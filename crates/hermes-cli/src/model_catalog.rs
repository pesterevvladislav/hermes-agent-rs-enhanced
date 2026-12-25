//! Model discovery for the CLI and the interactive picker.

use std::collections::{BTreeSet, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::Duration;

use hermes_agent::agent_builder::{configured_key, parse_model_string, provider_api_key_from_env};
use hermes_agent::ollama::OllamaProvider;
use hermes_agent::{auth, CodexProvider};
use hermes_config::{hermes_home, GatewayConfig};
use hermes_core::AgentError;
use hermes_intelligence::models_dev::cache;
use serde_json::{json, Value};

const PROVIDERS: [&str; 3] = ["anthropic", "openai-codex", "openrouter"];
// Match Hermes' provider catalog lifetime and discovery timeouts.
const CACHE_TTL: Duration = Duration::from_secs(3600);
/// Bounds a hung remote server; a closed local port fails at once.
const OLLAMA_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) fn home(config: &GatewayConfig) -> PathBuf {
    config
        .home_dir
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(hermes_home)
}

pub(crate) fn configured(config: &GatewayConfig, current: &str) -> Vec<String> {
    let mut models = BTreeSet::from([current.to_owned()]);
    models.extend(config.model.iter().cloned());
    for (provider, cfg) in &config.llm_providers {
        let custom = format!("custom:{provider}:");
        let prefix = if current.starts_with(&custom)
            || config
                .model
                .as_ref()
                .is_some_and(|m| m.starts_with(&custom))
            || provider == "opencode-console"
        {
            custom
        } else {
            format!("{provider}:")
        };
        for id in cfg.model.iter().chain(cfg.models.keys()) {
            if valid_id(id) {
                models.insert(format!("{prefix}{id}"));
            }
        }
    }
    models.into_iter().collect()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.contains(char::is_control) && !id.contains(char::is_whitespace)
}

pub async fn models(config: &GatewayConfig, current: &str) -> Vec<String> {
    let mut models = configured(config, current);
    // The local server is asked in parallel: a closed port fails at once, so
    // the menu waits no longer than for the slowest catalog.
    let (catalogs, local) = futures::future::join(
        futures::future::join_all(PROVIDERS.map(|provider| async move {
            let mut source = match Source::new(config, provider) {
                Ok(Some(source)) => source,
                Ok(None) => return Vec::new(),
                Err(e) => {
                    tracing::warn!(provider, "Catalog credentials unavailable: {e}");
                    return Vec::new();
                }
            };
            if source.oauth && source.cached().is_none() {
                match auth::resolve_at(&home(config), provider, None).await {
                    Ok(Some(credential)) => source.token = credential.access_token,
                    Ok(None) => return Vec::new(),
                    Err(e) => {
                        tracing::warn!(provider, "Catalog login unavailable: {e}");
                        return source.ids(false).unwrap_or_default();
                    }
                }
            }
            source.discover().await
        })),
        ollama_models(config),
    )
    .await;
    for (provider, ids) in PROVIDERS.into_iter().zip(catalogs) {
        models.extend(ids.into_iter().map(|id| format!("{provider}:{id}")));
    }
    models.extend(local);
    models.sort();
    models.dedup();
    models
}

/// `ollama:<name>` for each model the local (or configured) server holds. A
/// server that does not answer adds nothing and prints nothing; there is no
/// cache because a model may have been pulled a minute ago.
async fn ollama_models(config: &GatewayConfig) -> Vec<String> {
    let provider = OllamaProvider::from_config(
        config.llm_providers.get("ollama"),
        configured_key(config, "ollama"),
        "",
    );
    provider
        .list_models(OLLAMA_TIMEOUT)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|name| valid_id(name))
        .map(|name| format!("ollama:{name}"))
        .collect()
}

pub fn validate(config: &GatewayConfig, model: &str) -> Result<(), AgentError> {
    let (provider, id) = parse_model_string(model);
    if !valid_id(id) || !valid_id(provider) {
        return Err(AgentError::Config("Invalid provider or model".into()));
    }
    // The server holds the models; one that is missing gets its own error
    // from the server (`ollama pull`), so no list is checked here.
    if provider == "ollama" {
        return Ok(());
    }
    if let Some(source) = Source::new(config, provider)? {
        return source.validate(id);
    }
    if let Some(cfg) = config.llm_providers.get(provider) {
        if !cfg.models.is_empty()
            && !cfg.models.contains_key(id)
            && cfg.model.as_deref() != Some(id)
        {
            return Err(AgentError::Config(format!("Unknown model: {model}")));
        }
    }
    Ok(())
}

struct Source<'a> {
    provider: &'a str,
    url: String,
    token: String,
    oauth: bool,
    cache: PathBuf,
}

impl<'a> Source<'a> {
    fn new(config: &GatewayConfig, provider: &'a str) -> Result<Option<Self>, AgentError> {
        let default = match provider {
            "anthropic" => "https://api.anthropic.com",
            "openai-codex" => auth::CODEX_URL,
            "openrouter" => "https://openrouter.ai/api/v1",
            _ => return Ok(None),
        };
        let cfg = config.llm_providers.get(provider);
        let base = cfg
            .and_then(|c| c.base_url.as_deref())
            .unwrap_or(default)
            .trim_end_matches('/');
        let url = if provider == "anthropic" && !base.ends_with("/v1") {
            format!("{base}/v1/models")
        } else {
            format!("{base}/models")
        };
        let explicit = cfg
            .and_then(|c| c.api_key.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let standard =
            base == default || (provider == "anthropic" && base == "https://api.anthropic.com/v1");
        let (token, oauth) = if let Some(key) = explicit {
            (key, false)
        } else if !standard {
            // Stored credentials belong to the provider's own endpoint.
            return Ok(None);
        } else if let Some(key) = provider_api_key_from_env(provider) {
            (key, false)
        } else if let Some((_, credential)) = auth::lookup(&home(config), provider)? {
            (
                credential.access_token,
                credential.token_type.eq_ignore_ascii_case("bearer"),
            )
        } else {
            return Ok(None);
        };
        Ok(Some(Self {
            provider,
            url,
            token,
            oauth,
            cache: home(config)
                .join("cache")
                .join(format!("models-{provider}.json")),
        }))
    }

    fn identity(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        (&self.url, &self.token).hash(&mut hash);
        hash.finish()
    }

    fn ids(&self, fresh: bool) -> Option<Vec<String>> {
        let modified = self.cache.metadata().ok()?.modified().ok()?;
        if fresh && modified.elapsed().ok()? >= CACHE_TTL {
            return None;
        }
        let data = cache::load(&self.cache)?;
        if data["identity"].as_u64()? != self.identity() {
            return None;
        }
        let ids: Vec<String> = serde_json::from_value(data["models"].clone()).ok()?;
        (!ids.is_empty() && ids.iter().all(|id| valid_id(id))).then_some(ids)
    }

    fn cached(&self) -> Option<Vec<String>> {
        self.ids(true)
    }

    fn validate(&self, id: &str) -> Result<(), AgentError> {
        if self
            .cached()
            .is_some_and(|models| !models.iter().any(|m| m == id))
        {
            return Err(AgentError::Config(format!(
                "Unknown model: {}:{id}",
                self.provider
            )));
        }
        Ok(())
    }

    async fn discover(&self) -> Vec<String> {
        if let Some(ids) = self.cached() {
            return ids;
        }
        match self.fetch().await {
            Ok(ids) if !ids.is_empty() => {
                let data = json!({"identity": self.identity(), "models": ids});
                if let Err(e) = cache::save(&self.cache, &data) {
                    tracing::warn!(provider = self.provider, "Cannot cache models: {e}");
                }
                ids
            }
            _ => {
                tracing::warn!(
                    provider = self.provider,
                    "Model catalog unavailable, using cached models"
                );
                self.ids(false).unwrap_or_default()
            }
        }
    }

    async fn fetch(&self) -> Result<Vec<String>, reqwest::Error> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(if self.provider == "openai-codex" {
                10
            } else {
                5
            }))
            .build()?;
        let request = || client.get(&self.url);
        if self.provider == "openai-codex" {
            // Match agent/model_metadata.py::_codex_catalog_urls for account discovery.
            for version in ["99.0.0", "0.0.0"] {
                let response = request()
                    .headers(CodexProvider::subscription_headers(&self.token))
                    .bearer_auth(&self.token)
                    .query(&[("client_version", version)])
                    .send()
                    .await?;
                if response.status() == reqwest::StatusCode::BAD_REQUEST {
                    continue;
                }
                let data: Value = response.error_for_status()?.json().await?;
                let ids: Vec<_> = data["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|m| !matches!(m["visibility"].as_str(), Some("hidden" | "hide")))
                    .filter_map(|m| {
                        m["slug"]
                            .as_str()
                            .filter(|s| valid_id(s))
                            .map(str::to_owned)
                    })
                    .collect();
                if !ids.is_empty() {
                    return Ok(ids);
                }
            }
            return Ok(Vec::new());
        }
        let mut ids = Vec::new();
        let mut cursors = HashSet::new();
        let mut cursor = None;
        loop {
            let mut req = request();
            if self.provider == "anthropic" {
                req = req
                    .header("anthropic-version", "2023-06-01")
                    .query(&[("limit", "1000")]);
                req = if self.oauth {
                    req.bearer_auth(&self.token)
                        .header("anthropic-beta", auth::ANTHROPIC_OAUTH_BETAS)
                } else {
                    req.header("x-api-key", &self.token)
                };
                if let Some(after) = cursor {
                    req = req.query(&[("after_id", after)]);
                }
            } else {
                req = req.bearer_auth(&self.token);
            }
            let page: Value = req.send().await?.error_for_status()?.json().await?;
            let Some(rows) = page["data"].as_array() else {
                return Ok(Vec::new());
            };
            ids.extend(
                rows.iter()
                    .filter_map(|m| m["id"].as_str().filter(|s| valid_id(s)).map(str::to_owned)),
            );
            if page["has_more"] != true {
                return Ok(ids);
            }
            let Some(last) = page["last_id"].as_str().filter(|s| valid_id(s)) else {
                return Ok(Vec::new());
            };
            if self.provider != "anthropic"
                || cursors.len() >= 20
                || !cursors.insert(last.to_owned())
            {
                return Ok(Vec::new());
            }
            cursor = Some(last.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn anthropic_pages_are_cached_without_secrets_and_checked_before_switching() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("x-api-key", "fixture"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"id": "claude-opus-5-5"}], "has_more": true, "last_id": "cursor"
            })))
            .with_priority(2)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(query_param("after_id", "cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"id": "claude-sonnet-5-5"}]
            })))
            .with_priority(1)
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let source = Source {
            provider: "anthropic",
            url: format!("{}/v1/models", server.uri()),
            token: "fixture".into(),
            oauth: false,
            cache: dir.path().join("cache.json"),
        };
        for _ in 0..2 {
            assert_eq!(
                source.discover().await,
                ["claude-opus-5-5", "claude-sonnet-5-5"]
            );
        }
        assert!(source.validate("claude-sonnet-5-5").is_ok());
        assert!(source.validate("unknown").is_err());
        assert!(!std::fs::read_to_string(&source.cache)
            .unwrap()
            .contains("fixture"));
        let changed = Source {
            token: "other".into(),
            ..source
        };
        assert!(changed.cached().is_none());
    }

    #[tokio::test]
    async fn openrouter_uses_custom_config_dir_and_keeps_model_namespace() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .and(header("authorization", "Bearer fixture"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"id": "anthropic/claude-fable-5.2"}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = GatewayConfig::default();
        cfg.home_dir = Some(dir.path().display().to_string());
        let p = cfg.llm_providers.entry("openrouter".into()).or_default();
        p.api_key = Some("fixture".into());
        p.base_url = Some(server.uri());
        let source = Source::new(&cfg, "openrouter").unwrap().unwrap();
        assert!(source.cache.starts_with(dir.path()));
        assert_eq!(source.discover().await, ["anthropic/claude-fable-5.2"]);
        assert!(validate(&cfg, "openrouter:anthropic/claude-fable-5.2").is_ok());
        assert!(validate(&cfg, "openrouter:missing").is_err());
    }

    #[tokio::test]
    async fn codex_uses_subscription_catalog_and_omits_hidden_models() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("client_version", "99.0.0"))
            .and(header("authorization", "Bearer fixture"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [{"slug": "gpt-6.2-sol"}, {"slug": "hidden", "visibility": "hide"}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let source = Source {
            provider: "openai-codex",
            url: format!("{}/models", server.uri()),
            token: "fixture".into(),
            oauth: true,
            cache: dir.path().join("cache.json"),
        };
        assert_eq!(source.discover().await, ["gpt-6.2-sol"]);
    }

    #[tokio::test]
    async fn ollama_models_get_the_ollama_prefix_from_the_server_list() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [{"name": "qwen:latest"}, {"name": "llama3.2:3b"}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let mut cfg = GatewayConfig::default();
        cfg.llm_providers
            .entry("ollama".into())
            .or_default()
            .base_url = Some(server.uri());

        assert_eq!(
            ollama_models(&cfg).await,
            ["ollama:qwen:latest", "ollama:llama3.2:3b"]
        );
    }

    #[tokio::test]
    async fn closed_ollama_port_adds_no_models_and_does_not_wait() {
        // Bind and drop: the port is free, so a connect is refused at once.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut cfg = GatewayConfig::default();
        cfg.llm_providers
            .entry("ollama".into())
            .or_default()
            .base_url = Some(format!("http://127.0.0.1:{port}"));
        let started = std::time::Instant::now();

        assert!(ollama_models(&cfg).await.is_empty());
        // A server that made the call wait would end it at the request timeout, so
        // the bound is that timeout: the widest bound that still tells the cases apart.
        assert!(started.elapsed() < OLLAMA_TIMEOUT);
    }

    #[test]
    fn validate_accepts_any_valid_ollama_id() {
        let mut cfg = GatewayConfig::default();
        cfg.llm_providers
            .entry("ollama".into())
            .or_default()
            .models
            .insert("qwen:latest".into(), json!({}));

        // A model that is not pulled gets its error from the server.
        assert!(validate(&cfg, "ollama:never-pulled:7b").is_ok());
        assert!(validate(&cfg, "ollama:").is_err());
        assert!(validate(&cfg, "ollama:two words").is_err());
    }

    #[test]
    fn opencode_models_keep_the_custom_prefix_and_reject_missing_ids() {
        let mut cfg = GatewayConfig::default();
        cfg.model = Some("custom:opencode-console:opencode-go/muse-ember-1.1".into());
        let p = cfg
            .llm_providers
            .entry("opencode-console".into())
            .or_default();
        p.models
            .insert("opencode-go/muse-ember-1.1".into(), json!({}));
        let current = cfg.model.as_deref().unwrap();
        assert_eq!(configured(&cfg, current), [current]);
        assert!(validate(&cfg, current).is_ok());
        assert!(validate(&cfg, "custom:opencode-console:bad").is_err());
    }
}

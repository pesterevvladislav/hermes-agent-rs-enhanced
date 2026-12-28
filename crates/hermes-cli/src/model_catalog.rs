//! Model discovery for the CLI and the interactive picker.

use std::collections::{BTreeSet, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

use hermes_agent::agent_builder::{configured_key, parse_model_string, provider_api_key_from_env};
use hermes_agent::ollama::OllamaProvider;
use hermes_agent::{auth, CodexProvider};
use hermes_config::{hermes_home, GatewayConfig};
use hermes_core::AgentError;
use hermes_intelligence::models_dev::cache;
use serde_json::{json, Value};

use crate::i18n::Translator;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
}

const PROVIDERS: [&str; 4] = ["anthropic", "openai-codex", "openai", "openrouter"];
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

pub(crate) fn catalog_url(provider: &str, base: &str, has_explicit_key: bool) -> String {
    let default = match provider {
        "anthropic" => "https://api.anthropic.com",
        "openai-codex" => auth::CODEX_URL,
        "openai" => "https://api.openai.com/v1",
        "openrouter" => "https://openrouter.ai/api/v1",
        _ => base,
    };
    let base = if has_explicit_key {
        base.trim_end_matches('/')
    } else {
        default.trim_end_matches('/')
    };
    if provider == "anthropic" && !base.ends_with("/v1") {
        format!("{base}/v1/models")
    } else {
        format!("{base}/models")
    }
}

/// `[Paid $2/$10]`: USD for 1M input and 1M output tokens.
fn paid_tag(tr: &Translator, input: f64, output: f64) -> String {
    let (input, output) = (input.to_string(), output.to_string());
    tr.text("pickers.model.tag.paid", &[&input, &output])
}

pub(crate) fn parse_console_catalog(data: &Value, tr: &Translator) -> Vec<ModelOption> {
    let mut out = Vec::new();
    for group in ["opencode-go", "opencode"] {
        let Some(models) = data
            .get(group)
            .and_then(|g| g.get("models"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        let mut keys: Vec<&String> = models.keys().collect();
        keys.sort();
        for mid in keys {
            let entry = &models[mid];
            if entry.get("type").and_then(Value::as_str) != Some("chat") {
                continue;
            }
            if !valid_id(mid) {
                continue;
            }
            let in_p = entry
                .pointer("/cost/text/input/price")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let out_p = entry
                .pointer("/cost/text/output/price")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            if group == "opencode-go" {
                out.push(ModelOption {
                    id: format!("opencode-go/{mid}"),
                    label: format!("{} {mid}", tr.text("pickers.model.tag.plan", &["Go"])),
                });
            } else if in_p <= 0.0 && out_p <= 0.0 {
                out.push(ModelOption {
                    id: mid.to_string(),
                    label: format!("{} {mid}", tr.text("pickers.model.tag.free", &[])),
                });
            } else {
                out.push(ModelOption {
                    id: mid.to_string(),
                    label: format!("{} {mid}", paid_tag(tr, in_p, out_p)),
                });
            }
        }
    }
    out
}

async fn custom_provider_models(
    config: &GatewayConfig,
    provider: &str,
    cfg: &hermes_config::config::LlmProviderConfig,
) -> Vec<ModelOption> {
    if !cfg.discover_models_enabled() {
        return Vec::new();
    }
    let command = cfg
        .key_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let base_url = match cfg.base_url.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => s.to_owned(),
        _ => return Vec::new(),
    };

    // Token: configured api_key first, then key_cmd.
    let token = if let Some(t) = configured_key(config, provider) {
        t
    } else if let Some(command) = command {
        match hermes_agent::agent_builder::run_key_cmd(&command, Duration::from_secs(10)).await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(provider, "Catalog key_cmd unavailable: {e}");
                return Vec::new();
            }
        }
    } else {
        return Vec::new();
    };
    if token.trim().is_empty() {
        return Vec::new();
    }
    let token = token.trim().to_owned();

    let url = match reqwest::Url::parse(&base_url) {
        Ok(u) => u,
        Err(_) => return Vec::new(),
    };
    let console_url = format!(
        "{}/console/api/v1/models",
        url.origin().ascii_serialization()
    );
    let flat_url = format!("{}/models", base_url.trim_end_matches('/'));

    // Headers from extra_headers, plus a User-Agent when they name none.
    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in &cfg.extra_headers {
        if let (Ok(name), Ok(val)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }
    if !headers.contains_key(reqwest::header::USER_AGENT) {
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("HermesAgent/1.0.3"),
        );
    }

    // Cache path + identity.
    let cache_path = home(config)
        .join("cache")
        .join(format!("models-{provider}-catalog.json"));
    // The cache holds finished labels, so it belongs to one interface language.
    let language = config.display.language.as_deref().unwrap_or_default();
    let tr = Translator::new(language);
    let mut hasher = DefaultHasher::new();
    (console_url.clone(), token.clone(), language).hash(&mut hasher);
    let identity = hasher.finish();

    // Fresh cache hit.
    if let Ok(meta) = cache_path.metadata() {
        if let Ok(modified) = meta.modified() {
            if modified.elapsed().unwrap_or(Duration::MAX) < CACHE_TTL {
                if let Some(data) = cache::load(&cache_path) {
                    if data.get("identity").and_then(Value::as_u64) == Some(identity) {
                        if let Some(arr) = data.get("models").and_then(Value::as_array) {
                            let mut opts = Vec::new();
                            for m in arr {
                                let id = m.get("id").and_then(Value::as_str).unwrap_or("");
                                let label = m.get("label").and_then(Value::as_str).unwrap_or("");
                                if !id.is_empty() {
                                    opts.push(ModelOption {
                                        id: id.to_owned(),
                                        label: label.to_owned(),
                                    });
                                }
                            }
                            if !opts.is_empty() && opts.iter().all(|o| !o.id.is_empty()) {
                                return opts;
                            }
                        }
                    }
                }
            }
        }
    }

    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
    {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };

    // Request 1: console catalog.
    if let Ok(resp) = client
        .get(&console_url)
        .bearer_auth(&token)
        .headers(headers.clone())
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>().await {
                let parsed = parse_console_catalog(&v, &tr);
                if !parsed.is_empty() {
                    let full: Vec<ModelOption> = parsed
                        .into_iter()
                        .map(|m| ModelOption {
                            id: format!("custom:{provider}:{}", m.id),
                            label: m.label,
                        })
                        .collect();
                    let data = json!({
                        "identity": identity,
                        "models": full.iter().map(|m| json!({"id": m.id, "label": m.label})).collect::<Vec<_>>()
                    });
                    if let Err(e) = cache::save(&cache_path, &data) {
                        tracing::warn!(provider, "Cannot cache models: {e}");
                    }
                    return full;
                }
            }
        }
    }

    // Request 2: flat /models fallback.
    if let Ok(resp) = client
        .get(&flat_url)
        .bearer_auth(&token)
        .headers(headers.clone())
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>().await {
                let mut ids: BTreeSet<String> = BTreeSet::new();
                if let Some(arr) = v.get("data").and_then(Value::as_array) {
                    for m in arr {
                        if let Some(id) = m.get("id").and_then(Value::as_str) {
                            if valid_id(id) {
                                ids.insert(id.to_owned());
                            }
                        }
                    }
                }
                let opts: Vec<ModelOption> = ids
                    .into_iter()
                    .map(|id| ModelOption {
                        id: format!("custom:{provider}:{id}"),
                        label: id,
                    })
                    .collect();
                if !opts.is_empty() {
                    return opts;
                }
            }
        }
    }

    // Stale cache fallback (ignore TTL, check identity + non-empty).
    if let Some(data) = cache::load(&cache_path) {
        if data.get("identity").and_then(Value::as_u64) == Some(identity) {
            if let Some(arr) = data.get("models").and_then(Value::as_array) {
                let mut opts = Vec::new();
                for m in arr {
                    let id = m.get("id").and_then(Value::as_str).unwrap_or("");
                    let label = m.get("label").and_then(Value::as_str).unwrap_or("");
                    if !id.is_empty() {
                        opts.push(ModelOption {
                            id: id.to_owned(),
                            label: label.to_owned(),
                        });
                    }
                }
                if !opts.is_empty() && opts.iter().all(|o| !o.id.is_empty()) {
                    return opts;
                }
            }
        }
    }

    Vec::new()
}

async fn load_models_dev(home_dir: &Path) -> Option<Value> {
    let path = home_dir.join("cache").join("models_dev.json");
    if let Some(data) = hermes_intelligence::models_dev::cache::load(&path) {
        if let Some(obj) = data.as_object() {
            let has_anthropic = obj
                .get("anthropic")
                .and_then(|p| p.get("models"))
                .and_then(Value::as_object)
                .map(|m| !m.is_empty())
                .unwrap_or(false);
            let has_openai = obj
                .get("openai")
                .and_then(|p| p.get("models"))
                .and_then(Value::as_object)
                .map(|m| !m.is_empty())
                .unwrap_or(false);
            if has_anthropic || has_openai {
                return Some(data);
            }
        }
    }
    let client = hermes_intelligence::models_dev::client::ModelsDevClient::new(
        hermes_intelligence::models_dev::client::MODELS_DEV_URL,
        &path,
    );
    match tokio::time::timeout(Duration::from_secs(5), client.fetch(false)).await {
        Ok(v) if v.is_object() && !v.as_object().unwrap().is_empty() => Some(v),
        _ => None,
    }
}

pub(crate) fn enrich_standard_models(
    provider: &str,
    oauth: bool,
    ids: Vec<String>,
    mdev_models: Option<&serde_json::Map<String, Value>>,
    tr: &Translator,
) -> Vec<ModelOption> {
    let filtered: Vec<String> = if provider == "openai" {
        if let Some(map) = mdev_models {
            if !map.is_empty() {
                ids.into_iter()
                    .filter(|id| {
                        if let Some(entry) = map.get(id) {
                            let tool_call = entry
                                .get("tool_call")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let output_text = entry
                                .pointer("/modalities/output")
                                .and_then(Value::as_array)
                                .map(|a| a.iter().any(|v| v.as_str() == Some("text")))
                                .unwrap_or(false);
                            let deprecated =
                                entry.get("status").and_then(Value::as_str) == Some("deprecated");
                            tool_call && output_text && !deprecated
                        } else {
                            false
                        }
                    })
                    .collect()
            } else {
                ids
            }
        } else {
            ids
        }
    } else {
        ids
    };

    filtered
        .into_iter()
        .map(|id| {
            let label = match provider {
                "openai-codex" => {
                    let tag = tr.text("pickers.model.tag.plan", &["Codex"]);
                    format!("{tag} openai-codex:{id}")
                }
                "anthropic" if oauth => {
                    let tag = tr.text("pickers.model.tag.plan", &["Claude"]);
                    format!("{tag} anthropic:{id}")
                }
                "anthropic" => {
                    if let Some(map) = mdev_models {
                        if let Some(entry) = map.get(&id) {
                            if let (Some(in_p), Some(out_p)) = (
                                entry.pointer("/cost/input").and_then(Value::as_f64),
                                entry.pointer("/cost/output").and_then(Value::as_f64),
                            ) {
                                format!("{} anthropic:{id}", paid_tag(tr, in_p, out_p))
                            } else {
                                format!("anthropic:{id}")
                            }
                        } else {
                            format!("anthropic:{id}")
                        }
                    } else {
                        format!("anthropic:{id}")
                    }
                }
                "openai" => {
                    if let Some(map) = mdev_models {
                        if let Some(entry) = map.get(&id) {
                            if let (Some(in_p), Some(out_p)) = (
                                entry.pointer("/cost/input").and_then(Value::as_f64),
                                entry.pointer("/cost/output").and_then(Value::as_f64),
                            ) {
                                format!("{} openai:{id}", paid_tag(tr, in_p, out_p))
                            } else {
                                format!("openai:{id}")
                            }
                        } else {
                            format!("openai:{id}")
                        }
                    } else {
                        format!("openai:{id}")
                    }
                }
                _ => format!("{provider}:{id}"),
            };
            ModelOption {
                id: format!("{provider}:{id}"),
                label,
            }
        })
        .collect()
}

pub async fn models(config: &GatewayConfig, current: &str) -> Vec<ModelOption> {
    let mut out: Vec<ModelOption> = configured(config, current)
        .into_iter()
        .map(|id| ModelOption {
            label: id.clone(),
            id,
        })
        .collect();
    // Custom providers with key_cmd discovery run in parallel with static catalogs.
    let custom_providers: Vec<(&str, &hermes_config::config::LlmProviderConfig)> = config
        .llm_providers
        .iter()
        .filter(|(_, cfg)| cfg.discover_models_enabled())
        .map(|(name, cfg)| (name.as_str(), cfg))
        .collect();
    // The local server is asked in parallel: a closed port fails at once, so
    // the menu waits no longer than for the slowest catalog.
    let (catalogs, local, customs, mdev) = futures::future::join4(
        futures::future::join_all(PROVIDERS.map(|provider| async move {
            let mut source = match Source::new(config, provider) {
                Ok(Some(source)) => source,
                Ok(None) => return (false, Vec::new()),
                Err(e) => {
                    tracing::warn!(provider, "Catalog credentials unavailable: {e}");
                    return (false, Vec::new());
                }
            };
            let oauth = source.oauth;
            if oauth && source.cached().is_none() {
                match auth::resolve_at(&home(config), provider, None).await {
                    Ok(Some(credential)) => source.token = credential.access_token,
                    Ok(None) => return (oauth, Vec::new()),
                    Err(e) => {
                        tracing::warn!(provider, "Catalog login unavailable: {e}");
                        return (oauth, source.ids(false).unwrap_or_default());
                    }
                }
            }
            (oauth, source.discover().await)
        })),
        ollama_models(config),
        futures::future::join_all(
            custom_providers
                .iter()
                .map(|(name, cfg)| custom_provider_models(config, name, cfg)),
        ),
        load_models_dev(&home(config)),
    )
    .await;
    let tr = Translator::new(config.display.language.as_deref().unwrap_or_default());
    for (provider, (oauth, ids)) in PROVIDERS.into_iter().zip(catalogs) {
        let mdev_models = mdev
            .as_ref()
            .and_then(|v| v.get(provider))
            .and_then(|p| p.get("models"))
            .and_then(Value::as_object);
        let options = enrich_standard_models(provider, oauth, ids, mdev_models, &tr);
        out.extend(options);
    }
    for s in local {
        out.push(ModelOption {
            id: s.clone(),
            label: s,
        });
    }
    for ((name, _), live) in custom_providers.into_iter().zip(customs) {
        if live.is_empty() {
            continue;
        }
        let prefix = format!("custom:{name}:");
        out.retain(|o| !o.id.starts_with(&prefix));
        out.extend(live);
    }
    out.sort_by(|a, b| a.label.cmp(&b.label));
    let mut seen = HashSet::new();
    out.retain(|m| seen.insert(m.id.clone()));
    out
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
        if cfg.discover_models_enabled() && cfg.key_cmd.is_some() {
            return Ok(());
        }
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
            "openai" => "https://api.openai.com/v1",
            "openrouter" => "https://openrouter.ai/api/v1",
            _ => return Ok(None),
        };
        let cfg = config.llm_providers.get(provider);
        let base = cfg
            .and_then(|c| c.base_url.as_deref())
            .unwrap_or(default)
            .trim_end_matches('/');
        let explicit = cfg
            .and_then(|c| c.api_key.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let has_explicit = explicit.is_some();
        let url = catalog_url(provider, base, has_explicit);
        let (token, oauth) = if let Some(key) = explicit {
            let oauth = provider == "anthropic" && key.starts_with("sk-ant-oat");
            (key, oauth)
        } else if let Some(key) = provider_api_key_from_env(provider) {
            let oauth = provider == "anthropic" && key.starts_with("sk-ant-oat");
            (key, oauth)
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

    #[test]
    fn console_catalog_labels_free_paid_and_go_subscription_models() {
        let data = json!({
            "opencode": {"models": {
                "free-a": {"type":"chat","cost":{"text":{"input":{"price":0},"output":{"price":0}}}},
                "paid-b": {"type":"chat","cost":{"text":{"input":{"price":1},"output":{"price":2.5}}}},
                "img": {"type":"image"}
            }},
            "opencode-go": {"models": {
                "go-c": {"type":"chat","cost":{"text":{"input":{"price":1},"output":{"price":1}}}}
            }}
        });
        let russian = parse_console_catalog(&data, &Translator::new("ru"));
        let labels: Vec<&str> = russian.iter().map(|m| m.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "[Подписка Go] go-c",
                "[Бесплатно] free-a",
                "[Платно $1/$2.5] paid-b"
            ]
        );
        let got = parse_console_catalog(&data, &Translator::new("en"));
        assert_eq!(
            got,
            vec![
                ModelOption {
                    id: "opencode-go/go-c".into(),
                    label: "[Go plan] go-c".into()
                },
                ModelOption {
                    id: "free-a".into(),
                    label: "[Free] free-a".into()
                },
                ModelOption {
                    id: "paid-b".into(),
                    label: "[Paid $1/$2.5] paid-b".into()
                },
            ]
        );
    }

    #[tokio::test]
    async fn custom_provider_console_catalog_replaces_static_and_caches_without_token() {
        let server = MockServer::start().await;
        let fixture = json!({
            "opencode": {"models": {
                "free-a": {"type":"chat","cost":{"text":{"input":{"price":0},"output":{"price":0}}}}
            }},
            "opencode-go": {"models": {
                "go-c": {"type":"chat","cost":{"text":{"input":{"price":1},"output":{"price":1}}}}
            }}
        });
        Mock::given(method("GET"))
            .and(path("/console/api/v1/models"))
            .and(header("authorization", "Bearer tok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(fixture.clone()))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = GatewayConfig::default();
        cfg.home_dir = Some(dir.path().display().to_string());
        let p = cfg
            .llm_providers
            .entry("opencode-console".into())
            .or_default();
        p.api_key = Some("tok".into());
        p.base_url = Some(format!("{}/inference/openai/v1", server.uri()));
        p.models.insert("stale-model".into(), json!({}));
        p.discover_models = Some(true);

        let got = models(&cfg, "custom:opencode-console:opencode-go/go-c").await;
        assert!(got.iter().any(|m| {
            m.id == "custom:opencode-console:opencode-go/go-c" && m.label == "[Go plan] go-c"
        }));
        assert!(!got
            .iter()
            .any(|m| m.id == "custom:opencode-console:stale-model"));

        let cache_path = dir
            .path()
            .join("cache")
            .join("models-opencode-console-catalog.json");
        let cache_text = std::fs::read_to_string(&cache_path).unwrap();
        assert!(!cache_text.contains("tok"));
    }

    #[tokio::test]
    async fn custom_provider_falls_back_to_flat_models() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/console/api/v1/models"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/inference/openai/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"id":"flat-model"}]
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = GatewayConfig::default();
        cfg.home_dir = Some(dir.path().display().to_string());
        let p = cfg
            .llm_providers
            .entry("opencode-console".into())
            .or_default();
        p.api_key = Some("tok".into());
        p.base_url = Some(format!("{}/inference/openai/v1", server.uri()));
        p.discover_models = Some(true);

        let got = models(&cfg, "custom:opencode-console:opencode-go/go-c").await;
        assert!(got
            .iter()
            .any(|m| m.id == "custom:opencode-console:flat-model"));
    }

    #[test]
    fn validate_custom_provider_with_key_cmd_allows_new_id() {
        let mut cfg = GatewayConfig::default();
        {
            let p = cfg
                .llm_providers
                .entry("opencode-console".into())
                .or_default();
            p.models
                .insert("opencode-go/muse-ember-1.1".into(), json!({}));
            p.key_cmd = Some("printf tok".into());
            p.discover_models = Some(true);
        }
        assert!(validate(&cfg, "custom:opencode-console:opencode-go/new-id").is_ok());

        cfg.llm_providers
            .get_mut("opencode-console")
            .unwrap()
            .discover_models = Some(false);
        assert!(validate(&cfg, "custom:opencode-console:bad").is_err());
    }

    #[tokio::test]
    async fn source_new_uses_canonical_url_with_proxy_base_and_oauth_token() {
        let dir = tempfile::tempdir().unwrap();
        let auth_dir = dir.path().join("auth");
        std::fs::create_dir_all(&auth_dir).unwrap();
        std::fs::write(
            auth_dir.join("tokens.json"),
            serde_json::to_string(&serde_json::json!({
                "anthropic": {
                    "provider": "anthropic",
                    "access_token": "sk-ant-oat-oauth-tok",
                    "token_type": "bearer"
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let mut cfg = GatewayConfig::default();
        cfg.home_dir = Some(dir.path().display().to_string());
        let p = cfg.llm_providers.entry("anthropic".into()).or_default();
        p.base_url = Some("http://127.0.0.1:8787/bili/https://api.anthropic.com".into());

        let source = Source::new(&cfg, "anthropic").unwrap().unwrap();
        assert_eq!(source.url, "https://api.anthropic.com/v1/models");
        assert_eq!(source.token, "sk-ant-oat-oauth-tok");
        assert!(source.oauth);
    }

    #[tokio::test]
    async fn source_new_preserves_custom_url_with_explicit_key() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = GatewayConfig::default();
        cfg.home_dir = Some(dir.path().display().to_string());
        let p = cfg.llm_providers.entry("openrouter".into()).or_default();
        p.api_key = Some("explicit-key".into());
        p.base_url = Some(server.uri());

        let source = Source::new(&cfg, "openrouter").unwrap().unwrap();
        assert_eq!(source.url, format!("{}/models", server.uri()));
    }

    #[tokio::test]
    async fn openai_source_fetches_and_caches_without_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .and(header("authorization", "Bearer fixture"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"id": "gpt-6-sol"}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = GatewayConfig::default();
        cfg.home_dir = Some(dir.path().display().to_string());
        let p = cfg.llm_providers.entry("openai".into()).or_default();
        p.api_key = Some("fixture".into());
        p.base_url = Some(server.uri());

        let source = Source::new(&cfg, "openai").unwrap().unwrap();
        assert_eq!(source.discover().await, ["gpt-6-sol"]);

        let cache_path = dir.path().join("cache").join("models-openai.json");
        let cache_text = std::fs::read_to_string(&cache_path).unwrap();
        assert!(!cache_text.contains("fixture"));
    }

    #[test]
    fn enrich_standard_models_filters_and_labels() {
        let mdev: serde_json::Map<String, Value> = serde_json::from_value(json!({
            "gpt-6-sol": {
                "tool_call": true,
                "modalities": {"output": ["text"]},
                "status": "active",
                "cost": {"input": 2.0, "output": 10.0}
            },
            "text-embedding-3-large": {
                "tool_call": false,
                "modalities": {"output": ["text"]},
                "status": "active"
            },
            "whisper-1": {
                "tool_call": true,
                "modalities": {"output": ["audio"]},
                "status": "active"
            },
            "gpt-old": {
                "tool_call": true,
                "modalities": {"output": ["text"]},
                "status": "deprecated",
                "cost": {"input": 1.0, "output": 2.0}
            },
            "no-price": {
                "tool_call": true,
                "modalities": {"output": ["text"]},
                "status": "active"
            }
        }))
        .unwrap();

        let ids = vec![
            "gpt-6-sol".to_string(),
            "text-embedding-3-large".to_string(),
            "whisper-1".to_string(),
            "gpt-old".to_string(),
            "no-price".to_string(),
        ];
        let tr = Translator::new("en");
        let opts = enrich_standard_models("openai", false, ids, Some(&mdev), &tr);
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].label, "[Paid $2/$10] openai:gpt-6-sol");
        assert_eq!(opts[1].label, "openai:no-price");

        let codex = enrich_standard_models(
            "openai-codex",
            false,
            vec!["gpt-6.2-sol".to_string()],
            None,
            &tr,
        );
        assert_eq!(codex[0].label, "[Codex plan] openai-codex:gpt-6.2-sol");

        let anthropic_mdev: serde_json::Map<String, Value> = serde_json::from_value(json!({
            "claude-opus-5-6": {
                "cost": {"input": 4.0, "output": 20.0}
            }
        }))
        .unwrap();
        let anthropic_oauth = enrich_standard_models(
            "anthropic",
            true,
            vec!["claude-opus-5-6".to_string()],
            Some(&anthropic_mdev),
            &tr,
        );
        assert_eq!(
            anthropic_oauth[0].label,
            "[Claude plan] anthropic:claude-opus-5-6"
        );

        let anthropic_key = enrich_standard_models(
            "anthropic",
            false,
            vec!["claude-opus-5-6".to_string()],
            Some(&anthropic_mdev),
            &tr,
        );
        assert_eq!(
            anthropic_key[0].label,
            "[Paid $4/$20] anthropic:claude-opus-5-6"
        );

        let fallback = enrich_standard_models(
            "openai",
            false,
            vec!["a".to_string(), "b".to_string()],
            None,
            &tr,
        );
        assert_eq!(fallback.len(), 2);
        assert_eq!(fallback[0].label, "openai:a");
        assert_eq!(fallback[1].label, "openai:b");
    }
}

//! Credentials are scoped to one Rust installation, with profile overrides.
pub mod flows;
#[cfg(test)]
mod tests;

use chrono::{DateTime, Duration, Utc};
use hermes_core::AgentError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

pub const ANTHROPIC_OAUTH_BETAS: &str = concat!(
    "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,",
    "context-management-2025-06-27,per-turn-control-2026-07-01,",
    "mid-conversation-tool-changes-2026-07-01,inline-tools-2026-09-15,",
    "advisor-tool-2026-03-01,thinking-token-count-2026-05-13,",
    "advanced-tool-use-2025-11-20,effort-2025-11-24,fallback-credit-2026-06-01,",
    "dangerous-tool-use-2026-09-03,afk-mode-2026-01-31,extended-cache-ttl-2025-04-11"
);
pub const CODEX_URL: &str = "https://chatgpt.com/backend-api/codex";

#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthCredential {
    #[serde(default)]
    pub provider: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub token_type: String,
    pub scope: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

impl OAuthCredential {
    pub fn is_expired(&self, leeway_secs: i64) -> bool {
        self.expires_at
            .is_some_and(|exp| Utc::now() + Duration::seconds(leeway_secs) >= exp)
    }

    pub fn can_refresh(&self) -> bool {
        self.refresh_token
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }
}

pub fn login_error(provider: &str, reason: &str) -> AgentError {
    AgentError::AuthFailed(format!(
        "{provider}: {reason}. Run `hermes-rs auth login {provider}`"
    ))
}

fn io(e: std::io::Error) -> AgentError {
    AgentError::Io(e.to_string())
}

#[derive(Clone)]
pub struct FileTokenStore {
    pub path: PathBuf,
}

impl FileTokenStore {
    pub fn new(home: &Path) -> Self {
        Self {
            path: home.join("auth/tokens.json"),
        }
    }

    // Keep other providers' fields intact on refresh and refuse to overwrite corrupt data.
    fn read(&self) -> Result<BTreeMap<String, Value>, AgentError> {
        match fs::read(&self.path) {
            Ok(raw) => serde_json::from_slice(&raw).map_err(|_| {
                AgentError::Config(format!("Invalid token store {}", self.path.display()))
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(io(e)),
        }
    }

    pub fn get(&self, provider: &str) -> Result<Option<OAuthCredential>, AgentError> {
        let Some(value) = self.read()?.remove(provider) else {
            return Ok(None);
        };
        let mut credential: OAuthCredential = serde_json::from_value(value)
            .map_err(|_| login_error(provider, "invalid credential record"))?;
        if (!credential.provider.is_empty() && credential.provider != provider)
            || credential.access_token.trim().is_empty()
            || credential.access_token.contains(char::is_control)
        {
            return Err(login_error(provider, "invalid stored credential"));
        }
        credential.provider = provider.into();
        // Older CLI releases labelled manually entered API keys as bearer.
        if provider == "anthropic"
            && !credential.can_refresh()
            && !credential.access_token.starts_with("sk-ant-oat")
        {
            credential.token_type = "api_key".into();
        }
        Ok(Some(credential))
    }

    pub(crate) async fn lock(&self) -> Result<File, AgentError> {
        let path = self.path.with_extension("lock");
        tokio::task::spawn_blocking(move || {
            fs::create_dir_all(path.parent().unwrap()).map_err(io)?;
            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)
                .map_err(io)?;
            file.lock().map_err(io)?;
            Ok(file)
        })
        .await
        .map_err(|e| AgentError::Io(e.to_string()))?
    }

    pub(crate) fn save_locked(
        &self,
        _lock: &File,
        provider: &str,
        value: Option<Value>,
    ) -> Result<(), AgentError> {
        let mut entries = self.read()?;
        if let Some(value) = value {
            entries.insert(provider.to_owned(), value);
        } else if entries.remove(provider).is_none() {
            return Ok(());
        }
        let tmp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap()).map_err(io)?;
        serde_json::to_writer_pretty(tmp.as_file(), &entries)
            .map_err(|e| AgentError::Io(e.to_string()))?;
        tmp.as_file().sync_all().map_err(io)?;
        tmp.persist(&self.path).map_err(|e| io(e.error))?;
        Ok(())
    }

    pub async fn upsert(&self, cred: OAuthCredential) -> Result<(), AgentError> {
        let lock = self.lock().await?;
        self.save_locked(&lock, &cred.provider, Some(serde_json::json!(cred)))
    }

    pub async fn import_openrouter(&self, home: &Path) -> Result<(), AgentError> {
        let cred = import_openrouter(home)?;
        let lock = self.lock().await?;
        if self.get("openrouter")?.is_some() {
            return Err(AgentError::Config(
                "OpenRouter already has a stored credential".into(),
            ));
        }
        self.save_locked(&lock, "openrouter", Some(serde_json::json!(cred)))
    }

    pub async fn remove(&self, provider: &str) -> Result<(), AgentError> {
        let lock = self.lock().await?;
        self.save_locked(&lock, provider, None)
    }
}

pub fn lookup(
    home: &Path,
    provider: &str,
) -> Result<Option<(FileTokenStore, OAuthCredential)>, AgentError> {
    let local = FileTokenStore::new(home);
    if let Some(cred) = local.get(provider)? {
        return Ok(Some((local, cred)));
    }
    if let Some(parent) = home
        .parent()
        .filter(|p| p.ends_with("profiles"))
        .and_then(Path::parent)
    {
        let root = FileTokenStore::new(parent);
        return Ok(root.get(provider)?.map(|c| (root, c)));
    }
    Ok(None)
}

pub async fn resolve_at(
    home: &Path,
    provider: &str,
    rejected: Option<&str>,
) -> Result<Option<OAuthCredential>, AgentError> {
    let Some((store, cred)) = lookup(home, provider)? else {
        return Ok(None);
    };
    let needs_refresh = |c: &OAuthCredential| {
        c.is_expired(if c.can_refresh() { 30 } else { 0 })
            || rejected == Some(c.access_token.as_str())
    };
    if !needs_refresh(&cred) {
        return Ok(Some(cred));
    }
    // A concurrent profile may already have rotated the refresh token.
    let lock = store.lock().await?;
    let Some(cred) = store.get(provider)? else {
        return Ok(None);
    };
    if !needs_refresh(&cred) {
        return Ok(Some(cred));
    }
    if !cred.can_refresh() {
        return Err(login_error(provider, "credential expired or rejected"));
    }
    let fresh = flows::refresh(&cred).await.map_err(|err| match err {
        AgentError::AuthFailed(reason) => login_error(provider, &reason),
        other => other,
    })?;
    store.save_locked(&lock, provider, Some(serde_json::json!(fresh)))?;
    Ok(Some(fresh))
}

/// Import only the OpenRouter API key from this installation's copied Python config.
fn import_openrouter(home: &Path) -> Result<OAuthCredential, AgentError> {
    let data: Value = serde_json::from_slice(&fs::read(home.join("auth.json")).map_err(io)?)
        .map_err(|_| AgentError::Config("Invalid auth.json".into()))?;
    let key = data["credential_pool"]["openrouter"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["auth_type"] == "api_key" && entry["last_status"] != "dead")
        .filter(|entry| {
            entry["base_url"]
                .as_str()
                .is_none_or(|url| url.trim_end_matches('/') == "https://openrouter.ai/api/v1")
        })
        .filter_map(|entry| entry["access_token"].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty() && !s.contains(char::is_control))
        .ok_or_else(|| login_error("openrouter", "no OpenRouter key in auth.json"))?;
    Ok(OAuthCredential {
        provider: "openrouter".into(),
        access_token: key.into(),
        refresh_token: None,
        token_type: "api_key".into(),
        scope: None,
        expires_at: None,
    })
}

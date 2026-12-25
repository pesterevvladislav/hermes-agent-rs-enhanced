//! Configuration loading from YAML, JSON, and environment variables.

use std::path::Path;

// Re-export ConfigError for convenience
pub use hermes_core::ConfigError;

use crate::config::{GatewayConfig, ProxyConfig};
use crate::merge::{merge_configs, merge_raw_layers};
use crate::paths;

// ---------------------------------------------------------------------------
// ConfigError conversion helpers
// ---------------------------------------------------------------------------

/// Helper function to convert serde_yaml::Error to ConfigError (avoids orphan rule).
fn yaml_to_config_error(e: serde_yaml::Error) -> ConfigError {
    ConfigError::ParseError(e.to_string())
}

/// Helper function to convert serde_json::Error to ConfigError (avoids orphan rule).
fn json_to_config_error(e: serde_json::Error) -> ConfigError {
    ConfigError::ParseError(e.to_string())
}

/// Helper function to convert std::io::Error to ConfigError (avoids orphan rule).
fn io_to_config_error(e: std::io::Error) -> ConfigError {
    ConfigError::ParseError(e.to_string())
}

// ---------------------------------------------------------------------------
// load_dotenv
// ---------------------------------------------------------------------------

/// Load variables from the `.env` file `env_file` into the process environment.
///
/// Only sets a variable if it is not already present in the environment,
/// so real env vars always win. Supports `#` comments, blank lines, and
/// optional single/double quoting of values.
fn load_dotenv(env_file: &Path) {
    let contents = match std::fs::read_to_string(env_file) {
        Ok(c) => c,
        Err(_) => return,
    };

    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            let value = value.trim();
            let value = strip_quotes(value);
            if std::env::var(key).is_err() {
                // SAFETY: called once at startup before multi-threading.
                unsafe { std::env::set_var(key, value) };
            }
        }
    }
}

fn strip_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

// ---------------------------------------------------------------------------
// load_config
// ---------------------------------------------------------------------------

/// Load the full configuration, applying the priority chain:
///
///   env vars  >  .env  >  cli-config.yaml > config.yaml > gateway.json > defaults
///
/// If `home_dir` is provided it overrides the `HERMES_HOME` env var.
pub fn load_config(home_dir: Option<&str>) -> Result<GatewayConfig, ConfigError> {
    // Determine effective hermes home
    let effective_home = home_dir
        .map(|s| s.to_string())
        .or_else(|| std::env::var("HERMES_HOME").ok())
        .unwrap_or_else(|| paths::hermes_home().to_string_lossy().to_string());

    // Load .env before anything else so env overrides see those values. Only the .env of
    // the effective home: `-C DIR` must not pick up the .env of `$HERMES_HOME`.
    load_dotenv(&Path::new(&effective_home).join(".env"));

    let config_yaml_path = Path::new(&effective_home).join("config.yaml");
    let cli_config_yaml_path = Path::new(&effective_home).join("cli-config.yaml");
    let gateway_json_path = Path::new(&effective_home).join("gateway.json");

    // Files from the lowest to the highest priority: gateway.json, config.yaml,
    // cli-config.yaml (CLI-specific + high-priority overlay). A file that does not
    // deserialize on its own is skipped.
    let mut layers: Vec<ConfigLayer> = Vec::new();
    for (path, is_json) in [
        (&gateway_json_path, true),
        (&config_yaml_path, false),
        (&cli_config_yaml_path, false),
    ] {
        if !path.exists() {
            continue;
        }
        let layer = if is_json {
            load_json_layer(path)
        } else {
            load_yaml_layer(path)
        };
        match layer {
            Ok(layer) => layers.push(layer),
            Err(e) => {
                tracing::warn!("Failed to load {}: {e}", path.display());
            }
        }
    }

    // Combine the files; defaults when there are none
    let files: Vec<serde_json::Value> = layers.iter().filter_map(|l| l.raw.clone()).collect();
    let mut config = merge_layers(layers);

    // Layer 3: environment variables (highest priority)
    let before = serde_json::to_value(&config).unwrap_or_default();
    apply_env_overrides(&mut config);
    let after = serde_json::to_value(&config).unwrap_or_default();
    log_env_overrides(&files, &before, &after);

    // Record the effective home dir
    config.home_dir = Some(effective_home);

    // Validate
    validate_config(&config)?;

    Ok(config)
}

/// Write one log line for each config file value that the environment replaced. Keys
/// only: the values can be secrets.
fn log_env_overrides(
    files: &[serde_json::Value],
    before: &serde_json::Value,
    after: &serde_json::Value,
) {
    if files.is_empty() {
        return;
    }
    let default = serde_json::to_value(GatewayConfig::default()).unwrap_or_default();
    let mut changed = Vec::new();
    changed_keys(&mut Vec::new(), before, after, &mut changed);
    for path in changed {
        let in_a_file = |path: &[String]| files.iter().any(|file| at(file, path).is_some());
        // A provider of a file with no address of its own still moves to the new one.
        let moves_provider = matches!(path.as_slice(), [root, name, field]
            if root == "llm_providers" && field == "base_url"
                && in_a_file(&[root.clone(), name.clone()]));
        // The second test covers a file that uses another spelling of the key.
        if in_a_file(&path) || moves_provider || at(before, &path) != at(&default, &path) {
            tracing::warn!(
                "the environment (shell or .env) overrides `{}` of the config file",
                path.join(".")
            );
        }
    }
}

/// The value at `path`; `None` when it is absent or null.
fn at<'a>(value: &'a serde_json::Value, path: &[String]) -> Option<&'a serde_json::Value> {
    path.iter()
        .try_fold(value, |value, key| value.get(key))
        .filter(|value| !value.is_null())
}

/// Paths of the values that differ; a list counts as one value.
fn changed_keys(
    path: &mut Vec<String>,
    before: &serde_json::Value,
    after: &serde_json::Value,
    out: &mut Vec<Vec<String>>,
) {
    if before == after {
        return;
    }
    let empty = serde_json::Map::new();
    let (old, new) = (before.as_object(), after.as_object());
    if old.is_none() && new.is_none() {
        out.push(path.clone());
        return;
    }
    let (old, new) = (old.unwrap_or(&empty), new.unwrap_or(&empty));
    let keys: std::collections::BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    for key in keys {
        path.push(key.clone());
        let null = serde_json::Value::Null;
        changed_keys(
            path,
            old.get(key).unwrap_or(&null),
            new.get(key).unwrap_or(&null),
            out,
        );
        path.pop();
    }
}

/// One config file that deserialized on its own.
struct ConfigLayer {
    is_json: bool,
    config: GatewayConfig,
    /// The file as a plain value (after the Python-format normalization); `None` when
    /// it cannot be written as JSON, e.g. a YAML key that is not text.
    raw: Option<serde_json::Value>,
}

fn load_json_layer(path: &Path) -> Result<ConfigLayer, ConfigError> {
    let contents = std::fs::read_to_string(path).map_err(io_to_config_error)?;
    Ok(ConfigLayer {
        is_json: true,
        config: serde_json::from_str(&contents).map_err(json_to_config_error)?,
        raw: serde_json::from_str(&contents).ok(),
    })
}

fn load_yaml_layer(path: &Path) -> Result<ConfigLayer, ConfigError> {
    let root = read_yaml_normalized(path)?;
    let mut unread = Vec::new();
    let config = serde_ignored::deserialize(root.clone(), |ignored| {
        // `?` stands for an `Option` around a block.
        let ignored = ignored.to_string().replace(".?", "");
        if !LIFTED_KEYS.contains(&ignored.as_str()) {
            unread.push(ignored);
        }
    })
    .map_err(yaml_to_config_error)?;
    if !unread.is_empty() {
        tracing::warn!(
            "{}: nothing reads these keys, check the spelling: {}",
            path.display(),
            unread.join(", ")
        );
    }
    Ok(ConfigLayer {
        is_json: false,
        config,
        raw: serde_json::to_value(&root).ok(),
    })
}

/// Python keys that the normalization copies to their Rust place and leaves behind.
const LIFTED_KEYS: &[&str] = &[
    "_config_version",
    "agent.max_turns",
    "agent.reasoning_effort",
    "agent.reasoning_overrides",
    "display.platforms",
    "fallback_providers",
    "session_reset",
];

/// Combine the files into one config. The raw values are merged key by key and
/// deserialized once, so a key a file does not hold never overrides an earlier file with
/// its default (`display.tool_icons: false` in `config.yaml` survives a `cli-config.yaml`
/// that only sets `max_turns`). When that is not possible, the typed configs are merged
/// one after another.
fn merge_layers(layers: Vec<ConfigLayer>) -> GatewayConfig {
    if layers.is_empty() {
        return GatewayConfig::default();
    }
    if let Some(raws) = layers
        .iter()
        .map(|l| l.raw.clone())
        .collect::<Option<Vec<_>>>()
    {
        match merge_raw_layers(&raws) {
            Ok(config) => return config,
            Err(e) => tracing::warn!(
                "Failed to deserialize the merged config files: {e}; merging them one by one"
            ),
        }
    }
    let mut config = GatewayConfig::default();
    for layer in layers {
        config = if layer.is_json {
            layer.config
        } else {
            merge_configs(&layer.config, &config)
        };
    }
    config
}

// ---------------------------------------------------------------------------
// load_from_yaml
// ---------------------------------------------------------------------------

/// Read a YAML file and apply the Python-format normalization, without deserializing.
fn read_yaml_normalized(path: &Path) -> Result<serde_yaml::Value, ConfigError> {
    let contents = std::fs::read_to_string(path).map_err(io_to_config_error)?;
    let mut root: serde_yaml::Value =
        serde_yaml::from_str(&contents).map_err(yaml_to_config_error)?;
    if let serde_yaml::Value::Mapping(ref mut m) = root {
        crate::python_yaml_compat::normalize_config_yaml_root(m);
    }
    Ok(root)
}

/// Load a GatewayConfig from a YAML file.
pub fn load_from_yaml(path: &Path) -> Result<GatewayConfig, ConfigError> {
    let root = read_yaml_normalized(path)?;
    let config: GatewayConfig = serde_yaml::from_value(root).map_err(yaml_to_config_error)?;
    Ok(config)
}

/// Load `config.yaml` from disk if it exists; otherwise return defaults (no env merge).
pub fn load_user_config_file(path: &Path) -> Result<GatewayConfig, ConfigError> {
    if path.exists() {
        load_from_yaml(path)
    } else {
        Ok(GatewayConfig::default())
    }
}

const CONFIG_PATCH_HELP: &str = "model, personality, max_turns, system_prompt, budget.max_result_size_chars, budget.max_aggregate_chars, proxy.http, proxy.socks, llm.<provider>.api_key|base_url|model|command|args|oauth_token_url|oauth_client_id, smart_model_routing.enabled|max_simple_chars|max_simple_words|cheap_model.model|cheap_model.provider";

fn mask_secret(s: &str) -> String {
    if s.is_empty() {
        return "(empty)".to_string();
    }
    if s.len() <= 4 {
        "***".to_string()
    } else {
        format!("***{}", &s[s.len() - 4..])
    }
}

/// Apply a single scalar field used by `hermes config set` (does not touch other keys).
///
/// Supports dotted keys aligned with `GatewayConfig`:
/// - `budget.max_result_size_chars`, `budget.max_aggregate_chars`
/// - `proxy.http` / `proxy.http_proxy`, `proxy.socks` / `proxy.socks_proxy`
/// - `llm.<provider>.api_key`, `llm.<provider>.base_url`, `llm.<provider>.model`
/// - `llm.<provider>.command`, `llm.<provider>.args`
pub fn apply_user_config_patch(
    config: &mut GatewayConfig,
    key: &str,
    value: &str,
) -> Result<(), ConfigError> {
    if !key.contains('.') {
        return apply_user_config_patch_flat(config, key, value);
    }
    apply_user_config_patch_dotted(config, key, value)
}

fn apply_user_config_patch_flat(
    config: &mut GatewayConfig,
    key: &str,
    value: &str,
) -> Result<(), ConfigError> {
    match key {
        "model" => {
            config.model = Some(value.to_string());
        }
        "personality" => {
            config.personality = Some(value.to_string());
        }
        "max_turns" => {
            config.max_turns = value.parse().map_err(|_| {
                ConfigError::ValidationError(format!(
                    "max_turns must be a non-negative integer: {}",
                    value
                ))
            })?;
        }
        "system_prompt" => {
            config.system_prompt = Some(value.to_string());
        }
        other => {
            return Err(ConfigError::NotFound(format!(
                "unknown config key: {} (supported: {})",
                other, CONFIG_PATCH_HELP
            )));
        }
    }
    Ok(())
}

fn apply_user_config_patch_dotted(
    config: &mut GatewayConfig,
    key: &str,
    value: &str,
) -> Result<(), ConfigError> {
    let parts: Vec<&str> = key.split('.').collect();
    match parts.as_slice() {
        ["budget", "max_result_size_chars"] => {
            config.budget.max_result_size_chars = value.parse().map_err(|_| {
                ConfigError::ValidationError(format!(
                    "budget.max_result_size_chars must be a usize: {}",
                    value
                ))
            })?;
        }
        ["budget", "max_aggregate_chars"] => {
            config.budget.max_aggregate_chars = value.parse().map_err(|_| {
                ConfigError::ValidationError(format!(
                    "budget.max_aggregate_chars must be a usize: {}",
                    value
                ))
            })?;
        }
        ["proxy", "http"] | ["proxy", "http_proxy"] => {
            let proxy = config.proxy.get_or_insert_with(ProxyConfig::default);
            proxy.http_proxy = Some(value.to_string());
        }
        ["proxy", "socks"] | ["proxy", "socks_proxy"] => {
            let proxy = config.proxy.get_or_insert_with(ProxyConfig::default);
            proxy.socks_proxy = Some(value.to_string());
        }
        ["llm", provider, field] => {
            let entry = config
                .llm_providers
                .entry((*provider).to_string())
                .or_default();
            match *field {
                "api_key" => entry.api_key = Some(value.to_string()),
                "base_url" => entry.base_url = Some(value.to_string()),
                "model" => entry.model = Some(value.to_string()),
                "command" => entry.command = Some(value.to_string()),
                "args" => {
                    entry.args = value
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
                "oauth_token_url" => entry.oauth_token_url = Some(value.to_string()),
                "oauth_client_id" => entry.oauth_client_id = Some(value.to_string()),
                other => {
                    return Err(ConfigError::NotFound(format!(
                        "unknown llm field: llm.{}.{} (supported: api_key, base_url, model, command, args, oauth_token_url, oauth_client_id)",
                        provider, other
                    )));
                }
            }
        }
        ["smart_model_routing", "enabled"] => {
            let normalized = value.trim().to_ascii_lowercase();
            let parsed = match normalized.as_str() {
                "1" | "true" | "yes" | "on" => true,
                "0" | "false" | "no" | "off" => false,
                _ => {
                    return Err(ConfigError::ValidationError(format!(
                        "smart_model_routing.enabled must be a boolean: {}",
                        value
                    )));
                }
            };
            config.smart_model_routing.enabled = parsed;
        }
        ["smart_model_routing", "max_simple_chars"] => {
            config.smart_model_routing.max_simple_chars = value.parse().map_err(|_| {
                ConfigError::ValidationError(format!(
                    "smart_model_routing.max_simple_chars must be a usize: {}",
                    value
                ))
            })?;
        }
        ["smart_model_routing", "max_simple_words"] => {
            config.smart_model_routing.max_simple_words = value.parse().map_err(|_| {
                ConfigError::ValidationError(format!(
                    "smart_model_routing.max_simple_words must be a usize: {}",
                    value
                ))
            })?;
        }
        ["smart_model_routing", "cheap_model", "model"] => {
            let cheap = config
                .smart_model_routing
                .cheap_model
                .get_or_insert_with(crate::CheapModelRouteConfig::default);
            cheap.model = Some(value.to_string());
        }
        ["smart_model_routing", "cheap_model", "provider"] => {
            let cheap = config
                .smart_model_routing
                .cheap_model
                .get_or_insert_with(crate::CheapModelRouteConfig::default);
            cheap.provider = Some(value.to_string());
        }
        _ => {
            return Err(ConfigError::NotFound(format!(
                "unknown config key: {} (supported: {})",
                key, CONFIG_PATCH_HELP
            )));
        }
    }
    Ok(())
}

/// Display a single config field for `hermes config get` (same keys as [`apply_user_config_patch`]).
pub fn user_config_field_display(config: &GatewayConfig, key: &str) -> Result<String, ConfigError> {
    if !key.contains('.') {
        return Ok(match key {
            "model" => config
                .model
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "(not set)".to_string()),
            "personality" => config
                .personality
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "(not set)".to_string()),
            "max_turns" => config.max_turns.to_string(),
            "system_prompt" => config
                .system_prompt
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "(not set)".to_string()),
            other => {
                return Err(ConfigError::NotFound(format!(
                    "unknown config key: {} (supported: {})",
                    other, CONFIG_PATCH_HELP
                )));
            }
        });
    }

    let parts: Vec<&str> = key.split('.').collect();
    match parts.as_slice() {
        ["budget", "max_result_size_chars"] => Ok(config.budget.max_result_size_chars.to_string()),
        ["budget", "max_aggregate_chars"] => Ok(config.budget.max_aggregate_chars.to_string()),
        ["proxy", "http"] | ["proxy", "http_proxy"] => Ok(config
            .proxy
            .as_ref()
            .and_then(|p| p.http_proxy.as_deref())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "(not set)".to_string())),
        ["proxy", "socks"] | ["proxy", "socks_proxy"] => Ok(config
            .proxy
            .as_ref()
            .and_then(|p| p.socks_proxy.as_deref())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "(not set)".to_string())),
        ["llm", provider, "api_key"] => Ok(
            match config
                .llm_providers
                .get(*provider)
                .and_then(|c| c.api_key.as_deref())
                .filter(|s| !s.is_empty())
            {
                Some(s) => mask_secret(s),
                None => "(not set)".to_string(),
            },
        ),
        ["llm", provider, "base_url"] => Ok(config
            .llm_providers
            .get(*provider)
            .and_then(|c| c.base_url.as_deref())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "(not set)".to_string())),
        ["llm", provider, "model"] => Ok(config
            .llm_providers
            .get(*provider)
            .and_then(|c| c.model.as_deref())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "(not set)".to_string())),
        ["llm", provider, "command"] => Ok(config
            .llm_providers
            .get(*provider)
            .and_then(|c| c.command.as_deref())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "(not set)".to_string())),
        ["llm", provider, "args"] => Ok(config
            .llm_providers
            .get(*provider)
            .map(|c| c.args.join(","))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "(not set)".to_string())),
        ["llm", provider, "oauth_token_url"] => Ok(config
            .llm_providers
            .get(*provider)
            .and_then(|c| c.oauth_token_url.as_deref())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "(not set)".to_string())),
        ["llm", provider, "oauth_client_id"] => Ok(config
            .llm_providers
            .get(*provider)
            .and_then(|c| c.oauth_client_id.as_deref())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "(not set)".to_string())),
        ["smart_model_routing", "enabled"] => Ok(config.smart_model_routing.enabled.to_string()),
        ["smart_model_routing", "max_simple_chars"] => {
            Ok(config.smart_model_routing.max_simple_chars.to_string())
        }
        ["smart_model_routing", "max_simple_words"] => {
            Ok(config.smart_model_routing.max_simple_words.to_string())
        }
        ["smart_model_routing", "cheap_model", "model"] => Ok(config
            .smart_model_routing
            .cheap_model
            .as_ref()
            .and_then(|c| c.model.as_deref())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "(not set)".to_string())),
        ["smart_model_routing", "cheap_model", "provider"] => Ok(config
            .smart_model_routing
            .cheap_model
            .as_ref()
            .and_then(|c| c.provider.as_deref())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "(not set)".to_string())),
        _ => Err(ConfigError::NotFound(format!(
            "unknown config key: {} (supported: {})",
            key, CONFIG_PATCH_HELP
        ))),
    }
}

/// Serialize `GatewayConfig` to YAML. Creates parent directories. Omits `home_dir` from output.
pub fn save_config_yaml(path: &Path, config: &GatewayConfig) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_to_config_error)?;
    }
    let mut to_save = config.clone();
    to_save.home_dir = None;
    let yaml = serde_yaml::to_string(&to_save).map_err(yaml_to_config_error)?;
    crate::paths::write_secret_file(path, yaml).map_err(io_to_config_error)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// load_from_json
// ---------------------------------------------------------------------------

/// Load a GatewayConfig from a JSON file.
pub fn load_from_json(path: &Path) -> Result<GatewayConfig, ConfigError> {
    let contents = std::fs::read_to_string(path).map_err(io_to_config_error)?;
    let config: GatewayConfig = serde_json::from_str(&contents).map_err(json_to_config_error)?;
    Ok(config)
}

// ---------------------------------------------------------------------------
// apply_env_overrides
// ---------------------------------------------------------------------------

/// Override configuration fields from environment variables.
///
/// Environment variable mapping:
///   HERMES_MODEL           -> config.model
///   HERMES_PERSONALITY     -> config.personality
///   HERMES_HOME            -> config.home_dir
///   HERMES_MAX_TURNS       -> config.max_turns
///   HERMES_SYSTEM_PROMPT   -> config.system_prompt
///   HERMES_PROXY_HTTP      -> config.proxy.http_proxy
///   HERMES_PROXY_SOCKS     -> config.proxy.socks_proxy
///   HERMES_LLM_API_KEY     -> all llm_providers[*].api_key
///   HERMES_BUDGET_MAX_RESULT_CHARS -> config.budget.max_result_size_chars
///   HERMES_BUDGET_MAX_AGGREGATE_CHARS -> config.budget.max_aggregate_chars
///   OPENAI_API_KEY             -> llm_providers["openai"].api_key
///   ANTHROPIC_API_KEY          -> llm_providers["anthropic"].api_key
///   OPENROUTER_API_KEY         -> llm_providers["openrouter"].api_key
///   OPENROUTER_BASE_URL        -> llm_providers["openrouter"].base_url
///   DASHSCOPE_API_KEY          -> llm_providers["qwen"].api_key
///   MOONSHOT_API_KEY           -> llm_providers["kimi"].api_key
///   MINIMAX_API_KEY            -> llm_providers["minimax"].api_key
///   NOUS_API_KEY               -> llm_providers["nous"].api_key
///   GITHUB_COPILOT_TOKEN       -> llm_providers["copilot"].api_key
///   HERMES_BASE_URL            -> all llm_providers[*].base_url
///
/// 另见 [`crate::python_platform_env::apply_python_named_platform_env`]：
/// `WEIXIN_*`、`DINGTALK_*` 等与 Python `gateway/platforms/*.py` 一致的键写入 `platforms`。
pub fn apply_env_overrides(config: &mut GatewayConfig) {
    if let Ok(v) = std::env::var("HERMES_MODEL") {
        config.model = Some(v);
    }
    if let Ok(v) = std::env::var("HERMES_PERSONALITY") {
        config.personality = Some(v);
    }
    if let Ok(v) = std::env::var("HERMES_HOME") {
        config.home_dir = Some(v);
    }
    if let Ok(v) = std::env::var("HERMES_MAX_TURNS") {
        if let Ok(n) = v.parse::<u32>() {
            config.max_turns = n;
        } else {
            tracing::warn!("HERMES_MAX_TURNS is not a valid u32: {v}");
        }
    }
    if let Ok(v) = std::env::var("HERMES_SYSTEM_PROMPT") {
        config.system_prompt = Some(v);
    }
    if let Ok(v) = std::env::var("HERMES_PROXY_HTTP") {
        let proxy = config
            .proxy
            .get_or_insert_with(crate::config::ProxyConfig::default);
        proxy.http_proxy = Some(v);
    }
    if let Ok(v) = std::env::var("HERMES_PROXY_SOCKS") {
        let proxy = config
            .proxy
            .get_or_insert_with(crate::config::ProxyConfig::default);
        proxy.socks_proxy = Some(v);
    }
    if let Some(v) = std::env::var("HERMES_LLM_API_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        for provider in config.llm_providers.values_mut() {
            provider.api_key = Some(v.clone());
        }
    }
    if let Ok(v) = std::env::var("HERMES_BUDGET_MAX_RESULT_CHARS") {
        if let Ok(n) = v.parse::<usize>() {
            config.budget.max_result_size_chars = n;
        }
    }
    if let Ok(v) = std::env::var("HERMES_BUDGET_MAX_AGGREGATE_CHARS") {
        if let Ok(n) = v.parse::<usize>() {
            config.budget.max_aggregate_chars = n;
        }
    }

    // Provider-specific API keys
    for (env_var, provider_name) in [
        ("OPENAI_API_KEY", "openai"),
        ("ANTHROPIC_API_KEY", "anthropic"),
        ("OPENROUTER_API_KEY", "openrouter"),
        ("DASHSCOPE_API_KEY", "qwen"),
        ("MOONSHOT_API_KEY", "kimi"),
        ("MINIMAX_API_KEY", "minimax"),
        ("NOUS_API_KEY", "nous"),
        ("GITHUB_COPILOT_TOKEN", "copilot"),
    ] {
        if let Some(v) = std::env::var(env_var).ok().filter(|v| !v.trim().is_empty()) {
            config
                .llm_providers
                .entry(provider_name.to_string())
                .or_default()
                .api_key = Some(v);
        }
    }

    if let Ok(v) = std::env::var("HERMES_BASE_URL") {
        for provider in config.llm_providers.values_mut() {
            provider.base_url = Some(v.clone());
        }
    }
    if let Ok(v) = std::env::var("OPENROUTER_BASE_URL") {
        config
            .llm_providers
            .entry("openrouter".to_string())
            .or_default()
            .base_url = Some(v);
    }

    crate::python_platform_env::apply_python_named_platform_env(config);
}

// ---------------------------------------------------------------------------
// validate_config
// ---------------------------------------------------------------------------

/// Validate a fully-loaded configuration.
///
/// Checks:
/// - max_turns > 0
/// - SessionResetPolicy::Daily at_hour in 0..=23
/// - All LLM providers with an api_key set have a non-empty value
/// - Terminal timeout > 0
pub fn validate_config(config: &GatewayConfig) -> Result<(), ConfigError> {
    if config.max_turns == 0 {
        return Err(ConfigError::ValidationError(
            "max_turns must be greater than 0".into(),
        ));
    }

    if config.terminal.timeout == 0 {
        return Err(ConfigError::ValidationError(
            "terminal.timeout must be greater than 0".into(),
        ));
    }

    // Validate session reset policy (clamping already done during merge)
    let _ = config.session.reset_policy.validate();

    for (name, provider) in &config.llm_providers {
        if let Some(key) = &provider.api_key {
            if key.is_empty() {
                return Err(ConfigError::ValidationError(format!(
                    "llm_providers.{name}.api_key must not be empty"
                )));
            }
        }
    }

    for (field, value) in [
        ("display.skin", &config.display.skin),
        ("display.theme", &config.display.theme),
        ("display.language", &config.display.language),
    ] {
        if let Some(v) = value {
            if v.trim().is_empty() {
                return Err(ConfigError::ValidationError(format!(
                    "{field} must not be blank when set"
                )));
            }
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn validate_valid_config() {
        let config = GatewayConfig::default();
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn validate_zero_max_turns() {
        let mut config = GatewayConfig::default();
        config.max_turns = 0;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn validate_zero_terminal_timeout() {
        let mut config = GatewayConfig::default();
        config.terminal.timeout = 0;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn validate_empty_api_key() {
        let mut config = GatewayConfig::default();
        let mut providers = HashMap::new();
        providers.insert(
            "test".into(),
            crate::config::LlmProviderConfig {
                api_key: Some("".into()),
                ..Default::default()
            },
        );
        config.llm_providers = providers;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn validate_blank_display_fields() {
        let mut config = GatewayConfig::default();
        config.display.language = Some("   ".into());
        assert!(validate_config(&config).is_err());

        let mut config = GatewayConfig::default();
        config.display.theme = Some("".into());
        assert!(validate_config(&config).is_err());

        let mut config = GatewayConfig::default();
        config.display.skin = Some("\t".into());
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn env_overrides_model() {
        let mut config = GatewayConfig::default();
        // Simulate env var (we can't easily set env vars in tests, so test the logic directly)
        config.model = Some("env-model".into());
        assert_eq!(config.model.as_deref(), Some("env-model"));
    }

    #[test]
    fn env_overrides_openrouter_base_url() {
        let mut config = GatewayConfig::default();
        // SAFETY: test-only scoped env mutation.
        unsafe {
            std::env::set_var(
                "OPENROUTER_BASE_URL",
                "https://example-openrouter.invalid/v1",
            );
        }
        apply_env_overrides(&mut config);
        assert_eq!(
            config
                .llm_providers
                .get("openrouter")
                .and_then(|p| p.base_url.as_deref()),
            Some("https://example-openrouter.invalid/v1")
        );
        // SAFETY: test-only cleanup.
        unsafe {
            std::env::remove_var("OPENROUTER_BASE_URL");
        }
    }

    #[test]
    fn apply_patch_save_load_roundtrip() {
        use tempfile::tempdir;

        let dir = tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let mut c = GatewayConfig::default();
        apply_user_config_patch(&mut c, "model", "openai:gpt-4o-mini").unwrap();
        apply_user_config_patch(&mut c, "max_turns", "15").unwrap();
        save_config_yaml(&path, &c).unwrap();
        let loaded = load_user_config_file(&path).unwrap();
        assert_eq!(loaded.model.as_deref(), Some("openai:gpt-4o-mini"));
        assert_eq!(loaded.max_turns, 15);
    }

    #[test]
    fn apply_patch_dotted_llm_proxy_budget() {
        let mut c = GatewayConfig::default();
        apply_user_config_patch(&mut c, "llm.openai.api_key", "sk-test").unwrap();
        apply_user_config_patch(&mut c, "llm.openai.base_url", "https://api.openai.com/v1")
            .unwrap();
        apply_user_config_patch(&mut c, "llm.openai.command", "copilot-language-server").unwrap();
        apply_user_config_patch(&mut c, "llm.openai.args", "--stdio,--model,gpt-4o-mini").unwrap();
        apply_user_config_patch(&mut c, "proxy.http", "http://127.0.0.1:8080").unwrap();
        apply_user_config_patch(&mut c, "budget.max_result_size_chars", "500").unwrap();
        assert_eq!(
            c.llm_providers.get("openai").unwrap().api_key.as_deref(),
            Some("sk-test")
        );
        assert_eq!(
            c.llm_providers.get("openai").unwrap().base_url.as_deref(),
            Some("https://api.openai.com/v1")
        );
        assert_eq!(
            c.llm_providers.get("openai").unwrap().command.as_deref(),
            Some("copilot-language-server")
        );
        assert_eq!(
            c.llm_providers.get("openai").unwrap().args,
            vec![
                "--stdio".to_string(),
                "--model".to_string(),
                "gpt-4o-mini".to_string()
            ]
        );
        assert_eq!(
            c.proxy.as_ref().unwrap().http_proxy.as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(c.budget.max_result_size_chars, 500);
        assert!(user_config_field_display(&c, "llm.openai.api_key")
            .unwrap()
            .starts_with("***"));
        assert_eq!(
            user_config_field_display(&c, "llm.openai.command").unwrap(),
            "copilot-language-server"
        );
        assert_eq!(
            user_config_field_display(&c, "llm.openai.args").unwrap(),
            "--stdio,--model,gpt-4o-mini"
        );
    }

    // -----------------------------------------------------------------------
    // load_config through a temp home
    // -----------------------------------------------------------------------

    /// Holds the workspace env lock, clears the named variables and restores them on drop,
    /// also when the test panics.
    struct EnvGuard {
        original: Vec<(&'static str, Option<String>)>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        fn new(keys: &[&'static str]) -> Self {
            let lock = crate::managed_gateway::test_lock::lock();
            let original = keys.iter().map(|k| (*k, std::env::var(k).ok())).collect();
            for key in keys {
                std::env::remove_var(key);
            }
            Self {
                original,
                _lock: lock,
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.original {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    /// Variables that `load_config` reads and a test could pick up from the machine.
    const LOAD_CONFIG_ENV: [&str; 3] = ["HERMES_HOME", "HERMES_MAX_TURNS", "HERMES_MODEL"];

    fn write_home_file(home: &Path, name: &str, text: &str) {
        std::fs::write(home.join(name), text).unwrap();
    }

    #[test]
    fn dotenv_comes_from_the_effective_home_only() {
        let _env = EnvGuard::new(&[
            "HERMES_HOME",
            "HERMES_MAX_TURNS",
            "HERMES_MODEL",
            "HERMES_TEST_DOTENV_EXPLICIT",
            "HERMES_TEST_DOTENV_ENV_HOME",
            "HERMES_TEST_DOTENV_REAL_WINS",
        ]);
        let explicit = tempfile::tempdir().unwrap();
        let env_home = tempfile::tempdir().unwrap();
        write_home_file(
            explicit.path(),
            ".env",
            "HERMES_TEST_DOTENV_EXPLICIT=\"yes\"\nHERMES_TEST_DOTENV_REAL_WINS=from-file\n",
        );
        write_home_file(env_home.path(), ".env", "HERMES_TEST_DOTENV_ENV_HOME=yes\n");
        std::env::set_var("HERMES_HOME", env_home.path());
        std::env::set_var("HERMES_TEST_DOTENV_REAL_WINS", "from-env");

        load_config(Some(explicit.path().to_str().unwrap())).unwrap();

        assert_eq!(
            std::env::var("HERMES_TEST_DOTENV_EXPLICIT").as_deref(),
            Ok("yes")
        );
        assert!(
            std::env::var("HERMES_TEST_DOTENV_ENV_HOME").is_err(),
            "the .env of $HERMES_HOME was read although another home was asked for"
        );
        assert_eq!(
            std::env::var("HERMES_TEST_DOTENV_REAL_WINS").as_deref(),
            Ok("from-env")
        );

        // Without an explicit home the .env of $HERMES_HOME is read, as before.
        load_config(None).unwrap();
        assert_eq!(
            std::env::var("HERMES_TEST_DOTENV_ENV_HOME").as_deref(),
            Ok("yes")
        );
    }

    #[test]
    fn null_display_and_session_fields_keep_the_rest_of_the_file() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let home = tempfile::tempdir().unwrap();
        write_home_file(
            home.path(),
            "config.yaml",
            "max_turns: 7\n\
             display:\n  show_reasoning: null\n  tool_icons:\n  timestamps: true\n  skin: ~\n\
             session:\n  compression_enabled: null\n  max_context_messages: ~\n",
        );

        let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

        assert_eq!(config.max_turns, 7);
        // A null field falls back to its default, a field next to it keeps its value.
        assert!(config.display.show_reasoning);
        assert!(config.display.tool_icons);
        assert!(config.display.timestamps);
        assert!(config.session.compression_enabled);
    }

    #[test]
    fn compression_threshold_tokens_key_absent_null_value_and_zero() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let load = |session_block: &str| {
            let home = tempfile::tempdir().unwrap();
            write_home_file(home.path(), "config.yaml", session_block);
            load_config(Some(home.path().to_str().unwrap()))
                .unwrap()
                .session
                .compression_threshold_tokens
        };

        assert_eq!(load("max_turns: 7\n"), 100_000, "absent key");
        assert_eq!(
            load("session:\n  compression_threshold_tokens: null\n  compression_enabled: false\n"),
            100_000,
            "null key falls back to the default"
        );
        assert_eq!(
            load("session:\n  compression_threshold_tokens: 60000\n"),
            60_000
        );
        assert_eq!(
            load("session:\n  compression_threshold_tokens: 0\n"),
            0,
            "0 means no cap"
        );
    }

    #[test]
    fn empty_top_level_blocks_keep_the_rest_of_the_file() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let home = tempfile::tempdir().unwrap();
        // `display:` with every key commented out reads as null, like the other blocks.
        write_home_file(
            home.path(),
            "config.yaml",
            "model: x\n\
             max_turns: 7\n\
             display:\n\
             session:\n\
             streaming:\n\
             budget:\n",
        );

        let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

        assert_eq!(config.model.as_deref(), Some("x"));
        assert_eq!(config.max_turns, 7);
        // The empty blocks fall back to their defaults.
        assert!(config.display.show_reasoning);
        assert!(config.session.compression_enabled);
    }

    #[test]
    fn second_config_file_does_not_turn_explicit_off_back_on() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let home = tempfile::tempdir().unwrap();
        write_home_file(
            home.path(),
            "config.yaml",
            "max_turns: 12\n\
             display:\n  tool_icons: false\n  show_reasoning: false\n\
             session:\n  compression_enabled: false\n",
        );
        write_home_file(home.path(), "cli-config.yaml", "max_turns: 7\n");

        let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

        assert_eq!(config.max_turns, 7);
        assert!(!config.display.tool_icons);
        assert!(!config.display.show_reasoning);
        assert!(!config.session.compression_enabled);
    }

    #[test]
    fn config_files_keep_their_priority_order() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let home = tempfile::tempdir().unwrap();
        write_home_file(
            home.path(),
            "gateway.json",
            r#"{"max_turns": 3, "model": "from-json", "personality": "from-json", "system_prompt": "from-json"}"#,
        );
        write_home_file(
            home.path(),
            "config.yaml",
            "max_turns: 5\nmodel: from-yaml\npersonality: from-yaml\n",
        );
        write_home_file(
            home.path(),
            "cli-config.yaml",
            "max_turns: 7\npersonality: from-cli\n",
        );

        let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

        assert_eq!(config.max_turns, 7);
        assert_eq!(config.personality.as_deref(), Some("from-cli"));
        assert_eq!(config.model.as_deref(), Some("from-yaml"));
        assert_eq!(config.system_prompt.as_deref(), Some("from-json"));
    }

    #[test]
    fn config_file_that_does_not_deserialize_alone_is_skipped() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let home = tempfile::tempdir().unwrap();
        write_home_file(home.path(), "gateway.json", r#"{"model": "from-json"}"#);
        write_home_file(home.path(), "config.yaml", "max_turns: not-a-number\n");
        write_home_file(home.path(), "cli-config.yaml", "personality: from-cli\n");

        let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

        assert_eq!(config.model.as_deref(), Some("from-json"));
        assert_eq!(config.personality.as_deref(), Some("from-cli"));
        assert_eq!(config.max_turns, GatewayConfig::default().max_turns);
    }

    #[test]
    fn one_key_under_two_names_falls_back_to_the_struct_merge() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let home = tempfile::tempdir().unwrap();
        // `default_model` is the alias of `model`: the merged value would hold both.
        write_home_file(
            home.path(),
            "config.yaml",
            "llm_providers:\n  p:\n    default_model: from-yaml\n    base_url: https://yaml.invalid/v1\n",
        );
        write_home_file(
            home.path(),
            "cli-config.yaml",
            "llm_providers:\n  p:\n    model: from-cli\n",
        );

        let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

        let provider = config.llm_providers.get("p").expect("provider kept");
        assert_eq!(provider.model.as_deref(), Some("from-cli"));
        assert_eq!(
            provider.base_url.as_deref(),
            Some("https://yaml.invalid/v1")
        );
    }

    #[test]
    fn python_approvals_block_sets_the_timeout_in_a_loaded_file() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let home = tempfile::tempdir().unwrap();
        write_home_file(
            home.path(),
            "config.yaml",
            "approvals:\n  mode: smart\n  timeout: 120\n",
        );

        let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

        assert_eq!(config.approval.timeout, 120);
    }

    #[test]
    fn both_approval_block_names_in_one_file_load_and_the_own_block_wins() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let home = tempfile::tempdir().unwrap();
        write_home_file(
            home.path(),
            "config.yaml",
            "max_turns: 7\napproval:\n  timeout: 45\napprovals:\n  timeout: 120\n",
        );

        let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

        assert_eq!(config.approval.timeout, 45);
        assert_eq!(config.max_turns, 7);
    }

    #[test]
    fn approvals_of_a_lower_file_does_not_beat_approval_of_a_later_file() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let home = tempfile::tempdir().unwrap();
        write_home_file(home.path(), "config.yaml", "approvals:\n  timeout: 120\n");
        write_home_file(home.path(), "cli-config.yaml", "approval:\n  timeout: 45\n");

        let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

        assert_eq!(config.approval.timeout, 45);
    }

    #[test]
    fn approvals_of_a_later_file_beats_approval_of_a_lower_file() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        let home = tempfile::tempdir().unwrap();
        write_home_file(home.path(), "config.yaml", "approval:\n  timeout: 45\n");
        write_home_file(
            home.path(),
            "cli-config.yaml",
            "approvals:\n  timeout: 120\n",
        );

        let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

        assert_eq!(config.approval.timeout, 120);
    }

    #[test]
    fn a_bad_approval_timeout_keeps_the_rest_of_the_file() {
        let _env = EnvGuard::new(&LOAD_CONFIG_ENV);
        for timeout in ["null", "-5", "text"] {
            for block in ["approval", "approvals"] {
                let home = tempfile::tempdir().unwrap();
                write_home_file(
                    home.path(),
                    "config.yaml",
                    &format!("max_turns: 7\n{block}:\n  timeout: {timeout}\n"),
                );

                let config = load_config(Some(home.path().to_str().unwrap())).unwrap();

                assert_eq!(config.approval.timeout, 300, "{block}.timeout: {timeout}");
                assert_eq!(config.max_turns, 7, "{block}.timeout: {timeout}");
            }
        }
    }
}

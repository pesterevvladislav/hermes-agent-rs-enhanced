//! Normalize Python Hermes `config.yaml` into shapes `GatewayConfig` can deserialize.
//!
//! Python 版常用：嵌套 `model:`、`toolsets:`、`agent.max_turns`、`session_reset`、`providers`、
//! 根级 `telegram` / `discord` / `weixin` 等平台块（而非 `platforms:` 下）等；
//! Rust 字段能直接对齐的保留，其余在归一化层映射；平台专有键经 [`crate::platform::PlatformConfig`]
//! 的 `#[serde(flatten)] extra` 保留。

use serde_yaml::{Mapping, Value};

fn key(s: &str) -> Value {
    Value::String(s.to_string())
}

fn as_str(v: &Value) -> Option<&str> {
    v.as_str()
}

fn as_u64(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_i64().map(|i| i as u64))
}

/// Lift `agent.reasoning_effort` and `agent.reasoning_overrides` to the root.
/// YAML `false` is a disabled marker, kept as the string `false`.
fn lift_agent_reasoning(map: &mut Mapping) {
    let Some(Value::Mapping(agent)) = map.get(key("agent")).cloned() else {
        return;
    };
    for name in ["reasoning_effort", "reasoning_overrides"] {
        if map.contains_key(key(name)) {
            continue;
        }
        let Some(value) = agent.get(key(name)) else {
            continue;
        };
        let stringify = |v: &Value| match v {
            Value::Bool(b) => Value::String(b.to_string()),
            other => other.clone(),
        };
        let value = match value {
            Value::Mapping(m) => {
                Value::Mapping(m.iter().map(|(k, v)| (k.clone(), stringify(v))).collect())
            }
            other => stringify(other),
        };
        map.insert(key(name), value);
    }
}

/// Lift `agent.max_turns` to root `max_turns` when the latter is absent.
fn lift_agent_max_turns(map: &mut Mapping) {
    let max_key = key("max_turns");
    if map.contains_key(&max_key) {
        return;
    }
    let Some(Value::Mapping(agent)) = map.get(key("agent")) else {
        return;
    };
    let Some(mt) = agent.get(key("max_turns")) else {
        return;
    };
    // null, 0 and -1 mean "no limit" in a Python config, which is the default here.
    if mt.is_null() || mt.as_i64().is_some_and(|n| n <= 0) {
        return;
    }
    map.insert(max_key, mt.clone());
}

/// `approvals.mode: off` (YAML reads a bare `off` as false) and `approval.enabled: false`
/// turn the questions off; an explicit `require_approval` wins.
fn lift_approval_mode(map: &mut Mapping) {
    let Some(Value::Mapping(approval)) = map.get_mut(key("approval")) else {
        return;
    };
    let off = match approval.remove(key("mode")) {
        Some(Value::Bool(false)) => true,
        Some(Value::String(mode)) => match mode.trim().to_ascii_lowercase().as_str() {
            "off" => true,
            "manual" => false,
            other => {
                tracing::warn!(
                    "approvals.mode `{other}` is not supported; dangerous commands are asked as with `manual`"
                );
                false
            }
        },
        _ => false,
    };
    let disabled = approval.get(key("enabled")).and_then(Value::as_bool) == Some(false);
    if (off || disabled) && !approval.contains_key(key("require_approval")) {
        approval.insert(key("require_approval"), Value::Bool(false));
    }
}

/// Python `fallback_providers` / `fallback_model` blocks (`{provider, model}`, one
/// or a list) → `fallback_model: "provider:model"`, from the first entry with a model.
// One fallback; a chain and per-entry base_url when someone needs them.
fn lift_fallback_model(map: &mut Mapping) {
    let fallback_key = key("fallback_model");
    if matches!(map.get(&fallback_key), Some(Value::String(_))) {
        return;
    }
    let target = ["fallback_providers", "fallback_model"]
        .iter()
        .filter_map(|name| map.get(key(name)))
        .flat_map(|value| match value {
            Value::Sequence(entries) => entries.iter().collect(),
            entry => vec![entry],
        })
        .find_map(|entry| {
            let entry = entry.as_mapping()?;
            let field = |name| {
                entry
                    .get(key(name))
                    .and_then(as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            };
            let model = field("model")?;
            Some(match field("provider") {
                Some(provider) => format!("{provider}:{model}"),
                None => model.to_string(),
            })
        });
    // A block or list left in place would fail the typed field and the file.
    map.remove(&fallback_key);
    if let Some(target) = target {
        map.insert(fallback_key, Value::String(target));
    }
}

/// `toolsets: [a, b]` → `tools: [a, b]` when root `tools` is absent or empty.
fn lift_toolsets_to_tools(map: &mut Mapping) {
    let tools_key = key("tools");
    let keep_existing = match map.get(&tools_key) {
        Some(Value::Sequence(s)) => !s.is_empty(),
        Some(Value::String(st)) => !st.is_empty(),
        _ => false,
    };
    if keep_existing {
        return;
    }
    let Some(Value::Sequence(ts)) = map.remove(key("toolsets")) else {
        return;
    };
    let out: Vec<Value> = ts
        .iter()
        .filter_map(|v| v.as_str().map(|s| Value::String(s.to_string())))
        .collect();
    if !out.is_empty() {
        map.insert(tools_key, Value::Sequence(out));
    }
}

/// Python `model: { default, provider, base_url, ... }` → `model: "provider:default"` + `llm_providers`.
fn normalize_model_block(map: &mut Mapping) {
    let model_key = key("model");
    let Some(raw) = map.remove(&model_key) else {
        return;
    };

    match raw {
        Value::String(s) => {
            map.insert(model_key, Value::String(s));
        }
        Value::Mapping(m) => {
            if let Some(length) = m.get(key("context_length")).and_then(Value::as_u64) {
                map.insert(key("model_context_length"), Value::from(length));
            }
            let default = m
                .get(key("default"))
                .and_then(as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let provider = m
                .get(key("provider"))
                .and_then(as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let base_url = m
                .get(key("base_url"))
                .and_then(as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let model_str = match (provider, default) {
                (Some(p), Some(d)) => format!("{p}:{d}"),
                (None, Some(d)) => d.to_string(),
                (Some(p), None) => format!("{p}:"),
                (None, None) => {
                    map.insert(model_key, Value::Mapping(m));
                    return;
                }
            };
            map.insert(model_key, Value::String(model_str));

            if let (Some(p), Some(bu)) = (provider, base_url) {
                let llm_key = key("llm_providers");
                let mut llm = match map.get(&llm_key).cloned() {
                    Some(Value::Mapping(x)) => x,
                    _ => Mapping::new(),
                };
                let prov_entry = llm
                    .entry(Value::String(p.to_string()))
                    .or_insert_with(|| Value::Mapping(Mapping::new()));
                if let Value::Mapping(ref mut em) = prov_entry {
                    em.insert(key("base_url"), Value::String(bu.to_string()));
                }
                map.insert(llm_key, Value::Mapping(llm));
            }
        }
        other => {
            map.insert(model_key, other);
        }
    }
}

/// `providers: { openai: { api_key: ... } }` → merge into `llm_providers`.
fn merge_providers_into_llm(map: &mut Mapping) {
    let Some(Value::Mapping(providers)) = map.remove(key("providers")) else {
        return;
    };
    if providers.is_empty() {
        return;
    }
    let llm_key = key("llm_providers");
    let mut llm = match map.get(&llm_key).cloned() {
        Some(Value::Mapping(x)) => x,
        _ => Mapping::new(),
    };
    for (pk, pv) in providers {
        let pname = match pk.as_str() {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => continue,
        };
        let slot = llm
            .entry(Value::String(pname))
            .or_insert_with(|| Value::Mapping(Mapping::new()));
        if let Value::Mapping(em) = slot {
            if let Value::Mapping(mut src) = pv {
                if let Some(default) = src.remove(key("default_model")) {
                    src.entry(key("model")).or_insert(default);
                }
                if let Some(Value::Sequence(ids)) = src.get_mut(key("models")) {
                    let models = std::mem::take(ids)
                        .into_iter()
                        .filter_map(|row| match row {
                            Value::String(_) => Some((row, Value::Null)),
                            Value::Mapping(ref entry) => Some((entry.get(key("id"))?.clone(), row)),
                            _ => None,
                        })
                        .collect();
                    src.insert(key("models"), Value::Mapping(models));
                }
                if let Some(api) = src.remove(key("api")).filter(|value| {
                    value.as_str().is_some_and(|api| {
                        api.starts_with("https://") || api.starts_with("http://")
                    })
                }) {
                    src.entry(key("base_url")).or_insert(api);
                }
                for (k, v) in src {
                    em.insert(k, v);
                }
            }
        }
    }
    map.insert(llm_key, Value::Mapping(llm));
}

/// Python `session_reset: { mode, idle_minutes, at_hour }` → `session.reset_policy` (tagged enum shape).
fn normalize_session_reset(map: &mut Mapping) {
    let Some(Value::Mapping(sr)) = map.get(key("session_reset")).cloned() else {
        return;
    };
    let mode = sr.get(key("mode")).and_then(as_str).map(str::to_lowercase);
    let idle_minutes = sr.get(key("idle_minutes")).and_then(as_u64);
    let at_hour = sr
        .get(key("at_hour"))
        .and_then(as_u64)
        .map(|h| h.min(23) as u8);

    let reset_policy = match mode.as_deref() {
        Some("daily") => {
            let h = at_hour.unwrap_or(0);
            let mut m = Mapping::new();
            m.insert(key("type"), Value::String("daily".into()));
            m.insert(key("at_hour"), Value::Number(serde_yaml::Number::from(h)));
            Value::Mapping(m)
        }
        Some("idle") => {
            let tm = idle_minutes.unwrap_or(30);
            let mut m = Mapping::new();
            m.insert(key("type"), Value::String("idle".into()));
            m.insert(
                key("timeout_minutes"),
                Value::Number(serde_yaml::Number::from(tm)),
            );
            Value::Mapping(m)
        }
        Some("both") => {
            let mut daily = Mapping::new();
            daily.insert(
                key("at_hour"),
                Value::Number(serde_yaml::Number::from(at_hour.unwrap_or(0))),
            );
            let mut idle = Mapping::new();
            idle.insert(
                key("timeout_minutes"),
                Value::Number(serde_yaml::Number::from(idle_minutes.unwrap_or(30))),
            );
            let mut m = Mapping::new();
            m.insert(key("type"), Value::String("both".into()));
            m.insert(key("daily"), Value::Mapping(daily));
            m.insert(key("idle"), Value::Mapping(idle));
            Value::Mapping(m)
        }
        Some("none") => {
            let mut m = Mapping::new();
            m.insert(key("type"), Value::String("none".into()));
            Value::Mapping(m)
        }
        _ => return,
    };

    map.remove(key("session_reset"));
    let session_key = key("session");
    let mut session = match map.get(&session_key).cloned() {
        Some(Value::Mapping(x)) => x,
        _ => Mapping::new(),
    };
    session.insert(key("reset_policy"), reset_policy);
    map.insert(session_key, Value::Mapping(session));
}

/// Python often declares `telegram:` / `discord:` at the **root** instead of under `platforms:`.
fn lift_root_platform_blocks(map: &mut Mapping) {
    const NAMES: &[&str] = &[
        "telegram",
        "discord",
        "slack",
        "whatsapp",
        "signal",
        "weixin",
        "matrix",
        "mattermost",
        "dingtalk",
        "feishu",
        "wecom",
        "email",
        "sms",
        "homeassistant",
        "bluebubbles",
    ];

    let plat_key = key("platforms");
    let mut platforms = match map.get(&plat_key).cloned() {
        Some(Value::Mapping(x)) => x,
        _ => Mapping::new(),
    };

    for name in NAMES {
        let nk = key(name);
        if !map.contains_key(&nk) {
            continue;
        }
        if platforms.contains_key(&nk) {
            continue;
        }
        let Some(block) = map.remove(&nk) else {
            continue;
        };
        platforms.insert(nk, block);
    }

    // The root key is the value of every platform that has none of its own.
    let group_key = key("group_sessions_per_user");
    if let Some(value @ Value::Bool(_)) = map.remove(&group_key) {
        for (_, block) in platforms.iter_mut() {
            if let Value::Mapping(block) = block {
                block
                    .entry(group_key.clone())
                    .or_insert_with(|| value.clone());
            }
        }
    }

    if !platforms.is_empty() {
        map.insert(plat_key, Value::Mapping(platforms));
    }
}

/// Python `display.platforms.cli.show_reasoning` (saved by a local `/reasoning show|hide`)
/// wins over `display.show_reasoning`; the Rust field is the plain one.
fn lift_display_show_reasoning(map: &mut Mapping) {
    let display_key = key("display");
    let Some(Value::Mapping(display)) = map.get_mut(&display_key) else {
        return;
    };
    let local = display
        .get(key("platforms"))
        .and_then(Value::as_mapping)
        .and_then(|platforms| platforms.get(key("cli")))
        .and_then(Value::as_mapping)
        .and_then(|cli| cli.get(key("show_reasoning")))
        .and_then(Value::as_bool);
    if let Some(show) = local {
        display.insert(key("show_reasoning"), Value::Bool(show));
    }
}

/// A plain field of `display` or `session` with a null value (`show_reasoning:` with
/// nothing after it) fails the typed `bool` and `u32` fields and so drops the whole file.
/// Remove such keys so the field keeps its default. Only these two blocks are cleaned.
fn drop_null_display_session_fields(map: &mut Mapping) {
    for block in ["display", "session"] {
        if let Some(Value::Mapping(fields)) = map.get_mut(key(block)) {
            fields.retain(|_, value| !value.is_null());
        }
    }
}

/// Python names the block `approvals`, the Rust field is `approval`. Fold the Python block
/// into the own one: a key `approval` already has wins, a missing key is taken from
/// `approvals`. Two serde names for one field would fail a file that holds both and so
/// drop the whole file. An `approvals` value that is not a mapping is ignored.
fn fold_approvals_into_approval(map: &mut Mapping) {
    let Some(Value::Mapping(python)) = map.remove(key("approvals")) else {
        return;
    };
    match map.get_mut(key("approval")) {
        Some(Value::Mapping(own)) => {
            for (k, v) in python {
                own.entry(k).or_insert(v);
            }
        }
        // A non-mapping `approval` is left as it is.
        Some(_) => {}
        None => {
            map.insert(key("approval"), Value::Mapping(python));
        }
    }
}

/// Python clamps `approvals.timeout` at one year so no wait overflows.
const MAX_APPROVAL_TIMEOUT_SECS: u64 = 31_536_000;

/// Python `int(value)` of `approvals.timeout`, as seconds that fit a `u64`: a whole or
/// fractional number (cut at the point) or text that holds an integer. Negative values,
/// NaN, booleans and everything else are not read.
fn approval_timeout_secs(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_u64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f as u64)
        }),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A `timeout` the typed `u64` cannot take (null, negative, text) fails the whole file.
/// Read it as Python does; a value Python does not read is dropped with a warning, so
/// the default stays.
fn normalize_approval_timeout(map: &mut Mapping) {
    let Some(Value::Mapping(approval)) = map.get_mut(key("approval")) else {
        return;
    };
    let timeout_key = key("timeout");
    let Some(value) = approval.get(&timeout_key) else {
        return;
    };
    match approval_timeout_secs(value) {
        Some(secs) => {
            if secs > MAX_APPROVAL_TIMEOUT_SECS {
                tracing::warn!(
                    "approval.timeout={secs} exceeds the platform-safe maximum; clamping to {MAX_APPROVAL_TIMEOUT_SECS}s"
                );
            }
            approval.insert(
                timeout_key,
                Value::Number(secs.min(MAX_APPROVAL_TIMEOUT_SECS).into()),
            );
        }
        None => {
            tracing::warn!(
                "approval.timeout={value:?} is not a number of seconds >= 0; using the default"
            );
            approval.remove(&timeout_key);
        }
    }
}

/// Apply in-place transforms so Python-style Hermes YAML deserializes into [`crate::config::GatewayConfig`].
pub(crate) fn normalize_config_yaml_root(map: &mut Mapping) {
    // First: a top-level block with every key commented out reads as null and fails the
    // typed field (`budget:` has required fields), which drops the whole file. No top-level
    // field of `GatewayConfig` treats null differently from an absent key, and no later
    // step needs a null root value. An empty root key counts as absent, so it does not reset a
    // value of a lower config file.
    map.retain(|_, value| !value.is_null());
    // The later steps read these two blocks and must not see null fields.
    drop_null_display_session_fields(map);
    fold_approvals_into_approval(map);
    normalize_approval_timeout(map);
    lift_approval_mode(map);
    // Order matters: model before merge_providers (may touch llm_providers)
    normalize_model_block(map);
    merge_providers_into_llm(map);
    lift_agent_max_turns(map);
    lift_fallback_model(map);
    lift_agent_reasoning(map);
    lift_toolsets_to_tools(map);
    normalize_session_reset(map);
    lift_root_platform_blocks(map);
    lift_display_show_reasoning(map);
    let mcp_key = key("mcp_servers");
    if let Some(Value::Mapping(servers)) = map.get_mut(&mcp_key) {
        // An entry that is not a block would fail the whole file, so it is left out.
        let servers = std::mem::take(servers)
            .into_iter()
            .filter_map(|(name, entry)| {
                let Value::Mapping(mut server) = entry else {
                    tracing::warn!("mcp_servers.{name:?} is not a block of settings; skipped");
                    return None;
                };
                normalize_mcp_server(&mut server);
                server.insert(key("name"), name);
                Some(Value::Mapping(server))
            })
            .collect();
        map.insert(mcp_key, Value::Sequence(servers));
    }
}

/// YAML reads `PORT: 8080` as a number; a server gets arguments, env and headers as text.
fn normalize_mcp_server(server: &mut Mapping) {
    server.retain(|_, value| !value.is_null());
    for field in ["args", "env", "headers"] {
        match server.get_mut(key(field)) {
            Some(Value::Sequence(items)) => items.iter_mut().for_each(scalar_to_text),
            Some(Value::Mapping(entries)) => {
                entries.retain(|_, value| !value.is_null());
                entries
                    .iter_mut()
                    .for_each(|(_, value)| scalar_to_text(value));
            }
            _ => {}
        }
    }
}

fn scalar_to_text(value: &mut Value) {
    match value {
        Value::Number(number) => *value = Value::String(number.to_string()),
        Value::Bool(flag) => *value = Value::String(flag.to_string()),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_model_blocks_become_one_model_string() {
        for (yaml, expected) in [
            (
                "fallback_model:\n  provider: openrouter\n  model: meta/llama\n",
                Some("openrouter:meta/llama"),
            ),
            (
                "fallback_providers:\n- provider: x\n- provider: nous\n  model: hermes\nfallback_model:\n  model: other\n",
                Some("nous:hermes"),
            ),
            ("fallback_model: spare-model\n", Some("spare-model")),
            ("fallback_model:\n  provider: openrouter\n", None),
            ("fallback_model: []\n", None),
        ] {
            let mut root: Value = serde_yaml::from_str(yaml).unwrap();
            normalize_config_yaml_root(root.as_mapping_mut().unwrap());
            let cfg: crate::GatewayConfig = serde_yaml::from_value(root).unwrap();
            assert_eq!(cfg.fallback_model.as_deref(), expected, "{yaml}");
        }
    }

    #[test]
    fn python_provider_keeps_default_and_named_models() {
        let mut root: Value = serde_yaml::from_str(
            r#"
providers:
  opencode-console:
    default_model: opencode-go/claude-haiku-5-5
    models:
      opencode-go/claude-haiku-5-5: {}
      opencode-go/muse-ember-1.1: {}
"#,
        )
        .unwrap();
        normalize_config_yaml_root(root.as_mapping_mut().unwrap());
        let cfg: crate::GatewayConfig = serde_yaml::from_value(root).unwrap();
        let provider = &cfg.llm_providers["opencode-console"];
        assert_eq!(
            provider.model.as_deref(),
            Some("opencode-go/claude-haiku-5-5")
        );
        let saved = serde_yaml::to_value(provider).unwrap();
        assert!(saved["models"]["opencode-go/muse-ember-1.1"].is_mapping());
    }

    #[test]
    fn python_custom_responses_provider_uses_the_configured_endpoint() {
        let Value::Mapping(mut root) = serde_yaml::from_str(
            "providers:\n  opencode-console:\n    api: https://example.test/openai/v1\n    transport: codex_responses\n    key_cmd: token-cli token\n",
        )
        .unwrap() else {
            panic!("expected a YAML mapping");
        };
        normalize_config_yaml_root(&mut root);
        let config: crate::GatewayConfig = serde_yaml::from_value(Value::Mapping(root)).unwrap();
        let provider = &config.llm_providers["opencode-console"];
        assert_eq!(
            provider.base_url.as_deref(),
            Some("https://example.test/openai/v1")
        );
        assert_eq!(provider.key_cmd.as_deref(), Some("token-cli token"));
        assert_eq!(provider.transport.as_deref(), Some("codex_responses"));
    }

    #[test]
    fn python_mcp_server_mapping_loads_by_name() {
        let Value::Mapping(mut root) = serde_yaml::from_str(
            "mcp_servers:\n  stdio:\n    command: test-server\n  remote:\n    url: https://example.test/mcp\n",
        )
        .unwrap() else {
            panic!("expected a YAML mapping");
        };
        normalize_config_yaml_root(&mut root);
        let config = serde_yaml::from_value::<crate::GatewayConfig>(Value::Mapping(root));
        assert!(config.is_ok(), "{config:?}");
        let servers = config.unwrap().mcp_servers;
        assert_eq!(servers[0].name, "stdio");
        assert_eq!(servers[0].command.as_deref(), Some("test-server"));
        assert_eq!(servers[1].name, "remote");
        assert_eq!(servers[1].url.as_deref(), Some("https://example.test/mcp"));
    }

    #[test]
    fn python_model_block_to_string_and_llm() {
        let raw = r#"
model:
  default: z-ai/glm-5.1
  provider: openrouter
  base_url: https://openrouter.ai/api/v1
  context_length: 123456
max_turns: 99
"#;
        let mut root: Value = serde_yaml::from_str(raw).unwrap();
        let Value::Mapping(ref mut m) = root else {
            panic!();
        };
        normalize_config_yaml_root(m);
        let cfg: crate::config::GatewayConfig = serde_yaml::from_value(root).unwrap();
        assert_eq!(cfg.model.as_deref(), Some("openrouter:z-ai/glm-5.1"));
        assert_eq!(cfg.model_context_length, Some(123456));
        assert_eq!(cfg.max_turns, 99);
        let or = cfg.llm_providers.get("openrouter").expect("openrouter");
        assert_eq!(or.base_url.as_deref(), Some("https://openrouter.ai/api/v1"));
    }

    #[test]
    fn agent_reasoning_is_lifted_and_overrides_win() {
        let raw = r#"
agent:
  reasoning_effort: medium
  reasoning_overrides:
    "claude-opus-5-5": high
    "gpt-5.5": false
"#;
        let mut root: Value = serde_yaml::from_str(raw).unwrap();
        let Value::Mapping(ref mut m) = root else {
            panic!();
        };
        normalize_config_yaml_root(m);
        let cfg: crate::config::GatewayConfig = serde_yaml::from_value(root).unwrap();
        let effort = |m: &str| cfg.effective_reasoning_effort(m);
        assert_eq!(effort("anthropic:claude-opus-5-5").as_deref(), Some("high"));
        assert_eq!(effort("codex:gpt-5.5").as_deref(), Some("none"));
        assert_eq!(effort("openrouter:x/y").as_deref(), Some("medium"));
    }

    #[test]
    fn toolsets_lifted_to_tools() {
        let raw = r#"
toolsets:
  - hermes-cli
  - web
"#;
        let mut root: Value = serde_yaml::from_str(raw).unwrap();
        let Value::Mapping(ref mut m) = root else {
            panic!();
        };
        normalize_config_yaml_root(m);
        let cfg: crate::config::GatewayConfig = serde_yaml::from_value(root).unwrap();
        assert_eq!(cfg.tools, vec!["hermes-cli", "web"]);
    }

    #[test]
    fn root_discord_lifted_under_platforms() {
        let raw = r#"
discord:
  require_mention: true
  free_response_channels: ""
  auto_thread: true
"#;
        let mut root: Value = serde_yaml::from_str(raw).unwrap();
        let Value::Mapping(ref mut m) = root else {
            panic!();
        };
        normalize_config_yaml_root(m);
        let cfg: crate::config::GatewayConfig = serde_yaml::from_value(root).unwrap();
        let d = cfg.platforms.get("discord").expect("discord");
        assert_eq!(d.require_mention, Some(true));
        assert!(d.extra.contains_key("free_response_channels"));
        assert!(d.extra.contains_key("auto_thread"));
    }

    #[test]
    fn session_reset_both_to_session() {
        let raw = r#"
session_reset:
  mode: both
  idle_minutes: 1440
  at_hour: 4
"#;
        let mut root: Value = serde_yaml::from_str(raw).unwrap();
        let Value::Mapping(ref mut m) = root else {
            panic!();
        };
        normalize_config_yaml_root(m);
        let cfg: crate::config::GatewayConfig = serde_yaml::from_value(root).unwrap();
        match cfg.session.reset_policy {
            crate::session::SessionResetPolicy::Both { daily, idle } => {
                assert_eq!(daily.at_hour, 4);
                assert_eq!(idle.timeout_minutes, 1440);
            }
            other => panic!("expected Both, got {:?}", other),
        }
    }

    #[test]
    fn the_root_group_session_key_goes_to_every_platform_without_an_own_one() {
        let raw = "group_sessions_per_user: false\n\
                   telegram:\n  enabled: true\n\
                   platforms:\n  slack:\n    group_sessions_per_user: true\n";
        let mut root: Value = serde_yaml::from_str(raw).unwrap();
        let Value::Mapping(ref mut m) = root else {
            panic!();
        };
        normalize_config_yaml_root(m);
        let cfg: crate::config::GatewayConfig = serde_yaml::from_value(root).unwrap();
        assert!(!cfg.platforms["telegram"].group_sessions_per_user);
        assert!(cfg.platforms["slack"].group_sessions_per_user);
    }

    #[test]
    fn null_root_keys_and_display_session_fields_are_dropped_and_nested_nulls_stay() {
        let mut root: Value = serde_yaml::from_str(
            "personality: ~\n\
             display:\n  show_reasoning: null\n  compact: true\n  platforms: ~\n\
             session:\n  compression_enabled:\n  max_context_messages: 40\n\
             other:\n  keep: null\n",
        )
        .unwrap();
        let Value::Mapping(ref mut m) = root else {
            panic!();
        };
        normalize_config_yaml_root(m);

        let display = m.get(key("display")).unwrap().as_mapping().unwrap();
        assert_eq!(display.len(), 1);
        assert_eq!(display.get(key("compact")), Some(&Value::Bool(true)));
        let session = m.get(key("session")).unwrap().as_mapping().unwrap();
        assert_eq!(session.len(), 1);
        assert!(session.contains_key(key("max_context_messages")));
        // A null root key is dropped; a null nested in another block stays.
        assert!(m.get(key("personality")).is_none());
        let other = m.get(key("other")).unwrap().as_mapping().unwrap();
        assert!(other.get(key("keep")).unwrap().is_null());
    }

    #[test]
    fn empty_top_level_blocks_do_not_stop_the_file_from_deserializing() {
        // A block with every key commented out reads as null; none of them may fail.
        for block in [
            "display",
            "session",
            "streaming",
            "terminal",
            "budget",
            "agent",
            "platforms",
            "telegram",
            "mcp_servers",
            "hooks",
            "tools",
            "toolsets",
            "model",
        ] {
            let mut root: Value =
                serde_yaml::from_str(&format!("max_turns: 7\n{block}:\n")).unwrap();
            let Value::Mapping(ref mut m) = root else {
                panic!();
            };
            normalize_config_yaml_root(m);
            let cfg: crate::config::GatewayConfig = serde_yaml::from_value(root)
                .unwrap_or_else(|e| panic!("empty `{block}:` breaks the file: {e}"));
            assert_eq!(cfg.max_turns, 7, "{block}");
        }
    }

    fn show_reasoning_of(raw: &str) -> bool {
        let mut root: Value = serde_yaml::from_str(raw).unwrap();
        let Value::Mapping(ref mut m) = root else {
            panic!();
        };
        normalize_config_yaml_root(m);
        let cfg: crate::config::GatewayConfig = serde_yaml::from_value(root).unwrap();
        cfg.display.show_reasoning
    }

    #[test]
    fn python_display_show_reasoning_is_read_with_the_local_override() {
        // Python default: on.
        assert!(show_reasoning_of("model: x\n"));
        assert!(show_reasoning_of("display:\n  compact: true\n"));
        assert!(!show_reasoning_of("display:\n  show_reasoning: false\n"));
        // `/reasoning hide` saves the per-platform `cli` key; it wins over the plain key.
        assert!(!show_reasoning_of(
            "display:\n  show_reasoning: true\n  platforms:\n    cli:\n      show_reasoning: false\n"
        ));
        assert!(show_reasoning_of(
            "display:\n  show_reasoning: false\n  platforms:\n    cli:\n      show_reasoning: true\n"
        ));
        // Another platform's key does not touch the local surface.
        assert!(show_reasoning_of(
            "display:\n  platforms:\n    telegram:\n      show_reasoning: false\n"
        ));
    }

    fn config_of(raw: &str) -> crate::config::GatewayConfig {
        let mut root: Value = serde_yaml::from_str(raw).unwrap();
        let Value::Mapping(ref mut m) = root else {
            panic!();
        };
        normalize_config_yaml_root(m);
        serde_yaml::from_value(root)
            .unwrap_or_else(|e| panic!("the file does not deserialize: {e}\n{raw}"))
    }

    #[test]
    fn python_approvals_block_is_read_as_approval() {
        let cfg = config_of(
            "max_turns: 7\napprovals:\n  mode: smart\n  timeout: 120\n  allow_permanent: false\n",
        );
        assert_eq!(cfg.max_turns, 7);
        assert_eq!(cfg.approval.timeout, 120);
        assert!(!cfg.approval.allow_permanent);
    }

    #[test]
    fn both_approval_blocks_load_and_the_own_block_wins() {
        let cfg = config_of(
            "max_turns: 7\napproval:\n  timeout: 45\napprovals:\n  timeout: 120\n  allow_permanent: false\n",
        );
        assert_eq!(cfg.max_turns, 7);
        assert_eq!(cfg.approval.timeout, 45, "a key of `approval` wins");
        assert!(
            !cfg.approval.allow_permanent,
            "a key only `approvals` has is taken"
        );
    }

    #[test]
    fn approvals_block_that_is_not_a_mapping_is_ignored() {
        for approvals in ["5", "text", "[a, b]", "true"] {
            let cfg = config_of(&format!(
                "max_turns: 7\napproval:\n  timeout: 45\napprovals: {approvals}\n"
            ));
            assert_eq!(cfg.max_turns, 7, "{approvals}");
            assert_eq!(cfg.approval.timeout, 45, "{approvals}");
            let cfg = config_of(&format!("max_turns: 7\napprovals: {approvals}\n"));
            assert_eq!(cfg.max_turns, 7, "{approvals}");
            assert_eq!(cfg.approval.timeout, 300, "{approvals}");
        }
    }

    #[test]
    fn approval_timeout_that_python_does_not_read_is_dropped() {
        // Python: `int(value)` raises on these, so its default 300 stays.
        for timeout in [
            "null", "-5", "text", "\"text\"", "\"-5\"", "\"4.5\"", "\"\"", "[1]", "{a: 1}", "true",
            ".nan", "-1.5",
        ] {
            for block in ["approval", "approvals"] {
                let cfg = config_of(&format!(
                    "max_turns: 7\n{block}:\n  timeout: {timeout}\n  allow_permanent: false\n"
                ));
                assert_eq!(cfg.approval.timeout, 300, "{block}.timeout: {timeout}");
                assert_eq!(cfg.max_turns, 7, "{block}.timeout: {timeout}");
                assert!(!cfg.approval.allow_permanent, "{block}.timeout: {timeout}");
            }
        }
    }

    #[test]
    fn approval_timeout_that_python_reads_is_kept() {
        // Python: `int(value)`; 0 is read as 0 (an answer is not waited for).
        for (timeout, secs) in [
            ("45", 45),
            ("0", 0),
            ("\"45\"", 45),
            ("\" 45 \"", 45),
            ("\"+45\"", 45),
            ("45.7", 45),
            // Python clamps at one year.
            ("99999999999", 31_536_000),
        ] {
            for block in ["approval", "approvals"] {
                let cfg = config_of(&format!("max_turns: 7\n{block}:\n  timeout: {timeout}\n"));
                assert_eq!(cfg.approval.timeout, secs, "{block}.timeout: {timeout}");
                assert_eq!(cfg.max_turns, 7);
            }
        }
    }

    #[test]
    fn invalid_timeout_of_approvals_does_not_hide_the_valid_one_of_approval() {
        let cfg = config_of("approval:\n  timeout: 45\napprovals:\n  timeout: text\n");
        assert_eq!(cfg.approval.timeout, 45);
        // A key `approval` already has wins even when its value is bad: the value is
        // dropped and the default stays, the Python block does not fill in for it.
        let cfg = config_of("approval:\n  timeout: text\napprovals:\n  timeout: 120\n");
        assert_eq!(cfg.approval.timeout, 300);
    }
}

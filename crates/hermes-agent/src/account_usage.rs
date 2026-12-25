//! Subscription limits of the logged-in account (`/usage`).
//!
//! Port of `_fetch_anthropic_account_usage` in the Python `agent/account_usage.py`.
//! Only Anthropic OAuth has a limits endpoint here; other providers answer "unavailable".

use serde_json::Value;

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const WINDOWS: [(&str, &str); 4] = [
    ("five_hour", "Current session"),
    ("seven_day", "Current week"),
    ("seven_day_opus", "Opus week"),
    ("seven_day_sonnet", "Sonnet week"),
];

/// Render the usage payload as text lines. `utilization` is a percent (0-100).
pub fn render_anthropic_usage(payload: &Value) -> Vec<String> {
    let mut lines = vec![
        "📈 Account limits".to_string(),
        "Provider: anthropic".to_string(),
    ];
    for (key, label) in WINDOWS {
        let Some(window) = payload.get(key).filter(|w| w.get("utilization").is_some()) else {
            continue;
        };
        let Some(used) = window.get("utilization").and_then(Value::as_f64) else {
            lines.push(format!("{label}: unavailable"));
            continue;
        };
        let used = used.clamp(0.0, 100.0);
        let mut line = format!("{label}: {:.0}% remaining ({used:.0}% used)", 100.0 - used);
        if let Some(reset) = window.get("resets_at").and_then(Value::as_str) {
            line.push_str(&format!(" • resets {reset}"));
        }
        lines.push(line);
    }
    let extra = &payload["extra_usage"];
    if let (true, Some(used), Some(limit)) = (
        extra["is_enabled"].as_bool().unwrap_or(false),
        extra["used_credits"].as_f64(),
        extra["monthly_limit"].as_f64(),
    ) {
        let currency = extra["currency"].as_str().unwrap_or("USD");
        lines.push(format!("Extra usage: {used:.2} / {limit:.2} {currency}"));
    }
    lines
}

const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const OPENROUTER_BASE: &str = "https://openrouter.ai/api/v1";

/// Codex windows are labelled by `limit_window_seconds` (18000 = Session, 604800 = Weekly),
/// falling back to position, as in `_codex_window_labels`.
pub fn render_codex_usage(payload: &Value) -> Vec<String> {
    let mut lines = vec![
        "📈 Account limits".to_string(),
        "Provider: codex".to_string(),
    ];
    if let Some(plan) = payload["plan_type"].as_str() {
        lines.push(format!("Plan: {plan}"));
    }
    for (key, fallback) in [
        ("primary_window", "Session"),
        ("secondary_window", "Weekly"),
    ] {
        let window = &payload["rate_limit"][key];
        let Some(used) = window["used_percent"].as_f64() else {
            continue;
        };
        let label = match window["limit_window_seconds"].as_i64() {
            Some(18000) => "Session",
            Some(604800) => "Weekly",
            _ => fallback,
        };
        let used = used.clamp(0.0, 100.0);
        let mut line = format!("{label}: {:.0}% remaining ({used:.0}% used)", 100.0 - used);
        if let Some(reset) = window["reset_at"]
            .as_i64()
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        {
            line.push_str(&format!(" • resets {}", reset.to_rfc3339()));
        }
        lines.push(line);
    }
    let credits = &payload["credits"];
    if credits["has_credits"].as_bool().unwrap_or(false) {
        if let Some(balance) = credits["balance"].as_f64() {
            lines.push(format!("Credits balance: ${balance:.2}"));
        } else if credits["unlimited"].as_bool().unwrap_or(false) {
            lines.push("Credits balance: unlimited".into());
        }
    }
    lines
}

/// `credits` and `key` are the `data` objects of OpenRouter `/credits` and `/key`.
pub fn render_openrouter_usage(credits: &Value, key: &Value) -> Vec<String> {
    let balance = credits["total_credits"].as_f64().unwrap_or(0.0)
        - credits["total_usage"].as_f64().unwrap_or(0.0);
    let mut lines = vec![
        "📈 Account limits".to_string(),
        "Provider: openrouter".to_string(),
        format!("Credits balance: ${:.2}", balance.max(0.0)),
    ];
    if let (Some(limit), Some(left)) = (key["limit"].as_f64(), key["limit_remaining"].as_f64()) {
        if limit > 0.0 && (0.0..=limit).contains(&left) {
            lines.push(format!(
                "API key quota: ${left:.2} of ${limit:.2} remaining"
            ));
        }
    }
    if let Some(usage) = key["usage"].as_f64() {
        lines.push(format!("API key usage: ${usage:.2} total"));
    }
    lines
}

async fn get_json(
    url: &str,
    builder: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
) -> Result<Value, String> {
    let r = builder(reqwest::Client::new().get(url))
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status()));
    }
    r.json().await.map_err(|e| e.to_string())
}

/// Fetch and render limits for `provider`; never panics, errors become a line.
pub async fn account_usage_lines(home: &std::path::Path, provider: &str) -> Vec<String> {
    if matches!(provider, "openai-codex" | "openrouter") {
        let token = match crate::auth::resolve_at(home, provider, None).await {
            Ok(Some(cred)) => cred.access_token,
            Ok(None) => return vec![format!("Account limits need a `{provider}` login.")],
            Err(e) => return vec![format!("Account limits unavailable: {e}")],
        };
        let result = if provider == "openai-codex" {
            let headers = crate::api_bridge::CodexProvider::subscription_headers(&token);
            get_json(CODEX_USAGE_URL, |b| {
                b.bearer_auth(&token)
                    .headers(headers)
                    .header("user-agent", "codex-cli")
            })
            .await
            .map(|p| render_codex_usage(&p))
        } else {
            let data = |path: &str| {
                let url = format!("{OPENROUTER_BASE}/{path}");
                let token = token.clone();
                async move {
                    get_json(&url, |b| b.bearer_auth(token))
                        .await
                        .map(|v| v["data"].clone())
                }
            };
            match data("credits").await {
                Ok(credits) => Ok(render_openrouter_usage(
                    &credits,
                    &data("key").await.unwrap_or_default(),
                )),
                Err(e) => Err(e),
            }
        };
        return result.unwrap_or_else(|e| vec![format!("Account limits unavailable: {e}")]);
    }
    if provider != "anthropic" {
        return vec![format!(
            "Account limits are unavailable for provider '{provider}'."
        )];
    }
    let token = match crate::auth::resolve_at(home, provider, None).await {
        Ok(Some(cred)) => cred.access_token,
        Ok(None) => {
            return vec!["Account limits need `hermes-rs auth login anthropic` (OAuth).".into()]
        }
        Err(e) => return vec![format!("Account limits unavailable: {e}")],
    };
    let response = reqwest::Client::new()
        .get(USAGE_URL)
        .bearer_auth(&token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("user-agent", "claude-code/2.1.0")
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await;
    match response {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(payload) => render_anthropic_usage(&payload),
            Err(e) => vec![format!("Account limits unreadable: {e}")],
        },
        Ok(r) => vec![format!("Account limits unavailable: HTTP {}", r.status())],
        Err(e) => vec![format!("Account limits unavailable: {e}")],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_codex_and_openrouter_limits() {
        let codex = serde_json::json!({
            "plan_type": "plus",
            "rate_limit": {
                "primary_window": {"used_percent": 25.0, "limit_window_seconds": 604800},
                "secondary_window": {"used_percent": 10.0}
            },
            "credits": {"has_credits": true, "balance": 3.5}
        });
        let text = render_codex_usage(&codex).join("\n");
        assert!(text.contains("Weekly: 75% remaining (25% used)"), "{text}");
        assert!(text.contains("Weekly: 90% remaining (10% used)"), "{text}");
        assert!(text.contains("Credits balance: $3.50"));
        let router = render_openrouter_usage(
            &serde_json::json!({"total_credits": 10.0, "total_usage": 4.0}),
            &serde_json::json!({"limit": 5.0, "limit_remaining": 2.0, "usage": 3.0}),
        )
        .join("\n");
        assert!(router.contains("Credits balance: $6.00"));
        assert!(router.contains("API key quota: $2.00 of $5.00 remaining"));
    }

    #[test]
    fn renders_windows_and_extra_usage() {
        let payload = serde_json::json!({
            "five_hour": {"utilization": 12.4, "resets_at": "2026-12-21T12:00:00Z"},
            "seven_day": {"utilization": 90},
            "seven_day_opus": {},
            "extra_usage": {"is_enabled": true, "used_credits": 1.5, "monthly_limit": 20.0}
        });
        let text = render_anthropic_usage(&payload).join("\n");
        assert!(text
            .contains("Current session: 88% remaining (12% used) • resets 2026-12-21T12:00:00Z"));
        assert!(text.contains("Current week: 10% remaining (90% used)"));
        assert!(text.contains("Extra usage: 1.50 / 20.00 USD"));
        assert!(!text.contains("Opus"));
    }

    #[tokio::test]
    async fn missing_anthropic_login_hint_names_a_real_command() {
        // `hermes login` is not a top-level command: the hint must name
        // `hermes-rs auth login anthropic` (parsed by the hermes-cli tests).
        let home = tempfile::tempdir().unwrap();
        let lines = account_usage_lines(home.path(), "anthropic").await;
        assert_eq!(
            lines,
            vec!["Account limits need `hermes-rs auth login anthropic` (OAuth).".to_string()]
        );
    }
}

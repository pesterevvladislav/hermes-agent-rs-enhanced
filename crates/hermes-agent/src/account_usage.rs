//! Subscription limits of the logged-in account (`/usage`).
//!
//! Port of `_fetch_anthropic_account_usage` in the Python `agent/account_usage.py`.
//! The terminal and `/usage` use the same subscription response.

use futures::future::{BoxFuture, FutureExt, Shared};
use serde_json::Value;
use std::sync::{Arc, Mutex, Weak};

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

const TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 300 } else { 15_000 });

#[cfg(test)]
thread_local! {
    /// The address of the fake limits service of the test on this thread.
    static TEST_URL: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn usage_url(real: &str) -> String {
    #[cfg(test)]
    if let Some(url) = TEST_URL.with(|url| url.borrow().clone()) {
        return url;
    }
    real.to_owned()
}

async fn get_json(
    url: &str,
    builder: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
) -> Result<Value, String> {
    let r = builder(reqwest::Client::new().get(url))
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status()));
    }
    r.json().await.map_err(|e| e.to_string())
}

#[derive(Clone, Debug, Default)]
pub struct Limits {
    pub week: Option<Window>,
    pub session: Option<Window>,
    pub stale: bool,
}

#[derive(Clone, Debug)]
pub struct Window {
    pub remaining: f64,
    pub reset: Option<chrono::DateTime<chrono::Utc>>,
}

impl Limits {
    pub fn from_payload(provider: &str, payload: &Value) -> Self {
        let mut limits = Self::default();
        if provider == "anthropic" {
            let parse = |key: &str| {
                let window = &payload[key];
                Some(Window {
                    remaining: 100.0 - window["utilization"].as_f64()?.clamp(0.0, 100.0),
                    reset: window["resets_at"].as_str().and_then(|s| s.parse().ok()),
                })
            };
            limits.week = parse("seven_day");
            limits.session = parse("five_hour");
        } else if provider == "openai-codex" {
            for key in ["primary_window", "secondary_window"] {
                let window = &payload["rate_limit"][key];
                let Some(used) = window["used_percent"].as_f64() else {
                    continue;
                };
                let slot = match window["limit_window_seconds"].as_i64() {
                    Some(604800) => &mut limits.week,
                    Some(18000) => &mut limits.session,
                    None if key == "primary_window" => &mut limits.session,
                    None => &mut limits.week,
                    _ => continue,
                };
                *slot = Some(Window {
                    remaining: 100.0 - used.clamp(0.0, 100.0),
                    reset: window["reset_at"]
                        .as_i64()
                        .and_then(|t| chrono::DateTime::from_timestamp(t, 0)),
                });
            }
        }
        limits
    }
}

type UsageRequest = Shared<BoxFuture<'static, Result<Value, String>>>;
type PendingUsage = (&'static str, Weak<String>, Weak<UsageRequest>);
static PENDING_USAGE: Mutex<Vec<PendingUsage>> = Mutex::new(Vec::new());

pub async fn subscription_payload(home: &std::path::Path, provider: &str) -> Result<Value, String> {
    let provider = match provider {
        "anthropic" => "anthropic",
        "openai-codex" => "openai-codex",
        _ => return Err("Unsupported subscription".into()),
    };
    let token = crate::auth::resolve_at(home, provider, None)
        .await
        .map_err(|e| format!("Account limits unavailable: {e}"))?
        .ok_or_else(|| {
            if provider == "anthropic" {
                "Account limits need `hermes-rs auth login anthropic` (OAuth).".to_string()
            } else {
                format!("Account limits need a `{provider}` login.")
            }
        })?
        .access_token;
    let token = Arc::new(token);
    let request = {
        let mut pending = PENDING_USAGE.lock().unwrap();
        pending.retain(|(_, _, request)| request.strong_count() > 0);
        pending
            .iter()
            .find_map(|(name, key, request)| {
                if *name == provider && key.upgrade().as_deref() == Some(token.as_ref()) {
                    request.upgrade()
                } else {
                    None
                }
            })
            .unwrap_or_else(|| {
                let key = token.clone();
                let request = Arc::new(
                    async move { fetch_subscription(provider, &key).await }
                        .boxed()
                        .shared(),
                );
                pending.push((provider, Arc::downgrade(&token), Arc::downgrade(&request)));
                request
            })
    };
    let result = request.as_ref().clone().await;
    drop(request);
    result
}

async fn fetch_subscription(provider: &str, token: &str) -> Result<Value, String> {
    let result = match provider {
        "openai-codex" => {
            let headers = crate::api_bridge::CodexProvider::subscription_headers(token);
            get_json(&usage_url(CODEX_USAGE_URL), |b| {
                b.bearer_auth(token)
                    .headers(headers)
                    .header("user-agent", "codex-cli")
            })
            .await
        }
        "anthropic" => {
            get_json(&usage_url(USAGE_URL), |b| {
                b.bearer_auth(token)
                    .header("anthropic-beta", "oauth-2025-04-20")
                    .header("user-agent", "claude-code/2.1.0")
            })
            .await
        }
        _ => return Err("Unsupported subscription".into()),
    };
    result.map_err(|e| format!("Account limits unavailable: {e}"))
}

pub async fn account_usage_lines(home: &std::path::Path, provider: &str) -> Vec<String> {
    if matches!(provider, "anthropic" | "openai-codex") {
        return match subscription_payload(home, provider).await {
            Ok(payload) if provider == "anthropic" => render_anthropic_usage(&payload),
            Ok(payload) => render_codex_usage(&payload),
            Err(error) => vec![error],
        };
    }
    if provider != "openrouter" {
        return vec![format!(
            "Account limits are unavailable for provider '{provider}'."
        )];
    }
    let token = match crate::auth::resolve_at(home, provider, None).await {
        Ok(Some(cred)) => cred.access_token,
        Ok(None) => return vec![format!("Account limits need a `{provider}` login.")],
        Err(e) => return vec![format!("Account limits unavailable: {e}")],
    };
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
        Ok(credits) => render_openrouter_usage(&credits, &data("key").await.unwrap_or_default()),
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

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A limits service on a local port. It counts the requests and keeps their
    /// `authorization` headers.
    struct Fake {
        hits: Arc<AtomicUsize>,
        auth: Arc<Mutex<Vec<String>>>,
    }

    async fn fake(status: &'static str, body: &'static str, delay: Duration) -> Fake {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        TEST_URL.with(|url| {
            *url.borrow_mut() = Some(format!("http://{}/usage", listener.local_addr().unwrap()));
        });
        let fake = Fake {
            hits: Arc::default(),
            auth: Arc::default(),
        };
        let (hits, auth) = (fake.hits.clone(), fake.auth.clone());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (hits, auth) = (hits.clone(), auth.clone());
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut chunk).await {
                            Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                            _ => return,
                        }
                    }
                    hits.fetch_add(1, Ordering::SeqCst);
                    let request = String::from_utf8_lossy(&request).to_string();
                    let header = request
                        .lines()
                        .find_map(|line| line.strip_prefix("authorization: "))
                        .unwrap_or_default();
                    auth.lock().unwrap().push(header.to_owned());
                    tokio::time::sleep(delay).await;
                    let answer = format!(
                        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(answer.as_bytes()).await;
                });
            }
        });
        fake
    }

    async fn login(home: &std::path::Path, token: &str) {
        crate::auth::FileTokenStore::new(home)
            .upsert(crate::auth::OAuthCredential {
                provider: "anthropic".into(),
                access_token: token.into(),
                refresh_token: None,
                token_type: "Bearer".into(),
                scope: None,
                expires_at: None,
            })
            .await
            .unwrap();
    }

    const USED: &str = r#"{"seven_day":{"utilization":40},"five_hour":{"utilization":10}}"#;

    #[tokio::test]
    async fn two_readers_share_one_request_and_a_stopped_reader_does_not_hold_the_other() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().to_owned();
        login(&home, "share-token").await;
        let service = fake("200 OK", USED, Duration::from_millis(50)).await;

        let (row, command) = tokio::join!(
            subscription_payload(&home, "anthropic"),
            subscription_payload(&home, "anthropic")
        );
        assert_eq!(row.unwrap()["seven_day"]["utilization"], 40);
        assert_eq!(command.unwrap()["five_hour"]["utilization"], 10);
        assert_eq!(service.hits.load(Ordering::SeqCst), 1);

        let read = |home: std::path::PathBuf| {
            tokio::spawn(async move { subscription_payload(&home, "anthropic").await })
        };
        let (command, row) = (read(home.clone()), read(home.clone()));
        tokio::time::sleep(Duration::from_millis(10)).await;
        command.abort();
        assert!(row.await.unwrap().is_ok());
        assert_eq!(service.hits.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn each_account_gets_its_own_request_with_its_own_token() {
        let home = tempfile::tempdir().unwrap();
        let service = fake("200 OK", USED, Duration::ZERO).await;

        // No login: no request.
        assert!(subscription_payload(home.path(), "anthropic")
            .await
            .is_err());
        assert_eq!(service.hits.load(Ordering::SeqCst), 0);

        login(home.path(), "first-account").await;
        subscription_payload(home.path(), "anthropic")
            .await
            .unwrap();
        // Another account in the same home.
        login(home.path(), "second-account").await;
        subscription_payload(home.path(), "anthropic")
            .await
            .unwrap();
        // A profile without its own login uses the login of the root home.
        let profile = home.path().join("profiles").join("coder");
        std::fs::create_dir_all(&profile).unwrap();
        subscription_payload(&profile, "anthropic").await.unwrap();

        assert_eq!(
            *service.auth.lock().unwrap(),
            [
                "Bearer first-account",
                "Bearer second-account",
                "Bearer second-account"
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_answer_is_one_request_and_an_error_without_the_token() {
        let slow = Duration::from_secs(2);
        for (name, status, body, delay) in [
            ("limit", "429 Too Many Requests", "{}", Duration::ZERO),
            ("denied", "401 Unauthorized", "{}", Duration::ZERO),
            ("forbidden", "403 Forbidden", "{}", Duration::ZERO),
            ("page", "200 OK", "<html>Sign in</html>", Duration::ZERO),
            ("timeout", "200 OK", USED, slow),
        ] {
            let home = tempfile::tempdir().unwrap();
            let token = format!("secret-{name}");
            login(home.path(), &token).await;
            let service = fake(status, body, delay).await;

            let error = subscription_payload(home.path(), "anthropic")
                .await
                .expect_err(name);

            assert!(
                error.starts_with("Account limits unavailable: "),
                "{name}: {error}"
            );
            assert!(!error.contains(&token), "{name}: {error}");
            assert_eq!(service.hits.load(Ordering::SeqCst), 1, "{name}");
            let lines = account_usage_lines(home.path(), "anthropic").await;
            assert_eq!(lines.len(), 1, "{name}: {lines:?}");
            assert!(!lines[0].contains(&token), "{name}: {lines:?}");
        }
    }

    #[test]
    fn a_use_that_is_no_number_gives_no_window_and_a_use_over_the_limit_gives_zero() {
        for (provider, payload) in [
            (
                "anthropic",
                serde_json::json!({"seven_day": {"utilization": "12"}, "five_hour": {}}),
            ),
            (
                "openai-codex",
                serde_json::json!({"rate_limit": {
                    "primary_window": {"used_percent": "12", "limit_window_seconds": 18000},
                    "secondary_window": {"limit_window_seconds": 604800}
                }}),
            ),
        ] {
            let limits = Limits::from_payload(provider, &payload);
            assert!(
                limits.week.is_none() && limits.session.is_none(),
                "{provider}"
            );
        }
        for (provider, payload) in [
            (
                "anthropic",
                serde_json::json!({"seven_day": {"utilization": 140}}),
            ),
            (
                "openai-codex",
                serde_json::json!({"rate_limit": {"secondary_window": {"used_percent": 140}}}),
            ),
        ] {
            let week = Limits::from_payload(provider, &payload).week.unwrap();
            assert_eq!(week.remaining, 0.0, "{provider}");
        }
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

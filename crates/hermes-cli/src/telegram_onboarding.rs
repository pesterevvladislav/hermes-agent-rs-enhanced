//! Automatic Telegram bot creation through the Nous onboarding service
//! (port of `hermes_cli/telegram_managed_bot.py`): scan a QR code, tap "Create Bot",
//! get the token and the owner's user id back.

use std::time::{Duration, Instant};

use serde_json::Value;

const DEFAULT_API_URL: &str = "https://setup.hermes-agent.nousresearch.com";
const API_URL_ENV: &str = "TELEGRAM_ONBOARDING_URL";
const POLL_TIMEOUT: Duration = Duration::from_secs(180);
const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub struct Pairing {
    pub pairing_id: String,
    pub poll_token: String,
    pub deep_link: String,
    pub qr_payload: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BotSetup {
    pub token: String,
    pub bot_username: Option<String>,
    pub owner_user_id: Option<u64>,
}

pub fn is_valid_bot_token(token: &str) -> bool {
    let Some((id, secret)) = token.split_once(':') else {
        return false;
    };
    !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_digit())
        && secret.len() >= 30
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn api_url() -> String {
    std::env::var(API_URL_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_API_URL.to_string())
        .trim_end_matches('/')
        .to_string()
}

pub fn parse_pairing(data: &Value) -> Option<Pairing> {
    let text = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let deep_link = text("deep_link")?;
    Some(Pairing {
        pairing_id: text("pairing_id")?,
        poll_token: text("poll_token")?,
        qr_payload: text("qr_payload").unwrap_or_else(|| deep_link.clone()),
        deep_link,
    })
}

/// `Some` only when the service says `ready` and the token has Telegram's shape.
pub fn parse_ready(data: &Value) -> Option<BotSetup> {
    let token = data.get("token")?.as_str()?;
    if data.get("status")?.as_str()? != "ready" || !is_valid_bot_token(token) {
        return None;
    }
    let owner_user_id = match data.get("owner_user_id") {
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    }
    .filter(|id| *id > 0);
    Some(BotSetup {
        token: token.to_string(),
        bot_username: data
            .get("bot_username")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        owner_user_id,
    })
}

fn render_qr(payload: &str) -> Option<String> {
    use qrcode::render::unicode::Dense1x2;
    let code = qrcode::QrCode::with_error_correction_level(payload, qrcode::EcLevel::L).ok()?;
    Some(code.render::<Dense1x2>().quiet_zone(true).build())
}

/// Full flow. `None` means "fall back to the manual token".
pub async fn auto_setup() -> Option<BotSetup> {
    let base = api_url();
    println!("\n  Contacting Hermes Telegram onboarding service: {base}");
    let client = reqwest::Client::new();
    let created = async {
        let response = client
            .post(format!("{base}/v1/telegram/pairings"))
            .json(&serde_json::json!({"bot_name": "Hermes Agent"}))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .ok()?;
        if !matches!(response.status().as_u16(), 200 | 201) {
            return None;
        }
        parse_pairing(&response.json::<Value>().await.ok()?)
    }
    .await;
    let Some(pairing) = created else {
        println!(
            "  ✗ Could not reach the Hermes Telegram onboarding service.\n    Try the manual setup instead, or check your network."
        );
        return None;
    };
    println!(
        "  ✓ Pairing created\n\n  Scan this QR code with your phone, or open the link below:\n"
    );
    match render_qr(&pairing.qr_payload) {
        Some(qr) => println!("{qr}"),
        None => println!("  (QR code unavailable, use the link)"),
    }
    println!(
        "\n  Link: {}\n  When Telegram opens, tap 'Create Bot' to confirm.\n  (You can edit the bot display name before confirming)\n",
        pairing.deep_link
    );

    let start = Instant::now();
    while start.elapsed() < POLL_TIMEOUT {
        let left = POLL_TIMEOUT.saturating_sub(start.elapsed()).as_secs();
        print!("\r  Waiting for bot creation... ({left}s remaining) ");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        // transport and JSON errors count as "not ready yet"
        let polled = async {
            let response = client
                .get(format!(
                    "{base}/v1/telegram/pairings/{}",
                    pairing.pairing_id
                ))
                .bearer_auth(&pairing.poll_token)
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .ok()?;
            if response.status().as_u16() != 200 {
                return None;
            }
            parse_ready(&response.json::<Value>().await.ok()?)
        }
        .await;
        if let Some(setup) = polled {
            println!("\r  ✓ Bot created successfully!                              ");
            return Some(setup);
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    println!(
        "\r  ✗ Timed out waiting for bot creation.                    \n    The bot may still be created, check Telegram.\n    You can paste the token manually below, or re-run setup."
    );
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TOKEN: &str = "123456:ABCdefGHIjklMNOpqrSTUvwxYZ_0123456789";

    #[test]
    fn pairing_needs_all_fields_and_defaults_qr_to_link() {
        let full = json!({"pairing_id": "p", "poll_token": "t", "suggested_username": "u", "deep_link": "https://t.me/x"});
        let pairing = parse_pairing(&full).unwrap();
        assert_eq!(pairing.qr_payload, "https://t.me/x");
        assert_eq!(parse_pairing(&json!({"pairing_id": "p"})), None);
    }

    #[test]
    fn ready_requires_status_and_valid_token() {
        let ready = json!({"status": "ready", "token": TOKEN, "bot_username": "my_bot", "owner_user_id": "42"});
        let setup = parse_ready(&ready).unwrap();
        assert_eq!(setup.owner_user_id, Some(42));
        assert_eq!(setup.bot_username.as_deref(), Some("my_bot"));
        assert_eq!(
            parse_ready(&json!({"status": "pending", "token": TOKEN})),
            None
        );
        assert_eq!(
            parse_ready(&json!({"status": "ready", "token": "bad"})),
            None
        );
        let numeric = json!({"status": "ready", "token": TOKEN, "owner_user_id": 7});
        assert_eq!(parse_ready(&numeric).unwrap().owner_user_id, Some(7));
    }

    #[test]
    fn qr_renders_for_a_link() {
        assert!(render_qr("https://t.me/x").unwrap().lines().count() > 5);
    }
}

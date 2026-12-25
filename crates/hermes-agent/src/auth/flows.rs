//! Interactive OAuth grants and token rotation. Only the caller persists the result.

use super::OAuthCredential;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, TimeDelta, Utc};
use hermes_core::AgentError;
use reqwest::{Client, RequestBuilder, StatusCode, Url};
use ring::{digest, rand::SecureRandom};
use serde_json::{json, Value};
use std::time::Duration;

const ANTHROPIC_CLIENT: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const ANTHROPIC_REDIRECT: &str = "https://console.anthropic.com/oauth/code/callback";
const ANTHROPIC_TOKEN: &str = "https://platform.claude.com/v1/oauth/token";
const CODEX_CLIENT: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_TOKEN: &str = "https://auth.openai.com/oauth/token";

fn client() -> Result<Client, AgentError> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| AgentError::AuthFailed(e.to_string()))
}

async fn send(request: RequestBuilder) -> Result<reqwest::Response, AgentError> {
    request
        .send()
        .await
        .map_err(|e| AgentError::AuthFailed(format!("OAuth request failed: {}", e.without_url())))
}

async fn payload(response: reqwest::Response) -> Result<Value, AgentError> {
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        let retry_after_secs = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|n| n.to_str().ok()?.parse().ok());
        return Err(AgentError::RateLimited { retry_after_secs });
    }
    if !status.is_success() {
        // OAuth error bodies can include the grant or user identifiers.
        return Err(AgentError::AuthFailed(format!("OAuth HTTP {status}")));
    }
    response
        .json()
        .await
        .map_err(|_| AgentError::AuthFailed("Invalid OAuth response".into()))
}

fn field<'a>(data: &'a Value, name: &str) -> Result<&'a str, AgentError> {
    data[name]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.contains(char::is_control))
        .ok_or_else(|| AgentError::AuthFailed(format!("Invalid OAuth field: {name}")))
}

fn credentials(
    provider: &str,
    data: Value,
    old: Option<&OAuthCredential>,
) -> Result<OAuthCredential, AgentError> {
    let token = field(&data, "access_token")?;
    let refresh = field(&data, "refresh_token")
        .ok()
        .or_else(|| old?.refresh_token.as_deref())
        .ok_or_else(|| AgentError::AuthFailed("OAuth response lacks refresh_token".into()))?;
    let now = Utc::now();
    let expiry = if !data["expires_in"].is_null() {
        data["expires_in"]
            .as_i64()
            .and_then(TimeDelta::try_seconds)
            .and_then(|delta| now.checked_add_signed(delta))
    } else if provider == "openai-codex" {
        // An unverified JWT claim is used for scheduling only.
        token
            .split('.')
            .nth(1)
            .and_then(|part| URL_SAFE_NO_PAD.decode(part).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|claims| DateTime::from_timestamp(claims["exp"].as_i64()?, 0))
    } else {
        Some(now + TimeDelta::hours(1))
    };
    let expires_at = expiry
        .filter(|at| *at > now)
        .ok_or_else(|| AgentError::AuthFailed("Missing or invalid OAuth expiry".into()))?;
    Ok(OAuthCredential {
        provider: provider.into(),
        access_token: token.into(),
        refresh_token: Some(refresh.into()),
        token_type: "Bearer".into(),
        scope: field(&data, "scope")
            .ok()
            .map(String::from)
            .or_else(|| old?.scope.clone()),
        expires_at: Some(expires_at),
    })
}

fn nonce() -> Result<String, AgentError> {
    let mut bytes = [0; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| AgentError::AuthFailed("OAuth random source unavailable".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn authorize_url(verifier: &str, state: &str) -> Result<Url, AgentError> {
    let challenge = URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
    Url::parse_with_params(
        "https://claude.ai/oauth/authorize",
        &[
            ("code", "true"),
            ("client_id", ANTHROPIC_CLIENT),
            ("response_type", "code"),
            ("redirect_uri", ANTHROPIC_REDIRECT),
            ("scope", "org:create_api_key user:profile user:inference"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", state),
        ],
    )
    .map_err(|e| AgentError::Config(e.to_string()))
}

fn checked_code<'a>(input: &'a str, state: &str) -> Result<&'a str, AgentError> {
    input
        .trim()
        .split_once('#')
        .filter(|(code, received)| !code.trim().is_empty() && *received == state)
        .map(|(code, _)| code)
        .ok_or_else(|| {
            AgentError::AuthFailed("Missing authorization code or incorrect state".into())
        })
}

fn anthropic_request(
    client: &Client,
    read_masked_line: fn(&str) -> String,
) -> Result<RequestBuilder, AgentError> {
    let verifier = nonce()?;
    let state = nonce()?;
    let url = authorize_url(&verifier, &state)?;
    println!("Open this URL to authorize Anthropic:\n{url}");
    let input = read_masked_line("Paste authorization code (code#state): ");
    let code = checked_code(&input, &state)?;
    Ok(client.post(ANTHROPIC_TOKEN).json(&json!({
        "grant_type":"authorization_code",
        "client_id": ANTHROPIC_CLIENT,
        "code":code,
        "state":state,
        "redirect_uri":ANTHROPIC_REDIRECT,
        "code_verifier":verifier,
    })))
}

async fn codex_request(client: &Client) -> Result<RequestBuilder, AgentError> {
    let start = client
        .post("https://auth.openai.com/api/accounts/deviceauth/usercode")
        .json(&json!({"client_id": CODEX_CLIENT}));
    let device = payload(send(start).await?).await?;
    let user_code = field(&device, "user_code")?;
    let id = field(&device, "device_auth_id")?;
    // Hermes device login accepts a number or a decimal string.
    let interval = device["interval"]
        .as_u64()
        .or_else(|| device["interval"].as_str()?.parse().ok())
        .unwrap_or(5)
        .clamp(3, 900);
    println!("Open https://auth.openai.com/codex/device and enter {user_code}");
    let grant = tokio::time::timeout(Duration::from_secs(900), async {
        loop {
            tokio::time::sleep(Duration::from_secs(interval)).await;
            let request = client
                .post("https://auth.openai.com/api/accounts/deviceauth/token")
                .json(&json!({"device_auth_id": id, "user_code": user_code}));
            let response = send(request).await?;
            match response.status() {
                StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => continue,
                _ => return payload(response).await,
            }
        }
    })
    .await
    .map_err(|_| AgentError::Timeout("Codex device login expired".into()))??;

    Ok(client.post(CODEX_TOKEN).form(&[
        ("grant_type", "authorization_code"),
        ("code", field(&grant, "authorization_code")?),
        (
            "redirect_uri",
            "https://auth.openai.com/deviceauth/callback",
        ),
        ("client_id", CODEX_CLIENT),
        ("code_verifier", field(&grant, "code_verifier")?),
    ]))
}

pub async fn login(
    provider: &str,
    read_masked_line: fn(&str) -> String,
) -> Result<OAuthCredential, AgentError> {
    let client = client()?;
    let request = match provider {
        "anthropic" => anthropic_request(&client, read_masked_line)?,
        "openai-codex" => codex_request(&client).await?,
        _ => {
            return Err(AgentError::Config(format!(
                "Unknown OAuth provider: {provider}"
            )))
        }
    };
    credentials(provider, payload(send(request).await?).await?, None)
}

pub async fn refresh(cred: &OAuthCredential) -> Result<OAuthCredential, AgentError> {
    let provider = cred.provider.as_str();
    let (endpoint, client_id) = match provider {
        "anthropic" => (ANTHROPIC_TOKEN, ANTHROPIC_CLIENT),
        "openai-codex" => (CODEX_TOKEN, CODEX_CLIENT),
        _ => {
            return Err(AgentError::Config(format!(
                "Unknown OAuth provider: {provider}"
            )))
        }
    };
    let refresh = cred
        .refresh_token
        .as_deref()
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| AgentError::AuthFailed(format!("No refresh token for {provider}")))?;
    let request = client()?.post(endpoint).form(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh),
        ("client_id", client_id),
    ]);
    credentials(provider, payload(send(request).await?).await?, Some(cred))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc_7636_and_checks_state_before_exchange() {
        let url = authorize_url("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "expected").unwrap();
        assert!(url
            .query_pairs()
            .any(|(k, v)| k == "code_challenge"
                && v == "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert_eq!(checked_code("code#expected", "expected").unwrap(), "code");
        for input in ["code", "code#wrong", "#expected", "code#expected#extra"] {
            assert!(checked_code(input, "expected").is_err());
        }
    }

    #[test]
    fn refresh_keeps_old_grant_only_if_server_did_not_rotate_it() {
        let login = credentials(
            "anthropic",
            json!({"access_token":"first","refresh_token":"old","scope":"user:inference","expires_in":60}),
            None,
        ).unwrap();
        for (response, expected) in [
            (json!({"access_token":"next","expires_in":60}), "old"),
            (
                json!({"access_token":"next","refresh_token":"new","expires_in":60}),
                "new",
            ),
        ] {
            let next = credentials("anthropic", response, Some(&login)).unwrap();
            assert_eq!(next.refresh_token.as_deref(), Some(expected));
            assert_eq!(next.scope, login.scope);
            assert_eq!(next.access_token, "next");
            assert!(next.expires_at.unwrap() > Utc::now());
        }
        for bad in [
            json!({}),
            json!({"access_token": " "}),
            json!({"access_token": "x", "expires_in": -1}),
        ] {
            assert!(credentials("anthropic", bad, Some(&login)).is_err());
        }
    }

    #[test]
    fn codex_uses_jwt_expiry_when_expires_in_is_absent() {
        let expiry = Utc::now().timestamp() + 600;
        let claims = URL_SAFE_NO_PAD.encode(json!({"exp":expiry}).to_string());
        let cred = credentials(
            "openai-codex",
            json!({"access_token": format!("header.{claims}.signature"), "refresh_token":"refresh"}),
            None,
        ).unwrap();
        assert_eq!(cred.expires_at.unwrap().timestamp(), expiry);
    }
}

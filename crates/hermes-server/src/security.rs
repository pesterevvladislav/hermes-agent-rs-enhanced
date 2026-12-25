//! Optional Bearer API key, IP allowlist, and per-IP rate limiting for `hermes-server`.
//!
//! Environment:
//! - `HERMES_HTTP_API_KEY` — if set, require `Authorization: Bearer <key>` for all routes except `/health`, and `/metrics` unless `HERMES_HTTP_METRICS_REQUIRE_AUTH=1`.
//!   Without it the server binds loopback only and rejects foreign `Origin`/`Host` headers.
//! - `HERMES_HTTP_ALLOWED_IPS` — comma-separated client IPs (e.g. `127.0.0.1,::1`). When non-empty, only these IPs may access routes other than `/health` (metrics follow the same rule unless exempt below).
//! - `HERMES_HTTP_RATE_LIMIT_PER_MINUTE` — max requests per client IP per rolling 60s window (0 = disabled).
//! - `HERMES_HTTP_METRICS_REQUIRE_AUTH` — set to `1` to protect `/metrics` with the same Bearer rules.
//!
//! Policy admin routes (`/v1/policy/*`):
//! - `HERMES_POLICY_ADMIN_TOKEN` — preferred shared secret; mutating routes require header `X-Hermes-Policy-Admin: <same value>` (same env var for CLI `/policy`).
//! - `HERMES_HTTP_POLICY_ADMIN_KEY` — legacy alias for the same secret if `HERMES_POLICY_ADMIN_TOKEN` is unset.
//! - `HERMES_HTTP_POLICY_REQUIRE_ADMIN=1` — reject policy mutations with 503 unless an admin secret is configured (see above).
//! - `HERMES_HTTP_POLICY_ALLOWED_ACTORS` — comma-separated allowlist for JSON field `actor` on policy mutations; when non-empty, unknown actors get 403.
//! - `HERMES_HTTP_POLICY_EXPORT_REQUIRE_ADMIN=1` — require `X-Hermes-Policy-Admin` on `GET /v1/policy/export` (requires admin secret env to be set).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::header::{AUTHORIZATION, HOST, ORIGIN};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, Request, Response, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::IntoResponse;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct HttpSecurity {
    pub api_key: Option<Arc<str>>,
    pub metrics_require_auth: bool,
    pub rate_limit_per_minute: u32,
    /// When `Some` and non-empty, client IP must be in this set (not applied to `/health`).
    pub allowed_ips: Option<Vec<IpAddr>>,
    /// `HERMES_HTTP_CORS_ORIGINS`: browser origins allowed besides loopback ones.
    pub allowed_origins: Vec<String>,
}

pub(crate) fn api_key_from_env() -> Option<String> {
    std::env::var("HERMES_HTTP_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn cors_origins_from_env() -> Vec<String> {
    std::env::var("HERMES_HTTP_CORS_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn is_loopback_name(authority: &Authority) -> bool {
    let host = authority
        .host()
        .trim_start_matches('[')
        .trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// `http://localhost:5173` and the like: a page that this machine serves.
pub(crate) fn is_loopback_origin(origin: &str) -> bool {
    origin
        .parse::<Uri>()
        .ok()
        .and_then(|uri| uri.authority().map(is_loopback_name))
        .unwrap_or(false)
}

/// Guards policy lifecycle HTTP APIs (admin token + actor allowlist).
#[derive(Clone, Default)]
pub struct PolicyGuardConfig {
    /// When set, mutating routes require `X-Hermes-Policy-Admin` matching this value.
    pub admin_key: Option<Arc<str>>,
    /// When true and `admin_key` is missing, policy mutations return 503.
    pub require_admin: bool,
    /// When non-empty, JSON `actor` must be one of these (trimmed, exact match).
    pub allowed_actors: Vec<String>,
    /// When true, `GET /v1/policy/export` requires a valid `X-Hermes-Policy-Admin` header.
    pub export_require_admin: bool,
}

impl PolicyGuardConfig {
    pub fn from_env() -> Self {
        let admin_key = std::env::var("HERMES_POLICY_ADMIN_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("HERMES_HTTP_POLICY_ADMIN_KEY")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .map(|s| Arc::from(s.into_boxed_str()));
        let require_admin = std::env::var("HERMES_HTTP_POLICY_REQUIRE_ADMIN")
            .ok()
            .as_deref()
            == Some("1");
        let export_require_admin = std::env::var("HERMES_HTTP_POLICY_EXPORT_REQUIRE_ADMIN")
            .ok()
            .as_deref()
            == Some("1");
        let allowed_actors: Vec<String> = std::env::var("HERMES_HTTP_POLICY_ALLOWED_ACTORS")
            .ok()
            .map(|s| {
                s.split(',')
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            admin_key,
            require_admin,
            allowed_actors,
            export_require_admin,
        }
    }

    /// Validate `actor` for policy mutation bodies.
    pub fn check_actor(&self, actor: &str) -> Result<(), &'static str> {
        let actor = actor.trim();
        if actor.is_empty() {
            return Err("actor must be non-empty");
        }
        if !self.allowed_actors.is_empty() && !self.allowed_actors.iter().any(|a| a == actor) {
            return Err("actor not in HERMES_HTTP_POLICY_ALLOWED_ACTORS");
        }
        Ok(())
    }

    /// Require admin header for mutating policy routes.
    pub fn check_mutation_admin(&self, headers: &HeaderMap) -> Result<(), &'static str> {
        if self.require_admin && self.admin_key.is_none() {
            return Err("HERMES_HTTP_POLICY_REQUIRE_ADMIN is set but HERMES_POLICY_ADMIN_TOKEN (or HERMES_HTTP_POLICY_ADMIN_KEY) is empty");
        }
        if let Some(ref key) = self.admin_key {
            let got = header_policy_admin(headers);
            if got != Some(key.as_ref()) {
                return Err("missing or invalid X-Hermes-Policy-Admin");
            }
        }
        Ok(())
    }

    /// Optional admin for read-only export.
    pub fn check_export_admin(&self, headers: &HeaderMap) -> Result<(), &'static str> {
        if !self.export_require_admin {
            return Ok(());
        }
        let Some(ref key) = self.admin_key else {
            return Err("HERMES_HTTP_POLICY_EXPORT_REQUIRE_ADMIN is set but HERMES_POLICY_ADMIN_TOKEN (or HERMES_HTTP_POLICY_ADMIN_KEY) is empty");
        };
        let got = header_policy_admin(headers);
        if got != Some(key.as_ref()) {
            return Err("missing or invalid X-Hermes-Policy-Admin");
        }
        Ok(())
    }
}

fn header_policy_admin(headers: &HeaderMap) -> Option<&str> {
    const NAME: &str = "x-hermes-policy-admin";
    headers
        .get(NAME)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

impl HttpSecurity {
    pub fn from_env() -> Self {
        let api_key = api_key_from_env().map(|s| Arc::from(s.into_boxed_str()));
        let metrics_require_auth = std::env::var("HERMES_HTTP_METRICS_REQUIRE_AUTH")
            .ok()
            .as_deref()
            == Some("1");
        let rate_limit_per_minute = std::env::var("HERMES_HTTP_RATE_LIMIT_PER_MINUTE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let allowed_ips = parse_allowed_ips_from_env();
        Self {
            api_key,
            metrics_require_auth,
            rate_limit_per_minute,
            allowed_ips,
            allowed_origins: cors_origins_from_env(),
        }
    }

    /// Without an API key, a foreign web page must not drive the agent. `Origin`
    /// stops cross-site requests and WebSockets (CORS does not cover the latter);
    /// `Host` stops DNS rebinding, where a same-origin GET carries no `Origin`.
    fn is_foreign_browser_request(&self, headers: &HeaderMap) -> bool {
        if self.api_key.is_some() || self.allowed_origins.iter().any(|o| o == "*") {
            return false;
        }
        let text = |name| {
            headers
                .get(name)
                .map(|value| value.to_str().unwrap_or_default())
        };
        let foreign_origin = text(ORIGIN).is_some_and(|origin| {
            !is_loopback_origin(origin) && !self.allowed_origins.iter().any(|o| o == origin)
        });
        let foreign_host = text(HOST).is_some_and(|host| {
            let loopback = host
                .parse::<Authority>()
                .is_ok_and(|authority| is_loopback_name(&authority));
            // A reverse proxy passes its public name, which an allowed origin names.
            !loopback
                && !self
                    .allowed_origins
                    .iter()
                    .any(|o| o.split_once("://").is_some_and(|(_, a)| a == host))
        });
        foreign_origin || foreign_host
    }
}

fn parse_allowed_ips_from_env() -> Option<Vec<IpAddr>> {
    let raw = std::env::var("HERMES_HTTP_ALLOWED_IPS").ok()?;
    let ips = parse_allowed_ips(&raw);
    if ips.is_empty() {
        None
    } else {
        Some(ips)
    }
}

/// Parse a comma-separated IP list (for tests and tooling).
pub fn parse_allowed_ips(raw: &str) -> Vec<IpAddr> {
    raw.split(',')
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .collect()
}

#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<HashMap<String, Vec<Instant>>>>,
    per_minute: u32,
}

impl RateLimiter {
    pub fn new(per_minute: u32) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            per_minute,
        }
    }

    pub async fn allow(&self, key: String) -> bool {
        if self.per_minute == 0 {
            return true;
        }
        let mut g = self.inner.lock().await;
        let now = Instant::now();
        let window = Duration::from_secs(60);
        let v = g.entry(key).or_default();
        v.retain(|t| now.duration_since(*t) < window);
        if v.len() as u32 >= self.per_minute {
            return false;
        }
        v.push(now);
        true
    }
}

fn client_key(req: &Request<Body>) -> String {
    client_ip(req)
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// `?token=` is for WebSockets only: a browser cannot set their headers.
fn query_bearer_token(req: &Request<Body>) -> Option<String> {
    if !req.uri().path().starts_with("/v1/ws") {
        return None;
    }
    req.uri().query().and_then(|query| {
        query.split('&').find_map(|pair| {
            let mut iter = pair.splitn(2, '=');
            let key = iter.next()?;
            let value = iter.next().unwrap_or_default();
            if key == "token" && !value.trim().is_empty() {
                Some(value.to_string())
            } else {
                None
            }
        })
    })
}

fn client_ip(req: &Request<Body>) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

fn ip_allowed(security: &HttpSecurity, req: &Request<Body>) -> bool {
    let Some(ref allow) = security.allowed_ips else {
        return true;
    };
    if allow.is_empty() {
        return true;
    }
    let Some(ip) = client_ip(req) else {
        return false;
    };
    allow.contains(&ip)
}

pub async fn request_guard(
    security: Arc<HttpSecurity>,
    rate: Arc<RateLimiter>,
    req: Request<Body>,
    next: Next,
) -> Response<Body> {
    if req.method() == axum::http::Method::OPTIONS {
        return next.run(req).await;
    }

    let path = req.uri().path();
    if path == "/health" {
        return next.run(req).await;
    }
    if security.is_foreign_browser_request(req.headers()) {
        hermes_telemetry::record_http_reject();
        return (
            StatusCode::FORBIDDEN,
            "foreign browser origin or host: set HERMES_HTTP_CORS_ORIGINS or HERMES_HTTP_API_KEY",
        )
            .into_response();
    }
    if path == "/metrics" && !security.metrics_require_auth {
        if !ip_allowed(&security, &req) {
            hermes_telemetry::record_http_reject();
            return (StatusCode::FORBIDDEN, "client IP not in allowlist").into_response();
        }
        return next.run(req).await;
    }

    if !ip_allowed(&security, &req) {
        hermes_telemetry::record_http_reject();
        return (StatusCode::FORBIDDEN, "client IP not in allowlist").into_response();
    }

    // Before auth, so that wrong keys count against the limit too.
    if !rate.allow(client_key(&req)).await {
        hermes_telemetry::record_http_reject();
        return (StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded").into_response();
    }

    if let Some(key) = security.api_key.as_ref() {
        let header_token = req
            .headers()
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer ").map(str::trim));
        let token = header_token
            .map(std::string::ToString::to_string)
            .or_else(|| query_bearer_token(&req));
        let ok = token.as_deref() == Some(key.as_ref());
        if !ok {
            hermes_telemetry::record_http_reject();
            return (
                StatusCode::UNAUTHORIZED,
                "missing or invalid Authorization: Bearer token",
            )
                .into_response();
        }
    }

    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    async fn status(rate: &Arc<RateLimiter>, uri: &str, port: u16) -> StatusCode {
        use tower::ServiceExt;

        let security = Arc::new(HttpSecurity {
            api_key: Some(Arc::from("right")),
            metrics_require_auth: false,
            rate_limit_per_minute: rate.per_minute,
            allowed_ips: None,
            allowed_origins: Vec::new(),
        });
        let rate = rate.clone();
        let app = axum::Router::new()
            .fallback(|| async { "ok" })
            .layer(axum::middleware::from_fn(move |req, next| {
                request_guard(security.clone(), rate.clone(), req, next)
            }));
        let mut req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], port))));
        app.oneshot(req).await.unwrap().status()
    }

    #[tokio::test]
    async fn wrong_keys_are_limited_per_ip_not_per_port() {
        let rate = Arc::new(RateLimiter::new(2));
        assert_eq!(status(&rate, "/v1/sessions", 1000).await, 401);
        assert_eq!(status(&rate, "/v1/sessions", 1001).await, 401);
        assert_eq!(status(&rate, "/v1/sessions", 1002).await, 429);
    }

    #[tokio::test]
    async fn query_token_works_for_websockets_only() {
        let rate = Arc::new(RateLimiter::new(0));
        assert_eq!(status(&rate, "/v1/ws/a?token=right", 1).await, 200);
        assert_eq!(status(&rate, "/v1/ws-stream/a?token=right", 1).await, 200);
        assert_eq!(status(&rate, "/v1/sessions?token=right", 1).await, 401);
    }

    #[test]
    fn parse_allowed_ips_trims() {
        let v = parse_allowed_ips(" 127.0.0.1 , ::1 ");
        assert_eq!(v.len(), 2);
        assert!(v.contains(&"127.0.0.1".parse().unwrap()));
        assert!(v.contains(&"::1".parse().unwrap()));
    }

    #[test]
    fn policy_guard_admin_header() {
        let mut p = PolicyGuardConfig::default();
        p.admin_key = Some(Arc::from("secret-token"));
        let mut ok = HeaderMap::new();
        ok.insert(
            axum::http::HeaderName::from_static("x-hermes-policy-admin"),
            HeaderValue::from_static("secret-token"),
        );
        assert!(p.check_mutation_admin(&ok).is_ok());

        let bad = HeaderMap::new();
        assert!(p.check_mutation_admin(&bad).is_err());
    }

    #[test]
    fn policy_guard_actor_allowlist() {
        let p = PolicyGuardConfig {
            admin_key: None,
            require_admin: false,
            allowed_actors: vec!["ops".to_string(), "trainer".to_string()],
            export_require_admin: false,
        };
        assert!(p.check_actor("ops").is_ok());
        assert!(p.check_actor("trainer").is_ok());
        assert!(p.check_actor("hacker").is_err());
    }
}

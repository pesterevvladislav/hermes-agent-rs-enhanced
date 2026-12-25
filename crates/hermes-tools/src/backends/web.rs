//! Real web tool backends: web search (SearXNG, Exa, DuckDuckGo) and extract.

use std::sync::{LazyLock, RwLock};

use async_trait::async_trait;
use regex::Regex;
use reqwest::Client;
use serde_json::{json, Value};

use crate::tools::url_safety::{resolve_fetch_url, WebsitePolicy};
use crate::tools::web::{WebExtractBackend, WebSearchBackend};
use hermes_config::managed_gateway::{
    prefers_gateway, resolve_managed_tool_gateway, ManagedToolGatewayConfig, ResolveOptions,
};
use hermes_core::ToolError;
use std::net::SocketAddr;

// ---------------------------------------------------------------------------
// AutoSearchBackend (works without a key)
// ---------------------------------------------------------------------------

const EXA_API_URL: &str = "https://api.exa.ai/search";
/// Hosted MCP server of Exa: free, no key, one JSON-RPC POST per call.
const EXA_MCP_URL: &str = "https://mcp.exa.ai/mcp";
const DDG_URL: &str = "https://html.duckduckgo.com/html/";

/// `web.searxng_url` of config.yaml.
static CONFIGURED_SEARXNG_URL: RwLock<Option<String>> = RwLock::new(None);

/// Take the web settings of the config.
pub fn configure(config: &hermes_config::ToolCapabilityConfig) {
    *CONFIGURED_SEARXNG_URL
        .write()
        .unwrap_or_else(|e| e.into_inner()) = config.searxng_url.clone();
}

/// Search that works without a key: an own SearXNG when its URL is set, else
/// the Exa API with `EXA_API_KEY`, else the free Exa MCP and then DuckDuckGo.
pub struct AutoSearchBackend {
    client: Client,
    exa_api_key: Option<String>,
    searxng_url: Option<String>,
    exa_api_url: String,
    exa_mcp_url: String,
    ddg_url: String,
}

impl AutoSearchBackend {
    pub fn from_env() -> Self {
        let env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        Self {
            client: Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .user_agent("hermes-agent/1.0")
                .build()
                .unwrap_or_else(|_| Client::new()),
            exa_api_key: env("EXA_API_KEY"),
            searxng_url: env("SEARXNG_URL"),
            exa_api_url: EXA_API_URL.into(),
            exa_mcp_url: EXA_MCP_URL.into(),
            ddg_url: DDG_URL.into(),
        }
    }

    async fn searxng(&self, base: &str, query: &str) -> Result<Vec<Value>, String> {
        let request = self
            .client
            .get(format!("{}/search", base.trim_end_matches('/')))
            .query(&[("q", query), ("format", "json"), ("pageno", "1")])
            .header("Accept", "application/json");
        let (_, body) = send(request).await?;
        let value: Value = serde_json::from_str(&body).map_err(|e| {
            format!("not JSON ({e}); is the `json` format enabled in the SearXNG settings?")
        })?;
        let rows = value["results"].as_array().ok_or("no `results` list")?;
        Ok(rows
            .iter()
            .map(|r| json!({"title": r["title"], "url": r["url"], "text": r["content"]}))
            .collect())
    }

    async fn exa_mcp(&self, query: &str, num_results: usize) -> Result<Vec<Value>, String> {
        let request = self
            .client
            .post(&self.exa_mcp_url)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "web_search_exa",
                    "arguments": {"query": query, "numResults": num_results}
                }
            }));
        let (_, body) = send(request).await?;
        let rows = parse_exa_mcp(&body)?;
        if rows.is_empty() {
            return Err("no results".into());
        }
        Ok(rows)
    }

    async fn duckduckgo(&self, query: &str, num_results: usize) -> Result<Vec<Value>, String> {
        let request = self
            .client
            .post(&self.ddg_url)
            .header("User-Agent", "Mozilla/5.0 (compatible; hermes-agent/1.0)")
            .form(&[("q", query)]);
        let (status, body) = send(request).await?;
        let rows = parse_duckduckgo(&body, num_results);
        // 202 is the page of the bot check: it has no results.
        if rows.is_empty() && status != reqwest::StatusCode::OK {
            return Err(format!("HTTP {status}, no results"));
        }
        Ok(rows)
    }
}

#[async_trait]
impl WebSearchBackend for AutoSearchBackend {
    async fn search(
        &self,
        query: &str,
        num_results: usize,
        category: Option<&str>,
    ) -> Result<String, ToolError> {
        let failed =
            |what: String| ToolError::ExecutionFailed(format!("Web search failed. {what}"));
        let render = |provider: &str, results: Vec<Value>| {
            Ok(json!({"provider": provider, "results": results}).to_string())
        };
        let configured = CONFIGURED_SEARXNG_URL
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(base) = configured.or_else(|| self.searxng_url.clone()) {
            let mut rows = self
                .searxng(&base, query)
                .await
                .map_err(|e| failed(format!("SearXNG at {base}: {e}")))?;
            rows.truncate(num_results);
            return render("searxng", rows);
        }
        if let Some(key) = &self.exa_api_key {
            let exa = ExaSearchBackend {
                client: self.client.clone(),
                api_key: key.clone(),
                url: self.exa_api_url.clone(),
            };
            return exa.search(query, num_results, category).await;
        }
        let exa_error = match self.exa_mcp(query, num_results).await {
            Ok(rows) => return render("exa-mcp", rows),
            Err(e) => e,
        };
        tracing::warn!("Exa MCP search failed, trying DuckDuckGo: {exa_error}");
        let rows = self
            .duckduckgo(query, num_results)
            .await
            .map_err(|e| failed(format!("Exa MCP: {exa_error}. DuckDuckGo: {e}")))?;
        render("duckduckgo", rows)
    }
}

async fn send(request: reqwest::RequestBuilder) -> Result<(reqwest::StatusCode, String), String> {
    let response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    let body = response.text().await.map_err(|e| e.to_string())?;
    Ok((status, body))
}

/// The answer of the Exa MCP is one JSON object, plain or in an SSE `data:`
/// line. Its text lists `Title:`, `URL:` and `Highlights:` for each result.
fn parse_exa_mcp(body: &str) -> Result<Vec<Value>, String> {
    let message: Value = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .chain(std::iter::once(body))
        .find_map(|data| serde_json::from_str(data).ok())
        .ok_or("unreadable answer")?;
    let text = message["result"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|part| part["text"].as_str().filter(|t| !t.is_empty()))
        .unwrap_or_default();
    if !message["error"].is_null() {
        return Err(message["error"].to_string());
    }
    if message["result"]["isError"] == true {
        return Err(text.to_string());
    }

    let mut rows: Vec<(&str, &str, String)> = Vec::new();
    let mut in_highlights = false;
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("Title: ") {
            rows.push((title, "", String::new()));
            in_highlights = false;
        } else if let Some((_, url, highlights)) = rows.last_mut() {
            if line == "---" {
                in_highlights = false;
            } else if in_highlights {
                highlights.push_str(line);
                highlights.push('\n');
            } else if let Some(value) = line.strip_prefix("URL: ") {
                *url = value.trim();
            } else if line.starts_with("Highlights:") {
                in_highlights = true;
            }
        }
    }
    Ok(rows
        .into_iter()
        .filter(|(_, url, _)| !url.is_empty())
        .map(|(title, url, text)| json!({"title": title, "url": url, "text": text.trim()}))
        .collect())
}

fn parse_duckduckgo(html: &str, limit: usize) -> Vec<Value> {
    static TITLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?s)<a[^>]*class="result__a"[^>]*href="([^"]*)"[^>]*>(.*?)</a>"#).unwrap()
    });
    static SNIPPET: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?s)class="result__snippet"[^>]*>(.*?)</a>"#).unwrap());
    let plain = |fragment: &str| unescape_html(&strip_html_tags(fragment));
    let titles: Vec<_> = TITLE.captures_iter(html).collect();
    titles
        .iter()
        .enumerate()
        .filter_map(|(i, found)| {
            let url = duckduckgo_target(&unescape_html(&found[1]))?;
            let after = found.get(0).map_or(0, |m| m.end());
            let until = titles
                .get(i + 1)
                .and_then(|next| next.get(0))
                .map_or(html.len(), |m| m.start());
            let text = SNIPPET
                .captures(&html[after..until])
                .map(|snippet| plain(&snippet[1]))
                .unwrap_or_default();
            Some(json!({"title": plain(&found[2]), "url": url, "text": text}))
        })
        .take(limit)
        .collect()
}

/// The page behind a result link; `None` for an advertisement.
fn duckduckgo_target(href: &str) -> Option<String> {
    let full = if href.starts_with("//") {
        format!("https:{href}")
    } else {
        href.to_string()
    };
    let url = url::Url::parse(&full).ok()?;
    if url.host_str() != Some("duckduckgo.com") {
        return Some(full);
    }
    let target = url.query_pairs().find(|(key, _)| key == "uddg");
    target.map(|(_, value)| value.into_owned())
}

fn unescape_html(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

// ---------------------------------------------------------------------------
// SimpleExtractBackend (uses reqwest, no API key needed)
// ---------------------------------------------------------------------------

const MAX_EXTRACT_BYTES: usize = 512_000; // 500 KB

/// A web extraction backend that fetches HTML via reqwest with no external API dependency.
pub struct SimpleExtractBackend {
    client: Client,
    policy: WebsitePolicy,
    /// Origin of the local fake server of a test.
    #[cfg(test)]
    trusted_origin: Option<url::Origin>,
}

impl SimpleExtractBackend {
    pub fn new() -> Self {
        Self {
            client: Self::client_builder()
                .build()
                .unwrap_or_else(|_| Client::new()),
            policy: WebsitePolicy::from_user_file(),
            #[cfg(test)]
            trusted_origin: None,
        }
    }

    fn client_builder() -> reqwest::ClientBuilder {
        Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .user_agent("hermes-agent/1.0")
            // Each hop is checked before the request.
            .redirect(reqwest::redirect::Policy::none())
    }

    /// The client for one hop: `host` connects only to the checked addresses.
    fn client_for(&self, host: &str, addresses: &[SocketAddr]) -> Result<Client, reqwest::Error> {
        if addresses.is_empty() {
            return Ok(self.client.clone());
        }
        Self::client_builder()
            .resolve_to_addrs(host, addresses)
            .build()
    }

    /// The checked addresses of the host, see [`resolve_fetch_url`].
    async fn check(&self, url: &url::Url) -> Result<Vec<SocketAddr>, ToolError> {
        #[cfg(test)]
        if self.trusted_origin.as_ref() == Some(&url.origin()) {
            return Ok(Vec::new());
        }
        self.policy.pre_check(url.as_str())?;
        resolve_fetch_url(url)
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("Refused to fetch '{url}': {e}")))
    }

    /// GET with every redirect hop checked.
    async fn fetch(&self, url: &str) -> Result<reqwest::Response, ToolError> {
        let failed =
            |e: String| ToolError::ExecutionFailed(format!("Failed to fetch '{url}': {e}"));
        let mut target = url::Url::parse(url).map_err(|e| failed(e.to_string()))?;
        for _ in 0..10 {
            let addresses = self.check(&target).await?;
            let response = self
                .client_for(target.host_str().unwrap_or_default(), &addresses)
                .map_err(|e| failed(e.to_string()))?
                .get(target.clone())
                .send()
                .await
                .map_err(|e| failed(e.to_string()))?;
            let next = response
                .headers()
                .get(reqwest::header::LOCATION)
                .filter(|_| response.status().is_redirection())
                .and_then(|v| v.to_str().ok())
                .and_then(|location| target.join(location).ok());
            match next {
                Some(next) => target = next,
                None => return Ok(response),
            }
        }
        Err(failed("too many redirects".into()))
    }
}

impl Default for SimpleExtractBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl WebExtractBackend for SimpleExtractBackend {
    async fn extract(&self, url: &str, _include_links: bool) -> Result<String, ToolError> {
        let resp = self.fetch(url).await?;

        let status = resp.status();
        if !status.is_success() {
            return Err(ToolError::ExecutionFailed(format!(
                "HTTP {} when fetching '{}'",
                status, url
            )));
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        let bytes = resp.bytes().await.map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to read response body: {}", e))
        })?;

        // Strip first, then cut: the limit is for text, not for markup.
        let mut content = strip_html_tags(&String::from_utf8_lossy(&bytes));
        let truncated = content.len() > MAX_EXTRACT_BYTES;
        if truncated {
            let mut end = MAX_EXTRACT_BYTES;
            while !content.is_char_boundary(end) {
                end -= 1;
            }
            content.truncate(end);
        }

        let result = json!({
            "url": url,
            "content_type": content_type,
            "content": content,
            "truncated": truncated,
            "size": bytes.len(),
        });

        serde_json::to_string_pretty(&result)
            .map_err(|e| ToolError::ExecutionFailed(format!("Serialization error: {}", e)))
    }
}

/// Minimal HTML tag stripper for producing readable text from HTML.
fn strip_html_tags(html: &str) -> String {
    let mut result = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut in_script = false;
    let mut in_style = false;
    let mut last_was_space = false;

    let lower = html.to_lowercase();
    let chars: Vec<char> = html.chars().collect();
    let lower_chars: Vec<char> = lower.chars().collect();

    let mut i = 0;
    while i < chars.len() {
        if !in_tag && chars[i] == '<' {
            in_tag = true;
            let remaining: String = lower_chars[i..].iter().take(20).collect();
            if remaining.starts_with("<script") {
                in_script = true;
            } else if remaining.starts_with("</script") {
                in_script = false;
            } else if remaining.starts_with("<style") {
                in_style = true;
            } else if remaining.starts_with("</style") {
                in_style = false;
            }
            i += 1;
            continue;
        }

        if in_tag {
            if chars[i] == '>' {
                in_tag = false;
            }
            i += 1;
            continue;
        }

        if in_script || in_style {
            i += 1;
            continue;
        }

        let ch = chars[i];
        if ch.is_whitespace() {
            if !last_was_space && !result.is_empty() {
                result.push(' ');
                last_was_space = true;
            }
        } else {
            result.push(ch);
            last_was_space = false;
        }
        i += 1;
    }

    result.trim().to_string()
}

// ---------------------------------------------------------------------------
// ExaSearchBackend
// ---------------------------------------------------------------------------

/// Real Exa API search backend.
pub struct ExaSearchBackend {
    client: Client,
    api_key: String,
    url: String,
}

impl ExaSearchBackend {
    pub fn new(api_key: String) -> Self {
        Self {
            client: Client::new(),
            api_key,
            url: EXA_API_URL.into(),
        }
    }

    /// Create from environment variable `EXA_API_KEY`.
    pub fn from_env() -> Result<Self, ToolError> {
        let api_key = std::env::var("EXA_API_KEY").map_err(|_| {
            ToolError::ExecutionFailed("EXA_API_KEY environment variable not set".into())
        })?;
        Ok(Self::new(api_key))
    }
}

#[async_trait]
impl WebSearchBackend for ExaSearchBackend {
    async fn search(
        &self,
        query: &str,
        num_results: usize,
        category: Option<&str>,
    ) -> Result<String, ToolError> {
        let mut body = json!({
            "query": query,
            "numResults": num_results,
            "type": "auto",
            "contents": {
                "text": true
            }
        });

        if let Some(cat) = category {
            body["category"] = json!(cat);
        }

        let resp = self
            .client
            .post(&self.url)
            .header("x-api-key", &self.api_key)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("Exa API request failed: {}", e)))?;

        let status = resp.status();
        let text = resp.text().await.map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to read Exa response: {}", e))
        })?;

        if !status.is_success() {
            return Err(ToolError::ExecutionFailed(format!(
                "Exa API error ({}): {}",
                status, text
            )));
        }

        // Parse and reformat the response
        let data: Value = serde_json::from_str(&text).map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to parse Exa response: {}", e))
        })?;

        let results = data.get("results").and_then(|r| r.as_array());
        let formatted: Vec<Value> = results
            .map(|arr| {
                arr.iter()
                    .map(|r| {
                        json!({
                            "title": r.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                            "url": r.get("url").and_then(|v| v.as_str()).unwrap_or(""),
                            "text": r.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                            "score": r.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        serde_json::to_string_pretty(&json!({ "results": formatted }))
            .map_err(|e| ToolError::ExecutionFailed(format!("Failed to serialize results: {}", e)))
    }
}

// ---------------------------------------------------------------------------
// FirecrawlExtractBackend
// ---------------------------------------------------------------------------

/// Identifies how a Firecrawl request reaches the API. Reflected in the
/// returned JSON's `transport` field for observability.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FirecrawlTransport {
    /// Direct call to `https://api.firecrawl.dev/v1/...` with the user's
    /// `FIRECRAWL_API_KEY`.
    Direct { api_key: String },
    /// Routed through a Nous-managed gateway with a Nous OAuth bearer.
    Managed {
        endpoint_root: String,
        nous_token: String,
    },
}

impl FirecrawlTransport {
    fn label(&self) -> &'static str {
        match self {
            Self::Direct { .. } => "direct",
            Self::Managed { .. } => "managed",
        }
    }

    fn scrape_endpoint(&self) -> String {
        match self {
            Self::Direct { .. } => "https://api.firecrawl.dev/v1/scrape".into(),
            Self::Managed { endpoint_root, .. } => format!("{endpoint_root}/v1/scrape"),
        }
    }

    fn bearer(&self) -> &str {
        match self {
            Self::Direct { api_key } => api_key,
            Self::Managed { nous_token, .. } => nous_token,
        }
    }
}

/// Real Firecrawl API extract backend.
///
/// Resolution order at construction time:
///
/// 1. Direct: `FIRECRAWL_API_KEY` env var → calls firecrawl.dev directly.
/// 2. Managed: when (1) is missing AND `HERMES_ENABLE_NOUS_MANAGED_TOOLS`
///    is on with a Nous access token, the call is routed through the
///    `firecrawl` vendor gateway.
///
/// `transport` is reflected in the returned JSON so callers can audit
/// where the request actually went.
#[derive(Debug)]
pub struct FirecrawlExtractBackend {
    client: Client,
    transport: FirecrawlTransport,
}

impl FirecrawlExtractBackend {
    /// Construct a direct backend from an explicit API key.
    pub fn new(api_key: String) -> Self {
        Self {
            client: Client::new(),
            transport: FirecrawlTransport::Direct { api_key },
        }
    }

    /// Construct a managed-mode backend from a resolved gateway config.
    pub fn from_managed(cfg: &ManagedToolGatewayConfig) -> Self {
        Self {
            client: Client::new(),
            transport: FirecrawlTransport::Managed {
                endpoint_root: cfg.gateway_origin.trim_end_matches('/').to_string(),
                nous_token: cfg.nous_user_token.clone(),
            },
        }
    }

    /// Resolve the best-available transport.
    ///
    /// Priority: direct `FIRECRAWL_API_KEY` unless `web.use_gateway: true`,
    /// then Nous-managed `firecrawl` vendor → `Err` with a hint covering both
    /// paths.
    pub fn from_env_or_managed() -> Result<Self, ToolError> {
        let force_gateway = prefers_gateway("web");
        if !force_gateway {
            if let Ok(api_key) = std::env::var("FIRECRAWL_API_KEY") {
                let trimmed = api_key.trim();
                if !trimmed.is_empty() {
                    return Ok(Self::new(trimmed.to_string()));
                }
            }
        }
        if let Some(cfg) = resolve_managed_tool_gateway("firecrawl", ResolveOptions::default()) {
            return Ok(Self::from_managed(&cfg));
        }
        if let Ok(api_key) = std::env::var("FIRECRAWL_API_KEY") {
            let trimmed = api_key.trim();
            if !trimmed.is_empty() {
                return Ok(Self::new(trimmed.to_string()));
            }
        }
        Err(ToolError::ExecutionFailed(
            "FIRECRAWL_API_KEY not set and Nous-managed firecrawl gateway is not configured."
                .into(),
        ))
    }

    /// Backwards-compatible alias of [`from_env_or_managed`]. Kept for any
    /// existing callers that still call `from_env()`.
    pub fn from_env() -> Result<Self, ToolError> {
        Self::from_env_or_managed()
    }

    /// Reports the active transport. Useful for tests/logging.
    pub fn transport_label(&self) -> &'static str {
        self.transport.label()
    }
}

#[async_trait]
impl WebExtractBackend for FirecrawlExtractBackend {
    async fn extract(&self, url: &str, include_links: bool) -> Result<String, ToolError> {
        let body = json!({
            "url": url,
            "formats": ["markdown"],
            "onlyMainContent": true,
            "includeLinks": include_links,
        });

        let resp = self
            .client
            .post(self.transport.scrape_endpoint())
            .header(
                "Authorization",
                format!("Bearer {}", self.transport.bearer()),
            )
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                ToolError::ExecutionFailed(format!("Firecrawl API request failed: {}", e))
            })?;

        let status = resp.status();
        let text = resp.text().await.map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to read Firecrawl response: {}", e))
        })?;

        if !status.is_success() {
            return Err(ToolError::ExecutionFailed(format!(
                "Firecrawl API error ({}): {}",
                status, text
            )));
        }

        let data: Value = serde_json::from_str(&text).map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to parse Firecrawl response: {}", e))
        })?;

        let markdown = data
            .get("data")
            .and_then(|d| d.get("markdown"))
            .and_then(|m| m.as_str())
            .unwrap_or("");

        let metadata = data
            .get("data")
            .and_then(|d| d.get("metadata"))
            .cloned()
            .unwrap_or(json!({}));

        let links = data
            .get("data")
            .and_then(|d| d.get("links"))
            .cloned()
            .unwrap_or(json!([]));

        let result = json!({
            "content": markdown,
            "metadata": metadata,
            "links": links,
            "transport": self.transport.label(),
        });

        serde_json::to_string_pretty(&result)
            .map_err(|e| ToolError::ExecutionFailed(format!("Failed to serialize result: {}", e)))
    }
}

#[cfg(test)]
mod local_server_tests {
    #[tokio::test]
    async fn a_hop_connects_only_to_the_checked_address() {
        let server = serve(|_| "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".into());
        let port = url::Url::parse(&server).unwrap().port().unwrap();
        let checked = [std::net::SocketAddr::from(([127, 0, 0, 1], 0))];
        let client = super::SimpleExtractBackend::new()
            .client_for("pinned.invalid", &checked)
            .unwrap();
        // The name has no DNS answer: only the pinned address can serve it.
        let url = format!("http://pinned.invalid:{port}/");
        let body = client.get(url).send().await.unwrap().text().await.unwrap();
        assert_eq!(body, "ok");
    }

    use super::*;
    use std::io::{Read, Write};

    /// Answers every connection with what `route` returns for the raw request.
    fn serve(route: impl Fn(&str) -> String + Send + 'static) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let read = stream.read(&mut chunk).unwrap_or(0);
                    request.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&request).to_lowercase();
                    let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                        let expected = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        body.len() >= expected
                    });
                    if read == 0 || complete {
                        break;
                    }
                }
                let response = route(&String::from_utf8_lossy(&request));
                stream.write_all(response.as_bytes()).ok();
            }
        });
        base
    }

    fn reply(status: u16, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn search_at(base: &str, exa_api_key: Option<&str>, searxng: bool) -> AutoSearchBackend {
        AutoSearchBackend {
            client: Client::new(),
            exa_api_key: exa_api_key.map(String::from),
            searxng_url: searxng.then(|| base.to_string()),
            exa_api_url: format!("{base}/api"),
            exa_mcp_url: format!("{base}/mcp"),
            ddg_url: format!("{base}/ddg"),
        }
    }

    async fn first_result(backend: &AutoSearchBackend) -> (String, String, String) {
        let out = backend.search("rust lang", 2, None).await.unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        let row = &value["results"][0];
        assert!(row["url"].is_string(), "no result in: {out}");
        let field = |name: &str| row[name].as_str().unwrap_or_default().to_string();
        (field("title"), field("url"), field("text"))
    }

    const EXA_MCP_BODY: &str = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"Title: Rust\\nURL: https://rust-lang.org/\\nPublished: N/A\\nAuthor: N/A\\nHighlights:\\nFast and safe.\\n\\n---\\n\\nTitle: Book\\nURL: https://doc.rust-lang.org/book/\\nHighlights:\\nThe book.\"}]}}\n\n";

    const DDG_BODY: &str = r#"<div class="result"><a rel="nofollow" class="result__a" href="https://duckduckgo.com/y.js?ad=1">Ad</a></div>
<div class="result"><a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2F&amp;rut=1">Rust &amp; friends</a>
<a class="result__snippet" href="https://rust-lang.org/"><b>Rust</b> isn&#x27;t slow.</a></div>"#;

    #[tokio::test]
    async fn without_a_key_search_asks_the_free_exa_mcp() {
        let base = serve(|request| {
            if request.starts_with("POST /mcp") && request.contains("web_search_exa") {
                reply(200, "Content-Type: text/event-stream\r\n", EXA_MCP_BODY)
            } else {
                reply(404, "", "")
            }
        });
        let (title, url, text) = first_result(&search_at(&base, None, false)).await;
        assert_eq!(
            (title.as_str(), url.as_str(), text.as_str()),
            ("Rust", "https://rust-lang.org/", "Fast and safe.")
        );
    }

    #[tokio::test]
    async fn duckduckgo_answers_when_the_exa_mcp_fails() {
        let base = serve(|request| {
            if request.starts_with("POST /ddg") && request.contains("q=rust+lang") {
                reply(200, "Content-Type: text/html\r\n", DDG_BODY)
            } else {
                reply(429, "", "slow down")
            }
        });
        let (title, url, text) = first_result(&search_at(&base, None, false)).await;
        assert_eq!(
            (title.as_str(), url.as_str(), text.as_str()),
            (
                "Rust & friends",
                "https://rust-lang.org/",
                "Rust isn't slow."
            )
        );
    }

    #[tokio::test]
    async fn with_an_exa_key_the_request_goes_to_the_exa_api() {
        let base = serve(|request| {
            if request.starts_with("POST /api") && request.contains("x-api-key: k-123") {
                reply(
                    200,
                    "",
                    r#"{"results":[{"title":"A","url":"https://a.example/","text":"t"}]}"#,
                )
            } else {
                reply(401, "", "no key")
            }
        });
        let (_, url, _) = first_result(&search_at(&base, Some("k-123"), false)).await;
        assert_eq!(url, "https://a.example/");
    }

    /// Extract backend that may open the fake server at `base`.
    fn extract_trusting(base: &str) -> SimpleExtractBackend {
        SimpleExtractBackend {
            trusted_origin: Some(url::Url::parse(base).unwrap().origin()),
            ..SimpleExtractBackend::new()
        }
    }

    #[tokio::test]
    async fn extract_refuses_a_loopback_address() {
        let base = serve(|_| reply(200, "", "local secret"));
        let out = SimpleExtractBackend::new().extract(&base, false).await;
        let error = out.expect_err("a loopback address was fetched").to_string();
        assert!(error.contains("private or internal address"), "{error}");
    }

    #[tokio::test]
    async fn extract_refuses_a_redirect_to_a_loopback_address() {
        let inner = serve(|_| reply(200, "", "local secret"));
        let location = format!("Location: {inner}/\r\n");
        let base = serve(move |_| reply(302, &location, ""));
        let out = extract_trusting(&base).extract(&base, false).await;
        let error = out.expect_err("the redirect was followed").to_string();
        assert!(error.contains("private or internal address"), "{error}");
    }

    #[tokio::test]
    async fn extract_gives_a_big_page_as_text() {
        let base = serve(|_| {
            let page = format!(
                "<html><body>{}</body></html>",
                "<p>слово</p>\n".repeat(60_000)
            );
            reply(200, "Content-Type: text/html\r\n", &page)
        });
        let out = extract_trusting(&base).extract(&base, false).await.unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        let content = value["content"].as_str().unwrap();
        let start: String = content.chars().take(30).collect();
        assert!(
            content.starts_with("слово слово"),
            "page starts with: {start}"
        );
        assert!(!content.contains('<'), "tags are left in the text");
        assert_eq!(value["truncated"], true);
        assert!(content.len() <= MAX_EXTRACT_BYTES);
    }

    #[tokio::test]
    async fn an_own_searxng_url_is_used_first() {
        let base = serve(|request| {
            if request.starts_with("GET /search?q=rust+lang&format=json") {
                reply(
                    200,
                    "",
                    r#"{"results":[{"title":"S","url":"https://s.example/","content":"c"}]}"#,
                )
            } else {
                reply(404, "", "")
            }
        });
        let found = first_result(&search_at(&base, Some("k-123"), true)).await;
        assert_eq!(found, ("S".into(), "https://s.example/".into(), "c".into()));
    }
}

#[cfg(test)]
mod firecrawl_managed_tests {
    use super::*;
    use hermes_config::managed_gateway::test_lock;

    /// Hermetic env scope: HERMES_HOME → tempdir + flag/token cleared.
    struct EnvScope {
        _tmp: tempfile::TempDir,
        original: Vec<(&'static str, Option<String>)>,
        _g: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvScope {
        fn new() -> Self {
            let g = test_lock::lock();
            let tmp = tempfile::tempdir().unwrap();
            let keys = [
                "HERMES_HOME",
                "FIRECRAWL_API_KEY",
                "HERMES_ENABLE_NOUS_MANAGED_TOOLS",
                "TOOL_GATEWAY_USER_TOKEN",
                "TOOL_GATEWAY_DOMAIN",
                "TOOL_GATEWAY_SCHEME",
            ];
            let original = keys.iter().map(|k| (*k, std::env::var(k).ok())).collect();
            for k in &keys {
                std::env::remove_var(k);
            }
            std::env::set_var("HERMES_HOME", tmp.path());
            Self {
                _tmp: tmp,
                original,
                _g: g,
            }
        }
    }

    impl Drop for EnvScope {
        fn drop(&mut self) {
            for (k, v) in &self.original {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    #[test]
    fn from_env_or_managed_prefers_direct_key() {
        let _g = EnvScope::new();
        std::env::set_var("FIRECRAWL_API_KEY", "direct-key");
        let b = FirecrawlExtractBackend::from_env_or_managed().unwrap();
        assert_eq!(b.transport_label(), "direct");
    }

    #[test]
    fn from_env_or_managed_falls_back_to_nous_gateway() {
        let _g = EnvScope::new();
        std::env::remove_var("FIRECRAWL_API_KEY");
        std::env::set_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
        std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "nous-tok");
        let b = FirecrawlExtractBackend::from_env_or_managed().unwrap();
        assert_eq!(b.transport_label(), "managed");
    }

    #[test]
    fn from_env_or_managed_honors_web_use_gateway() {
        let _g = EnvScope::new();
        std::fs::write(
            std::path::Path::new(&std::env::var("HERMES_HOME").unwrap()).join("config.yaml"),
            "web:\n  use_gateway: true\n",
        )
        .unwrap();
        std::env::set_var("FIRECRAWL_API_KEY", "direct-key");
        std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "nous-tok");
        let b = FirecrawlExtractBackend::from_env_or_managed().unwrap();
        assert_eq!(b.transport_label(), "managed");
    }

    #[test]
    fn from_env_or_managed_errors_when_neither_configured() {
        let _g = EnvScope::new();
        let err = FirecrawlExtractBackend::from_env_or_managed().unwrap_err();
        assert!(err.to_string().contains("FIRECRAWL_API_KEY"));
        assert!(err.to_string().contains("firecrawl gateway"));
    }

    #[test]
    fn from_managed_uses_resolved_origin_and_token() {
        let cfg = ManagedToolGatewayConfig {
            vendor: "firecrawl".into(),
            gateway_origin: "https://firecrawl.gw.example.com/".into(),
            nous_user_token: "tok".into(),
            managed_mode: true,
        };
        let b = FirecrawlExtractBackend::from_managed(&cfg);
        match &b.transport {
            FirecrawlTransport::Managed {
                endpoint_root,
                nous_token,
            } => {
                assert_eq!(endpoint_root, "https://firecrawl.gw.example.com");
                assert_eq!(nous_token, "tok");
                assert_eq!(
                    b.transport.scrape_endpoint(),
                    "https://firecrawl.gw.example.com/v1/scrape"
                );
            }
            _ => panic!("expected managed transport"),
        }
    }

    #[test]
    fn empty_direct_key_falls_through_to_managed_fallback_or_error() {
        let _g = EnvScope::new();
        std::env::set_var("FIRECRAWL_API_KEY", "   ");
        // No managed config either → expect Err.
        let err = FirecrawlExtractBackend::from_env_or_managed().unwrap_err();
        assert!(err.to_string().contains("FIRECRAWL_API_KEY"));
    }
}

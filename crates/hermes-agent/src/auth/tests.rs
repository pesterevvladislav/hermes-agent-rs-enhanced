use super::*;
use serde_json::json;

fn credential(provider: &str, token: &str) -> OAuthCredential {
    OAuthCredential {
        provider: provider.into(),
        access_token: token.into(),
        refresh_token: None,
        token_type: "api_key".into(),
        scope: None,
        expires_at: None,
    }
}

#[tokio::test]
async fn concurrent_profile_writes_survive_restart_and_logout() {
    let root = tempfile::tempdir().unwrap();
    let shared = FileTokenStore::new(root.path());
    let path = root.path().join("profiles/master-codex");
    let profile = FileTokenStore::new(&path);
    let (a, b) = tokio::join!(
        shared.upsert(credential("anthropic", "shared")),
        shared.upsert(credential("openai-codex", "codex"))
    );
    a.unwrap();
    b.unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&shared.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    profile
        .upsert(credential("anthropic", "private"))
        .await
        .unwrap();
    let read = |provider| lookup(&path, provider).unwrap().unwrap().1.access_token;
    assert_eq!(read("anthropic"), "private");
    assert_eq!(read("openai-codex"), "codex");
    profile.remove("anthropic").await.unwrap();
    assert_eq!(read("anthropic"), "shared");
    shared.remove("anthropic").await.unwrap();
    assert!(lookup(&path, "anthropic").unwrap().is_none());
    assert_eq!(read("openai-codex"), "codex");
}

#[tokio::test]
async fn stale_401_uses_rotated_token_and_expired_key_requests_login() {
    let root = tempfile::tempdir().unwrap();
    let store = FileTokenStore::new(root.path());
    let mut cred = credential("anthropic", "new");
    store.upsert(cred.clone()).await.unwrap();
    let fresh = resolve_at(root.path(), "anthropic", Some("old"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fresh.access_token, "new");
    cred.expires_at = Some(Utc::now() - Duration::seconds(1));
    store.upsert(cred).await.unwrap();
    assert!(matches!(resolve_at(root.path(), "anthropic", None).await,
        Err(AgentError::AuthFailed(msg)) if msg.contains("auth login anthropic")));
}

#[tokio::test]
async fn import_preserves_python_file_and_never_overwrites_a_login() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("auth.json");
    let raw = json!({"credential_pool":{
        "openrouter":[{"auth_type":"api_key","access_token":"example","base_url":"https://openrouter.ai/api/v1"}],
        "anthropic":[{"auth_type":"oauth","access_token":"not-imported"}]
    }}).to_string();
    fs::write(&source, &raw).unwrap();
    let store = FileTokenStore::new(dir.path());
    store.import_openrouter(dir.path()).await.unwrap();
    assert!(store.import_openrouter(dir.path()).await.is_err());
    assert_eq!(
        store.get("openrouter").unwrap().unwrap().access_token,
        "example"
    );
    assert!(store.get("anthropic").unwrap().is_none());
    assert_eq!(fs::read_to_string(source).unwrap(), raw);
    fs::write(&store.path, "invalid").unwrap();
    assert!(store.upsert(credential("anthropic", "test")).await.is_err());
    assert_eq!(fs::read_to_string(&store.path).unwrap(), "invalid");
}

#[test]
fn provider_tokens_never_follow_a_custom_route() {
    for provider in ["anthropic", "openai-codex", "openrouter"] {
        assert!(
            crate::agent_builder::check_endpoint(provider, Some("https://proxy.invalid")).is_err()
        );
    }
}

#[test]
fn anthropic_login_passes_only_a_billion_context_proxy_on_this_machine() {
    let check = |url: &str| crate::agent_builder::check_endpoint("anthropic", Some(url));
    for url in [
        "http://127.0.0.1:18788/bili/https://api.anthropic.com",
        "http://localhost:8787/bili/https://api.anthropic.com/v1/",
        "http://[::1]:8787/bili/https://api.anthropic.com",
    ] {
        assert!(check(url).is_ok(), "{url} must pass");
    }
    for url in [
        "http://127.0.0.1:18788/bili/https://proxy.invalid",
        "http://127.0.0.1:18788/https://api.anthropic.com",
        "https://proxy.invalid/bili/https://api.anthropic.com",
        "http://127.0.0.1@proxy.invalid/bili/https://api.anthropic.com",
        "http://127.0.0.1.proxy.invalid/bili/https://api.anthropic.com",
    ] {
        assert!(check(url).is_err(), "{url} must be refused");
    }
}

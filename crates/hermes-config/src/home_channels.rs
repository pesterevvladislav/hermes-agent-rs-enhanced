//! Home chats set with `/sethome`. They live in `<home>/home_channels.json`, so that
//! `config.yaml` keeps its comments and its layout.

use std::collections::BTreeMap;
use std::path::Path;

use crate::config::GatewayConfig;

const FILE: &str = "home_channels.json";

fn read(home: &Path) -> std::io::Result<BTreeMap<String, String>> {
    let path = home.join(FILE);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| std::io::Error::other(format!("{} cannot be read: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e),
    }
}

/// Make `chat_id` the home chat of `platform`.
pub fn save_home_channel(home: &Path, platform: &str, chat_id: &str) -> std::io::Result<()> {
    let mut chats = read(home)?;
    chats.insert(platform.to_string(), chat_id.to_string());
    std::fs::create_dir_all(home)?;
    let temporary = home.join(format!("{FILE}.tmp"));
    std::fs::write(&temporary, serde_json::to_vec_pretty(&chats)?)?;
    std::fs::rename(temporary, home.join(FILE))
}

/// The home chat of `platform`: the one set with `/sethome`, else `home_channel` of the
/// configuration. The file is read on each call, so that `/sethome` works at once.
pub fn home_channel(config: &GatewayConfig, platform: &str) -> Option<String> {
    let saved = config.home_dir.as_deref().and_then(|home| {
        read(Path::new(home))
            .map_err(|e| tracing::warn!("home chats: {e}"))
            .ok()?
            .remove(platform)
    });
    saved.or_else(|| config.platforms.get(platform)?.home_channel.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_home_chat_replaces_the_configured_one() {
        let home = tempfile::tempdir().unwrap();
        let mut config = GatewayConfig::default();
        config.home_dir = Some(home.path().display().to_string());
        config
            .platforms
            .entry("telegram".to_string())
            .or_default()
            .home_channel = Some("0".to_string());
        assert_eq!(home_channel(&config, "telegram").as_deref(), Some("0"));

        save_home_channel(home.path(), "telegram", "1").unwrap();
        save_home_channel(home.path(), "telegram", "2").unwrap();

        assert_eq!(home_channel(&config, "telegram").as_deref(), Some("2"));
    }
}

//! DM (Direct Message) pairing mechanism (Requirement 7.9).
//!
//! Handles authorization decisions when an unregistered user sends a
//! direct message to the bot. Supports configurable behaviors:
//! - Pair: Tell the stranger how an admin can let him in (`/approve <id>`)
//! - Ignore: Silently discard the message

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use tracing::warn;

use hermes_config::{PlatformConfig, UnauthorizedDmBehavior};

// ---------------------------------------------------------------------------
// DmDecision
// ---------------------------------------------------------------------------

/// Decision outcome for a DM from an unregistered/unauthorized user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DmDecision {
    /// Allow the DM through (user is authorized).
    Allow,
    /// Pair the user: answer with how an admin can let him in.
    Pair {
        /// The answer for the user.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Deny the DM entirely.
    Deny,
}

// ---------------------------------------------------------------------------
// DmManager
// ---------------------------------------------------------------------------

/// Access lists of one platform, taken from its `platforms.<name>` config block.
#[derive(Debug, Clone)]
struct PlatformAccess {
    allowed_users: HashSet<String>,
    /// The `allowed_users` of the config. A user approved at run time is not in it.
    configured_users: HashSet<String>,
    admin_users: HashSet<String>,
    unauthorized_dm_behavior: UnauthorizedDmBehavior,
}

/// Manages DM authorization decisions for incoming messages.
pub struct DmManager {
    /// Set of user IDs that are explicitly authorized to DM the bot.
    authorized_users: HashSet<String>,

    /// Set of user IDs that have admin privileges.
    admin_users: HashSet<String>,

    /// How to handle DMs from unauthorized users.
    unauthorized_dm_behavior: UnauthorizedDmBehavior,

    /// Lists per platform: a user listed for one platform gets no access to another.
    platforms: HashMap<String, PlatformAccess>,
}

impl DmManager {
    /// Create a new `DmManager`.
    pub fn new(
        authorized_users: HashSet<String>,
        admin_users: HashSet<String>,
        unauthorized_dm_behavior: UnauthorizedDmBehavior,
    ) -> Self {
        Self {
            authorized_users,
            admin_users,
            unauthorized_dm_behavior,
            platforms: HashMap::new(),
        }
    }

    /// Create a `DmManager` with the Pair behavior and no pre-authorized users.
    pub fn with_pair_behavior() -> Self {
        Self::new(HashSet::new(), HashSet::new(), UnauthorizedDmBehavior::Pair)
    }

    /// Create a `DmManager` with the Ignore behavior and no pre-authorized users.
    pub fn with_ignore_behavior() -> Self {
        Self::new(
            HashSet::new(),
            HashSet::new(),
            UnauthorizedDmBehavior::Ignore,
        )
    }

    /// Build the manager from the enabled platform blocks of the config. An empty
    /// `allowed_users` and `admin_users` means nobody: one warning names the platform.
    /// `pair` without an admin of that platform acts as `ignore`: nobody could approve.
    pub fn from_platforms(platforms: &HashMap<String, PlatformConfig>) -> Self {
        let mut dm = Self::with_ignore_behavior();
        for (name, cfg) in platforms.iter().filter(|(_, cfg)| cfg.enabled) {
            if cfg.allowed_users.is_empty() && cfg.admin_users.is_empty() {
                warn!(
                    platform = %name,
                    "platforms.{name}.allowed_users is empty: nobody can use the bot on this platform"
                );
            }
            let mut behavior = cfg.unauthorized_dm_behavior;
            if behavior == UnauthorizedDmBehavior::Pair && cfg.admin_users.is_empty() {
                warn!(
                    platform = %name,
                    "platforms.{name}.unauthorized_dm_behavior is pair but admin_users is empty: nobody can approve, strangers are ignored"
                );
                behavior = UnauthorizedDmBehavior::Ignore;
            }
            dm.platforms.insert(
                name.clone(),
                PlatformAccess {
                    allowed_users: cfg.allowed_users.iter().cloned().collect(),
                    configured_users: cfg.allowed_users.iter().cloned().collect(),
                    admin_users: cfg.admin_users.iter().cloned().collect(),
                    unauthorized_dm_behavior: behavior,
                },
            );
        }
        dm
    }

    /// True when the user may talk to the bot on this platform (private chat or group):
    /// authorized or admin globally, or listed in the block of that platform.
    pub fn is_allowed_on(&self, user_id: &str, platform: &str) -> bool {
        self.is_authorized(user_id)
            || self.platforms.get(platform).is_some_and(|access| {
                access.allowed_users.contains(user_id) || access.admin_users.contains(user_id)
            })
    }

    /// True when the user may run `/approve` and `/deny` for this platform: a global admin,
    /// or an admin listed in the block of that platform.
    pub fn is_admin_on(&self, user_id: &str, platform: &str) -> bool {
        self.is_admin(user_id)
            || self
                .platforms
                .get(platform)
                .is_some_and(|access| access.admin_users.contains(user_id))
    }

    /// Whether the text of this sender counts as typed by the owner: with an admin configured
    /// for the platform only an admin; without one a user of the `allowed_users` of the
    /// config. A user approved at run time, a stranger and an open bot never do.
    pub fn is_owner_on(&self, user_id: &str, platform: &str) -> bool {
        if self.has_admins_on(platform) {
            return self.is_admin_on(user_id, platform);
        }
        self.platforms
            .get(platform)
            .is_some_and(|access| access.configured_users.contains(user_id))
    }

    /// True when somebody is an admin for this platform.
    pub fn has_admins_on(&self, platform: &str) -> bool {
        !self.admin_users.is_empty()
            || self
                .platforms
                .get(platform)
                .is_some_and(|access| !access.admin_users.is_empty())
    }

    /// Let a user in until the restart: into `allowed_users` of the platform block,
    /// else into the global list. The config file is never written.
    pub fn approve_on(&mut self, user_id: &str, platform: &str) {
        match self.platforms.get_mut(platform) {
            Some(access) => {
                access.allowed_users.insert(user_id.to_string());
            }
            None => self.authorize_user(user_id),
        }
    }

    /// Take a user out of the list that `approve_on` fills. Admins are not in it.
    pub fn deny_on(&mut self, user_id: &str, platform: &str) {
        match self.platforms.get_mut(platform) {
            Some(access) => {
                access.allowed_users.remove(user_id);
            }
            None => self.deauthorize_user(user_id),
        }
    }

    /// Handle an incoming DM from a user on a platform.
    ///
    /// Returns a `DmDecision` indicating how to proceed:
    /// - `Allow` if the user is authorized or is an admin
    /// - `Pair` if unauthorized and behavior is Pair
    /// - `Deny` if unauthorized and behavior is Ignore
    pub async fn handle_dm(&self, user_id: &str, platform: &str) -> DmDecision {
        // Admins and authorized users are always allowed
        if self.is_allowed_on(user_id, platform) {
            return DmDecision::Allow;
        }

        // Unauthorized user: apply the behavior of the platform, else the global one
        let behavior = self
            .platforms
            .get(platform)
            .map_or(self.unauthorized_dm_behavior, |access| {
                access.unauthorized_dm_behavior
            });
        match behavior {
            // Nobody is notified: the admin learns the id from the stranger or from the log.
            UnauthorizedDmBehavior::Pair => DmDecision::Pair {
                message: Some(format!(
                    "You are not on the list of this bot. An admin can let you in with /approve {user_id}."
                )),
            },
            UnauthorizedDmBehavior::Ignore => DmDecision::Deny,
        }
    }

    /// Add a user to the authorized users set.
    pub fn authorize_user(&mut self, user_id: impl Into<String>) {
        self.authorized_users.insert(user_id.into());
    }

    /// Remove a user from the authorized users set.
    pub fn deauthorize_user(&mut self, user_id: &str) {
        self.authorized_users.remove(user_id);
    }

    /// Add a user to the admin users set.
    pub fn add_admin(&mut self, user_id: impl Into<String>) {
        self.admin_users.insert(user_id.into());
    }

    /// Remove a user from the admin users set.
    pub fn remove_admin(&mut self, user_id: &str) {
        self.admin_users.remove(user_id);
    }

    /// Check if a user is authorized.
    pub fn is_authorized(&self, user_id: &str) -> bool {
        self.authorized_users.contains(user_id) || self.admin_users.contains(user_id)
    }

    /// Check if a user is an admin.
    pub fn is_admin(&self, user_id: &str) -> bool {
        self.admin_users.contains(user_id)
    }

    /// Get the number of authorized users.
    pub fn authorized_user_count(&self) -> usize {
        self.authorized_users.len()
    }

    /// Get the number of admin users.
    pub fn admin_user_count(&self) -> usize {
        self.admin_users.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dm_manager_allows_authorized_user() {
        let mut dm = DmManager::with_ignore_behavior();
        dm.authorize_user("user1");

        let decision = dm.handle_dm("user1", "telegram").await;
        assert_eq!(decision, DmDecision::Allow);
    }

    #[tokio::test]
    async fn dm_manager_allows_admin() {
        let mut dm = DmManager::with_ignore_behavior();
        dm.add_admin("admin1");

        let decision = dm.handle_dm("admin1", "discord").await;
        assert_eq!(decision, DmDecision::Allow);
    }

    #[tokio::test]
    async fn dm_manager_pair_behavior() {
        let dm = DmManager::with_pair_behavior();
        let decision = dm.handle_dm("unknown_user", "telegram").await;
        assert!(matches!(decision, DmDecision::Pair { .. }));
    }

    #[tokio::test]
    async fn dm_manager_ignore_behavior() {
        let dm = DmManager::with_ignore_behavior();
        let decision = dm.handle_dm("unknown_user", "telegram").await;
        assert_eq!(decision, DmDecision::Deny);
    }

    #[tokio::test]
    async fn dm_manager_authorize_and_deauthorize() {
        let mut dm = DmManager::with_ignore_behavior();
        dm.authorize_user("user1");
        assert!(dm.is_authorized("user1"));

        dm.deauthorize_user("user1");
        assert!(!dm.is_authorized("user1"));
    }

    fn platform_block(enabled: bool, allowed: &[&str], admins: &[&str]) -> PlatformConfig {
        PlatformConfig {
            enabled,
            allowed_users: allowed.iter().map(|s| s.to_string()).collect(),
            admin_users: admins.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn two_platforms() -> DmManager {
        let platforms = HashMap::from([
            (
                "telegram".to_string(),
                platform_block(true, &["100"], &["1"]),
            ),
            ("discord".to_string(), platform_block(true, &["200"], &[])),
            ("slack".to_string(), platform_block(false, &["300"], &[])),
        ]);
        DmManager::from_platforms(&platforms)
    }

    #[test]
    fn only_admins_or_configured_users_without_admins_are_the_owner() {
        // Admins set: only the admin; an allowed user is not.
        let dm = two_platforms();
        assert!(dm.is_owner_on("1", "telegram"));
        assert!(!dm.is_owner_on("100", "telegram"));
        assert!(!dm.is_owner_on("stranger", "telegram"));
        // No admin: a user of the config, not one approved at run time and not a stranger.
        let mut dm = two_platforms();
        assert!(dm.is_owner_on("200", "discord"));
        assert!(!dm.is_owner_on("stranger", "discord"));
        dm.approve_on("201", "discord");
        assert!(dm.is_allowed_on("201", "discord"));
        assert!(!dm.is_owner_on("201", "discord"));
        // A platform that is not configured gives nobody the mark.
        assert!(!dm.is_owner_on("200", "matrix"));
    }

    #[tokio::test]
    async fn platform_lists_allow_listed_user_and_deny_stranger() {
        let dm = two_platforms();
        assert_eq!(dm.handle_dm("100", "telegram").await, DmDecision::Allow);
        assert_eq!(dm.handle_dm("1", "telegram").await, DmDecision::Allow);
        assert_eq!(dm.handle_dm("999", "telegram").await, DmDecision::Deny);
    }

    #[tokio::test]
    async fn platform_lists_do_not_open_another_platform() {
        let dm = two_platforms();
        assert_eq!(dm.handle_dm("100", "discord").await, DmDecision::Deny);
        assert_eq!(dm.handle_dm("200", "telegram").await, DmDecision::Deny);
        // a platform that is not configured has nobody
        assert_eq!(dm.handle_dm("100", "matrix").await, DmDecision::Deny);
    }

    #[tokio::test]
    async fn disabled_platform_block_is_not_read() {
        let dm = two_platforms();
        assert_eq!(dm.handle_dm("300", "slack").await, DmDecision::Deny);
    }

    #[tokio::test]
    async fn empty_lists_mean_nobody() {
        let platforms = HashMap::from([("telegram".to_string(), platform_block(true, &[], &[]))]);
        let dm = DmManager::from_platforms(&platforms);
        assert_eq!(dm.handle_dm("100", "telegram").await, DmDecision::Deny);
        assert!(!dm.is_allowed_on("100", "telegram"));
    }

    #[tokio::test]
    async fn platform_behavior_decides_the_answer_to_a_stranger() {
        // `pair` needs an admin who can approve, else it acts as `ignore`.
        let mut block = platform_block(true, &["100"], &["1"]);
        block.unauthorized_dm_behavior = UnauthorizedDmBehavior::Pair;
        let dm = DmManager::from_platforms(&HashMap::from([("telegram".to_string(), block)]));
        assert!(matches!(
            dm.handle_dm("999", "telegram").await,
            DmDecision::Pair { .. }
        ));
    }

    #[tokio::test]
    async fn pair_text_names_the_approve_command_and_promises_no_notification() {
        let mut block = platform_block(true, &[], &["1"]);
        block.unauthorized_dm_behavior = UnauthorizedDmBehavior::Pair;
        let dm = DmManager::from_platforms(&HashMap::from([("telegram".to_string(), block)]));
        let DmDecision::Pair {
            message: Some(text),
        } = dm.handle_dm("999", "telegram").await
        else {
            panic!("a stranger on a pair platform must get the pair answer");
        };
        assert!(text.contains("/approve 999"), "{text}");
        assert!(!text.contains("notified"), "{text}");
        assert!(!text.contains("submitted"), "{text}");
    }

    /// Collects every event as a `LEVEL field=value ...` line.
    struct LogLines(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl tracing::Subscriber for LogLines {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Fields(String);
            impl tracing::field::Visit for Fields {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0.push_str(&format!("{}={:?} ", field.name(), value));
                }
            }
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.0
                .lock()
                .unwrap()
                .push(format!("{} {}", event.metadata().level(), fields.0));
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[tokio::test]
    async fn pair_without_admins_acts_as_ignore_and_warns_once_with_the_platform_name() {
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut block = platform_block(true, &["100"], &[]);
        block.unauthorized_dm_behavior = UnauthorizedDmBehavior::Pair;
        let platforms = HashMap::from([("telegram".to_string(), block)]);
        let dm = tracing::subscriber::with_default(LogLines(lines.clone()), || {
            DmManager::from_platforms(&platforms)
        });

        assert_eq!(dm.handle_dm("999", "telegram").await, DmDecision::Deny);
        assert_eq!(dm.handle_dm("100", "telegram").await, DmDecision::Allow);
        let lines = lines.lock().unwrap();
        let warnings: Vec<_> = lines.iter().filter(|l| l.starts_with("WARN")).collect();
        assert_eq!(warnings.len(), 1, "{lines:?}");
        assert!(warnings[0].contains("platform=telegram"), "{lines:?}");
        assert!(warnings[0].contains("pair"), "{lines:?}");
    }

    #[test]
    fn global_lists_still_count_on_every_platform() {
        let mut dm = two_platforms();
        dm.authorize_user("7");
        assert!(dm.is_allowed_on("7", "discord"));
        assert!(dm.is_allowed_on("7", "matrix"));
    }

    #[test]
    fn dm_decision_serde() {
        let allow = DmDecision::Allow;
        let json = serde_json::to_string(&allow).unwrap();
        assert!(json.contains("allow"));

        let pair = DmDecision::Pair {
            message: Some("pending".to_string()),
        };
        let json = serde_json::to_string(&pair).unwrap();
        assert!(json.contains("pair"));

        let deny = DmDecision::Deny;
        let json = serde_json::to_string(&deny).unwrap();
        assert!(json.contains("deny"));
    }
}

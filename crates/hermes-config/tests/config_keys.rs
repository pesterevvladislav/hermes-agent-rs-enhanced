//! Keys of config.yaml that must take effect, and a warning for keys that nothing reads.
//! A separate test binary: it captures the log.

use std::io::Write;
use std::sync::{Arc, Mutex};

use tracing_subscriber::fmt::MakeWriter;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Log {
    type Writer = Log;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn load(yaml: &str) -> (hermes_config::GatewayConfig, String) {
    let home = tempfile::tempdir().expect("home");
    std::fs::write(home.path().join("config.yaml"), yaml).expect("config.yaml");
    let log = Log::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(log.clone())
        .with_ansi(false)
        .finish();
    let config = tracing::subscriber::with_default(subscriber, || {
        hermes_config::load_config(home.path().to_str()).expect("load")
    });
    let log = String::from_utf8(log.0.lock().expect("log").clone()).expect("utf-8");
    (config, log)
}

#[test]
fn a_key_that_nothing_reads_is_named_in_a_warning() {
    // Keys that the Python layout normalization consumes must not be named.
    let (_, log) = load(
        "modle: openai:typo\n\
         _config_version: 12\n\
         _default_plugins_installed: [some-plugin]\n\
         toolsets: [web]\n\
         agent:\n  max_turns: 5\n  reasoning_effort: low\n\
         approvals:\n  timeout: 10\n\
         approval:\n  require_aproval: false\n\
         session_reset:\n  mode: idle\n\
         compression:\n  threshold: 0.6\n\
         telegram:\n  whatever_platform_key: 1\n\
         fallback_providers:\n  - provider: openrouter\n    model: some/model\n",
    );
    assert!(log.contains("approval.require_aproval"), "{log}");
    assert!(log.contains("modle"), "{log}");
    for read in [
        "_config_version",
        "_default_plugins_installed",
        "toolsets",
        "max_turns",
        "reasoning_effort",
        "approvals",
        "session_reset",
        "compression",
        "telegram",
        "fallback_providers",
    ] {
        assert!(!log.contains(read), "`{read}` is read:\n{log}");
    }
}

#[test]
fn approvals_mode_off_and_enabled_false_stop_the_questions() {
    for (yaml, asks) in [
        ("approvals:\n  mode: off\n", false),
        ("approvals:\n  mode: \"OFF\"\n", false),
        ("approval:\n  enabled: false\n", false),
        ("approvals:\n  mode: manual\n", true),
        ("approvals:\n  mode: smart\n", true),
        // The explicit key wins.
        (
            "approval:\n  enabled: false\n  require_approval: true\n",
            true,
        ),
    ] {
        let (config, _) = load(yaml);
        assert_eq!(config.approval.require_approval, asks, "{yaml}");
    }
}

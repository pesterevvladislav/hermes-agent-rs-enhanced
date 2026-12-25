//! `.env` wins over config.yaml, and each value it replaces is named in the log.
//! A separate test binary: it changes the process environment.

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

#[test]
fn every_env_override_of_a_config_value_is_logged() {
    let home = tempfile::tempdir().expect("home");
    std::fs::write(
        home.path().join("config.yaml"),
        "model: openai:yaml-model\n\
         llm_providers:\n  openai:\n    base_url: https://yaml.example/v1\n  local:\n    model: qwen\n",
    )
    .expect("config.yaml");
    std::fs::write(
        home.path().join(".env"),
        "HERMES_MODEL=openai:env-model\n\
         HERMES_BASE_URL=https://env.example/v1\n\
         HERMES_PERSONALITY=not-in-the-file\n",
    )
    .expect(".env");
    for name in ["HERMES_MODEL", "HERMES_BASE_URL", "HERMES_PERSONALITY"] {
        std::env::remove_var(name);
    }

    let log = Log::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(log.clone())
        .with_ansi(false)
        .finish();
    let config = tracing::subscriber::with_default(subscriber, || {
        hermes_config::load_config(home.path().to_str()).expect("load")
    });
    let log = String::from_utf8(log.0.lock().expect("log").clone()).expect("utf-8");

    assert_eq!(
        config.model.as_deref(),
        Some("openai:env-model"),
        "env wins"
    );
    for path in [
        "`model`",
        "`llm_providers.openai.base_url`",
        "`llm_providers.local.base_url`",
    ] {
        assert!(log.contains(path), "no log line for {path}:\n{log}");
    }
    assert!(
        !log.contains("`personality`"),
        "nothing to override in the file:\n{log}"
    );
    assert!(
        !log.contains("env.example") && !log.contains("yaml.example"),
        "the log names keys, never values:\n{log}"
    );
}

use super::*;
use chrono::TimeZone;
use std::os::unix::fs::{symlink, PermissionsExt};

fn fact(event: &str, session: &str, agent: &str, effort: &str, weight: i32) -> HonorFact {
    HonorFact {
        event_id: event.into(),
        action_id: format!("action-{event}"),
        result_id: format!("result-{event}"),
        session_id: session.into(),
        agent_id: agent.into(),
        project_id: Some("project-a".into()),
        effort: Effort::from_sent(Some(effort)),
        rule_id: "verified_fix".into(),
        rule_version: 1,
        rule_group: "fix".into(),
        rule_specificity: 1,
        rule_weight: weight,
        timestamp: Utc.with_ymd_and_hms(2026, 12, 26, 12, 0, 0).unwrap(),
        related_result_id: None,
        corrects: false,
    }
}

fn request<'a>(session: &'a str, agent: &'a str, effort: &str) -> ScoreRequest<'a> {
    ScoreRequest {
        session_id: session,
        agent_id: agent,
        project_id: Some("project-a"),
        effort: Effort::from_sent(Some(effort)),
    }
}

fn lines(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn facts_survive_and_publish_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let home = root.join("profiles").join("p1");
    let logs = dir.path().join("logs");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&logs).unwrap();

    // A version 1 database upgrades without losing data.
    let db = home.join("sessions.db");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT, platform TEXT DEFAULT 'cli',
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL, title TEXT,
                message_count INTEGER DEFAULT 0, system_prompt TEXT);
             INSERT INTO sessions (id, created_at, updated_at, title) VALUES ('old', 't', 't', 'kept');
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }

    // Off: nothing is written.
    let off_home = dir.path().join("off");
    let off = HonorStore::new(&off_home, &logs, false);
    assert_eq!(off.agent_id().unwrap(), None);
    assert_eq!(
        off.record_fact(&fact("e0", "s1", "a", "high", 1)).unwrap(),
        RecordOutcome::Disabled
    );
    assert!(!off_home.exists());

    let store = HonorStore::new(&home, &logs, true);
    let agent = store.agent_id().unwrap().unwrap();
    assert_eq!(store.agent_id().unwrap().unwrap(), agent);

    let proof =
        crate::honor_rules::OwnerProof::for_test(crate::honor_rules::OwnerChannel::Terminal);
    // The automatic path refuses a positive weight, the owner path takes it.
    assert!(store
        .record_fact(&fact("auto", "s1", &agent, "high", 3))
        .is_err());
    assert_eq!(
        store
            .record_owner_fact(&proof, &fact("e1", "s1", &agent, "high", 3))
            .unwrap(),
        RecordOutcome::Recorded
    );
    assert_eq!(
        store
            .record_owner_fact(&proof, &fact("e1", "s1", &agent, "high", 3))
            .unwrap(),
        RecordOutcome::Duplicate
    );
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        let title: String = conn
            .query_row("SELECT title FROM sessions WHERE id='old'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(title, "kept");
        // The honor tables have their own version; the schema version of
        // the sessions stays 1 and honor_schema says 1.
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 1);
        let honor_version: i64 = conn
            .query_row("SELECT version FROM honor_schema", [], |r| r.get(0))
            .unwrap();
        assert_eq!(honor_version, 1);
    }

    // Before publishing only the session sees the fact.
    let snap = store
        .scores(&request("s1", &agent, "high"))
        .unwrap()
        .unwrap();
    assert_eq!(snap.pending_facts, 1);
    assert_eq!(snap.scores().session.score(), 3);
    assert!(snap.scores().agent.is_none());
    drop(snap);

    // A reopened store still has the fact and publishes it once.
    drop(store);
    let store = HonorStore::new(&home, &logs, true);
    let report = store.publish_pending().unwrap();
    assert_eq!((report.published, report.already_known), (1, 0));
    assert_eq!(report.journal.pending, 0);
    assert_eq!(store.publish_pending().unwrap().published, 0);

    // A repeated queue row never scores twice.
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO honor_queue (fact_seq, queued_at) VALUES (1, 't')",
            [],
        )
        .unwrap();
    }
    let report = store.publish_pending().unwrap();
    assert_eq!((report.published, report.already_known), (0, 1));
    let snap = store
        .scores(&request("s1", &agent, "high"))
        .unwrap()
        .unwrap();
    assert_eq!(snap.pending_facts, 0);
    let scores = snap.scores();
    assert_eq!(scores.agent.as_ref().unwrap().contributions.len(), 1);
    assert_eq!(scores.agent.as_ref().unwrap().median, 3.0);
    drop(snap);

    // The index is private and holds no raw ids.
    let index = root.join("honor.db");
    assert_eq!(
        std::fs::metadata(&index).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let conn = rusqlite::Connection::open(&index).unwrap();
    let stored: String = conn
        .query_row("SELECT session_id FROM events", [], |r| r.get(0))
        .unwrap();
    assert_ne!(stored, "s1");

    // Four logs, one line each, mode 0600.
    for (name, scope) in [
        ("honor-project.jsonl", "project"),
        ("honor-agent.jsonl", "agent"),
        ("honor-effort.jsonl", "effort"),
        ("honor-session.jsonl", "session"),
    ] {
        let path = logs.join(name);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let rows = lines(&path);
        assert_eq!(rows.len(), 1, "{name}");
        assert_eq!(rows[0]["scope"], scope);
        assert_eq!(rows[0]["event"], "e1");
        assert_eq!(rows[0]["kind"], "score");
        assert_eq!(rows[0]["weight"], 3);
        assert_eq!(rows[0]["after"], 3);
        assert_eq!(rows[0]["reason"], "other_result");
        assert!(rows[0]["before"].is_null() || scope == "session");
        assert!(!rows[0].to_string().contains("\"s1\""));
    }

    // A new session starts at 0 but sees the history.
    let snap = store
        .scores(&request("s2", &agent, "high"))
        .unwrap()
        .unwrap();
    assert_eq!(snap.scores().session.score(), 0);
    assert!(snap.scores().agent.is_some());
    assert!(snap.scores().effort.is_some());
    drop(snap);

    // A penalty that still waits in the queue is published into the old epoch.
    store
        .record_fact(&fact("queued", "s2", &agent, "high", -5))
        .unwrap();

    // Resetting the effort key leaves the agent alone.
    let epoch = store
        .reset_key(
            &HonorKey::Effort {
                agent_id: agent.clone(),
                effort: Effort::from_sent(Some("high")),
            },
            ResetReason::OwnerRequest,
        )
        .unwrap();
    assert_eq!(epoch, Some(2));
    assert_eq!(
        store
            .scores(&request("s2", &agent, "high"))
            .unwrap()
            .unwrap()
            .pending_facts,
        0
    );
    let snap = store
        .scores(&request("s2", &agent, "high"))
        .unwrap()
        .unwrap();
    assert!(snap.scores().effort.is_none());
    assert!(snap.scores().agent.is_some());
    assert!(snap.scores().project.is_some());
    drop(snap);
    let changes = store.recent_changes(1).unwrap();
    assert_eq!(changes[0].kind, "reset");
    assert_eq!(changes[0].reason, "owner_request");
    assert_eq!(changes[0].epoch, 2);

    // A refused symlink keeps the line queued; a later flush appends it.
    let agent_log = logs.join("honor-agent.jsonl");
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "").unwrap();
    std::fs::remove_file(&agent_log).unwrap();
    symlink(&outside, &agent_log).unwrap();
    store
        .record_owner_fact(&proof, &fact("e2", "s2", &agent, "high", 2))
        .unwrap();
    let report = store.publish_pending().unwrap();
    assert_eq!(report.published, 1);
    assert!(report.journal.pending >= 1);
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "");
    std::fs::remove_file(&agent_log).unwrap();
    let flush = store.flush_journals().unwrap();
    assert_eq!(flush.pending, 0);
    assert!(flush.written >= 1);
    assert_eq!(lines(&agent_log).len(), 1);
    assert_eq!(lines(&agent_log)[0]["event"], "e2");
    assert_eq!(store.flush_journals().unwrap(), JournalFlush::default());

    // A mode change goes only to the effort log.
    let before_other = lines(&logs.join("honor-session.jsonl")).len();
    let change = EffortChange {
        event_id: "c1".into(),
        agent_id: agent.clone(),
        from: Effort::from_sent(Some("low")),
        to: Effort::from_sent(Some("high")),
        reason: EffortChangeReason::OwnerChoice,
        timestamp: Utc::now(),
    };
    assert!(store.record_effort_change(&change).unwrap());
    assert!(!store.record_effort_change(&change).unwrap());
    store.flush_journals().unwrap();
    let rows = lines(&logs.join("honor-effort.jsonl"));
    let last = rows.last().unwrap();
    assert_eq!(last["kind"], "effort_change");
    assert_eq!(last["weight"], 0);
    assert_eq!(last["effort_from"], "low");
    assert_eq!(last["effort_to"], "high");
    assert_eq!(last["reason"], "owner_choice");
    assert_eq!(lines(&logs.join("honor-session.jsonl")).len(), before_other);

    // The folder is never created.
    let missing = HonorStore::new(&home, dir.path().join("none"), true);
    let report = missing.flush_journals().unwrap();
    assert_eq!(report.written, 0);
    assert!(!dir.path().join("none").exists());
}

/// The scores read with the agent and project filter equal those of `calculate` over all rows.
#[test]
fn filtered_scores_equal_the_scores_over_all_rows() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("root").join("profiles").join("p1");
    let logs = dir.path().join("logs");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&logs).unwrap();
    let store = HonorStore::new(&home, &logs, true);
    let proof =
        crate::honor_rules::OwnerProof::for_test(crate::honor_rules::OwnerChannel::Terminal);
    let agents = ["agent-a", "agent-b"];
    let projects = [Some("project-a"), Some("project-b")];
    let efforts = ["low", "high"];
    for n in 0..48usize {
        let agent = agents[n % 2];
        let mut f = fact(
            &format!("e{n}"),
            &format!("s{}", n % 5),
            agent,
            efforts[(n / 2) % 2],
            0,
        );
        f.project_id = projects[(n / 4) % 2].map(str::to_string);
        f.rule_weight = [1, -1, 3, -3, 5][n % 5];
        f.rule_id = format!("rule-{}", n % 4);
        f.rule_group = format!("group-{}", n % 6);
        if n == 40 {
            // A correction of an earlier fact.
            f.corrects = true;
            f.related_result_id = Some("result-e10".to_string());
        }
        store.record_owner_fact(&proof, &f).unwrap();
        if n % 8 == 7 {
            store.publish_pending().unwrap();
        }
        if n == 24 {
            // An epoch of one history: facts before it no longer count there.
            store.publish_pending().unwrap();
            store
                .reset_key(
                    &HonorKey::Effort {
                        agent_id: "agent-a".to_string(),
                        effort: Effort::from_sent(Some("low")),
                    },
                    ResetReason::OwnerRequest,
                )
                .unwrap();
        }
    }
    let index = store.index().unwrap();
    let all = load_rows(&index, "events", true).unwrap();
    assert!(all.len() > 30);
    let owner = meta(&index, "owner").unwrap();
    for agent in agents {
        for project in projects {
            for effort in efforts {
                let request = ScoreRequest {
                    session_id: "s1",
                    agent_id: agent,
                    project_id: project,
                    effort: Effort::from_sent(Some(effort)),
                };
                let snapshot = store.scores(&request).unwrap().unwrap();
                let got = snapshot.scores();
                let epochs = epochs_for(&index, agent, project, request.effort).unwrap();
                let salt = meta(&index, "salt").unwrap();
                let session_key = opaque(&salt, "s1");
                let events = to_events(&all, &owner);
                let want = calculate(
                    &events,
                    HonorQuery {
                        owner_id: &owner,
                        session_id: &session_key,
                        agent_id: agent,
                        project_id: project,
                        effort: request.effort,
                        epochs: epochs.starts,
                    },
                );
                let view = |h: &Option<History<'_>>| {
                    h.as_ref()
                        .map(|h| (h.median.to_bits(), h.contributions.len()))
                };
                assert_eq!(
                    view(&got.project),
                    view(&want.project),
                    "{agent} {project:?}"
                );
                assert_eq!(view(&got.agent), view(&want.agent), "{agent} {project:?}");
                assert_eq!(view(&got.effort), view(&want.effort), "{agent} {project:?}");
            }
        }
    }
}

/// A database that says a higher schema version than this build keeps working, and
/// the honor tables are made at the first use of honor only.
#[test]
fn a_database_with_a_high_version_gets_the_honor_tables_on_first_use() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("root").join("profiles").join("p1");
    std::fs::create_dir_all(&home).unwrap();
    let db = home.join("sessions.db");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE honor_state (session_id TEXT PRIMARY KEY, steps TEXT NOT NULL DEFAULT '',
                score INTEGER NOT NULL DEFAULT 0, blocked INTEGER NOT NULL DEFAULT 0,
                paused INTEGER NOT NULL DEFAULT 0);
             PRAGMA user_version = 5;",
        )
        .unwrap();
    }
    let persistence = SessionPersistence::new(&home);
    // The plain open makes no honor table.
    let conn = persistence.open().unwrap();
    assert!(conn.prepare("SELECT 1 FROM honor_facts").is_err());
    drop(conn);
    let conn = persistence.open_honor().unwrap();
    conn.prepare("SELECT tracker, pause_fired FROM honor_state")
        .unwrap();
    conn.prepare("SELECT 1 FROM honor_facts").unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 5);
    // The sessions tables of this build exist too, and a session saves and reads back.
    let message = hermes_core::Message::user("hi");
    persistence
        .persist_session("s", &[message], None, None, None, Some("sys"))
        .unwrap();
    let loaded = persistence.load_session("s").unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(
        persistence.get_system_prompt("s").unwrap().as_deref(),
        Some("sys")
    );
    // A database that never saw honor has no honor table after the plain schema.
    let clean = SessionPersistence::new(dir.path().join("clean"));
    let conn = clean.open().unwrap();
    assert!(conn.prepare("SELECT 1 FROM honor_facts").is_err());
}

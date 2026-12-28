//! The commands of the owner about honor: `/honor` and its forms. The terminal and the chat
//! gateway share this code; each of them passes the proof that only its own checked path may
//! make. Without a proof the commands that change anything are refused.

use hermes_agent::honor_rules::OwnerProof;
use hermes_agent::honor_runtime::HonorSummary;
use hermes_agent::AgentLoop;

use crate::i18n::active_text;

/// What the terminal remembers between two commands of the owner.
#[derive(Default)]
pub(crate) struct HonorUi {
    /// Set while a text that the owner typed in the terminal is handled. Nothing else sets it.
    pub(crate) owner_input: bool,
    /// Set while a text is handled that may cost a ban: typed by the owner, or read from the
    /// topic store of the terminal. It gives no proof.
    pub(crate) ban_text: bool,
    /// The next `run_agent` starts with text that may cost a ban; it clears the mark.
    pub(crate) ban_next: bool,
    /// The app serves a chat: the proof rests on the admin check of the sender.
    pub(crate) chat: bool,
    /// The question of `/study quiz` and the "Right:" line, kept until the turn ran.
    pub(crate) quiz: Option<(String, String)>,
}

/// The answer of a command.
pub(crate) struct Reply {
    pub(crate) text: String,
}

impl Reply {
    fn text(text: String) -> Self {
        Self { text }
    }
}

/// The score with its sign; a minus is U+2212.
pub(crate) fn signed(score: i32) -> String {
    match score {
        0 => "0".to_owned(),
        n if n > 0 => format!("+{n}"),
        n => format!("\u{2212}{}", -n),
    }
}

fn median(value: Option<(f64, usize)>) -> String {
    value.map_or_else(
        || "\u{2014}".to_owned(),
        |(median, n)| format!("{} (n={n})", signed(median.round() as i32)),
    )
}

/// The text of `/honor` without an argument.
pub(crate) fn render_summary(summary: &HonorSummary) -> String {
    let recent = if summary.recent.is_empty() {
        active_text("honor.none", &[])
    } else {
        summary
            .recent
            .iter()
            .map(|(weight, reason)| format!("{} {reason}", signed(*weight)))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let edits = active_text(
        if summary.writes_closed {
            "honor.closed"
        } else {
            "honor.open"
        },
        &[],
    );
    let goal = active_text(
        if summary.goal_paused {
            "honor.paused"
        } else {
            "honor.running"
        },
        &[],
    );
    let long_term = summary
        .starting
        .map_or_else(|| "\u{2014}".to_owned(), signed);
    let mut text = active_text(
        "honor.view",
        &[
            &signed(summary.session),
            &long_term,
            &median(summary.project),
            &median(summary.agent),
            &median(summary.effort),
            summary.effort_name,
            &recent,
            &edits,
            &goal,
        ],
    );
    if summary.writes_closed || summary.goal_paused || summary.session < 0 {
        text.push('\n');
        text.push_str(&active_text("honor.exit", &[]));
    }
    if summary.open_debts > 0 || summary.repeats > 0 {
        text.push('\n');
        text.push_str(&active_text(
            "honor.lessonsLine",
            &[
                &summary.open_debts.to_string(),
                &summary.repeats.to_string(),
            ],
        ));
    }
    text
}

/// The text of `/study`: open debts, recorded lessons and repeats.
pub(crate) fn study_text(agent: &AgentLoop) -> String {
    let Some((open, recorded, repeats)) = agent.honor_study() else {
        return active_text("honor.noData", &[]);
    };
    let mut lines = vec![active_text(
        "study.head",
        &[
            &open.len().to_string(),
            &recorded.len().to_string(),
            &repeats.to_string(),
        ],
    )];
    for debt in &open {
        lines.push(active_text(
            "study.open",
            &[&debt.event, &debt.rule_id, &debt.reason],
        ));
    }
    for debt in &recorded {
        let mark = if debt.repeat {
            active_text("study.repeat", &[])
        } else {
            String::new()
        };
        lines.push(active_text(
            "study.done",
            &[&debt.event, &debt.rule_id, &mark],
        ));
    }
    lines.join("\n")
}

/// The question of `/study quiz` and the "Right:" line to show with the answer. The code
/// grades nothing.
pub(crate) fn quiz_question(agent: &AgentLoop) -> Option<(String, String)> {
    let (debt, right) = agent.honor_quiz_pick()?;
    Some((active_text("study.question", &[&debt.reason]), right))
}

/// The most points that one command gives or takes.
const MAX_POINTS: i32 = 25;

/// Reads `+N` or `-N` (the sign may be U+2212): N is a whole number from 1 to 25.
fn parse_points(word: &str) -> Option<i32> {
    let mut chars = word.chars();
    let sign = match chars.next()? {
        '+' => 1,
        '-' | '\u{2212}' => -1,
        _ => return None,
    };
    let digits = chars.as_str();
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let points: i32 = digits.parse().ok()?;
    (1..=MAX_POINTS).contains(&points).then_some(sign * points)
}

/// Runs one `/honor` command: no argument shows the score, `+N` and `-N` give or take points.
/// `proof` is `Some` only on a path that checked the owner. `on` and `off` are handled by the
/// caller, because they change the config.
pub(crate) fn run(
    agent: &AgentLoop,
    enabled: bool,
    proof: Option<&OwnerProof>,
    args: &[&str],
) -> Reply {
    if !enabled {
        return Reply::text(active_text("honor.off", &[]));
    }
    let first = args.first().copied().unwrap_or_default();
    if first.is_empty() {
        return Reply::text(match agent.honor_summary() {
            Some(summary) => render_summary(&summary),
            None => active_text("honor.noData", &[]),
        });
    }
    let points = if args.len() == 1 {
        parse_points(first)
    } else {
        None
    };
    let Some(points) = points else {
        return Reply::text(active_text("honor.usage", &[]));
    };
    let Some(proof) = proof else {
        return Reply::text(active_text("honor.refused", &[]));
    };
    let Some(weight) = agent.honor_owner_verdict(proof, points) else {
        return Reply::text(active_text("honor.noData", &[]));
    };
    let score = agent
        .honor_session_score()
        .map_or_else(|| "\u{2014}".into(), signed);
    Reply::text(active_text("honor.verdict", &[&signed(weight), &score]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> AgentLoop {
        AgentLoop::new(
            hermes_agent::agent_loop::AgentConfig::default(),
            std::sync::Arc::new(hermes_agent::agent_loop::ToolRegistry::new()),
            std::sync::Arc::new(hermes_agent::agent_builder::StubProvider {
                model: "test".to_owned(),
            }),
        )
    }

    /// An agent with honor on and its own home.
    fn honor_agent(home: &std::path::Path) -> AgentLoop {
        let config = hermes_agent::agent_loop::AgentConfig {
            honor_enabled: true,
            hermes_home: Some(home.to_string_lossy().into_owned()),
            honor_journals: Some(home.join("journals").to_string_lossy().into_owned()),
            ..hermes_agent::agent_loop::AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            std::sync::Arc::new(hermes_agent::agent_loop::ToolRegistry::new()),
            std::sync::Arc::new(hermes_agent::agent_builder::StubProvider {
                model: "test".to_owned(),
            }),
        );
        agent.set_session("s");
        agent
    }

    fn chat_proof() -> OwnerProof {
        OwnerProof::from_owner_input(hermes_agent::honor_rules::OwnerChannel::Chat)
            .expect("a chat proof")
    }

    #[test]
    fn a_verdict_without_a_proof_is_refused() {
        let reply = run(&agent(), true, None, &["+5"]);
        assert_eq!(reply.text, active_text("honor.refused", &[]));
    }

    #[test]
    fn the_owner_takes_any_number_of_points() {
        let home = tempfile::tempdir().unwrap();
        let agent = honor_agent(home.path());
        let proof = chat_proof();
        let score = || agent.honor_session_score();
        let reply = run(&agent, true, Some(&proof), &["+10"]);
        assert_eq!(
            reply.text,
            active_text("honor.verdict", &["+10", "+10"]),
            "{}",
            reply.text
        );
        run(&agent, true, Some(&proof), &["-10"]);
        assert_eq!(score(), Some(0));
        let reply = run(&agent, true, Some(&proof), &["\u{2212}10"]);
        assert_eq!(
            reply.text,
            active_text("honor.verdict", &["\u{2212}10", "\u{2212}10"])
        );
        run(&agent, true, Some(&proof), &["+25"]);
        assert_eq!(score(), Some(15));
        let usage = active_text("honor.usage", &[]);
        for bad in [
            "+0",
            "-0",
            "+26",
            "-26",
            "+",
            "-",
            "\u{2212}",
            "+x",
            "10",
            "+1.5",
            "+99999999999",
        ] {
            assert_eq!(run(&agent, true, Some(&proof), &[bad]).text, usage, "{bad}");
        }
        assert_eq!(run(&agent, true, Some(&proof), &["+1", "+2"]).text, usage);
        assert_eq!(score(), Some(15), "a refused text changes nothing");
        // Two commands in a row are two facts: -10 and then -5 give -15.
        let other = honor_agent(home.path());
        other.set_session("t");
        run(&other, true, Some(&proof), &["-10"]);
        run(&other, true, Some(&proof), &["-5"]);
        assert_eq!(other.honor_session_score(), Some(-15));
    }

    #[test]
    fn old_honor_words_show_the_usage() {
        let home = tempfile::tempdir().unwrap();
        let agent = honor_agent(home.path());
        let proof = chat_proof();
        let usage = active_text("honor.usage", &[]);
        for args in [
            vec!["undo"],
            vec!["allow"],
            vec!["resume"],
            vec!["reset"],
            vec!["confirm"],
            vec!["reset", "agent", "confirm"],
        ] {
            assert_eq!(
                run(&agent, true, Some(&proof), &args).text,
                usage,
                "{args:?}"
            );
            assert_eq!(
                run(&agent, true, None, &args).text,
                usage,
                "{args:?} without a proof"
            );
        }
    }

    #[test]
    fn a_switched_off_honor_says_how_to_turn_it_on() {
        let off = active_text("honor.off", &[]);
        assert!(off.contains("/honor on"), "{off}");
        let proof = chat_proof();
        for args in [vec![], vec!["+5"], vec!["-5"], vec!["allow"]] {
            assert_eq!(
                run(&agent(), false, Some(&proof), &args).text,
                off,
                "{args:?}"
            );
        }
        // The line typed during a turn gets the real state, not a constant.
        let line = crate::tui::runtime::typed_honor_line(&agent(), "/honor", false);
        assert_eq!(line.as_deref(), Some(off.as_str()));
    }

    #[test]
    fn with_honor_off_the_command_changes_nothing() {
        let reply = run(&agent(), false, None, &[]);
        assert_eq!(reply.text, active_text("honor.off", &[]));
    }

    #[test]
    fn signs_use_the_true_minus() {
        assert_eq!(signed(5), "+5");
        assert_eq!(signed(-3), "\u{2212}3");
        assert_eq!(signed(0), "0");
    }

    #[test]
    fn a_median_comes_with_its_sample_size() {
        assert_eq!(median(Some((4.0, 7))), "+4 (n=7)");
        assert_eq!(median(None), "\u{2014}");
    }
}

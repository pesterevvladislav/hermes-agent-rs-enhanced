//! Pure scoring of verified, owner-scoped results. No storage or reactions.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use crate::reasoning_effort::EFFORT_LADDER;

const LIMIT: i32 = 25;

/// The level sent to the provider, or `unknown` if no canonical level was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Effort(Option<&'static str>);

impl Effort {
    pub fn from_sent(value: Option<&str>) -> Self {
        Self(value.and_then(|sent| EFFORT_LADDER.into_iter().find(|&level| level == sent)))
    }

    pub fn as_str(self) -> &'static str {
        self.0.unwrap_or("unknown")
    }

    pub fn is_known(self) -> bool {
        self.0.is_some()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HonorRule<'a> {
    pub id: &'a str,
    pub version: u32,
    pub group: &'a str,
    /// Higher values represent more specific rules in the same group.
    pub specificity: u32,
    pub weight: i32,
}

/// An already verified fact. IDs and attribution come from the caller, not model text.
#[derive(Clone, Copy, Debug)]
pub struct HonorEvent<'a> {
    pub owner_id: &'a str,
    pub action_id: &'a str,
    pub result_id: &'a str,
    pub session_id: &'a str,
    pub agent_id: &'a str,
    pub project_id: Option<&'a str>,
    pub effort: Effort,
    pub rule: HonorRule<'a>,
    pub timestamp: DateTime<Utc>,
    pub sequence: u64,
    pub related_result_id: Option<&'a str>,
    /// For a correction, the sequence of the corrected fact; repairs leave this unset.
    pub corrected_sequence: Option<u64>,
    /// Whether the result has been published to project, agent and effort history.
    pub published: bool,
}

/// First eligible sequence of each historical key. Zero includes all facts.
#[derive(Clone, Copy, Debug, Default)]
pub struct EpochStarts {
    pub project: u64,
    pub agent: u64,
    pub effort: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct HonorQuery<'a> {
    pub owner_id: &'a str,
    pub session_id: &'a str,
    pub agent_id: &'a str,
    pub project_id: Option<&'a str>,
    pub effort: Effort,
    pub epochs: EpochStarts,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Contribution {
    pub raw_sum: i64,
    pub known_effort: bool,
    latest: Option<(u64, DateTime<Utc>)>,
}

impl Contribution {
    pub fn score(self) -> i32 {
        let limit = i64::from(LIMIT);
        self.raw_sum.clamp(-limit, limit) as i32
    }

    pub fn last_fact(self) -> Option<DateTime<Utc>> {
        self.latest.map(|(_, timestamp)| timestamp)
    }

    fn include(&mut self, event: &HonorEvent<'_>) {
        self.raw_sum += i64::from(event.rule.weight);
        self.known_effort |= event.effort.is_known();
        self.latest = self.latest.max(Some((event.sequence, event.timestamp)));
    }
}

#[derive(Debug)]
pub struct History<'a> {
    /// One vote per session. The size of the sample is the length of this map.
    pub contributions: BTreeMap<&'a str, Contribution>,
    pub median: f64,
    pub last_fact: DateTime<Utc>,
    pub last_contribution: i32,
    pub known_effort_sessions: usize,
    pub recovery_sessions: usize,
}

#[derive(Debug)]
pub struct HonorScores<'a> {
    pub project: Option<History<'a>>,
    pub agent: Option<History<'a>>,
    pub effort: Option<History<'a>>,
    pub session: Contribution,
    pub starting_score: Option<f64>,
}

/// Calculate the current executor's session score and the three historical views.
/// Result IDs are unique within the owner. The caller preserves a result's attribution on replay.
/// Repairs and corrections carry their own result IDs and do not replace earlier facts.
pub fn calculate<'a>(events: &[HonorEvent<'a>], query: HonorQuery<'_>) -> HonorScores<'a> {
    let mut current = BTreeMap::new();
    let mut published = BTreeMap::new();
    for event in events
        .iter()
        .filter(|event| event.owner_id == query.owner_id)
    {
        if event.session_id == query.session_id && event.agent_id == query.agent_id {
            choose_rule(&mut current, event);
        }
        if event.published {
            choose_rule(&mut published, event);
        }
    }

    let mut session = Contribution::default();
    for event in current.values() {
        session.include(event);
    }

    let mut projects = BTreeMap::<_, Contribution>::new();
    let mut agents = BTreeMap::<_, Contribution>::new();
    let mut efforts = BTreeMap::<_, Contribution>::new();
    for event in published.values() {
        let epoch_sequence = event.corrected_sequence.unwrap_or(event.sequence);
        if query.project_id.is_some()
            && event.project_id == query.project_id
            && epoch_sequence >= query.epochs.project
        {
            projects.entry(event.session_id).or_default().include(event);
        }
        if event.agent_id == query.agent_id {
            if epoch_sequence >= query.epochs.agent {
                agents.entry(event.session_id).or_default().include(event);
            }
            if event.effort == query.effort && epoch_sequence >= query.epochs.effort {
                efforts.entry(event.session_id).or_default().include(event);
            }
        }
    }

    let project = history(projects);
    let agent = history(agents);
    let effort = history(efforts);
    let mut starting: Vec<_> = [
        project.as_ref(),
        agent.as_ref(),
        effort.as_ref().filter(|_| query.effort.is_known()),
    ]
    .into_iter()
    .flatten()
    .map(|history| history.median)
    .collect();
    starting.sort_unstable_by(f64::total_cmp);

    HonorScores {
        project,
        agent,
        effort,
        session,
        starting_score: median(starting.len(), |index| starting[index]),
    }
}

fn choose_rule<'a, 'event>(
    winners: &mut BTreeMap<(&'a str, &'a str), &'event HonorEvent<'a>>,
    event: &'event HonorEvent<'a>,
) {
    // Replays and competing rules share a single slot per result and cause group.
    let winner = winners
        .entry((event.result_id, event.rule.group))
        .or_insert(event);
    if priority(event) > priority(winner) {
        *winner = event;
    }
}

fn priority<'a>(
    event: &HonorEvent<'a>,
) -> (u32, u32, Reverse<&'a str>, Reverse<u64>, Reverse<&'a str>) {
    (
        event.rule.specificity,
        event.rule.weight.unsigned_abs(),
        Reverse(event.rule.id),
        Reverse(event.sequence),
        Reverse(event.action_id),
    )
}

fn history(contributions: BTreeMap<&str, Contribution>) -> Option<History<'_>> {
    let latest = contributions.values().max_by_key(|vote| vote.latest)?;
    let last_fact = latest.last_fact()?;
    let last_contribution = latest.score();
    let known_effort_sessions = contributions
        .values()
        .filter(|vote| vote.known_effort)
        .count();
    let mut votes: Vec<_> = contributions
        .values()
        .map(|vote| f64::from(vote.score()))
        .collect();
    votes.sort_unstable_by(f64::total_cmp);
    Some(History {
        contributions,
        median: median(votes.len(), |index| votes[index])?,
        last_fact,
        last_contribution,
        known_effort_sessions,
        recovery_sessions: recovery_sessions(&votes),
    })
}

fn median(len: usize, at: impl Fn(usize) -> f64) -> Option<f64> {
    let lower = len.checked_sub(1)? / 2;
    Some((at(lower) + at(len / 2)) / 2.0)
}

fn recovery_sessions(sorted: &[f64]) -> usize {
    let bound = sorted.len() + 1;
    (0..=bound)
        .find(|&extra| {
            // Every added vote is at the upper limit, so no re-sorting is needed.
            median(sorted.len() + extra, |index| {
                sorted.get(index).copied().unwrap_or(f64::from(LIMIT))
            })
            .is_some_and(|value| value >= 0.0)
        })
        .unwrap_or(bound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;

    fn event(id: &'static str, weight: i32) -> HonorEvent<'static> {
        HonorEvent {
            owner_id: "owner-a",
            action_id: id,
            result_id: id,
            session_id: id,
            agent_id: "agent-a",
            project_id: None,
            effort: Effort::from_sent(Some("high")),
            rule: HonorRule {
                id: "score",
                version: 1,
                group: "outcome",
                specificity: 1,
                weight,
            },
            timestamp: DateTime::from_timestamp(1, 0).unwrap(),
            sequence: 1,
            related_result_id: None,
            corrected_sequence: None,
            published: true,
        }
    }

    fn query() -> HonorQuery<'static> {
        HonorQuery {
            owner_id: "owner-a",
            session_id: "current",
            agent_id: "agent-a",
            project_id: Some("project-a"),
            effort: Effort::from_sent(Some("low")),
            epochs: EpochStarts::default(),
        }
    }

    #[test]
    fn median_example() {
        let mut query = query();
        let empty = calculate(&[], query);
        assert_eq!(empty.session.score(), 0);
        assert!(empty.agent.is_none());
        assert!(empty.starting_score.is_none());

        let mut events = [
            event("first", -8),
            event("second", -4),
            event("third", 2),
            event("fourth", 6),
            event("fifth", 9),
        ]
        .to_vec();
        events[0].effort = query.effort;
        events[1].effort = query.effort;
        events[2].project_id = query.project_id;
        events[3].project_id = query.project_id;

        let low = calculate(&events, query);
        assert_eq!(low.session.score(), 0);
        assert_eq!(low.project.unwrap().median, 4.0);
        assert_eq!(low.agent.unwrap().median, 2.0);
        assert_eq!(low.effort.unwrap().median, -6.0);
        assert_eq!(low.starting_score, Some(2.0));
        let high = calculate(
            &events,
            HonorQuery {
                effort: Effort::from_sent(Some("high")),
                ..query
            },
        );
        assert_eq!(high.session.score(), 0);
        assert_eq!(high.effort.unwrap().median, 6.0);
        assert_eq!(high.starting_score, Some(4.0));

        events.push(HonorEvent {
            effort: query.effort,
            published: false,
            ..event("current", 5)
        });
        let pending = calculate(&events, query);
        assert_eq!(pending.session.score(), 5);
        assert_eq!(pending.agent.unwrap().contributions.len(), 5);
        assert_eq!(pending.starting_score, Some(2.0));

        events[5].published = true;
        events.push(events[5]);
        let published = calculate(&events, query);
        assert_eq!(published.session.raw_sum, 5);
        let agent = published.agent.unwrap();
        assert_eq!(agent.median, 3.5);
        assert_eq!(agent.contributions.len(), 6);
        assert_eq!(published.effort.unwrap().median, -4.0);

        events.push(HonorEvent {
            session_id: "current",
            effort: query.effort,
            sequence: 2,
            ..event("next", -1)
        });
        let updated = calculate(&events, query);
        assert_eq!(updated.session.score(), 4);
        assert_eq!(updated.agent.as_ref().unwrap().median, 3.0);
        assert_eq!(updated.agent.unwrap().contributions.len(), 6);

        query.epochs.effort = 2;
        let reset = calculate(&events, query);
        assert_eq!(reset.effort.unwrap().median, -1.0);
        assert_eq!(reset.agent.unwrap().contributions.len(), 6);
        assert_eq!(reset.session.score(), 4);

        // A correction of an old fact stays in the epoch of that fact.
        let correction = HonorEvent {
            session_id: "current",
            effort: query.effort,
            sequence: 3,
            related_result_id: Some("current"),
            corrected_sequence: Some(1),
            ..event("correction", -3)
        };
        events.push(correction);
        let corrected = calculate(&events, query);
        assert_eq!(corrected.session.raw_sum, 1);
        assert_eq!(corrected.effort.unwrap().median, -1.0);
        assert_eq!(corrected.agent.unwrap().contributions["current"].raw_sum, 1);
        let mut control = events.clone();
        control.last_mut().unwrap().corrected_sequence = None;
        assert_eq!(calculate(&control, query).effort.unwrap().median, -4.0);

        ownership_and_recovery();
        rule_priority_and_clamping();
    }

    fn ownership_and_recovery() {
        let query = query();
        let events = [
            HonorEvent {
                project_id: query.project_id,
                effort: Effort::from_sent(Some("unsupported")),
                ..event("first", -9)
            },
            HonorEvent {
                project_id: query.project_id,
                effort: Effort::from_sent(Some("none")),
                ..event("second", -5)
            },
            HonorEvent {
                agent_id: "agent-b",
                project_id: query.project_id,
                session_id: "current",
                ..event("third", -3)
            },
            HonorEvent {
                agent_id: "agent-b",
                project_id: Some("project-b"),
                session_id: "current",
                ..event("fourth", 20)
            },
            HonorEvent {
                owner_id: "owner-b",
                project_id: query.project_id,
                session_id: "current",
                ..event("first", 20)
            },
        ];
        let scores = calculate(&events, query);
        let project = scores.project.unwrap();
        assert_eq!(scores.session.score(), 0);
        assert_eq!(project.median, -5.0);
        assert_eq!(project.recovery_sessions, 3);
        assert_eq!(project.contributions.len(), 3);
        assert_eq!(project.known_effort_sessions, 2);
        let agent = scores.agent.unwrap();
        assert_eq!(agent.median, -7.0);
        assert_eq!(agent.recovery_sessions, 2);
        assert_eq!(agent.contributions.len(), 2);
        assert!(scores.effort.is_none());
        let unknown = calculate(
            &events,
            HonorQuery {
                effort: Effort::from_sent(None),
                ..query
            },
        );
        assert_eq!(unknown.effort.unwrap().median, -9.0);
        assert_eq!(unknown.starting_score, Some(-6.0));

        let halves = calculate(&[event("first", -4), event("second", 1)], query);
        assert_eq!(halves.agent.unwrap().median, -1.5);
        let one = calculate(&[event("zero", 0)], query);
        let one = one.agent.unwrap();
        assert_eq!(one.median, 0.0);
        assert_eq!(one.recovery_sessions, 0);
        assert_eq!(one.contributions.len(), 1);
    }

    fn rule_priority_and_clamping() {
        let query = query();
        let outcome = HonorEvent {
            session_id: "current",
            project_id: query.project_id,
            effort: query.effort,
            ..event("outcome", 20)
        };
        let specific = HonorEvent {
            rule: HonorRule {
                id: "specific",
                specificity: 2,
                weight: 7,
                ..outcome.rule
            },
            ..outcome
        };
        let strongest = HonorEvent {
            rule: HonorRule {
                id: "strongest",
                weight: -9,
                ..specific.rule
            },
            ..specific
        };
        let winner = HonorEvent {
            rule: HonorRule {
                id: "a-winner",
                weight: 9,
                ..strongest.rule
            },
            ..strongest
        };
        let other_group = HonorEvent {
            rule: HonorRule {
                group: "another-cause",
                ..outcome.rule
            },
            ..outcome
        };
        let repair = HonorEvent {
            session_id: outcome.session_id,
            project_id: Some("project-b"),
            related_result_id: Some(outcome.result_id),
            sequence: 2,
            timestamp: DateTime::from_timestamp(2, 0).unwrap(),
            ..event("repair", -12)
        };
        let mut events = vec![outcome, specific, strongest, winner, winner, other_group];
        let clipped = calculate(&events, query);
        assert_eq!(clipped.session.raw_sum, 29);
        assert_eq!(clipped.session.score(), 25);
        assert_eq!(clipped.effort.unwrap().median, 25.0);
        events.push(repair);
        events.reverse();
        let scores = calculate(&events, query);
        assert_eq!(scores.session.raw_sum, 17);
        assert_eq!(scores.project.unwrap().median, 25.0);
        let agent = scores.agent.unwrap();
        assert_eq!(agent.median, 17.0);
        assert_eq!(agent.last_fact, repair.timestamp);
        assert_eq!(agent.contributions["current"].raw_sum, 17);
    }
}

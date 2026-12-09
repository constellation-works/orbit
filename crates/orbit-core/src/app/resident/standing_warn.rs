//! A warn or blocked reason a resident keeps restating without anyone acting.
//!
//! A cycle records each warn it posts or re-posts, and each blocked reason it
//! carries, as an `actions[]` entry: kind [`WARN_KIND`] or [`BLOCKED_KIND`],
//! `subject` the warn's dedupe key (or the blocked task id) and `ref` the ask
//! or reason as worded. The same subject and wording on consecutive
//! checkpoints is one restatement per cycle. Once [`RESTATED_BEFORE_ESCALATION`]
//! checkpoints in a row carry it, the brief tells the next cycle to escalate
//! it once. The cycle records that as a [`ESCALATION_KIND`] action on the same
//! subject, which ends the duty while the wording stands; a changed wording
//! is a new ask and starts again. A warn about a pull request that already has
//! an open landing-stop request is [`State::Covered`]: the cycle cites that
//! request in a `warn-covered` action instead of raising a second one.

use orbit_common::OrbitError;
use orbit_types::record::{Notice, NoticeEvidence};
use orbit_types::workflow::ResidentCheckpoint;
use serde_json::{Value, json};

use crate::OrbitRuntime;
use crate::app::task;

/// Action kind of a posted or re-posted warn.
const WARN_KIND: &str = "warn";

/// Action kind of a blocked reason the cycle carried.
const BLOCKED_KIND: &str = "blocked";

/// Action kind recording the one escalation of a standing ask.
const ESCALATION_KIND: &str = "warn-escalation";

/// Consecutive checkpoints that restate an ask before it escalates.
pub(super) const RESTATED_BEFORE_ESCALATION: usize = 3;

/// Where a standing ask stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Restated, but fewer than [`RESTATED_BEFORE_ESCALATION`] times.
    Restated,
    /// Restated enough and not yet escalated: this cycle escalates it.
    Escalate,
    /// Escalated in a checkpoint of the streak: do not repeat it.
    Escalated(String),
    /// An open landing-stop request covers the pull request it is about.
    Covered { holder: String, request: String },
}

/// One ask restated on the newest checkpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Standing {
    kind: String,
    subject: String,
    reason: String,
    cycles: usize,
    /// The pull request the ask is about, when its notice carries one.
    pull_request: Option<u64>,
    escalated_in: Option<String>,
}

impl Standing {
    fn state(&self, covering: Option<(String, String)>) -> State {
        if let Some((holder, request)) = covering {
            return State::Covered { holder, request };
        }
        if let Some(cycle) = &self.escalated_in {
            return State::Escalated(cycle.clone());
        }
        if self.cycles >= RESTATED_BEFORE_ESCALATION {
            State::Escalate
        } else {
            State::Restated
        }
    }
}

/// Reads the standing asks of a mandate against the workspace.
pub(super) struct StandingWarns<'a>(pub(super) &'a OrbitRuntime);

impl StandingWarns<'_> {
    /// The brief's `standing_warns`: every ask the newest checkpoint restates.
    /// `notices` are the notices in scope, which name the pull request a warn is
    /// about. A warn about a pull request with an open landing-stop request is
    /// covered by it, and a cycle must not raise a second request.
    pub(super) fn brief_entries(
        &self,
        checkpoints: &[&ResidentCheckpoint],
        notices: &[Notice],
    ) -> Result<Vec<Value>, OrbitError> {
        let mut entries = Vec::new();
        for mut ask in standing(checkpoints) {
            if ask.kind == WARN_KIND {
                ask.pull_request = notices
                    .iter()
                    .find(|notice| notice.dedupe_key == ask.subject)
                    .and_then(pull_request_number);
            }
            let covering = match ask.pull_request {
                Some(number) => task::LandingStops(self.0)
                    .open_request_for_pull(number)?
                    .map(|open| (open.holder, open.request_id)),
                None => None,
            };
            let state = ask.state(covering);
            let (label, detail) = match &state {
                State::Restated => ("restated", Value::Null),
                State::Escalate => ("escalate", Value::Null),
                State::Escalated(cycle) => ("escalated", json!({"cycle": cycle})),
                State::Covered { holder, request } => (
                    "covered",
                    json!({"landing_stop_request": request, "holder": holder}),
                ),
            };
            entries.push(json!({
                "kind": ask.kind,
                "subject": ask.subject,
                "reason": ask.reason,
                "restated_checkpoints": ask.cycles,
                "state": label,
                "detail": detail,
            }));
        }
        Ok(entries)
    }
}

/// The asks the newest checkpoint restates and how many checkpoints in a row
/// have carried each with the same wording. `checkpoints` is oldest first.
fn standing(checkpoints: &[&ResidentCheckpoint]) -> Vec<Standing> {
    let Some((newest, earlier)) = checkpoints.split_last() else {
        return Vec::new();
    };
    let mut found: Vec<Standing> = Vec::new();
    for action in &newest.actions {
        if !matches!(action.kind.as_str(), WARN_KIND | BLOCKED_KIND) {
            continue;
        }
        let reason = action.reference.clone().unwrap_or_default();
        if found
            .iter()
            .any(|entry| entry.kind == action.kind && entry.subject == action.subject)
        {
            continue;
        }
        let carries = |checkpoint: &ResidentCheckpoint| {
            checkpoint.actions.iter().any(|other| {
                other.kind == action.kind
                    && other.subject == action.subject
                    && other.reference.clone().unwrap_or_default() == reason
            })
        };
        let streak: Vec<&&ResidentCheckpoint> = std::iter::once(newest)
            .chain(earlier.iter().rev())
            .take_while(|checkpoint| carries(checkpoint))
            .collect();
        let escalated_in = streak
            .iter()
            .find(|checkpoint| {
                checkpoint
                    .actions
                    .iter()
                    .any(|other| other.kind == ESCALATION_KIND && other.subject == action.subject)
            })
            .map(|checkpoint| checkpoint.cycle.clone());
        found.push(Standing {
            kind: action.kind.clone(),
            subject: action.subject.clone(),
            reason,
            cycles: streak.len(),
            pull_request: None,
            escalated_in,
        });
    }
    found
}

/// The pull request a notice names as evidence, from `#412`, `owner/repo#412`
/// or a `.../pull/412` URL.
fn pull_request_number(notice: &Notice) -> Option<u64> {
    notice
        .evidence
        .iter()
        .filter(|evidence: &&NoticeEvidence| evidence.kind == "pull_request")
        .find_map(|evidence| {
            let value = evidence.value.trim_end_matches('/');
            let digits: String = value
                .chars()
                .rev()
                .take_while(char::is_ascii_digit)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            digits.parse().ok()
        })
}

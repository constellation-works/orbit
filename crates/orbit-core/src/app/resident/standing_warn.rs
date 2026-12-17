//! A warn or blocked reason a resident keeps restating without anyone acting.
//!
//! A cycle records each warn it posts or re-posts, and each blocked reason it
//! carries, as an `actions[]` entry: kind [`WARN_KIND`] or [`BLOCKED_KIND`],
//! `subject` the warn's dedupe key (or the blocked task id) and `ref` the ask
//! or reason as worded. The same subject and wording on consecutive
//! checkpoints is one restatement per cycle. Once [`RESTATED_BEFORE_ESCALATION`]
//! checkpoints in a row carry it, the brief tells the next cycle to escalate
//! it once. The cycle records that as a [`ESCALATION_KIND`] action on the same
//! subject, with or without repeating the warn, which ends the duty while the
//! wording stands, provided its result is `ok` or `already_done` (a `failed`
//! or `refused` attempt leaves the duty open); a changed wording is a new
//! ask and starts again. A crashed
//! cycle's synthesized `incomplete` checkpoint is skipped, not a gap; an
//! `incomplete` one the agent wrote counts like any other. A warn about a pull
//! request that already has an open landing-stop request is
//! [`State::Covered`]: the cycle cites that request in a `warn-covered`
//! action instead of raising a second one. Evidence that names another
//! repository than the workspace's own never matches a local request, whatever
//! its number.
//!
//! Apart from the restatement count, the brief lists the mandate's own open
//! warns ([`StandingWarns::open_entries`]) so each cycle re-reads the
//! condition behind every one and closes or updates it once it changed.

use orbit_common::OrbitError;
use orbit_types::record::{EffectiveStatus, Notice, NoticeCloseCause, NoticeEvidence, NoticeKind};
use orbit_types::workflow::ResidentCheckpoint;
use serde_json::{Value, json};

use crate::app::task;
use crate::runtime::Run;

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

/// A pull request a `pull_request` evidence value names.
#[derive(Debug, PartialEq, Eq)]
struct PullRequestRef {
    /// The `owner/repo` it names; a repository on another host keeps its host
    /// (`gitlab.com/o/r`). `None` for the unqualified `412` and `#412`.
    repository: Option<String>,
    number: u64,
}

/// Reads the standing asks of a mandate against the workspace.
pub(super) struct StandingWarns<'a>(pub(super) &'a Run);

impl StandingWarns<'_> {
    /// The brief's `standing_warns`: every ask the newest checkpoint restates.
    /// `notices` are the notices in scope; the open warn of the mandate's own
    /// workspace with the ask's key names the pull request it is about. A warn
    /// about a pull request with an open landing-stop request is covered by
    /// it, and a cycle must not raise a second request.
    pub(super) fn brief_entries(
        &self,
        checkpoints: &[&ResidentCheckpoint],
        notices: &[Notice],
    ) -> Result<Vec<Value>, OrbitError> {
        let home = self.0.base().workspace_id()?;
        let mut entries = Vec::new();
        for mut ask in standing(checkpoints) {
            if ask.kind == WARN_KIND {
                let latest = notices
                    .iter()
                    .filter(|notice| {
                        notice.dedupe_key == ask.subject
                            && notice.kind == NoticeKind::Warn
                            && notice.workspace.id == home
                    })
                    .max_by_key(|notice| notice.opened_at);
                if latest
                    .and_then(|notice| notice.closed.as_ref())
                    .is_some_and(|closed| {
                        matches!(
                            closed.cause,
                            NoticeCloseCause::ResidentWarningResolved
                                | NoticeCloseCause::LinkedTaskDone
                        )
                    })
                {
                    continue;
                }
                ask.pull_request = latest
                    .filter(|notice| notice.status == EffectiveStatus::Open)
                    .and_then(|notice| self.pull_request_number(notice));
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

    /// The brief's `open_warns`: every warn this mandate's cycles posted in
    /// its own workspace that is still open, so each cycle re-reads the
    /// condition behind it and closes or updates the warn instead of restating
    /// it. Each entry quotes the warn's evidence; a `task` evidence also
    /// carries that task's current status (`null` when it is not readable
    /// here), the one condition core can read without the forge.
    pub(super) fn open_entries(
        &self,
        mandate: &str,
        notices: &[Notice],
    ) -> Result<Vec<Value>, OrbitError> {
        let home = self.0.base().workspace_id()?;
        let prefix = orbit_types::record::resident_notice_key_prefix(mandate);
        Ok(notices
            .iter()
            .filter(|notice| {
                notice.kind == NoticeKind::Warn
                    && notice.status == EffectiveStatus::Open
                    && notice.workspace.id == home
                    && notice.dedupe_key.starts_with(&prefix)
            })
            .map(|notice| {
                let evidence: Vec<Value> = notice
                    .evidence
                    .iter()
                    .map(|evidence| {
                        let mut entry = json!({"type": evidence.kind, "value": evidence.value});
                        if evidence.kind == "task" {
                            entry["task_status"] =
                                task::get_task(self.0.stored(), evidence.value.trim())
                                    .map_or(Value::Null, |task| json!(task.status));
                        }
                        entry
                    })
                    .collect();
                json!({
                    "id": notice.id,
                    "dedupe_key": notice.dedupe_key,
                    "untrusted_title": notice.title,
                    "linked_task": notice.linked_task.as_ref().map(|linked| &linked.id),
                    "evidence": evidence,
                    "updated_at": notice.updated_at,
                })
            })
            .collect())
    }

    /// The local pull request a warn is about: the one its `pull_request`
    /// evidence names, else the one its dedupe key ends in (`…:warn:pr-412`).
    /// Evidence wins over the key, and evidence that names another repository than
    /// the workspace's own is about no local pull request, so it never falls back
    /// to the key.
    fn pull_request_number(&self, notice: &Notice) -> Option<u64> {
        match notice
            .evidence
            .iter()
            .filter(|evidence: &&NoticeEvidence| evidence.kind == "pull_request")
            .find_map(|evidence| parse_pull_request(&evidence.value))
        {
            Some(PullRequestRef {
                repository: Some(named),
                number,
            }) => self
                .home_repository()
                .is_some_and(|home| home.eq_ignore_ascii_case(&named))
                .then_some(number),
            Some(PullRequestRef {
                repository: None,
                number,
            }) => Some(number),
            None => key_pull_number(&notice.dedupe_key),
        }
    }

    /// The workspace's own GitHub repository as `owner/repo`, from its `origin`
    /// remote in any form Orbit recognizes (HTTPS, scp-style or SSH URL); `None`
    /// when it has no GitHub remote, so no qualified evidence is local. This is
    /// read apart from the persisted source identity, which hashes SSH URLs.
    fn home_repository(&self) -> Option<String> {
        task::origin_repository(&self.0.base().paths().repo_root)
    }
}

/// The asks the newest checkpoint restates and how many checkpoints in a row
/// have carried each with the same wording. `checkpoints` is oldest first.
///
/// The caller leaves out the `incomplete` checkpoint core synthesized for a
/// crashed or timed-out cycle: it says nothing about any ask, so it neither
/// counts nor ends a streak. An `incomplete` checkpoint the agent wrote is an
/// observation like any other and stays in `checkpoints`. A checkpoint
/// that records [`ESCALATION_KIND`] for a subject without repeating the
/// `warn`/`blocked` entry is the escalation cycle: it neither counts nor ends
/// the streak either, and it marks the ask escalated when the checkpoints
/// before it carry the same wording. Only an escalation whose result is `ok`
/// or `already_done` marks the ask escalated; a `failed` or `refused` one
/// leaves it for the next cycle to escalate.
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
        let states_ask = |checkpoint: &ResidentCheckpoint| {
            checkpoint
                .actions
                .iter()
                .any(|other| other.kind == action.kind && other.subject == action.subject)
        };
        // An escalation that failed or was refused did not happen: it leaves
        // the ask unescalated, so the next brief still asks for one.
        let attempts = |checkpoint: &ResidentCheckpoint| {
            checkpoint
                .actions
                .iter()
                .any(|other| other.kind == ESCALATION_KIND && other.subject == action.subject)
        };
        let escalates = |checkpoint: &ResidentCheckpoint| {
            checkpoint.actions.iter().any(|other| {
                other.kind == ESCALATION_KIND
                    && other.subject == action.subject
                    && matches!(other.result.as_str(), "ok" | "already_done")
            })
        };
        let mut cycles = 0;
        let mut escalated_in: Option<String> = None;
        // An escalation-only checkpoint counts once a carrying one stands
        // before it: the ask it escalated is then the one still restated.
        let mut pending: Option<String> = None;
        for checkpoint in std::iter::once(newest).chain(earlier.iter().rev()) {
            if carries(checkpoint) {
                cycles += 1;
                if escalated_in.is_none() {
                    escalated_in = pending
                        .take()
                        .or_else(|| escalates(checkpoint).then(|| checkpoint.cycle.clone()));
                }
            } else if !states_ask(checkpoint) && attempts(checkpoint) {
                if escalates(checkpoint) {
                    pending.get_or_insert_with(|| checkpoint.cycle.clone());
                }
            } else {
                break;
            }
        }
        found.push(Standing {
            kind: action.kind.clone(),
            subject: action.subject.clone(),
            reason,
            cycles,
            pull_request: None,
            escalated_in,
        });
    }
    found
}

/// A `pull_request` evidence value: `412`, `#412`, `owner/repo#412`, or a
/// `.../pull/412` URL with an optional sub-page (`/checks`, `/files`), query or
/// fragment.
fn parse_pull_request(value: &str) -> Option<PullRequestRef> {
    let value = value.trim();
    let url_path = value.split(['?', '#']).next().unwrap_or(value);
    let (qualifier, number) = match url_path.rsplit_once("/pull/") {
        Some((qualifier, rest)) => (
            qualifier,
            rest.split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap_or_default(),
        ),
        None => value.rsplit_once('#').unwrap_or(("", value)),
    };
    Some(PullRequestRef {
        repository: named_repository(qualifier),
        number: number.parse().ok()?,
    })
}

/// The repository a qualifier names, lowercase: `owner/repo`, optionally
/// behind `github.com/` or a URL scheme. A qualifier that is not empty always
/// names a repository, so one that cannot be read is never the local one.
fn named_repository(qualifier: &str) -> Option<String> {
    let qualifier = qualifier.trim().trim_end_matches('/');
    if qualifier.is_empty() {
        return None;
    }
    let qualifier = qualifier.to_ascii_lowercase();
    let host_path = qualifier
        .strip_prefix("https://")
        .or_else(|| qualifier.strip_prefix("http://"))
        .unwrap_or(&qualifier);
    let host_path = host_path.strip_prefix("www.").unwrap_or(host_path);
    Some(
        host_path
            .strip_prefix("github.com/")
            .unwrap_or(host_path)
            .to_string(),
    )
}

/// The number in a dedupe key whose last segment is `pr-<number>`.
fn key_pull_number(key: &str) -> Option<u64> {
    key.rsplit(':').next()?.strip_prefix("pr-")?.parse().ok()
}

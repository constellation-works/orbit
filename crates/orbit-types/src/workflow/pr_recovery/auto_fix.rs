//! The durable ledger behind `orbit run auto --auto-fix`.
//!
//! With auto-fix authorized, the completion watcher may send a pull request
//! whose required checks failed, or whose branch conflicts with its base, to
//! the run's existing repair pipeline. Every dispatch it admits is one
//! [`PrAutoFixAttempt`], recorded in the history of the bundle's primary task
//! (its lowest id) under the task's write lock before any agent runs, and
//! every repaired head the watcher publishes is one [`PrAutoFixPush`]. The
//! history is the record restarts, resumes and later runs read, so the per-PR
//! budget and the per-head deduplication survive all of them.

use serde::{Deserialize, Serialize};

use super::ledger::read_pr_ledger_note;
use crate::task::{TaskDecision, TaskHistoryEntry};
use crate::workflow::PrLedgerError;

/// Repairs one pull request may receive across every head, run and restart.
/// Exhausting it stops the watcher with diagnostics; nothing escalates.
pub const PR_AUTO_FIX_BUDGET: u32 = 3;

/// History event recording one admitted repair dispatch.
pub const PR_AUTO_FIX_ADMITTED_EVENT: &str = "pr_auto_fix_admitted";

/// History event recording a repaired head the watcher published.
pub const PR_AUTO_FIX_PUSHED_EVENT: &str = "pr_auto_fix_pushed";

/// History event recorded when completion refreshes a pull request onto its
/// base branch after a shared repair or base failure clears.
pub const PR_AUTO_FIX_BASE_REFRESH_EVENT: &str = "pr_auto_fix_base_refresh";

/// History event recording an admitted check repair that made no edit and
/// wrote no scope record: the repair judged the failure not caused by the
/// candidate, so the watcher reruns the failed checks once on the same head.
pub const PR_AUTO_FIX_NO_EDIT_RERUN_EVENT: &str = "pr_auto_fix_no_edit_rerun";

/// History event recording a failed head held for an inherited base failure.
pub const PR_AUTO_FIX_BASE_RED_EVENT: &str = "pr_auto_fix_base_red";

/// History event recording the failed checks an admitted check repair was
/// handed, with their normalized signatures, on the exact head [ORB-25510].
pub const PR_AUTO_FIX_HEAD_FAILURE_EVENT: &str = "pr_auto_fix_head_failure";

/// Leads the completion failure that hands an admitted check repair to the
/// step's repair activity. Only the watcher writes it, after admission.
pub const PR_AUTO_FIX_CHECK_REPAIR_MARKER: &str = "pr_auto_fix_check_repair";

/// The configuration key auto-fix repairs draw their crew from: the auto-fix
/// purpose pool, which falls back to the low complexity pool while unset,
/// through the ordinary activity-crew draw.
pub const PR_AUTO_FIX_CREWS_KEY: &str = "workflow.purpose_crews.auto_fix";

/// History event recording one bounded wait for a throttled log read.
pub const PR_AUTO_FIX_READ_DEFERRED_EVENT: &str = "pr_auto_fix_read_deferred";

/// History event recording one out-of-run auto-fix a drain or the dashboard
/// started.
pub const PR_AUTO_FIX_OUT_OF_RUN_EVENT: &str = "pr_auto_fix_out_of_run";

/// One no-edit check repair, recorded on [`PR_AUTO_FIX_NO_EDIT_RERUN_EVENT`] as
/// [`TaskDecision::PrAutoFixNoEditRerun`] beside the same fields as a JSON
/// note. The repair attempt that produced it already spent one auto-fix
/// attempt for the head; the rerun it triggers additionally reserves the
/// head's shared CI rerun budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAutoFixNoEditRerun {
    pub pr_number: String,
    pub head_sha: String,
    pub run_id: String,
    pub attempt: u32,
}

impl PrAutoFixNoEditRerun {
    /// Decode a [`PR_AUTO_FIX_NO_EDIT_RERUN_EVENT`] history entry; `Ok(None)`
    /// for another event.
    ///
    /// A matching decision is authoritative even when the note disagrees. The
    /// JSON note is read only from an entry with no decision, written before
    /// the decision existed.
    ///
    /// # Errors
    ///
    /// The entry is this event but carries another decision, or carries no
    /// decision and no readable note.
    pub fn from_ledger_entry(entry: &TaskHistoryEntry) -> Result<Option<Self>, PrLedgerError> {
        if entry.event != PR_AUTO_FIX_NO_EDIT_RERUN_EVENT {
            return Ok(None);
        }
        match &entry.decision {
            Some(TaskDecision::PrAutoFixNoEditRerun(record)) => Ok(Some(record.clone())),
            Some(_) => Err(PrLedgerError::MismatchedDecision {
                event: entry.event.clone(),
                at: entry.at,
            }),
            None => read_pr_ledger_note(entry).map(Some),
        }
    }
}

/// A failed head whose repair is held until the base proves it fixed.
///
/// Only `failed_head` supplies hold authority. The optional fields retain the
/// rich base-tip evidence or the minimal poll reason. New history entries
/// carry this record in their decision and a one-line [`Self::history_note`];
/// entries written before the decision hold it as their JSON note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAutoFixBaseRed {
    pub failed_head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The base commit a minimal poll hold found failing the same way. Rich
    /// base-tip evidence names it per check, as `base_commit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red_base: Option<String>,
    /// The base tip the hold was read at, which need not have finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The head's failures the base was found failing too. While the head
    /// still fails this way, only a base that passes them ends the hold.
    /// Empty on a record written before they were kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<PrAutoFixFailedCheck>,
}

impl PrAutoFixBaseRed {
    /// A poll's minimal same-head hold and its diagnostic reason.
    #[must_use]
    pub fn for_failed_head(failed_head: String, reason: String) -> Self {
        Self {
            failed_head,
            reason: Some(reason),
            red_base: None,
            landed_base: None,
            base_branch: None,
            source: None,
            checks: None,
            path: None,
            failures: Vec::new(),
        }
    }

    /// Decode the base-tip evidence boundary, selecting only known-red
    /// evidence. A refresh decision supplies no inherited-failure hold.
    #[must_use]
    pub fn from_base_tip_evidence(evidence: &serde_json::Value) -> Option<Self> {
        let record: Self = serde_json::from_value(evidence.clone()).ok()?;
        (record.path.as_deref() == Some("known_red_base")).then_some(record)
    }

    /// Read a hold once at the task-history boundary. A typed decision wins
    /// over diagnostic text; only an absent decision permits legacy decoding.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != PR_AUTO_FIX_BASE_RED_EVENT {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::PrAutoFixBaseRed(record)) => Some(record.clone()),
            Some(_) => None,
            None => Self::from_legacy_note(entry.note.as_deref()?),
        }
    }

    /// Both historical shapes are this record's JSON: rich base-tip evidence
    /// and a minimal failed-head/reason pair. Neither requires a rewrite.
    fn from_legacy_note(note: &str) -> Option<Self> {
        serde_json::from_str(note).ok()
    }

    /// Names of the checks the base-tip evidence proved red on the base,
    /// sorted and without repeats. An entry carrying a `passing_job` records a
    /// check the base passed, which the evidence keeps only for a base refresh;
    /// it proves no inherited failure and is left out. Empty for a minimal
    /// poll hold.
    #[must_use]
    pub fn failing_check_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .checks
            .iter()
            .flatten()
            .filter(|check| check.get("passing_job").is_none())
            .filter_map(|check| check["failed_job"]["name"].as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// The base commits this hold recorded as red, sorted and without repeats:
    /// each proven-red check's `base_commit`, else [`Self::red_base`]. A hold
    /// written before that field named only the tip it was read at. The red
    /// commit is that tip or behind it, so the tip stands in for it: whatever
    /// contains the tip contains the red commit too.
    #[must_use]
    pub fn red_commits(&self) -> Vec<&str> {
        let mut commits: Vec<&str> = self
            .checks
            .iter()
            .flatten()
            .filter(|check| check.get("passing_job").is_none())
            .filter_map(|check| check["base_commit"].as_str())
            .collect();
        if commits.is_empty() {
            commits.extend(self.red_base.as_deref().or(self.landed_base.as_deref()));
        }
        commits.sort_unstable();
        commits.dedup();
        commits
    }

    /// Whether the record names a check the base-tip evidence proved red on
    /// the base, as opposed to a minimal poll hold that only observed the
    /// base or evidence of passing checks alone.
    #[must_use]
    pub fn retains_failure_evidence(&self) -> bool {
        !self.failing_check_names().is_empty()
    }

    /// Whether every failure `other` proves is already proven here: each of
    /// its proven-red checks appears by name, normalized signature and
    /// decisive base commit. An entry carrying a `passing_job` records a
    /// check the base passed; it proves no failure, so it is neither required
    /// of the holder nor counted as held. A record proving no failure is
    /// covered by any record. A re-read that sees fewer red checks, or an
    /// extra passing-base sibling, is covered; one that sees another red check
    /// is not, so the new proof is retained.
    #[must_use]
    pub fn covers_failures(&self, other: &Self) -> bool {
        let proven = |check: &serde_json::Value| {
            (
                check["failed_job"]["name"].as_str().map(str::to_owned),
                check["signature"].as_str().map(str::to_owned),
                check["base_commit"].as_str().map(str::to_owned),
            )
        };
        let red = |record: &Self| -> Vec<_> {
            record
                .checks
                .iter()
                .flatten()
                .filter(|check| check.get("passing_job").is_none())
                .map(proven)
                .collect()
        };
        let held = red(self);
        red(other).iter().all(|check| held.contains(check))
    }

    /// Whether `other` records the same hold: the same failed head, landed
    /// base and failing checks. A hold with no named checks is told apart by
    /// its reason. Evidence payloads (job objects, log excerpts) do not
    /// count. This is the hold's identity, not proof equivalence: a record
    /// that is the same hold can still carry a new normalized signature or
    /// decisive base commit, which [`Self::covers_failures`] tells apart.
    #[must_use]
    pub fn same_hold(&self, other: &Self) -> bool {
        let names = self.failing_check_names();
        self.failed_head == other.failed_head
            && self.landed_base == other.landed_base
            && names == other.failing_check_names()
            && (!names.is_empty() || self.reason == other.reason)
    }

    /// The one-line history note: what is held, why and what releases it.
    /// The full record lives in the entry's decision.
    #[must_use]
    pub fn history_note(&self) -> String {
        const RELEASE: &str = "; waits for a green base";
        let names = self.failing_check_names();
        let body = if let Some(base) = &self.landed_base
            && !names.is_empty()
        {
            let quoted = names
                .iter()
                .map(|name| format!("'{name}'"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{} also red on base {}",
                clip_chars(&quoted, 120),
                short_sha(base)
            )
        } else if let Some(reason) = &self.reason {
            let reason = reason.lines().next().unwrap_or_default();
            clip_chars(reason.strip_prefix("base_red: ").unwrap_or(reason), 120)
        } else {
            format!(
                "head {} fails as its base does",
                short_sha(&self.failed_head)
            )
        };
        format!("auto-fix held: {body}{RELEASE}")
    }
}

/// One required check that failed on a pull request head, as an admitted
/// check repair read it from the job log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAutoFixFailedCheck {
    /// The job label (`workflow / job`).
    pub check: String,
    /// The failed step the signature was read from.
    pub step: String,
    /// The normalized error signature, the identity CI failure filing keys
    /// its sweep repairs on. Never a step fallback.
    pub signature: String,
}

impl PrAutoFixFailedCheck {
    /// Whether `other` is the same check failing with the same diagnostic.
    #[must_use]
    pub fn same_failure(&self, other: &Self) -> bool {
        self.check == other.check && self.signature == other.signature
    }
}

/// The failure of a pull request head that auto-fix handed to a check
/// repair, kept on the task so it outlives the run that read it.
///
/// A run whose repair did not repair the head holds in run state only, and
/// the task stays in `review` holding its locks. This record is what
/// admission reads to prove that a CI-failure sweep repair of the base fixes
/// the same failure the held head waits on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAutoFixHeadFailure {
    pub pr_number: String,
    pub failed_head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// The auto-fix run that admitted the repair.
    pub run_id: String,
    pub checks: Vec<PrAutoFixFailedCheck>,
    /// Every failed check names its own diagnostic, and none cites a file the
    /// candidate changed: another pull request can fail the same way, so one
    /// repair can serve both. Absent on a record written before it was read.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outside_candidate: bool,
}

impl PrAutoFixHeadFailure {
    /// Read the record from its history entry's typed decision.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != PR_AUTO_FIX_HEAD_FAILURE_EVENT {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::PrAutoFixHeadFailure(record)) => Some(record.clone()),
            _ => None,
        }
    }

    /// Whether one repair of this failure can serve other pull requests.
    #[must_use]
    pub fn can_share_repair(&self) -> bool {
        self.outside_candidate && !self.checks.is_empty()
    }

    /// The one-line history note; the full record lives in the decision.
    #[must_use]
    pub fn history_note(&self) -> String {
        let mut names: Vec<&str> = self.checks.iter().map(|c| c.check.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        let quoted = names
            .iter()
            .map(|name| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "auto-fix repair handed {} failing on head {}",
            clip_chars(&quoted, 120),
            short_sha(&self.failed_head)
        )
    }
}

/// What blocks the pull request's merge, or the before-landing review that
/// advanced its published head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrAutoFixBlocker {
    /// A required hosted check failed on the head.
    FailedChecks,
    /// The branch conflicts with its base.
    Conflict,
    /// A before-landing review committed and published a fix on the PR branch.
    LandingReview,
}

impl PrAutoFixBlocker {
    /// The stable token recorded in the ledger.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FailedChecks => "failed_checks",
            Self::Conflict => "conflict",
            Self::LandingReview => "landing_review",
        }
    }
}

/// One out-of-run auto-fix, recorded on [`PR_AUTO_FIX_OUT_OF_RUN_EVENT`] as
/// [`TaskDecision::PrAutoFixOutOfRunStart`] beside the same fields as a JSON
/// note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAutoFixOutOfRunStart {
    /// The pull request handed back to its delivery.
    pub pr_number: String,
    /// The head it was handed back on.
    pub head_sha: String,
    /// The blocker a repair resumed delivery for; absent for a held
    /// hand-back with no blocker on the pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<PrAutoFixBlocker>,
    /// The delivery hold a held hand-back resumed completion from
    /// (`held`); absent for a repair of a stopped leaf.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_code: Option<String>,
    /// The stopped delivery run that was resumed.
    pub source_run_id: String,
    /// The run the resume started.
    pub resumed_run_id: String,
    /// The drain that started it; absent for a dashboard start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_run_id: Option<String>,
}

impl PrAutoFixOutOfRunStart {
    /// Decode a [`PR_AUTO_FIX_OUT_OF_RUN_EVENT`] history entry; `Ok(None)`
    /// for another event.
    ///
    /// A matching decision is authoritative even when the note disagrees. The
    /// JSON note is read only from an entry with no decision, written before
    /// the decision existed.
    ///
    /// # Errors
    ///
    /// The entry is this event but carries another decision, or carries no
    /// decision and no readable note.
    pub fn from_entry(
        entry: &TaskHistoryEntry,
    ) -> Result<Option<Self>, PrAutoFixOutOfRunStartError> {
        if entry.event != PR_AUTO_FIX_OUT_OF_RUN_EVENT {
            return Ok(None);
        }
        match &entry.decision {
            Some(TaskDecision::PrAutoFixOutOfRunStart(start)) => Ok(Some(start.clone())),
            Some(_) => Err(PrAutoFixOutOfRunStartError::MismatchedDecision),
            None => {
                let note = entry
                    .note
                    .as_deref()
                    .ok_or(PrAutoFixOutOfRunStartError::MissingNote)?;
                Ok(Some(serde_json::from_str(note)?))
            }
        }
    }
}

/// Why a [`PR_AUTO_FIX_OUT_OF_RUN_EVENT`] history entry is unreadable.
#[derive(Debug, thiserror::Error)]
pub enum PrAutoFixOutOfRunStartError {
    /// The entry carries a decision of another kind, so its note may not
    /// stand in for it.
    #[error("out-of-run auto-fix history carries a mismatched decision")]
    MismatchedDecision,
    /// The entry carries neither a decision nor a note.
    #[error("out-of-run auto-fix history carries no record")]
    MissingNote,
    /// The note of an entry with no decision is not this record.
    #[error("out-of-run auto-fix history note is unreadable: {0}")]
    Note(#[from] serde_json::Error),
}

/// One admitted repair dispatch, recorded on [`PR_AUTO_FIX_ADMITTED_EVENT`] as
/// [`TaskDecision::PrAutoFixAdmitted`] beside the same fields as a JSON note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAutoFixAttempt {
    pub pr_number: String,
    pub head_sha: String,
    pub blocker: PrAutoFixBlocker,
    /// 1-based position of this attempt in the pull request's budget.
    pub attempt: u32,
    pub budget: u32,
    pub run_id: String,
    /// The crew the run's auto-fix draw selected.
    pub crew: String,
    /// The draw's source: the pool, or the fallback and filters it applied.
    pub crew_source: String,
}

impl PrAutoFixAttempt {
    /// The attempt a [`PR_AUTO_FIX_ADMITTED_EVENT`] entry records, for a
    /// reader that only reports; `None` also for an entry that cannot be read.
    /// A decision reads [`pr_auto_fix_attempts`], which refuses that entry.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        Self::from_ledger_entry(entry).ok().flatten()
    }

    /// Decode a [`PR_AUTO_FIX_ADMITTED_EVENT`] history entry; `Ok(None)` for
    /// another event.
    ///
    /// A matching decision is authoritative even when the note disagrees. The
    /// JSON note is read only from an entry with no decision, written before
    /// the decision existed. A decision of another kind is not an attempt.
    fn from_ledger_entry(entry: &TaskHistoryEntry) -> Result<Option<Self>, PrLedgerError> {
        if entry.event != PR_AUTO_FIX_ADMITTED_EVENT {
            return Ok(None);
        }
        match &entry.decision {
            Some(TaskDecision::PrAutoFixAdmitted(attempt)) => Ok(Some(attempt.clone())),
            Some(_) => Ok(None),
            None => read_pr_ledger_note(entry).map(Some),
        }
    }
}

/// The pull request, head and blocker one auto-fix history entry observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrAutoFixObservation {
    pub pr_number: String,
    pub head_sha: String,
    pub blocker: PrAutoFixBlocker,
}

impl PrAutoFixObservation {
    /// Read an admitted attempt or an out-of-run start, for a reader that only
    /// reports. `None` for another event, for an entry that cannot be read,
    /// and for a held hand-back: it names no blocker, so it saw no check fail.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event == PR_AUTO_FIX_ADMITTED_EVENT {
            let attempt = PrAutoFixAttempt::from_entry(entry)?;
            return Some(Self {
                pr_number: attempt.pr_number,
                head_sha: attempt.head_sha,
                blocker: attempt.blocker,
            });
        }
        let start = PrAutoFixOutOfRunStart::from_entry(entry).ok().flatten()?;
        Some(Self {
            pr_number: start.pr_number,
            head_sha: start.head_sha,
            blocker: start.blocker?,
        })
    }
}

/// One repaired head the watcher published, as recorded in task history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAutoFixPush {
    pub pr_number: String,
    pub from_head_sha: String,
    pub to_head_sha: String,
    pub blocker: PrAutoFixBlocker,
    pub run_id: String,
}

/// What the ledger allows for one requested repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrAutoFixDecision {
    /// Dispatch, as the attempt to record.
    Admit(PrAutoFixAttempt),
    /// The same run continues the conflict repair it was already admitted
    /// for on this head; nothing new is recorded or spent.
    Continue(PrAutoFixAttempt),
    /// A repair was already dispatched for this head and blocker.
    Duplicate(PrAutoFixAttempt),
    /// The pull request spent its whole budget.
    Exhausted(Vec<PrAutoFixAttempt>),
}

/// A repair the watcher asks the ledger to admit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrAutoFixClaim<'a> {
    pub pr_number: &'a str,
    pub head_sha: &'a str,
    pub blocker: PrAutoFixBlocker,
    pub run_id: &'a str,
}

/// Where a throttled read's not-before came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PrAutoFixReadReset {
    /// The provider named `Retry-After` or a rate-limit reset.
    Provider,
    /// The provider named neither, so the wait is a conservative backoff.
    #[default]
    Unknown,
}

/// One bounded wait for a throttled pull-request log read.
///
/// New entries store this record as [`TaskDecision::PrAutoFixReadDeferred`]
/// beside a one-line [`Self::history_note`]. A note written before that
/// decision, holding the record's JSON, still parses through
/// [`Self::from_entry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAutoFixReadDeferral {
    pub execution: String,
    pub pr: String,
    pub head_sha: String,
    #[serde(default)]
    pub repository: Option<String>,
    pub run_id: u64,
    pub job_id: u64,
    /// Absent when the provider's job did not name a run attempt.
    #[serde(default)]
    pub run_attempt: Option<u64>,
    #[serde(default)]
    pub attempt: u64,
    #[serde(default)]
    pub observed_at_ms: u64,
    /// Absent on a legacy note that recorded no not-before. Readers treat
    /// that as a wait that does not fit a deadline.
    #[serde(default)]
    pub not_before_ms: Option<u64>,
    #[serde(default)]
    pub deadline_ms: u64,
    #[serde(default)]
    pub reset: PrAutoFixReadReset,
    #[serde(default)]
    pub retry_after_seconds: Option<u64>,
    #[serde(default)]
    pub reset_epoch_seconds: Option<u64>,
    #[serde(default)]
    pub resource: String,
    #[serde(default)]
    pub principal: String,
    #[serde(default)]
    pub request_id: String,
    /// Absent on a legacy note that recorded no diagnostic.
    #[serde(default)]
    pub diagnostic: Option<String>,
}

impl PrAutoFixReadDeferral {
    /// The deferral a `pr_auto_fix_read_deferred` entry records.
    ///
    /// A matching decision is authoritative, including when its note
    /// disagrees. An entry with no decision is read from its note. A
    /// decision of another kind is not that note.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != PR_AUTO_FIX_READ_DEFERRED_EVENT {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::PrAutoFixReadDeferred(record)) => Some(record.clone()),
            Some(_) => None,
            None => Self::from_legacy_note(entry.note.as_deref()?),
        }
    }

    /// Isolated compatibility reader for a note written before the typed
    /// decision. The note is the record's JSON and nothing else.
    fn from_legacy_note(note: &str) -> Option<Self> {
        serde_json::from_str(note).ok()
    }

    /// Not-before instant in milliseconds, or [`u64::MAX`] when a legacy
    /// note omitted it.
    #[must_use]
    pub fn effective_not_before_ms(&self) -> u64 {
        self.not_before_ms.unwrap_or(u64::MAX)
    }

    /// Diagnostic recorded for the wait. A legacy note that omitted one
    /// still surfaces the historical placeholder.
    #[must_use]
    pub fn diagnostic_text(&self) -> &str {
        self.diagnostic.as_deref().unwrap_or("a throttled log read")
    }

    /// The one-line history note: what waits, and until when. The full
    /// record lives in the entry's decision.
    #[must_use]
    pub fn history_note(&self) -> String {
        let until = match self.not_before_ms {
            Some(ms) => format!("retries at {ms} ms"),
            None => "retries when the throttle lifts".to_owned(),
        };
        format!(
            "auto-fix waiting: log read for job {} throttled (attempt {}); {until}",
            self.job_id, self.attempt
        )
    }
}

/// Every no-edit repair recorded for `pr_number`, oldest first. A typed
/// decision is authoritative; an entry written before it is read from its JSON
/// note.
///
/// # Errors
///
/// A [`PR_AUTO_FIX_NO_EDIT_RERUN_EVENT`] entry of any pull request is
/// unreadable, so what it recorded is unknown.
pub fn pr_auto_fix_no_edit_reruns(
    history: &[TaskHistoryEntry],
    pr_number: &str,
) -> Result<Vec<PrAutoFixNoEditRerun>, PrLedgerError> {
    let mut reruns = Vec::new();
    for entry in history {
        reruns.extend(
            PrAutoFixNoEditRerun::from_ledger_entry(entry)?
                .filter(|record| record.pr_number == pr_number),
        );
    }
    Ok(reruns)
}

/// Every attempt recorded for `pr_number`, oldest first. A typed decision is
/// authoritative; an entry written before it is read from its JSON note.
///
/// # Errors
///
/// A [`PR_AUTO_FIX_ADMITTED_EVENT`] entry of any pull request is unreadable:
/// dropping it would refund the budget it may have spent.
pub fn pr_auto_fix_attempts(
    history: &[TaskHistoryEntry],
    pr_number: &str,
) -> Result<Vec<PrAutoFixAttempt>, PrLedgerError> {
    let mut attempts = Vec::new();
    for entry in history {
        attempts.extend(
            PrAutoFixAttempt::from_ledger_entry(entry)?
                .filter(|attempt| attempt.pr_number == pr_number),
        );
    }
    Ok(attempts)
}

/// Every repaired head published for `pr_number`, oldest first.
///
/// # Errors
///
/// A [`PR_AUTO_FIX_PUSHED_EVENT`] entry of any pull request is unreadable, so
/// the published head it recorded is unknown.
pub fn pr_auto_fix_pushes(
    history: &[TaskHistoryEntry],
    pr_number: &str,
) -> Result<Vec<PrAutoFixPush>, PrLedgerError> {
    let mut pushes: Vec<PrAutoFixPush> = ledger_notes(history, PR_AUTO_FIX_PUSHED_EVENT)?;
    pushes.retain(|push| push.pr_number == pr_number);
    Ok(pushes)
}

/// `published` and every repaired head it reached on `pr_number`, oldest first:
/// each one recorded by the host, under a run `in_lineage` accepts, and taken
/// only from the head before it. A push another writer or run recorded, or one
/// that does not continue the chain when it is read, is not followed.
///
/// # Errors
///
/// A host-written [`PR_AUTO_FIX_PUSHED_EVENT`] entry of any pull request is
/// unreadable: the chain may continue through it.
pub fn pr_auto_fix_head_chain(
    history: &[TaskHistoryEntry],
    pr_number: &str,
    published: &str,
    in_lineage: impl Fn(&str) -> bool,
) -> Result<Vec<String>, PrLedgerError> {
    let mut head = published.to_string();
    let mut chain = vec![head.clone()];
    for entry in history
        .iter()
        .filter(|entry| entry.by == "system" && entry.event == PR_AUTO_FIX_PUSHED_EVENT)
    {
        let push: PrAutoFixPush = read_pr_ledger_note(entry)?;
        if push.pr_number == pr_number && in_lineage(&push.run_id) && push.from_head_sha == head {
            head = push.to_head_sha;
            chain.push(head.clone());
        }
    }
    Ok(chain)
}

/// Every out-of-run auto-fix recorded for `pr_number`, oldest first, as
/// [`PrAutoFixOutOfRunStart::from_entry`] reads them.
///
/// # Errors
///
/// A [`PR_AUTO_FIX_OUT_OF_RUN_EVENT`] entry of any pull request is
/// unreadable: dropping it would refund the start it may have spent.
pub fn pr_auto_fix_out_of_run_starts(
    history: &[TaskHistoryEntry],
    pr_number: &str,
) -> Result<Vec<PrAutoFixOutOfRunStart>, PrLedgerError> {
    let mut starts = Vec::new();
    for entry in history {
        let start = PrAutoFixOutOfRunStart::from_entry(entry).map_err(|error| {
            let (event, at) = (entry.event.clone(), entry.at);
            match error {
                PrAutoFixOutOfRunStartError::MismatchedDecision => {
                    PrLedgerError::MismatchedDecision { event, at }
                }
                PrAutoFixOutOfRunStartError::MissingNote => {
                    PrLedgerError::MissingNote { event, at }
                }
                PrAutoFixOutOfRunStartError::Note(error) => PrLedgerError::MalformedNote {
                    event,
                    at,
                    reason: error.to_string(),
                },
            }
        })?;
        starts.extend(start.filter(|start| start.pr_number == pr_number));
    }
    Ok(starts)
}

fn ledger_notes<T: serde::de::DeserializeOwned>(
    history: &[TaskHistoryEntry],
    event: &str,
) -> Result<Vec<T>, PrLedgerError> {
    history
        .iter()
        .filter(|entry| entry.event == event)
        .map(read_pr_ledger_note)
        .collect()
}

/// Decide `claim` against the attempts already recorded for its pull request.
///
/// A head and blocker are repaired at most once: a later poll, restart or
/// run that meets them again is a duplicate. The one exception is the run
/// that holds a conflict repair on that head, whose post-recovery retry
/// re-enters the watcher before anything is published. Otherwise a new
/// attempt is admitted while the budget lasts.
pub fn decide_pr_auto_fix(
    attempts: &[PrAutoFixAttempt],
    claim: &PrAutoFixClaim<'_>,
    budget: u32,
    crew: &str,
    crew_source: &str,
) -> PrAutoFixDecision {
    decide_pr_auto_fix_settled(attempts, claim, budget, crew, crew_source, &|_| false)
}

/// [`decide_pr_auto_fix`], where an attempt of another run that `settled`
/// reports as ended no longer makes its head and blocker a duplicate.
///
/// A repair that published no new head, or whose head still fails, ends with
/// its run; the pull request's unspent budget stays usable on that unchanged
/// head by a later run. An attempt of a run that may still be live keeps
/// refusing, so two runs never repair one head at once.
pub fn decide_pr_auto_fix_settled(
    attempts: &[PrAutoFixAttempt],
    claim: &PrAutoFixClaim<'_>,
    budget: u32,
    crew: &str,
    crew_source: &str,
    settled: &dyn Fn(&PrAutoFixAttempt) -> bool,
) -> PrAutoFixDecision {
    if let Some(previous) = attempts.iter().rev().find(|attempt| {
        attempt.head_sha == claim.head_sha
            && attempt.blocker == claim.blocker
            && (attempt.run_id == claim.run_id || !settled(attempt))
    }) {
        if claim.blocker == PrAutoFixBlocker::Conflict && previous.run_id == claim.run_id {
            return PrAutoFixDecision::Continue(previous.clone());
        }
        return PrAutoFixDecision::Duplicate(previous.clone());
    }
    let spent = u32::try_from(attempts.len()).unwrap_or(u32::MAX);
    if spent >= budget {
        return PrAutoFixDecision::Exhausted(attempts.to_vec());
    }
    PrAutoFixDecision::Admit(PrAutoFixAttempt {
        pr_number: claim.pr_number.to_string(),
        head_sha: claim.head_sha.to_string(),
        blocker: claim.blocker,
        attempt: spent + 1,
        budget,
        run_id: claim.run_id.to_string(),
        crew: crew.to_string(),
        crew_source: crew_source.to_string(),
    })
}

fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// `text` cut to at most `max` characters, ending in `...` when cut.
fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max.saturating_sub(3)).collect();
    format!("{kept}...")
}

/// Whether a step failure is the watcher's handoff of an admitted check
/// repair: the marker, then the pull request it names. Wrappers may prefix
/// the message, so the marker need not lead it. Only the authoritative
/// failure text counts: a generic CLI exit's stderr tail is provider output
/// and may quote the marker without the watcher having admitted anything.
pub fn is_pr_auto_fix_check_repair(message: &str) -> bool {
    let authoritative = crate::workflow::failure_classification_text(message);
    authoritative
        .match_indices(PR_AUTO_FIX_CHECK_REPAIR_MARKER)
        .any(|(at, marker)| authoritative[at + marker.len()..].starts_with(": pull request #"))
}

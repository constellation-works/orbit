//! Typed task history evidence for candidate-check landing requeues, kept claim
//! candidates, and actual candidate resumes.
//!
//! Existing prose notes remain unchanged for people and older readers. Consumers
//! read the typed [`TaskDecision`] payloads directly without note parsing:
//!
//! - [`TaskDecision::LandingRepairRequeued`] on `landing_repair_requeued`
//! - [`TaskDecision::LandingRepairExhausted`] on `landing_repair_exhausted`
//! - [`TaskDecision::ClaimCandidateKept`] on `claim_candidate_kept`
//! - [`TaskDecision::CandidateResume`] on `candidate_resume`
//!
//! Pre-change history entries have `decision: None` and remain readable without
//! inventing identifiers or fabricating links from prose notes.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::TaskDecision;
use crate::task::{
    CANDIDATE_DISCARDED_EVENT, CANDIDATE_RESUME_EVENT, CLAIM_CANDIDATE_KEPT_EVENT, TaskHistoryEntry,
};
use crate::workflow::handoff::{LANDING_REPAIR_EXHAUSTED_EVENT, LANDING_REPAIR_REQUEUED_EVENT};

/// Maximum character count retained for a bounded check-failure cause on typed
/// landing-repair history decisions (matches `OwnerLandingRefusal`'s 4,096-char
/// human reason bound).
pub const MAX_LANDING_REPAIR_CAUSE_CHARS: usize = 4096;

/// Structured evidence for a candidate-check landing stop recorded on
/// `landing_repair_requeued` ([`TaskDecision::LandingRepairRequeued`]) or
/// `landing_repair_exhausted` ([`TaskDecision::LandingRepairExhausted`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LandingRepairEvidence {
    /// The accepted handoff whose landing stopped on a candidate-caused check.
    pub handoff_id: String,
    /// The execution claim that delivered the failing candidate.
    pub claim_id: String,
    /// The machine that executed the stopped claim.
    pub machine_id: String,
    /// The head commit SHA evaluated by the failed check, when observed.
    pub failed_head_sha: String,
    /// The original candidate retained for replay, when distinct from the checked head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserved_head_sha: Option<String>,
    /// The candidate's source branch.
    pub branch: String,
    /// The leaf run that produced the failed candidate, when known.
    /// Absent when the claim carried no bound producing run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producing_run_id: Option<String>,
    /// The pull request number for the failed candidate, when delivered via PR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<String>,
    /// Bounded, redacted check-failure cause (never raw logs or diagnostic JSON).
    pub cause: String,
    /// 1-based landing repair stop number within the current budget window.
    pub attempt: u32,
    /// Configured landing repair budget when this stop was recorded.
    pub budget: u32,
}

impl LandingRepairEvidence {
    /// Read typed requeue evidence from a `landing_repair_requeued` entry.
    /// Returns `None` for any other event or a pre-change decisionless entry.
    #[must_use]
    pub fn requeued_from_entry(entry: &TaskHistoryEntry) -> Option<&Self> {
        if entry.event != LANDING_REPAIR_REQUEUED_EVENT {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::LandingRepairRequeued(evidence)) => Some(evidence),
            _ => None,
        }
    }

    /// Read typed budget-exhaustion evidence from a `landing_repair_exhausted` entry.
    /// Returns `None` for any other event or a pre-change decisionless entry.
    #[must_use]
    pub fn exhausted_from_entry(entry: &TaskHistoryEntry) -> Option<&Self> {
        if entry.event != LANDING_REPAIR_EXHAUSTED_EVENT {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::LandingRepairExhausted(evidence)) => Some(evidence),
            _ => None,
        }
    }
}

/// Structured candidate identity recorded on `claim_candidate_kept`
/// ([`TaskDecision::ClaimCandidateKept`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClaimCandidateKept {
    /// The claim whose settlement kept this candidate.
    pub claim_id: String,
    /// The machine that executed the claim.
    pub machine_id: String,
    /// The kept candidate head commit SHA.
    pub head_sha: String,
    /// The candidate's source branch.
    pub branch: String,
    /// The run that produced this candidate, when known. Absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run_id: Option<String>,
    /// The stopped handoff ID when kept from a candidate-check landing stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_id: Option<String>,
    /// The pull request opened for this candidate, when one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<String>,
    /// The first step the leaf did not complete, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step_id: Option<String>,
    /// Whether the candidate branch reached `origin`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub published: bool,
    /// The durable ref on `origin`, when carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_ref: Option<String>,
    /// Bounded, redacted landing-stop cause when kept from a candidate-check
    /// landing stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing_stop: Option<String>,
}

impl ClaimCandidateKept {
    /// Read typed kept-candidate evidence from a `claim_candidate_kept` entry.
    /// Returns `None` for any other event or a pre-change decisionless entry.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<&Self> {
        if entry.event != CLAIM_CANDIDATE_KEPT_EVENT {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::ClaimCandidateKept(kept)) => Some(kept),
            _ => None,
        }
    }
}

/// Outcome recorded on a `candidate_resume` history event.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CandidateResumeOutcome {
    /// No candidate was resumed; the run implements fresh.
    Fresh,
    /// A completed owner-local candidate applied cleanly without re-implementing.
    ResumedCarried,
    /// A held candidate applied cleanly after its named evidence arrived.
    ResumedHeld,
    /// A candidate was applied and handed to the implementer for repair or continuation.
    ResumedRepaired,
}

/// Repair trigger recorded when [`CandidateResumeOutcome::ResumedRepaired`] applies.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CandidateResumeTrigger {
    /// The candidate conflicted with the current base.
    Conflict,
    /// The prior run stopped before commit.
    Implementation,
    /// The owner's landing stopped this candidate on a base or required-check failure.
    Landing,
    /// Review findings or an interrupted review requested repair.
    Review,
    /// A claimed leaf continues a committed candidate.
    Continuation,
    /// A trigger string not recognized by this build.
    #[serde(other)]
    Unknown,
}

impl CandidateResumeTrigger {
    /// Parse a wire trigger label from `candidate_resume` repair output.
    #[must_use]
    pub fn from_wire(raw: &str) -> Self {
        match raw.trim() {
            "conflict" => Self::Conflict,
            "implementation" => Self::Implementation,
            "landing" => Self::Landing,
            "review" => Self::Review,
            "continuation" => Self::Continuation,
            _ => Self::Unknown,
        }
    }
}

/// Structured evidence recorded on a `candidate_resume` history event
/// ([`TaskDecision::CandidateResume`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CandidateResumeDecision {
    /// Whether the candidate was actually resumed or the run fell back to fresh.
    pub outcome: CandidateResumeOutcome,
    /// The run that performed this resume check or repair, when a run executed it.
    /// Absent when claim admission refused the offer before any leaf run started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// The machine executing `run_id` (or the admitted claim's machine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    /// The execution claim performing this resume (or refused at admission).
    /// Absent for owner-local runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_id: Option<String>,
    /// Repair trigger when `outcome == CandidateResumeOutcome::ResumedRepaired`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_trigger: Option<CandidateResumeTrigger>,
    /// Stable reason code when `outcome == CandidateResumeOutcome::Fresh`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_reason_code: Option<String>,
    /// The preserved candidate head commit SHA that was evaluated or resumed.
    pub source_head_sha: String,
    /// The preserved candidate branch, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_branch: Option<String>,
    /// The run that produced the preserved candidate, when known.
    /// Absent when the producer was missing or unknown (never a placeholder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run_id: Option<String>,
    /// The claim that preserved the candidate, when it came from a claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_claim_id: Option<String>,
    /// The machine that executed the source claim, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_machine_id: Option<String>,
    /// The stopped handoff ID when resuming a candidate kept by a landing stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_handoff_id: Option<String>,
    /// True when the evaluated or resumed candidate carried a landing-stop cause.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub landing_repair: bool,
}

impl CandidateResumeDecision {
    /// Read typed resume evidence from a `candidate_resume` entry.
    /// Returns `None` for any other event or a pre-change decisionless entry.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<&Self> {
        if entry.event != CANDIDATE_RESUME_EVENT {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::CandidateResume(decision)) => Some(decision),
            _ => None,
        }
    }
}

/// Correlation state of one typed candidate-check landing requeue attempt.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LandingRepairLinkStatus {
    /// Requeued to backlog, with no proven repair resume yet.
    Queued,
    /// Candidate was discarded or retired before a proven repair resume.
    Discarded,
    /// A repair run resumed the kept head, but the requeue had no known
    /// producing run, so a producing-run-to-repair-run link is incomplete.
    IncompleteMissingProducer,
    /// Both the producing run and the actual resumed repair run are proven and
    /// associated on the same failed head / handoff / claim.
    Linked,
}

/// One candidate-check landing requeue correlated with its proven repair resume
/// from typed task history entries alone (no note parsing).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LandingRepairLink {
    /// Correlation status for this requeue attempt.
    pub status: LandingRepairLinkStatus,
    /// Timestamp of the `landing_repair_requeued` event.
    pub requeued_at: DateTime<Utc>,
    /// Typed evidence recorded on the `landing_repair_requeued` event.
    pub requeue: LandingRepairEvidence,
    /// Timestamp of the proven `candidate_resume` repair event, when resumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_at: Option<DateTime<Utc>>,
    /// The actual repair run that resumed this candidate, when proven.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_run_id: Option<String>,
    /// The machine executing `repair_run_id`, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_machine_id: Option<String>,
    /// The claim executing `repair_run_id`, when resumed on a claimed leaf.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_claim_id: Option<String>,
    /// The repair trigger recorded when `repair_run_id` resumed the candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_trigger: Option<CandidateResumeTrigger>,
}

impl LandingRepairLink {
    /// Whether this requeue has a complete, proven producing-run-to-repair-run link.
    #[must_use]
    pub fn is_complete_link(&self) -> bool {
        self.status == LandingRepairLinkStatus::Linked
            && self.requeue.producing_run_id.is_some()
            && self.repair_run_id.is_some()
    }
}

/// Bound `cause` to [`MAX_LANDING_REPAIR_CAUSE_CHARS`] characters on clean
/// UTF-8 boundaries. Callers must redact secrets before storing the text.
#[must_use]
pub fn bounded_landing_repair_cause(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= MAX_LANDING_REPAIR_CAUSE_CHARS {
        return trimmed.to_string();
    }
    const ELLIPSIS: &str = "…";
    let keep = MAX_LANDING_REPAIR_CAUSE_CHARS.saturating_sub(ELLIPSIS.chars().count());
    let head = keep / 2;
    let tail = keep - head;
    let start: String = trimmed.chars().take(head).collect();
    let end_chars: Vec<char> = trimmed.chars().rev().take(tail).collect();
    let end: String = end_chars.into_iter().rev().collect();
    format!("{start}{ELLIPSIS}{end}")
}

/// Correlate typed `landing_repair_requeued` entries with their proven
/// `candidate_resume` repair entries in chronological order.
///
/// Only typed [`TaskDecision::LandingRepairRequeued`] and
/// [`TaskDecision::CandidateResume`] entries participate; prose notes are never
/// parsed, unknown fields are never invented, and repeated attempts stay
/// separate. A queued repair alone, an unrelated next run, a discarded
/// candidate, or a missing producer never yields a complete link.
#[must_use]
pub fn correlate_landing_repairs(history: &[TaskHistoryEntry]) -> Vec<LandingRepairLink> {
    let mut links = Vec::new();
    for (index, entry) in history.iter().enumerate() {
        let Some(requeue) = LandingRepairEvidence::requeued_from_entry(entry) else {
            continue;
        };
        let mut status = LandingRepairLinkStatus::Queued;
        let mut resumed_at = None;
        let mut repair_run_id = None;
        let mut repair_machine_id = None;
        let mut repair_claim_id = None;
        let mut repair_trigger = None;

        for later in &history[index + 1..] {
            if later.event == LANDING_REPAIR_REQUEUED_EVENT
                || later.event == LANDING_REPAIR_EXHAUSTED_EVENT
            {
                break;
            }
            if later.event == CANDIDATE_DISCARDED_EVENT {
                status = LandingRepairLinkStatus::Discarded;
                break;
            }
            let Some(resume) = CandidateResumeDecision::from_entry(later) else {
                continue;
            };
            if !resume_matches_requeue(resume, requeue) {
                continue;
            }
            match resume.outcome {
                CandidateResumeOutcome::Fresh => {
                    if matches!(
                        resume.fresh_reason_code.as_deref(),
                        Some("candidate_discarded" | "discarded" | "spec_changed")
                    ) {
                        status = LandingRepairLinkStatus::Discarded;
                        break;
                    }
                }
                CandidateResumeOutcome::ResumedRepaired => {
                    let Some(run_id) = resume
                        .run_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                    else {
                        continue;
                    };
                    if !resume.landing_repair
                        && resume.repair_trigger != Some(CandidateResumeTrigger::Landing)
                        && resume.source_handoff_id.as_deref() != Some(requeue.handoff_id.as_str())
                    {
                        continue;
                    }
                    resumed_at = Some(later.at);
                    repair_run_id = Some(run_id.to_string());
                    repair_machine_id.clone_from(&resume.machine_id);
                    repair_claim_id.clone_from(&resume.claim_id);
                    repair_trigger = resume.repair_trigger;
                    status = if requeue.producing_run_id.is_some() {
                        LandingRepairLinkStatus::Linked
                    } else {
                        LandingRepairLinkStatus::IncompleteMissingProducer
                    };
                    break;
                }
                CandidateResumeOutcome::ResumedCarried | CandidateResumeOutcome::ResumedHeld => {}
            }
        }

        links.push(LandingRepairLink {
            status,
            requeued_at: entry.at,
            requeue: requeue.clone(),
            resumed_at,
            repair_run_id,
            repair_machine_id,
            repair_claim_id,
            repair_trigger,
        });
    }
    links
}

fn resume_matches_requeue(
    resume: &CandidateResumeDecision,
    requeue: &LandingRepairEvidence,
) -> bool {
    if resume.source_head_sha
        != requeue
            .preserved_head_sha
            .as_deref()
            .unwrap_or(&requeue.failed_head_sha)
    {
        return false;
    }
    if let Some(handoff_id) = resume.source_handoff_id.as_deref()
        && handoff_id != requeue.handoff_id
    {
        return false;
    }
    if let Some(claim_id) = resume.source_claim_id.as_deref()
        && claim_id != requeue.claim_id
    {
        return false;
    }
    if resume.source_run_id != requeue.producing_run_id {
        return false;
    }
    true
}

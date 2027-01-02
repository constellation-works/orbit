//! Why a task entered `blocked`: the pure classification of one history
//! entry, and the footprint anchor a base conflict names.
//!
//! `task` owns it so its blocked-recovery readout classifies a block without
//! reaching `codebase`, which sits above `task`. `codebase` reads the failed
//! claim settlements the classifier is given (from `distributed`) and keeps
//! the persisted representation of [`BlockCause`].

use chrono::{DateTime, Utc};
use orbit_common::fs::selector::Selector;
use orbit_store::contract::{ClaimFailedNote, ClaimSettlementEvidence};
use orbit_types::identity::{all_agent_families, is_program_actor, is_unattributed_actor};
use orbit_types::task::{
    RecordedEscalation, RecordedFinalRecovery, TaskDecision, TaskHistoryEntry, TaskStatus,
    paired_final_recovery_entry,
};
use orbit_types::workflow::{
    BUBBLEWRAP_NAMESPACE_REFUSALS, ClaimFailureClass, FORGE_UNAVAILABLE_EXPIRED_EVENT,
    FailureHandoffHistoryNote, FailureHandoffStep, ProviderFailureClass, RecoveryFault,
};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

use crate::app::task::SYSTEM_ACTOR_LABEL;

const FINAL_RECOVERY_ESCALATED_EVENT: &str = "final_recovery_escalated";

/// Status events that put a task in `blocked` because a run judged the work:
/// the failure is attributed to the task's footprint unless its text names an
/// infrastructure cause. A before-PR review gate's escalation judged the
/// candidate too.
const RUN_BLOCK_EVENTS: &[&str] = &[
    "workflow_run_failed",
    "task_blocked_by_agent",
    FINAL_RECOVERY_ESCALATED_EVENT,
    "review_gate_escalation",
];

const RUN_INTERRUPTED_EVENT: &str = "workflow_run_interrupted";

/// A claimed leaf's failure settlement, recorded on its owner.
const CLAIM_FAILED_EVENT: &str = "claim_failed";

/// The failure handoff of a run whose candidate could not be carried onto
/// its moved base, with the conflicting paths it recorded.
const CONFLICT_BLOCKED_EVENT: &str = "pr_conflict_blocked";

/// A run's failure handoff; a base conflict when the step that failed was
/// `sync_base`, a failure of the work otherwise.
const FAILURE_HANDOFF_EVENT: &str = "pr_failure_handoff";

/// Required validation could not find a tool: the host, not the candidate.
const VALIDATION_ENVIRONMENT_EVENT: &str = "validation_environment_blocked";

/// Status writes an operator, agent session or automation made by hand.
const MANUAL_BLOCK_EVENTS: &[&str] = &["status_changed", "claim_revoked", "forced"];

/// How far a claim settlement's time may stand from the `claim_failed` entry
/// it explains: both are stamped in the same owner commit.
const SETTLEMENT_MATCH_SECONDS: i64 = 300;

/// A footprint entry: a workspace-relative path and whether it names a
/// directory (`dir:` selector) rather than a file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Anchor {
    pub(crate) path: String,
    pub(crate) dir: bool,
}

impl Anchor {
    /// Parse a context selector (`file:`, `dir:`, `symbol:`) or a bare
    /// reservation path. Module and command selectors carry no path.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        let selector = if raw.contains(':') && !raw.starts_with('/') {
            Selector::from_str(raw).ok()
        } else {
            None
        };
        let (path, dir) = match selector {
            Some(Selector::Dir { path }) => (path, true),
            Some(Selector::File { path } | Selector::Symbol { path, .. }) => (path, false),
            Some(Selector::Module { .. } | Selector::Command { .. }) => return None,
            None => (raw.to_string(), false),
        };
        let path = path
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_string();
        if path.is_empty() || path == "." {
            return None;
        }
        Some(Self { path, dir })
    }
}

/// Why a task entered `blocked`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BlockCause {
    /// An infrastructure failure the run failure classification names; never
    /// counted against the task's files.
    Infra(&'static str),
    /// A run failed or escalated on the work itself: counted against the
    /// task's footprint.
    Run,
    /// The candidate could not be carried onto a base that moved under it:
    /// counted only against the conflicting paths it recorded.
    BaseConflict(Vec<Anchor>),
    /// A status write made by hand, by the named [actor kind](actor_kind).
    Manual(&'static str),
    /// Not a failure: a review evidence hold or an operator's cancel.
    NotFailure,
    /// Nothing identifies the cause; reported in its own bucket.
    Unclassified,
}

/// What a claimed leaf's failure settlement recorded: from its owner's
/// `claim_failed` note, or for an entry older than that note, from the
/// claim's settlement record.
#[derive(Debug, Clone)]
pub(crate) struct SettledFailure {
    /// Set when the settlement was matched by time rather than read off the
    /// entry; the entry it explains is the nearest.
    settled_at: Option<DateTime<Utc>>,
    evidence: String,
    failure_class: Option<ClaimFailureClass>,
    leaf_run: bool,
    reason: String,
}

impl SettledFailure {
    /// A failed claim's settlement as its settlement record reads, settled at
    /// `settled_at`; matched to the `claim_failed` entry nearest in time.
    pub(crate) fn from_settlement_record(
        settled_at: DateTime<Utc>,
        evidence: String,
        failure_class: Option<ClaimFailureClass>,
        leaf_run: bool,
        reason: String,
    ) -> Self {
        Self {
            settled_at: Some(settled_at),
            evidence,
            failure_class,
            leaf_run,
            reason,
        }
    }
}

/// A history entry only a job run writes: worktree setup moving the task to
/// `in-progress`, or a run outcome naming its run.
pub(crate) fn entry_marks_run(entry: &TaskHistoryEntry) -> bool {
    entry.event == "started"
        || entry.to_status == Some(TaskStatus::InProgress)
        || entry.note.as_deref().is_some_and(names_run)
}

/// Whether a note names the run that wrote it: `run_id=<id>` as a run
/// failure writes it, or `run=<id>` as a run's failure handoff does. A field
/// that merely ends in `run`, such as `source_run=`, does not count.
fn names_run(note: &str) -> bool {
    ["run_id=", "run="].iter().any(|key| {
        note.match_indices(key).any(|(start, _)| {
            !note[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        })
    })
}

/// The settlement behind a `claim_failed` entry: the note it carries, else
/// the task's failed claim settled nearest to it.
fn settled_failure(
    entry: &TaskHistoryEntry,
    settlements: &[SettledFailure],
) -> Option<SettledFailure> {
    if let Some(note) = entry.note.as_deref().and_then(ClaimFailedNote::parse) {
        return Some(SettledFailure {
            settled_at: None,
            evidence: note.evidence.as_str().to_string(),
            failure_class: note.failure_class,
            leaf_run: note.run_id.is_some(),
            reason: note.reason,
        });
    }
    settlements
        .iter()
        .filter_map(|settlement| {
            let distance = (settlement.settled_at? - entry.at).num_seconds().abs();
            (distance <= SETTLEMENT_MATCH_SECONDS).then_some((distance, settlement))
        })
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, settlement)| settlement.clone())
}

/// The kind of actor a history entry's `by` label names: an agent family, an
/// Orbit automation (`system`, `system:*`, `program:*`), an unattributed write
/// (`unknown`, `unidentified`, `anonymous`), or else a person (`human:<user>`,
/// `operator`, an `ORBIT_ACTOR` label, or the machine of an operator's claim
/// recovery).
pub(crate) fn actor_kind(by: &str) -> &'static str {
    let by = by.trim();
    if all_agent_families().contains(&by) {
        "agent"
    } else if by == "system" || by.starts_with("system:") || is_program_actor(by) {
        "system"
    } else if by.is_empty() || is_unattributed_actor(by) {
        "unknown"
    } else {
        "operator"
    }
}

/// Whether `entry` is a final-recovery escalation: the status transition
/// event or the typed `final_recovery_decided` escalation recorded by Orbit.
pub(super) fn is_escalation(entry: &TaskHistoryEntry) -> bool {
    entry.event == FINAL_RECOVERY_ESCALATED_EVENT
        || (entry.by == SYSTEM_ACTOR_LABEL
            && matches!(
                entry.decision,
                Some(TaskDecision::FinalRecovery {
                    outcome: RecordedFinalRecovery::Escalated { .. },
                    ..
                })
            ))
}

/// The typed final-recovery escalation that `entry` explains: its own
/// decision, or the paired `final_recovery_decided` entry for the same run.
/// Returns the run id, optional [`RecordedEscalation`] (`None` for records
/// written before escalations were typed), and the recorded [`RecoveryFault`].
pub(super) fn paired_escalation_decision<'a>(
    entry: &'a TaskHistoryEntry,
    history: &'a [TaskHistoryEntry],
) -> Option<(&'a str, Option<&'a RecordedEscalation>, RecoveryFault)> {
    if !is_escalation(entry) {
        return None;
    }
    let decided = match &entry.decision {
        Some(TaskDecision::FinalRecovery { .. }) => entry,
        _ => paired_final_recovery_entry(entry, history, entry.transition_run_id()?)?,
    };
    match &decided.decision {
        Some(TaskDecision::FinalRecovery {
            run_id,
            outcome: RecordedFinalRecovery::Escalated { escalation, .. },
            fault,
            ..
        }) => Some((run_id, escalation.as_deref(), *fault)),
        _ => None,
    }
}

/// Classify one entry into `blocked` from its status event, its typed
/// fields, any paired final-recovery escalation decision, and, where no typed
/// field names the cause, its note. The note of a run failure carries the
/// run's `error_code` and error text, which the run failure classification
/// reads; a final-recovery escalation stores its full diagnosis on the paired
/// `final_recovery_decided` entry while its note holds only a one-line
/// summary. For an escalation, a recorded fault other than `unknown` decides
/// the cause before the diagnosis or note is scanned for infrastructure
/// phrases: `infrastructure` uses those texts only to name a specific cause
/// (else `environment`), `unknown` scans them for one (else `run`), and an
/// escalation with no paired decision falls back to its note.
pub(crate) fn classify_block(
    entry: &TaskHistoryEntry,
    history: &[TaskHistoryEntry],
    settlements: &[SettledFailure],
) -> BlockCause {
    let event = entry.event.as_str();
    let text = entry.note.as_deref().unwrap_or("");
    match event {
        CLAIM_FAILED_EVENT => {
            return match settled_failure(entry, settlements) {
                Some(settled) => claim_cause(&settled),
                None => BlockCause::Unclassified,
            };
        }
        CONFLICT_BLOCKED_EVENT | FAILURE_HANDOFF_EVENT => {
            let conflict = FailureHandoffHistoryNote::decode(entry.note.as_deref());
            if event == CONFLICT_BLOCKED_EVENT
                || matches!(conflict.failed_step, Some(FailureHandoffStep::SyncBase))
            {
                let mut anchors: Vec<_> = conflict
                    .conflicting_paths
                    .iter()
                    .filter_map(|path| Anchor::parse(path))
                    .collect();
                anchors.sort();
                anchors.dedup();
                return BlockCause::BaseConflict(anchors);
            }
        }
        VALIDATION_ENVIRONMENT_EVENT => return BlockCause::Infra("environment"),
        FORGE_UNAVAILABLE_EXPIRED_EVENT => return BlockCause::Infra("forge_unavailable"),
        _ if MANUAL_BLOCK_EVENTS.contains(&event) => {
            return BlockCause::Manual(actor_kind(&entry.by));
        }
        _ => {}
    }
    if let Some((_, escalation, fault)) = paired_escalation_decision(entry, history) {
        let diagnosis_cause = || {
            escalation
                .and_then(|escalation| infra_cause(&escalation.diagnosis))
                .or_else(|| infra_cause(text))
        };
        return match fault {
            RecoveryFault::Infrastructure => {
                BlockCause::Infra(diagnosis_cause().unwrap_or("environment"))
            }
            RecoveryFault::Unknown => diagnosis_cause().map_or(BlockCause::Run, BlockCause::Infra),
            RecoveryFault::Implementer
            | RecoveryFault::Specification
            | RecoveryFault::Review
            | RecoveryFault::Orbit
            | RecoveryFault::External => BlockCause::Run,
        };
    }
    if let Some(cause) = infra_cause(text) {
        return BlockCause::Infra(cause);
    }
    if event == RUN_INTERRUPTED_EVENT {
        return BlockCause::Infra("interrupted");
    }
    if RUN_BLOCK_EVENTS.contains(&event) || event == FAILURE_HANDOFF_EVENT || names_run(text) {
        return BlockCause::Run;
    }
    BlockCause::Unclassified
}

/// A claimed leaf's failure by its settlement's evidence class, then its
/// typed failure class. The reason's text only tells apart the
/// infrastructure causes a typed provider or environment class leaves open.
fn claim_cause(settled: &SettledFailure) -> BlockCause {
    let refine = |allowed: &[&'static str], fallback: &'static str| {
        infra_cause(&settled.reason)
            .filter(|cause| allowed.contains(cause))
            .unwrap_or(fallback)
    };
    let provider = || {
        BlockCause::Infra(refine(
            &["auth", "sandbox", "provider_limit"],
            "provider_unavailable",
        ))
    };
    match ClaimSettlementEvidence::parse(&settled.evidence) {
        Some(ClaimSettlementEvidence::EvidenceHold) => return BlockCause::NotFailure,
        Some(ClaimSettlementEvidence::ProviderUnavailable) => return provider(),
        Some(ClaimSettlementEvidence::ForgeUnavailable) => {
            return BlockCause::Infra("forge_unavailable");
        }
        Some(ClaimSettlementEvidence::BaselineRed) => return BlockCause::Infra("baseline_red"),
        Some(ClaimSettlementEvidence::FinalRecovery) => return BlockCause::Run,
        Some(ClaimSettlementEvidence::Failure | ClaimSettlementEvidence::Summary) | None => {}
    }
    match settled.failure_class {
        Some(ClaimFailureClass::Candidate | ClaimFailureClass::TaskInput) => BlockCause::Run,
        Some(ClaimFailureClass::OperatorCancel) => BlockCause::NotFailure,
        Some(ClaimFailureClass::Provider) => provider(),
        Some(ClaimFailureClass::Environment) => {
            BlockCause::Infra(refine(&["auth", "sandbox", "disk"], "environment"))
        }
        Some(ClaimFailureClass::BaselineRed) => BlockCause::Infra("baseline_red"),
        Some(ClaimFailureClass::OwnerRoute) => BlockCause::Infra("owner_route"),
        Some(ClaimFailureClass::Transient) => BlockCause::Infra("transient"),
        Some(ClaimFailureClass::BaseConflict) => BlockCause::BaseConflict(Vec::new()),
        // An untyped settlement: the leaf's reason as a run failure's note
        // would read, when a leaf ran; one that never launched says nothing
        // about the work.
        None => match infra_cause(&settled.reason) {
            Some(cause) => BlockCause::Infra(cause),
            None if settled.leaf_run => BlockCause::Run,
            None => BlockCause::Unclassified,
        },
    }
}

fn infra_cause(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    // A component or test name is not evidence of a failed infrastructure
    // operation. Match concrete diagnostics, outside identifier tokens.
    let any = |needles: &[&str]| {
        needles.iter().any(|needle| {
            let needle = needle.to_ascii_lowercase();
            lower.match_indices(&needle).any(|(start, matched)| {
                let identifier = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
                !lower[..start].chars().next_back().is_some_and(identifier)
                    && !lower[start + matched.len()..]
                        .chars()
                        .next()
                        .is_some_and(identifier)
            })
        })
    };
    if any(BUBBLEWRAP_NAMESPACE_REFUSALS)
        || any(&[
            "sandbox_apply: Operation not permitted",
            "sandbox-exec cannot apply a profile",
            "trusted sandbox-exec not available at",
            "Bubblewrap capability probe failed",
            "trusted Bubblewrap not available at",
            "bwrap: Creating new namespace failed:",
            "Orbit linux-bwrap policy denied the attempted write",
            "macOS sandbox hid the stored credential",
        ])
    {
        return Some("sandbox");
    }
    if any(&[
        "oauth session expired",
        "authentication failed",
        "provider authentication failure",
        "failed to authenticate",
        "authentication required",
        "not authenticated",
        "no authentication information found",
        "401 unauthorized",
        "http 401",
        "oauth token revoked",
        "invalid api key",
        "api key not valid",
        "login required",
        "please log in",
        "please login",
        "token expired",
        "expired token",
        "invalid token",
        "token has expired",
        "not logged in",
        "real login failure",
        "provider_unavailable/auth",
    ]) {
        return Some("auth");
    }
    if any(&["no space left", "enospc", "disk full", "disk quota"]) {
        return Some("disk");
    }
    let error_code = text
        .split_once("error_code=")
        .map(|(_, rest)| rest.split([',', ' ']).next().unwrap_or(""))
        .filter(|code| !code.is_empty() && *code != "-");
    match ProviderFailureClass::of(error_code, Some(text)) {
        // Terse provider responses need the typed infrastructure evidence:
        // these tokens alone also occur as symbols in repository failures.
        Some(ProviderFailureClass::Unavailable)
            if any(&[
                "unauthorized",
                "unauthenticated",
                "authentication_error",
                "invalid_api_key",
            ]) =>
        {
            Some("auth")
        }
        Some(ProviderFailureClass::Limit | ProviderFailureClass::Capacity) => {
            Some("provider_limit")
        }
        Some(ProviderFailureClass::Unavailable | ProviderFailureClass::Refusal) => {
            Some("provider_unavailable")
        }
        None => None,
    }
}

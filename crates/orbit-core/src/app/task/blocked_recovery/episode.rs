//! Block episodes, their sources and recorded final-recovery decisions, and what the backstop does about each.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use orbit_engine::{WORKFLOW_RUN_FAILED_EVENT, WORKFLOW_RUN_INTERRUPTED_EVENT};
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{
    ArtifactManifestFileV2, DECISION_REQUESTED_EVENT, DECISION_WITHDRAWN_EVENT, RunFailureBlock,
    Task, TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus, missing_launcher_in,
};
use orbit_types::workflow::{DeliveryRefusal, RecoveryFault};

use super::backstop::note_field;
use super::{ATTRIBUTION_SLACK_MS, MAX_EPISODE_AGE_HOURS};
use crate::app::task::SYSTEM_ACTOR_LABEL;

/// Typed run-failure block data read from a blocking history entry, paired with
/// the run id it names.
pub(in crate::app::task) struct RunFailureBlockRead {
    pub run_id: Option<String>,
    pub failure: Option<RunFailureBlock>,
}

/// What put a task into its current block, for the blocks the backstop owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockSource {
    /// A delivery run failed, timed out or was cancelled.
    RunFailed,
    /// A run was reconciled `interrupted` (its worker died).
    RunInterrupted,
    /// A gate or auto run failed before or around its leaf.
    GateFailed,
    /// A claimed leaf's settlement reported failure to the owner.
    ClaimFailed,
}

impl BlockSource {
    pub(in crate::app::task) fn of(entry: &TaskHistoryEntry) -> Option<Self> {
        match entry.event.as_str() {
            WORKFLOW_RUN_FAILED_EVENT => {
                let failure = read_run_failure_block(entry).failure;
                Some(match failure.as_ref().map(|block| block.job_id.as_str()) {
                    Some("task_gate_pipeline" | "task_auto_pipeline") => Self::GateFailed,
                    _ => Self::RunFailed,
                })
            }
            WORKFLOW_RUN_INTERRUPTED_EVENT => Some(Self::RunInterrupted),
            "claim_failed" => Some(Self::ClaimFailed),
            _ => None,
        }
    }

    /// Stable name recorded in the run input.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RunFailed => "run_failed",
            Self::RunInterrupted => "run_interrupted",
            Self::GateFailed => "gate_failed",
            Self::ClaimFailed => "claim_failed",
        }
    }
}

/// The task's current block, when one of `BlockSource` wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockEpisode {
    /// The blocked task.
    pub task_id: String,
    /// What blocked it.
    pub source: BlockSource,
    /// When the blocking history entry was recorded; identifies the episode.
    pub blocked_at: DateTime<Utc>,
    /// The run that failed, when one is known.
    pub failed_run_id: Option<String>,
    /// The blocking entry's note.
    pub note: String,
}

impl BlockEpisode {
    /// The current episode of `task`, from its history.
    pub fn current(task: &Task, history: &[TaskHistoryEntry]) -> Option<Self> {
        if task.status != TaskStatus::Blocked {
            return None;
        }
        let entry = history
            .iter()
            .rev()
            .find(|entry| entry.to_status == Some(TaskStatus::Blocked))?;
        let source = BlockSource::of(entry)?;
        let note = entry.note.clone().unwrap_or_default();
        // [ORB-13987] Required validation lacked a tool: the host needs
        // fixing, not the task, so no recovery agent is spent on it.
        // [ORB-14269] An implementer-declared blocker is the same shape of
        // stop: another agent does not clear it. The marker is what a
        // `workflow_run_failed` fallback note still carries.
        // A claimed leaf records its failure diagnostic in the task's
        // execution summary; its `claim_failed` history entry may have no
        // status note. Check that durable evidence too, or the backstop would
        // spend a recovery agent immediately after the implementer stopped.
        let agent_blocker = orbit_types::workflow::is_task_blocked_by_agent(None, Some(&note))
            || (source == BlockSource::ClaimFailed
                && orbit_types::workflow::is_task_blocked_by_agent(
                    None,
                    Some(&task.execution_summary),
                ));
        let claim_note = orbit_store::contract::ClaimFailedNote::parse(&note);
        let operator_prerequisite = claim_note
            .as_ref()
            .and_then(|note| note.failure_class)
            .is_some_and(orbit_types::workflow::ClaimFailureClass::requires_operator_decision);
        let block = read_run_failure_block(entry);
        // [ORB-23967] A run held on owner sign-off blocks under its
        // `workflow_run_failed` event, but it waits for the operator's approval,
        // which no recovery agent can record. Its decision carries the typed code,
        // or the diagnostic token in the message when the code is missing,
        // mirroring the writer's `HeldFailure::of_local` check.
        let owner_signoff = orbit_types::workflow::is_owner_signoff_required(
            block
                .failure
                .as_ref()
                .and_then(|failure| failure.error_code.as_deref()),
            Some(&note),
        );
        // [ORB-43161] A run held on a refused source repair blocks the same
        // way: only the operator can choose explicit repair or discard.
        let source_repair = block
            .failure
            .as_ref()
            .and_then(|failure| failure.error_code.as_deref())
            .and_then(DeliveryRefusal::from_error_code)
            == Some(DeliveryRefusal::SourceRepairDecision);
        if orbit_types::workflow::is_validation_environment_failure(None, Some(&note))
            || operator_prerequisite
            || agent_blocker
            || owner_signoff
            || source_repair
        {
            return None;
        }
        let failed_run_id = match source {
            BlockSource::ClaimFailed => match claim_note {
                Some(parsed) => parsed.run_id,
                None => block.run_id,
            },
            BlockSource::RunFailed | BlockSource::GateFailed | BlockSource::RunInterrupted => {
                block.run_id
            }
        }
        .or_else(|| task.job_run_id.clone());
        Some(Self {
            task_id: task.id.clone(),
            source,
            blocked_at: entry.at,
            failed_run_id,
            note,
        })
    }

    /// The key one recovery run is admitted under.
    pub fn key(&self) -> String {
        format!(
            "{}@{}",
            self.task_id,
            self.blocked_at.to_rfc3339_opts(SecondsFormat::Nanos, true)
        )
    }
}

/// The last final-recovery decision recorded on a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalRecoveryRecord {
    /// When the decision was recorded.
    pub at: DateTime<Utc>,
    /// The run the decision belongs to.
    pub run_id: String,
    /// The decision kind the agent proposed.
    pub decision: String,
    /// What the applier did with it.
    pub outcome: String,
    /// Whose fault the failure was; `unknown` on an older decision.
    pub fault: RecoveryFault,
    /// The one line of evidence the fault rests on; empty on an older
    /// decision.
    pub fault_evidence: String,
    /// The model or provider that judged the fault, when Orbit observed one.
    pub fault_judged_by: Option<String>,
}

impl FinalRecoveryRecord {
    /// The newest decision recorded in a task's `history`.
    pub fn last(history: &[TaskHistoryEntry]) -> Option<Self> {
        Self::newest_since(history, DateTime::<Utc>::MIN_UTC)
    }

    /// The newest typed decision the applier recorded at or after `since`.
    pub(super) fn newest_since(history: &[TaskHistoryEntry], since: DateTime<Utc>) -> Option<Self> {
        history
            .iter()
            .filter_map(Self::typed)
            .filter(|record| record.at >= since)
            .max_by_key(|record| record.at)
    }

    fn typed(entry: &TaskHistoryEntry) -> Option<Self> {
        let Some(TaskDecision::FinalRecovery {
            run_id,
            decision,
            outcome,
            fault,
            fault_evidence,
            fault_judged_by,
        }) = &entry.decision
        else {
            return None;
        };
        (entry.by == SYSTEM_ACTOR_LABEL).then(|| Self {
            at: entry.at,
            run_id: run_id.clone(),
            decision: decision.clone(),
            outcome: outcome.as_str().to_string(),
            fault: *fault,
            fault_evidence: fault_evidence.clone(),
            fault_judged_by: fault_judged_by.clone(),
        })
    }
}

/// Why an episode is or is not recovered now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EpisodeDisposition {
    /// No recovery yet; the backstop will dispatch one.
    Eligible,
    /// A final-recovery decision is already recorded for this episode.
    Decided(FinalRecoveryRecord),
    /// Someone outside Orbit's automation acted after the block.
    HumanIntervened {
        /// Who acted.
        by: String,
    },
    /// The task was written after the block with no recorded actor (for
    /// example, a legacy field-only write), so a human's edit cannot be ruled out.
    UnexplainedChange {
        /// The unattributed write.
        changed_at: DateTime<Utc>,
    },
    /// Blocked longer than `MAX_EPISODE_AGE_HOURS`.
    TooOld,
}

/// A write to a task after its block that Orbit's automation did not make,
/// or cannot be shown to have made.
pub(super) enum LaterTouch {
    /// Someone outside Orbit's automation commented, changed a field or the
    /// status, or attached an artifact.
    Human { by: String },
    /// The task changed with no recorded actor.
    Unexplained { changed_at: DateTime<Utc> },
}

/// Read the typed [`RunFailureBlock`] and run id from a blocking history entry.
///
/// When `entry.decision` is [`TaskDecision::RunTransition`] with
/// `failure: Some(...)`, both fields are authoritative and the note is not
/// consulted. When `failure` is absent (`RunTransition { failure: None, .. }`
/// or `None`), [`legacy_run_failure_block_from_note`] parses the note. Any
/// other decision yields empty without reading the note.
pub(in crate::app::task) fn read_run_failure_block(
    entry: &TaskHistoryEntry,
) -> RunFailureBlockRead {
    match &entry.decision {
        Some(TaskDecision::RunTransition {
            run_id,
            failure: Some(failure),
        }) => RunFailureBlockRead {
            run_id: (!run_id.is_empty()).then(|| run_id.clone()),
            failure: Some(failure.clone()),
        },
        Some(TaskDecision::RunTransition {
            run_id,
            failure: None,
        }) => {
            legacy_run_failure_block_from_note(entry, (!run_id.is_empty()).then(|| run_id.clone()))
        }
        None => legacy_run_failure_block_from_note(entry, None),
        Some(_) => RunFailureBlockRead {
            run_id: None,
            failure: None,
        },
    }
}

/// Compatibility fallback for blocking entries written before
/// [`TaskDecision::RunTransition`] carried `failure` (or before
/// `RunTransition` existed), and for `claim_failed` notes that do not parse as
/// `ClaimFailedNote`.
// compat-until: 2027-01-27 (ORB-41863)
fn legacy_run_failure_block_from_note(
    entry: &TaskHistoryEntry,
    typed_run_id: Option<String>,
) -> RunFailureBlockRead {
    let Some(note) = entry.note.as_deref() else {
        return RunFailureBlockRead {
            run_id: typed_run_id,
            failure: None,
        };
    };
    let run_id = typed_run_id.or_else(|| note_field(note, "run_id=").map(str::to_string));
    let failure = matches!(
        entry.event.as_str(),
        WORKFLOW_RUN_FAILED_EVENT | WORKFLOW_RUN_INTERRUPTED_EVENT
    )
    .then(|| RunFailureBlock {
        job_id: note_field(note, "job=").unwrap_or_default().to_string(),
        error_code: note_field(note, "error_code=").map(str::to_string),
        missing_launcher: missing_launcher_in(note),
    });
    RunFailureBlockRead { run_id, failure }
}

/// Classify `episode` from the task's last write (`updated_at`) and the
/// attributed writes recorded for it: history, comments and artifacts.
pub(crate) fn episode_disposition(
    episode: &BlockEpisode,
    updated_at: DateTime<Utc>,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    artifacts: &[ArtifactManifestFileV2],
    now: DateTime<Utc>,
) -> EpisodeDisposition {
    if let Some(record) = FinalRecoveryRecord::newest_since(history, episode.blocked_at) {
        return EpisodeDisposition::Decided(record);
    }
    match later_touch(episode.blocked_at, updated_at, history, comments, artifacts) {
        Some(LaterTouch::Human { by }) => return EpisodeDisposition::HumanIntervened { by },
        Some(LaterTouch::Unexplained { changed_at }) => {
            return EpisodeDisposition::UnexplainedChange { changed_at };
        }
        None => {}
    }
    if now - episode.blocked_at > Duration::hours(MAX_EPISODE_AGE_HOURS) {
        return EpisodeDisposition::TooOld;
    }
    EpisodeDisposition::Eligible
}

/// Whether anyone but Orbit's automation touched the task after `since`:
/// the human-intervention rule the backstop and the blocked-task triage
/// share. `updated_at` is the task's last write.
pub(super) fn later_touch(
    since: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    artifacts: &[ArtifactManifestFileV2],
) -> Option<LaterTouch> {
    let later_actor = history
        .iter()
        .filter(|entry| entry.at > since)
        // A plugin can surface or withdraw a question about the episode
        // without taking over recovery from the operator.
        .filter(|entry| {
            !matches!(
                entry.event.as_str(),
                DECISION_REQUESTED_EVENT | DECISION_WITHDRAWN_EVENT
            ) || !entry.by.starts_with("plugin:")
        })
        .map(|entry| entry.by.as_str())
        .chain(
            comments
                .iter()
                .filter(|comment| comment.at > since)
                .map(|comment| comment.by.as_str()),
        )
        .chain(
            artifacts
                .iter()
                .filter(|artifact| artifact.created_at > since)
                .map(|artifact| artifact.created_by.as_str()),
        )
        .find(|by| !is_automation_actor(by));
    if let Some(by) = later_actor {
        return Some(LaterTouch::Human { by: by.to_string() });
    }
    // Every attributed write above is automation's. A newer write than all of
    // them changed a field without recording who did it: fail closed.
    let last_attributed = history
        .iter()
        .map(|entry| entry.at)
        .chain(comments.iter().map(|comment| comment.at))
        .chain(artifacts.iter().map(|artifact| artifact.created_at))
        .filter(|at| *at >= since)
        .max()
        .unwrap_or(since);
    (updated_at - last_attributed > Duration::milliseconds(ATTRIBUTION_SLACK_MS)).then_some(
        LaterTouch::Unexplained {
            changed_at: updated_at,
        },
    )
}

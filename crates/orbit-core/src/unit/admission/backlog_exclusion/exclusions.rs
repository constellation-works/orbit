use chrono::Utc;
use orbit_types::task::{
    ExecutorOsLimit, NO_DRAIN_TAG, ReadinessGap, ReadinessStage, Task, TaskHistoryEntry, TaskHold,
    TaskPilotState, TaskStatus, browser_kit_wait, readiness_gaps, requires_browser_kit,
};
use std::collections::BTreeMap;

use super::{BacklogTaskConflict, BacklogTaskExclusion, BacklogTaskExclusionReason};
use crate::app::task;
use crate::app::task::pilot::PilotAdmissionHold;
use crate::app::task::pilot::pilot_admission_hold;
use crate::app::task::schedule_hold_in;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::admission::auto_admission::{DeferralReason, DeferredAdmission};
use crate::unit::admission::pass_error::PassError;
use crate::unit::crew_pool::{self, CapturedCrewPools};
use crate::unit::host_label::task_host_labels_wait;

/// A ship's exclusion for a task the unknown-footprint rule withheld. A
/// whole-tree conflict is a context lock on every path, named by its holder.
pub(super) fn footprint_exclusion(deferred: DeferredAdmission) -> BacklogTaskExclusion {
    let reason = match deferred.reason {
        DeferralReason::Conflict => BacklogTaskExclusionReason::ContextLockConflict,
        DeferralReason::AwaitingFootprint => BacklogTaskExclusionReason::AwaitingFootprint,
        DeferralReason::AwaitingExclusiveSlot => BacklogTaskExclusionReason::AwaitingExclusiveSlot,
        // [ORB-26479] `FootprintWave` never defers on the perf lane; only
        // `select_admissions` does, so no ship exclusion carries it.
        DeferralReason::PerfLaneBusy => {
            unreachable!("the footprint wave never defers on the perf lane")
        }
    };
    BacklogTaskExclusion {
        id: deferred.task_id,
        reason,
        conflicts: deferred
            .conflicts
            .into_iter()
            .map(|conflict| BacklogTaskConflict {
                requested_file: conflict.requested_selector,
                locking_task_id: conflict.blocking_task_id,
            })
            .collect(),
        crew: None,
        detail: deferred.detail,
    }
}

/// The exclusion for a task whose effective OS requirement this host does not
/// satisfy: its tags and assigned crew, or an unsupported default reached
/// after the automatic route has no usable pool.
///
/// Shared by automatic selection and the explicit ship override, so a drain,
/// ship discovery and a gate carrying a named task withhold the same tasks and
/// name the same wait. `limits` is empty when no executor declares `host_os`,
/// which leaves the tag requirement unchanged.
pub(super) fn host_os_exclusion(
    runtime: &Run,
    task: &Task,
    limits: &BTreeMap<String, ExecutorOsLimit>,
    pools: &CapturedCrewPools,
    admitted_crew: Option<&str>,
) -> Option<BacklogTaskExclusion> {
    let reason = crew_pool::task_host_os_wait_with_admitted_crew(
        runtime,
        task,
        pools,
        limits,
        admitted_crew,
    )?;
    Some(BacklogTaskExclusion {
        id: task.id.clone(),
        reason: BacklogTaskExclusionReason::HostOsMismatch,
        conflicts: Vec::new(),
        crew: None,
        detail: Some(reason),
    })
}

/// The exclusion for a task whose `requires_labels` this host does not
/// carry. Shared by automatic selection and the explicit ship override, like
/// [`host_os_exclusion`].
pub(super) fn host_labels_exclusion(runtime: &Base, task: &Task) -> Option<BacklogTaskExclusion> {
    let reason = task_host_labels_wait(runtime, task)?;
    Some(BacklogTaskExclusion {
        id: task.id.clone(),
        reason: BacklogTaskExclusionReason::HostLabelsMissing,
        conflicts: Vec::new(),
        crew: None,
        detail: Some(reason),
    })
}

/// The exclusion for a `ui` task on a host whose browser kit is not
/// verified (`kit_verified`, read once per admission pass).
///
/// Shared by automatic selection and the explicit ship override, like
/// [`host_os_exclusion`], so a drain, ship discovery and `orbit run ship`
/// withhold the same tasks and name the same wait.
pub(super) fn browser_kit_exclusion(
    task: &Task,
    kit_verified: bool,
) -> Option<BacklogTaskExclusion> {
    if kit_verified || !requires_browser_kit(&task.tags) {
        return None;
    }
    Some(BacklogTaskExclusion {
        id: task.id.clone(),
        reason: BacklogTaskExclusionReason::BrowserKitMissing,
        conflicts: Vec::new(),
        crew: None,
        detail: Some(browser_kit_wait()),
    })
}

/// The exclusion for a task carrying the reserved `no-drain` tag. Automatic
/// selection only: the explicit ship override in `listing.rs` deliberately
/// does not apply it, so `orbit run ship <id>` still runs the task.
pub(crate) fn no_drain_exclusion(
    task: &Task,
    hold: Option<&TaskHold>,
) -> Option<BacklogTaskExclusion> {
    if !task.tags.iter().any(|tag| tag == NO_DRAIN_TAG) {
        return None;
    }
    let hold_detail = hold.map_or_else(
        || "no hold recorded".to_string(),
        |hold| format!("hold: {}; release when {}", hold.reason, hold.until),
    );
    Some(BacklogTaskExclusion {
        id: task.id.clone(),
        reason: BacklogTaskExclusionReason::NoDrainTag,
        conflicts: Vec::new(),
        crew: None,
        detail: Some(format!(
            "tagged `{NO_DRAIN_TAG}` ({hold_detail}): no automatic drain or follower admits it; \
             run it explicitly with `orbit run ship <id>`, claim it interactively, \
             or remove the tag to make it eligible again"
        )),
    })
}

/// The exclusion for a task assigned to a human crew: operator work no drain
/// or ship admits. Shared by automatic selection and the explicit ship
/// override, like [`scheduled_exclusion`], and read by the `held_ready`
/// attention kind.
pub(crate) fn human_crew_exclusion(runtime: &Host, task: &Task) -> Option<BacklogTaskExclusion> {
    let human = runtime.human_crew(task.crew.as_deref())?;
    Some(BacklogTaskExclusion {
        id: task.id.clone(),
        reason: BacklogTaskExclusionReason::HumanCrew,
        conflicts: Vec::new(),
        crew: Some(human.name.clone()),
        detail: Some(format!(
            "assigned to human crew `{}`: operator work that no drain, follower or task pilot \
             picks up; the operator completes it, or reassigns it to an agent crew",
            human.name
        )),
    })
}

/// The exclusion for a `backlog` task whose `not_before` is still ahead.
/// Shared by automatic selection and the explicit ship override, like
/// [`host_os_exclusion`]. A hold that cannot be read is not one: the
/// workflow-entry check at dispatch reads it again.
pub(super) fn scheduled_exclusion(runtime: &Stored, task: &Task) -> Option<BacklogTaskExclusion> {
    match task::schedule_hold(runtime, task) {
        Ok(hold) => hold.map(|hold| scheduled_hold_exclusion(task, hold.detail())),
        Err(error) => {
            tracing::warn!(task_id = %task.id, "could not read scheduled hold: {error}");
            None
        }
    }
}

/// [`scheduled_exclusion`] from history the caller already read. The
/// `held_ready` attention kind reads it too.
pub(crate) fn scheduled_exclusion_from_history(
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Option<BacklogTaskExclusion> {
    match schedule_hold_in(task, Utc::now(), &|| Ok(history.to_vec())) {
        Ok(hold) => hold.map(|hold| scheduled_hold_exclusion(task, hold.detail())),
        Err(error) => {
            tracing::warn!(task_id = %task.id, "could not read scheduled hold: {error}");
            None
        }
    }
}

fn scheduled_hold_exclusion(task: &Task, detail: String) -> BacklogTaskExclusion {
    BacklogTaskExclusion {
        id: task.id.clone(),
        reason: BacklogTaskExclusionReason::Scheduled,
        conflicts: Vec::new(),
        crew: None,
        detail: Some(detail),
    }
}

pub(super) fn recovery_wait_exclusion(
    task: &Task,
    hold: Result<Option<task::RecoveryWait>, orbit_common::OrbitError>,
) -> Option<BacklogTaskExclusion> {
    let detail = match hold {
        Ok(Some(wait)) => wait.detail(),
        Ok(None) => return None,
        Err(error) => format!("Could not read the final-recovery hold. {error}"),
    };
    Some(BacklogTaskExclusion {
        id: task.id.clone(),
        reason: BacklogTaskExclusionReason::FinalRecoveryWait,
        conflicts: Vec::new(),
        crew: None,
        detail: Some(detail),
    })
}

/// The exclusion for an inherited-only `epic` root.
///
/// Shared by automatic backlog selection and the explicit ship override so both
/// withhold the same population and say the same thing about it. The detail
/// names the descendants that do declare context: those are what an operator
/// writes the root's own `context_files` from, and they are why this root is
/// withheld at all.
pub(super) fn inherited_only_epic_root_exclusion(
    task_id: &str,
    descendants_with_context: &[&str],
) -> BacklogTaskExclusion {
    BacklogTaskExclusion {
        id: task_id.to_string(),
        reason: BacklogTaskExclusionReason::InheritedOnlyEpicRoot,
        conflicts: Vec::new(),
        crew: None,
        detail: Some(format!(
            "this task carries the `epic` size tag and declares no `context_files` of its own, \
             while its descendants do. Admission no longer inherits their surface, so it would \
             run holding no reservation against the work it would touch. Declare its own surface \
             with `orbit task update --context`, or retire the root. Descendants that declare \
             context: {}.",
            descendants_with_context.join(", ")
        )),
    }
}

/// The one complexity-admission rule, shared by automatic backlog selection,
/// named-task selection (which an operator's explicit ship overrides; see
/// `operator_override`), and the readiness diagnostic that reports their
/// exclusions.
///
/// An implementation lane needs a complexity assessment to size the work it is
/// about to do. Work tagged exactly `no-diff-expected` produces its durable
/// result outside the repository, so requiring task-pilot preparation only to
/// clear this gate withholds operational work for a judgement it does not
/// consume [ORB-12118]. The exemption is the tag alone: automated mint
/// provenance does not grant it, and nothing here rewrites the task's stored
/// complexity — an exempt task keeps `unassessed` and resolves its crew from
/// the configured crew or the workspace default.
/// Whether a backlog task has no blocking readiness gap. Missing context
/// files are advisory in the backlog, so this is the assessed-complexity gate
/// with its `no-diff-expected` exemption.
pub(super) fn clears_complexity_gate(task: &Task, pilot: TaskPilotState) -> bool {
    let pilot = if task.status == TaskStatus::Backlog {
        pilot
    } else {
        TaskPilotState::Enabled
    };
    !readiness_gaps(
        ReadinessStage::Backlog,
        &task.tags,
        &task.context_files,
        task.complexity,
        pilot,
    )
    .iter()
    .any(ReadinessGap::is_blocking)
}

pub(super) fn pilot_finding_exclusion(
    runtime: &Host,
    action: &str,
    task: &Task,
) -> Result<Option<BacklogTaskExclusion>, PassError> {
    let hold = pilot_admission_hold(runtime, &task.id)
        .map_err(|error| PassError::store(action, "read pilot findings", error))?;
    Ok(pilot_hold_exclusion(runtime.stored(), task, hold))
}

/// The exclusion `hold` reports for `task`. `None` admits it. `task` is the
/// snapshot's task: native-host waits read its tags.
pub(super) fn pilot_hold_exclusion(
    runtime: &Stored,
    task: &Task,
    hold: Option<PilotAdmissionHold>,
) -> Option<BacklogTaskExclusion> {
    hold.and_then(|hold| {
        let (reason, detail) = match hold {
            // Stable-tier-breaking holds apply only to `proposed` work; tasks
            // already in `backlog` are never retroactively held.
            PilotAdmissionHold::StableTierBreaking(_) => return None,
            PilotAdmissionHold::StaleAssessment(detail) => {
                (BacklogTaskExclusionReason::PilotAssessmentStale, detail)
            }
            PilotAdmissionHold::HostOperational(hold) => (
                BacklogTaskExclusionReason::HostOperationalHandoff,
                hold.detail(),
            ),
            PilotAdmissionHold::OperatorValidation(hold) => (
                BacklogTaskExclusionReason::OperatorValidationHandoff,
                hold.detail(),
            ),
            PilotAdmissionHold::NativeOs(hold) => (
                BacklogTaskExclusionReason::NativeOsRequired,
                hold.wait_on(
                    task,
                    crate::runtime::host_os(runtime.base()),
                    runtime.automation_machine_identity(),
                )?,
            ),
            PilotAdmissionHold::FootprintUnresolved(detail) => {
                (BacklogTaskExclusionReason::PilotFootprintUnresolved, detail)
            }
            PilotAdmissionHold::Duplicate => (
                BacklogTaskExclusionReason::PilotDuplicate,
                pilot_decision_detail("duplicate_of"),
            ),
            PilotAdmissionHold::AlreadyLanded => (
                BacklogTaskExclusionReason::PilotAlreadyLanded,
                pilot_decision_detail("already_landed"),
            ),
        };
        Some(BacklogTaskExclusion {
            id: task.id.clone(),
            reason,
            conflicts: Vec::new(),
            crew: None,
            detail: Some(detail),
        })
    })
}

fn pilot_decision_detail(field: &str) -> String {
    format!(
        "The latest task-pilot assessment records {field}. Run task-pilot again \
         to clear the finding, or append a human comment whose first line is \
         `task-pilot-admission: approve-anyway` or `task-pilot-admission: clear`. \
         A later pilot assessment supersedes that decision."
    )
}

pub(super) fn pilot_preparation_exclusion(task_id: &str) -> BacklogTaskExclusion {
    BacklogTaskExclusion {
        id: task_id.to_string(),
        reason: BacklogTaskExclusionReason::ActivePilotPreparation,
        conflicts: Vec::new(),
        crew: None,
        detail: Some(
            "An active task-pilot preparation holds this task until its run settles.".into(),
        ),
    }
}

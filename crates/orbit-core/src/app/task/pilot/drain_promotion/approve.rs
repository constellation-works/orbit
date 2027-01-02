//! The drain-scoped approval of promotable `proposed` tasks and the drain admission assessment.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_engine::DispatchError;
use orbit_types::task::{
    NO_DIFF_EXPECTED_TAG, ReadinessGap, ReadinessStage, Task, TaskComplexity, TaskDecision,
    TaskHistoryEntry, TaskPilotState, TaskStatus, readiness_gaps,
};
use orbit_types::workflow::automation::members::PreparationPolicy;
use orbit_types::workflow::{
    JobRun, JobRunTriggerKind, TASK_PILOT_PIPELINE_JOB, WORKSPACE_AUTO_PIPELINE_JOB,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::legacy_decision;
use crate::app::task::pilot::FINDING_INVALID;
use crate::app::task::pilot::apply::admission::{PreparedTaskSnapshot, ValidatedTask};
use crate::app::task::pilot::discover_pilot_dependency_graph;
use crate::app::task::pilot::persist::{assessed_material_drift, with_task_locks};
use crate::app::task::pilot::promotion::{
    DECISION_PENDING, PromotionFindings, auto_approval_hold, promotion_findings,
    promotion_task_ids, warning_text,
};
use crate::app::task::pilot::reread_pilot_dependency_graph;
use crate::app::task::pilot::utility_warning::{FOOTPRINT_UNRESOLVED, UtilityHold};
use crate::app::task::pilot::{
    PILOT_VERIFIED_NO_DIFF, STABLE_TIER_BREAKING_HOLD, StableTierBreakingHold, VerifiedNoDiff,
    stable_tier_breaking_hold,
};
use crate::app::task::{AdmissionClosure, PromotionDecision, TaskRunReadPort};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::context::ActorIdentity;
use crate::runtime::with_actor;

/// Why a run cannot approve `proposed` tasks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrainRefusal {
    NoSuchRun,
    NotAutoDrain,
    Ended,
    NotApproving,
}

impl DrainRefusal {
    fn reason(self) -> &'static str {
        match self {
            Self::NoSuchRun => "no such run",
            Self::NotAutoDrain => "it is not an auto drain",
            Self::Ended => "the drain has ended",
            Self::NotApproving => "the drain was not started with approve_proposed",
        }
    }
}

/// A verified drain authority record.
pub(in crate::app::task::pilot) struct DrainAuthority {
    pub(in crate::app::task::pilot) run_id: String,
}

impl DrainAuthority {
    /// Verify `record` (`{"run_id": ...}`) against the stores. `pilot_run_id`
    /// is the engine-injected ID of the run applying these results, never a
    /// value the caller chose.
    pub(in crate::app::task::pilot) fn verify(
        runtime: &Stored,
        action: &str,
        record: &Value,
        pilot_run_id: Option<&str>,
    ) -> Result<Self, DispatchError> {
        let run_id = record
            .get("run_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|run_id| !run_id.is_empty())
            .ok_or_else(|| {
                DispatchError::action_failed(action, "drain_promotion.run_id must be a string")
            })?;
        let refused = |reason: &str| {
            DispatchError::action_failed(
                action,
                format!("drain promotion authority from run {run_id} refused: {reason}"),
            )
        };
        let store_failed =
            |error: OrbitError| DispatchError::action_failed(action, error.to_string());
        live_approving_drain(runtime, run_id)
            .map_err(store_failed)?
            .map_err(|refusal| refused(refusal.reason()))?;
        let pilot_run_id = pilot_run_id.ok_or_else(|| refused("the pilot run is unknown"))?;
        if !drain_dispatched_pilot(runtime, run_id, pilot_run_id).map_err(store_failed)? {
            return Err(refused("the drain did not dispatch this pilot run"));
        }
        Ok(Self {
            run_id: run_id.to_string(),
        })
    }
}

/// A drain admission record, with approval and closure appended in persisted order.
#[derive(Serialize)]
pub(in crate::app::task::pilot) struct DrainAdmissionDecision {
    pub(in crate::app::task::pilot) task_id: String,
    pub(in crate::app::task::pilot) decision: PromotionDecision,
    pub(in crate::app::task::pilot) classification: String,
    pub(in crate::app::task::pilot) drain_run_id: String,
    pub(in crate::app::task::pilot) evidence: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::app::task::pilot) approved: Option<bool>,
    #[serde(flatten)]
    pub(in crate::app::task::pilot) closure: AdmissionClosure,
}

/// The task, its pilot assessment and its snapshot that one drain admission
/// decides over.
pub(in crate::app::task::pilot) struct DrainAdmissionTask<'a> {
    pub(in crate::app::task::pilot) action: &'a str,
    pub(in crate::app::task::pilot) task_id: &'a str,
    pub(in crate::app::task::pilot) snapshot: &'a PreparedTaskSnapshot,
    pub(in crate::app::task::pilot) current: &'a Task,
    pub(in crate::app::task::pilot) assessment: &'a Value,
    pub(in crate::app::task::pilot) selectors: &'a [String],
    pub(in crate::app::task::pilot) complexity: TaskComplexity,
    pub(in crate::app::task::pilot) dependencies: &'a [String],
    pub(in crate::app::task::pilot) is_done: &'a dyn Fn(&str) -> bool,
    /// The pilot's write adds `no-diff-expected` to this task, so it is
    /// judged as the tagged task it becomes.
    pub(in crate::app::task::pilot) no_diff_expected: bool,
    /// Unresolved deterministic `stable-tier-breaking` admission hold on the
    /// task, if any.
    pub(in crate::app::task::pilot) stable_tier_hold: Option<&'a StableTierBreakingHold>,
    /// The workspace's `workflow.approval_hold_tags`.
    pub(in crate::app::task::pilot) hold_tags: &'a [String],
}

/// Inputs to [`classify_promotion`], shared by fresh drain apply and certified
/// assessment reuse.
pub(super) struct PromotionClassification<'a> {
    pub(super) snapshot: &'a PreparedTaskSnapshot,
    pub(super) current: &'a Task,
    pub(super) assessment: &'a Value,
    pub(super) findings: &'a PromotionFindings<'a>,
    pub(super) selectors: &'a [String],
    pub(super) complexity: Option<TaskComplexity>,
    pub(super) policy: PromotionPolicy,
    pub(super) stable_tier_hold: Option<&'a StableTierBreakingHold>,
    pub(super) hold_tags: &'a [String],
}

/// The first promotion condition a task fails. Fresh apply records
/// `classification` and `evidence`; certified reuse records `classification`
/// and `detail` (footprint holds only).
pub(super) struct PromotionHold {
    pub(super) classification: &'static str,
    evidence: Value,
    pub(super) detail: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app::task::pilot) enum PromotionPolicy {
    Drain,
    ResidentHeld,
}

/// What the drain's approve step did with a promoted task.
pub(in crate::app::task::pilot) enum Approval {
    Approved,
    /// The task already left `proposed` (a replayed apply, or an operator who
    /// got there first), so it is not approved twice.
    NotProposed,
    /// Approval was withheld after the pilot wrote its assessment.
    Held {
        classification: &'static str,
        evidence: Value,
    },
}

/// What a drain pass should do with an explicit or routine pilot receipt.
///
/// `NotReusable` leaves the ordinary candidate path alone: a drain child's
/// own assessment, a run with no recorded trigger, and a history note with
/// no receipt are not this identity.
pub(crate) enum ExplicitAssessmentReuse {
    /// Fresh certified assessment. Approve it without another provider call.
    Promote { operation_id: String },
    /// Certified assessment that must stay proposed. Do not pilot it again.
    Hold {
        reason: &'static str,
        detail: Option<String>,
    },
    /// No host-owned explicit or routine assessment to consume.
    NotReusable,
}

/// Read `run_id` as a live auto drain started with `approve_proposed`. A store
/// failure is an error, not a refusal.
pub(crate) fn live_approving_drain(
    runtime: &Stored,
    run_id: &str,
) -> Result<Result<JobRun, DrainRefusal>, OrbitError> {
    let Some(drain) = runtime.stores().jobs().get_job_run(run_id)? else {
        return Ok(Err(DrainRefusal::NoSuchRun));
    };
    if drain.job_id != WORKSPACE_AUTO_PIPELINE_JOB {
        return Ok(Err(DrainRefusal::NotAutoDrain));
    }
    if drain.state.is_terminal() {
        return Ok(Err(DrainRefusal::Ended));
    }
    let approving = drain
        .input
        .as_ref()
        .and_then(|input| input.get("approve_proposed"))
        .and_then(Value::as_bool)
        == Some(true);
    if !approving {
        return Ok(Err(DrainRefusal::NotApproving));
    }
    Ok(Ok(drain))
}

/// Whether drain `drain_run_id` recorded dispatching the pilot run
/// `pilot_run_id`.
pub(crate) fn drain_dispatched_pilot(
    runtime: &Stored,
    drain_run_id: &str,
    pilot_run_id: &str,
) -> Result<bool, OrbitError> {
    Ok(runtime
        .stores()
        .jobs()
        .read_run_state(drain_run_id)?
        .is_some_and(|state| {
            state.child_dispatches.iter().any(|child| {
                child.child_run_id == pilot_run_id && child.job_name == TASK_PILOT_PIPELINE_JOB
            })
        }))
}

/// The first blocking readiness gap ([`readiness_gaps`]) that withholds a
/// `proposed` task from approval, before any pilot runs. A tag that keeps the
/// task for a person is judged first, by [`auto_approval_hold`].
pub(crate) fn approval_readiness_gap(
    tags: &[String],
    context_files: &[String],
    complexity: Option<TaskComplexity>,
) -> Option<&'static str> {
    readiness_gaps(
        ReadinessStage::Proposed,
        tags,
        context_files,
        complexity,
        TaskPilotState::Enabled,
    )
    .into_iter()
    .find(ReadinessGap::is_blocking)
    .map(|gap| gap.code.as_str())
}

/// The approve-transition note; task history names the approving drain.
pub(crate) fn approval_note(run_id: &str) -> String {
    format!("approved by auto drain {run_id} after task-pilot verification")
}

/// Approve `task_id` as drain `drain_run_id`, recording the approving drain
/// (and the reused pilot receipt's `operation_id`) as a typed decision on the
/// `proposal_approved` event. The note text history views show is unchanged.
pub(super) fn approve_as_drain(
    runtime: &Run,
    task_id: &str,
    drain_run_id: &str,
    operation_id: Option<&str>,
) -> Result<(), OrbitError> {
    let note = approval_note(drain_run_id);
    let drain_runtime = with_actor(runtime.clone(), ActorIdentity::program("drain"));
    let provenance = orbit_types::task::TaskWriteProvenance {
        actor: Some(Box::new(orbit_types::identity::RecordActor::new(
            orbit_types::identity::RecordActorKind::Routine,
            "program:drain",
        ))),
        surface: None,
        caller: None,
    };
    task::with_task_write_provenance(provenance, || {
        task::approve_task_with_decision(
            &drain_runtime,
            task_id,
            Some(note),
            Some(TaskDecision::DrainApproved {
                drain_run_id: drain_run_id.to_string(),
                operation_id: operation_id.map(str::to_string),
            }),
        )
    })?;
    Ok(())
}

/// Whether a `proposal_approved` history entry records drain `run_id`'s
/// approval: its typed decision, or the note of an entry written before
/// drain approvals carried one.
pub(crate) fn approved_by_drain(entry: &TaskHistoryEntry, run_id: &str) -> bool {
    match &entry.decision {
        Some(TaskDecision::DrainApproved { drain_run_id, .. }) => drain_run_id == run_id,
        Some(_) => false,
        None => legacy_decision::drain_approval_note_names(entry, run_id),
    }
}

/// The pilot classification a drain hold recorded on a `task_pilot_applied`
/// history entry: its typed decision only, never its note, which carries the
/// pilot agent's rationale.
pub(crate) fn held_classification(entry: &TaskHistoryEntry) -> Option<&str> {
    match &entry.decision {
        Some(TaskDecision::DrainApprovalHeld { classification }) => Some(classification),
        _ => None,
    }
}

/// Classify one task in the priority order fresh apply and certified reuse
/// share. `None` means the selected authority may promote it.
///
/// The inputs come from each caller's own source: readiness reads `snapshot`,
/// the opt-out and status read `current`, and `selectors` and `complexity` are
/// the assessed values. Certified reuse passes a snapshot built from the task
/// it certifies, so its readiness and no-diff reads match the task's.
pub(super) fn classify_promotion(input: &PromotionClassification<'_>) -> Option<PromotionHold> {
    let PromotionClassification {
        snapshot,
        current,
        assessment,
        findings,
        selectors,
        complexity,
        policy,
        stable_tier_hold,
        hold_tags,
    } = *input;
    let hold = |classification: &'static str, evidence: Value| {
        Some(PromotionHold {
            classification,
            evidence,
            detail: None,
        })
    };
    // A resident's held promotion judges the tags itself.
    let tag_hold = |tags: &[String]| {
        (policy == PromotionPolicy::Drain)
            .then(|| auto_approval_hold(hold_tags, tags))
            .flatten()
            .map(|hold| PromotionHold {
                classification: hold.classification,
                evidence: hold.evidence(),
                detail: hold.detail(),
            })
    };
    let disposition = assessment
        .get("disposition")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let no_diff = snapshot.tags.iter().any(|tag| tag == NO_DIFF_EXPECTED_TAG);
    if current.status != TaskStatus::Proposed {
        return hold("not_proposed", json!(format!("task is {}", current.status)));
    }
    // Apply rejects the task once the pilot write lands; never approve it.
    if let Some(finding) = assessment
        .get(FINDING_INVALID)
        .filter(|finding| !finding.is_null())
    {
        return hold(FINDING_INVALID, finding.clone());
    }
    if let Some(hold) = tag_hold(&current.tags) {
        return Some(hold);
    }
    if let Some(stable_tier) = stable_tier_hold {
        let detail = stable_tier.detail();
        return Some(PromotionHold {
            classification: STABLE_TIER_BREAKING_HOLD,
            evidence: json!(detail),
            detail: Some(detail),
        });
    }
    if !no_diff && let Some(finding) = VerifiedNoDiff::from_assessment(assessment) {
        return hold(PILOT_VERIFIED_NO_DIFF, finding.to_json());
    }
    if let Some(hold) = tag_hold(&snapshot.tags) {
        return Some(hold);
    }
    if let Some(reason) =
        approval_readiness_gap(&snapshot.tags, &snapshot.context_files, snapshot.complexity)
    {
        return hold(reason, Value::Null);
    }
    if !findings.already_landed.is_null() {
        return hold("already_landed", findings.already_landed.clone());
    }
    if !findings.duplicate_of.is_null() {
        return hold("duplicate", findings.duplicate_of.clone());
    }
    if let Some(finding) = assessment
        .get("release_action_required")
        .filter(|finding| !finding.is_null())
    {
        return hold("release_action_required", finding.clone());
    }
    if let Some(finding) = UtilityHold::FootprintUnresolved.find(assessment) {
        return Some(PromotionHold {
            classification: FOOTPRINT_UNRESOLVED,
            evidence: finding.clone(),
            detail: warning_text(finding).map(str::to_string),
        });
    }
    if !findings.warnings.is_empty() {
        return hold("warnings", json!(findings.warnings));
    }
    if policy == PromotionPolicy::ResidentHeld
        && !matches!(disposition, "selectors" | "verified_no_diff")
    {
        return hold("unassessed_disposition", json!(disposition));
    }
    if !no_diff && (disposition != "selectors" || selectors.is_empty()) {
        return hold(
            "no_actionable_selectors",
            assessment.get("evidence").cloned().unwrap_or(Value::Null),
        );
    }
    if !no_diff && !complexity.is_some_and(TaskComplexity::is_assessed) {
        return hold("unassessed_complexity", Value::Null);
    }
    None
}

/// Decide one task under drain authority. Pilot output that is malformed
/// fails the task; every well-formed finding becomes a classified hold.
pub(in crate::app::task::pilot) fn assess_drain_admission(
    task: DrainAdmissionTask<'_>,
    authority: &DrainAuthority,
) -> Result<Box<DrainAdmissionDecision>, DispatchError> {
    let DrainAdmissionTask {
        action,
        task_id,
        snapshot,
        current,
        assessment,
        selectors,
        complexity,
        dependencies,
        is_done,
        no_diff_expected,
        stable_tier_hold,
        hold_tags,
    } = task;
    // The pilot write adds the tag in the same atomic mutation, so judge the
    // task as the tagged one it becomes: the verdict that earned the tag must
    // not also hold the task as an already-fixed finding.
    let tagged;
    let snapshot =
        if no_diff_expected && !snapshot.tags.iter().any(|tag| tag == NO_DIFF_EXPECTED_TAG) {
            let mut tags = snapshot.tags.clone();
            tags.push(NO_DIFF_EXPECTED_TAG.to_string());
            tagged = PreparedTaskSnapshot {
                tags,
                ..snapshot.clone()
            };
            &tagged
        } else {
            snapshot
        };
    let findings = promotion_findings(action, task_id, assessment, dependencies, is_done)?;
    let (decision, classification, evidence) = match classify_promotion(&PromotionClassification {
        snapshot,
        current,
        assessment,
        findings: &findings,
        selectors,
        complexity: Some(complexity),
        policy: PromotionPolicy::Drain,
        stable_tier_hold,
        hold_tags,
    }) {
        Some(hold) => (
            PromotionDecision::Withhold,
            hold.classification,
            hold.evidence,
        ),
        None => (
            PromotionDecision::Promote,
            "verified_ready",
            json!(
                "pilot validated the task with no duplicate, already-landed, conflict, or warning finding"
            ),
        ),
    };
    Ok(Box::new(DrainAdmissionDecision {
        task_id: task_id.to_string(),
        decision,
        classification: classification.to_string(),
        drain_run_id: authority.run_id.clone(),
        evidence,
        approved: None,
        closure: Default::default(),
    }))
}

/// The typed decision a hold records on the pilot's own history entry.
pub(in crate::app::task::pilot) fn drain_admission_hold_decision(
    admission: &DrainAdmissionDecision,
) -> Option<TaskDecision> {
    match admission.decision {
        PromotionDecision::Withhold => Some(TaskDecision::DrainApprovalHeld {
            classification: admission.classification.clone(),
        }),
        PromotionDecision::Promote => None,
    }
}

/// Whether a dependency read through its registered owner counts as done,
/// including the shared archived-after-done rule.
fn dependency_is_done(runtime: &Stored, target: &Task) -> bool {
    if target.status == TaskStatus::Done {
        return true;
    }
    target.status == TaskStatus::Archived
        && task::get_dependency_history(runtime, &target.id)
            .ok()
            .flatten()
            .is_some_and(|history| {
                orbit_types::task::archived_task_completed_before_archive(&history)
            })
}

/// Approve a promoted task through the ordinary approve transition. The
/// decision is made under the task and dependency locks the pilot write took,
/// and the transition runs inside them, so a concurrent edit either lands
/// before the check or waits behind the approval. A task given a tag that
/// keeps it for a person since it was assessed is held, as is one whose
/// pilot-assessed material changed after the pilot write: the next drain pass
/// pilots it again. Named prerequisites without stored edges must still be
/// done under their own locks; an unlocked earlier completion read cannot
/// authorize approval.
pub(in crate::app::task::pilot) fn approve(
    runtime: &Run,
    validated: &ValidatedTask,
    snapshot: &PreparedTaskSnapshot,
    policy: &PreparationPolicy,
    authority_run_id: &str,
) -> Result<Approval, OrbitError> {
    let task_id = validated.task_id.as_str();
    for attempt in 0..4 {
        let discovered = task::get_task(runtime.stored(), task_id)?;
        let named = promotion_task_ids(&validated.assessment);
        let graph = discover_pilot_dependency_graph(runtime.stored(), &discovered, &named)?;
        let mut lock_ids = vec![task_id.to_string()];
        lock_ids.extend(graph.task_ids().cloned());
        // A dependency owned by another registered workspace is external:
        // it takes no lock in this store, and its status comes from the
        // registered-owner lookup `resolved_dependencies` uses. A
        // dependency no registered workspace holds is the only `task not
        // found` [ORB-21172].
        let mut external_done = BTreeSet::new();
        for id in task::get_task(runtime.stored(), task_id)?.dependencies() {
            if runtime.stored().stores().tasks().get_task(&id)?.is_some() {
                lock_ids.push(id);
            } else if let Some(target) = task::get_dependency_task(runtime.stored(), &id)? {
                if dependency_is_done(runtime.stored(), &target) {
                    external_done.insert(id);
                }
            } else {
                return Err(OrbitError::not_found(NotFoundKind::Task, id));
            }
        }
        // A prerequisite that was done at the pilot write has no stored edge.
        // Lock those named local tasks too before checking completion again.
        for id in &named {
            if runtime.stored().stores().tasks().get_task(id)?.is_some() {
                lock_ids.push(id.clone());
            } else if let Ok(Some(target)) = task::get_dependency_task(runtime.stored(), id)
                && dependency_is_done(runtime.stored(), &target)
            {
                external_done.insert(id.clone());
            }
        }
        lock_ids.sort();
        lock_ids.dedup();
        #[cfg(test)]
        super::approval_hook::before_lock(runtime, task_id);
        let mut approval = None;
        let mut entered = false;
        let mut graph_changed = false;
        let result = with_task_locks(runtime.stored(), task_id, &lock_ids, 0, &mut || {
            entered = true;
            let task = task::get_task(runtime.stored(), task_id)?;
            let Some(locked_graph) =
                reread_pilot_dependency_graph(runtime.stored(), &task, &named, &graph)?
            else {
                graph_changed = true;
                return Ok(());
            };
            let mut done = external_done.clone();
            for id in &named {
                // A task absent during discovery is held conservatively without
                // reading a newly appeared task outside the sorted lock set.
                if lock_ids.contains(id)
                    && runtime
                        .stored()
                        .stores()
                        .tasks()
                        .get_task(id)?
                        .is_some_and(|target| target.status == TaskStatus::Done)
                {
                    done.insert(id.clone());
                }
            }
            let warnings = promotion_findings(
                "apply_task_pilot_results",
                task_id,
                &validated.assessment,
                &locked_graph.dependencies(&task),
                &|id| done.contains(id),
            )
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?
            .warnings;
            approval = Some(if task.status != TaskStatus::Proposed {
                Approval::NotProposed
            } else if task::has_open_plugin_decision(runtime.stored(), &task)? {
                Approval::Held {
                    classification: DECISION_PENDING,
                    evidence: Value::Null,
                }
            } else if let Some(hold) =
                auto_approval_hold(runtime.base().approval_hold_tags(), &task.tags)
            {
                Approval::Held {
                    classification: hold.classification,
                    evidence: hold.evidence(),
                }
            } else if let Some(hold) = stable_tier_breaking_hold(runtime.host(), &task, &|| {
                task::get_task_history(runtime.stored(), task_id)
            })? {
                Approval::Held {
                    classification: STABLE_TIER_BREAKING_HOLD,
                    evidence: json!(hold.detail()),
                }
            } else if let Some((reason, detail)) =
                assessed_material_drift(runtime, &task, snapshot, validated, policy)
            {
                Approval::Held {
                    classification: "changed_since_pilot",
                    evidence: json!({ "reason": reason, "detail": detail }),
                }
            } else if !warnings.is_empty() {
                Approval::Held {
                    classification: "warnings",
                    evidence: json!(warnings),
                }
            } else {
                approve_as_drain(runtime, task_id, authority_run_id, None)?;
                Approval::Approved
            });
            Ok(())
        });
        if !entered && matches!(&result, Err(OrbitError::NotFound { .. })) && attempt < 3 {
            // A named prerequisite vanished before its lock. Rebuild the sorted
            // set; absence now holds the finding without taking an absent lock.
            continue;
        }
        result?;
        if graph_changed {
            continue;
        }
        return approval.ok_or_else(|| {
            OrbitError::Execution("drain approval did not run under the task lock".to_string())
        });
    }
    Err(OrbitError::Execution(
        "drain approval lock discovery did not settle".to_string(),
    ))
}

/// Whether `pilot_run_id` is a child another run dispatched.
///
/// The trigger is a host write at admission. `task_ids` and
/// `promotion_authorized` on the run input are not authority. A child is
/// never an operator request, whether or not its parent is still live.
pub(crate) fn dispatched_child_pilot(
    runtime: &Run,
    pilot_run_id: Option<&str>,
) -> Result<bool, OrbitError> {
    let Some(pilot_run_id) = pilot_run_id
        .map(str::trim)
        .filter(|run_id| !run_id.is_empty())
    else {
        return Ok(false);
    };
    Ok(TaskJob(runtime)
        .stored_run_state(pilot_run_id)?
        .and_then(|state| state.trigger)
        .is_some_and(|trigger| trigger.kind == JobRunTriggerKind::Child))
}

/// The tasks a live execution claim holds, footprint-protecting phases only.
/// The claim guard both stale-repilot selection sites share: while a claim
/// holds a task, its meaning is still being executed against, so a stale
/// assessment keeps holding instead of queueing a fresh pilot.
pub(crate) fn live_execution_claim_tasks(
    runtime: &Stored,
) -> Result<std::collections::BTreeSet<String>, OrbitError> {
    Ok(task::inspect_live_execution_claims(runtime)?
        .into_iter()
        .map(|inspection| inspection.claim.task_id)
        .collect())
}

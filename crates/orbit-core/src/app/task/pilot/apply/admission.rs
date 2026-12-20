//! What a task-pilot apply admits: the prepared snapshot of each task, the
//! validated task and its promotion decision, and the promotion steps that run
//! once the pilot write has landed.

use orbit_common::OrbitError;
use orbit_types::task::{CrewSource, TaskComplexity, TaskRelation, TaskStatus};
use orbit_types::workflow::automation::members::PreparationPolicy;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::app::task::pilot;
use crate::app::task::pilot::MachineRequirement;
use crate::app::task::pilot::NativeOsRequirement;
use crate::app::task::pilot::PostDeployRequirement;
use crate::app::task::pilot::drain_promotion::{
    self, Approval, DrainAdmissionDecision, DrainAuthority,
};
use crate::app::task::pilot::{NoDiffClosure, PILOT_VERIFIED_NO_DIFF};
use crate::app::task::{CiSweepAdmissionDecision, CiSweepFilingEvidence, PromotionDecision};
use crate::runtime::Run;

#[derive(Clone)]
pub(in crate::app::task::pilot) struct PreparedTaskSnapshot {
    pub(in crate::app::task::pilot) context_files: Vec<String>,
    pub(in crate::app::task::pilot) status: TaskStatus,
    pub(in crate::app::task::pilot) complexity: Option<TaskComplexity>,
    pub(in crate::app::task::pilot) title: String,
    pub(in crate::app::task::pilot) tags: Vec<String>,
    pub(in crate::app::task::pilot) material: Option<(String, String)>,
    pub(in crate::app::task::pilot) status_neutral_fingerprint: Option<String>,
    /// Freshness-component digests captured with the fingerprint. Absent on a
    /// payload prepared before components were recorded; malformed input fails
    /// the apply instead of dropping the names.
    pub(in crate::app::task::pilot) material_components: Option<BTreeMap<String, String>>,
    /// History boundary used to prove a durable edit superseded preparation.
    /// Older payloads retain their existing drift refusal without that evidence.
    pub(in crate::app::task::pilot) history_len: Option<usize>,
    /// Deterministic feasibility findings for the tools this task's acceptance
    /// criteria require, computed at preparation [ORB-11980].
    pub(in crate::app::task::pilot) validation_tool_warnings: Vec<String>,
    /// Identity of the durable context creation grant the task held at
    /// preparation, `None` for none (or a payload prepared before grants).
    pub(in crate::app::task::pilot) context_creation_identity: Option<String>,
    /// Existing selectors trusted preparation explicitly established as
    /// required changes alongside any creation grants.
    pub(in crate::app::task::pilot) required_existing_selectors: Vec<String>,
    /// The pilot mode preparation chose for the task.
    pub(in crate::app::task::pilot) pilot_mode: PilotModeSnapshot,
    /// Host-verified deterministic `comment-hygiene` batch preparation, when
    /// this task is a selector-free `comment-hygiene` chore [ORB-26787].
    pub(in crate::app::task::pilot) comment_hygiene_batch: Option<Value>,
    /// Effective `[workflow.agent_corpus]` mapping for a corpus-dependent
    /// task. Absent when the template does not depend on the corpus,
    /// including a payload prepared before the field existed.
    pub(in crate::app::task::pilot) agent_corpus_mapping: Option<Value>,
}

/// How preparation asked the pilot to assess a task. The default, also read
/// from a payload prepared before modes, is a full pilot with no prior.
#[derive(Debug, Clone, Default)]
pub(in crate::app::task::pilot) struct PilotModeSnapshot {
    /// The re-check input; `Some` only when the task is re-checked.
    pub(in crate::app::task::pilot) recheck: Option<serde_json::Value>,
    /// Why a full pilot ran although a prior assessment existed.
    pub(in crate::app::task::pilot) reason: Option<String>,
    /// The latest assessment's receipt id at preparation.
    pub(in crate::app::task::pilot) prior_assessment_id: Option<String>,
}

pub(in crate::app::task::pilot) struct ValidatedTask {
    pub(in crate::app::task::pilot) task_id: String,
    pub(in crate::app::task::pilot) after: Vec<String>,
    pub(in crate::app::task::pilot) assessment: Value,
    pub(in crate::app::task::pilot) admission: Option<Admission>,
    /// Write `backlog` in the atomic pilot mutation itself (CI sweep).
    pub(in crate::app::task::pilot) promote: bool,
    /// Recorded as the typed decision of the pilot's history entry: a
    /// drain hold.
    pub(in crate::app::task::pilot) history_decision: Option<orbit_types::task::TaskDecision>,
    pub(in crate::app::task::pilot) complexity: TaskComplexity,
    pub(in crate::app::task::pilot) operation_id: String,
    /// The typed native-OS finding, persisted as the audit's
    /// `native_os_hold`.
    pub(in crate::app::task::pilot) required_os: Vec<NativeOsRequirement>,
    /// The typed owner-machine finding, persisted in the same hold.
    pub(in crate::app::task::pilot) required_machine: Option<MachineRequirement>,
    /// The typed post-deploy finding, persisted as the audit's
    /// `post_deploy`. It holds no admission.
    pub(in crate::app::task::pilot) post_deploy: Vec<PostDeployRequirement>,
    /// The typed UI finding: add the `ui` tag when the task lacks it.
    pub(in crate::app::task::pilot) user_facing_ui: bool,
    /// The pilot verified the task expects no repository diff: add the
    /// `no-diff-expected` tag when the task lacks it.
    pub(in crate::app::task::pilot) no_diff_expected: bool,
    /// Exact material certified by the atomic write, recovered from its audit
    /// on replay rather than adopted from a later task read.
    pub(in crate::app::task::pilot) applied_material: Option<AppliedTaskMaterial>,
    /// The pilot job run that produced the assessment, persisted as the
    /// audit's `pilot_run_id`.
    pub(in crate::app::task::pilot) pilot_run_id: Option<String>,
    /// The pilot run's crew, which an invalid-finding record attributes.
    pub(in crate::app::task::pilot) pilot_crew: Option<String>,
    /// The `<crew>@<effort>` this task's partition ran as when the run drew a
    /// task-pilot `<crew>@auto` member; reported as the result's
    /// `pilot_crew`, which pilot attribution prefers over the run's draw.
    pub(in crate::app::task::pilot) pilot_auto_crew: Option<String>,
}

impl ValidatedTask {
    /// Keep the atomic status, typed history hold and apply report tied to the
    /// admission decision made against the locked graph.
    pub(in crate::app::task::pilot) fn set_admission(&mut self, admission: Option<Admission>) {
        self.promote = matches!(
            &admission,
            Some(Admission::CiSweep(decision))
                if matches!(decision.decision, PromotionDecision::Promote)
        );
        self.history_decision = match &admission {
            Some(Admission::Drain(decision)) => {
                drain_promotion::drain_admission_hold_decision(decision)
            }
            _ => None,
        };
        self.admission = admission;
    }
}

/// The pilot's authorized output, sealed in the same atomic mutation as its
/// receipt. Selectors and complexity are already carried by `ValidatedTask`.
#[derive(Serialize, Deserialize)]
pub(in crate::app::task::pilot) struct AppliedTaskMaterial {
    pub(in crate::app::task::pilot) tags: Vec<String>,
    pub(in crate::app::task::pilot) crew: Option<String>,
    pub(in crate::app::task::pilot) crew_source: Option<CrewSource>,
    pub(in crate::app::task::pilot) relations: Vec<TaskRelation>,
    pub(in crate::app::task::pilot) material: Option<(String, String)>,
    pub(in crate::app::task::pilot) status_neutral_fingerprint: Option<String>,
    pub(in crate::app::task::pilot) material_components: Option<BTreeMap<String, String>>,
    /// The finding material and status this write left, so a rejection of
    /// the pilot's judgement binds to them rather than to a later read.
    /// Receipts written before this was sealed carry neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::app::task::pilot) finding_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::app::task::pilot) status: Option<TaskStatus>,
}

/// One task's promotion decision, by the authority that requested it.
pub(in crate::app::task::pilot) enum Admission {
    CiSweep(Box<CiSweepAdmissionDecision>),
    Drain(Box<DrainAdmissionDecision>),
}

/// Who, if anyone, authorized this apply to move `proposed` work to backlog.
pub(in crate::app::task::pilot) enum PromotionAuthority<'a> {
    None,
    /// A CI sweep's exact filing record; `promotion_authorized` is the literal
    /// authority, carried into each decision.
    CiSweep(&'a CiSweepFilingEvidence, bool),
    /// A verified `--approve-proposed` drain.
    Drain(DrainAuthority),
}

pub(in crate::app::task::pilot) enum CheckedAdmission {
    Apply(Option<Admission>),
    Superseded(Value),
}

/// Approve a drain-promoted task once its pilot write landed, recording on
/// the decision whether this apply made the transition. A hold found at the
/// approval boundary turns the decision into a withhold with its own
/// classification.
pub(in crate::app::task::pilot) fn approve_promoted(
    runtime: &Run,
    validated: &mut ValidatedTask,
    snapshot: &PreparedTaskSnapshot,
    policy: &PreparationPolicy,
    drain: &DrainAuthority,
) -> Result<(), OrbitError> {
    let Some(Admission::Drain(decision)) = validated.admission.as_ref() else {
        return Ok(());
    };
    if !matches!(decision.decision, PromotionDecision::Promote) {
        return Ok(());
    }
    let approval = drain_promotion::approve(runtime, validated, snapshot, policy, &drain.run_id)?;
    let Some(Admission::Drain(decision)) = validated.admission.as_mut() else {
        return Ok(());
    };
    decision.approved = Some(matches!(approval, Approval::Approved));
    if let Approval::Held {
        classification,
        evidence,
    } = approval
    {
        decision.decision = PromotionDecision::Withhold;
        decision.classification = classification.to_string();
        decision.evidence = evidence;
    }
    Ok(())
}

/// Close a task either authority held as `pilot_verified_no_diff` once its
/// pilot write landed, recording on the decision whether it was archived and
/// on which commits, or why it stays proposed. The pilot write already
/// stands, so a failed close is reported rather than failing the apply.
pub(in crate::app::task::pilot) fn close_verified_no_diff(
    runtime: &Run,
    validated: &mut ValidatedTask,
) {
    let closure = match validated.admission.as_mut() {
        Some(Admission::CiSweep(decision)) if decision.classification == PILOT_VERIFIED_NO_DIFF => {
            &mut decision.closure
        }
        Some(Admission::Drain(decision)) if decision.classification == PILOT_VERIFIED_NO_DIFF => {
            &mut decision.closure
        }
        _ => return,
    };
    match pilot::close_verified_no_diff(runtime, &validated.task_id) {
        Ok(Some(NoDiffClosure::Archived { covering_commits })) => {
            closure.closed = Some(true);
            closure.covering_commits = Some(covering_commits);
        }
        Ok(Some(NoDiffClosure::Held { reason, .. })) => {
            closure.closed = Some(false);
            closure.not_closed_reason = Some(reason);
        }
        Ok(None) => closure.closed = Some(false),
        Err(error) => {
            tracing::warn!(
                target: "orbit.core.task_pilot",
                task_id = %validated.task_id,
                %error,
                "could not close a task task-pilot verified as already fixed"
            );
            closure.closed = Some(false);
            closure.not_closed_reason = Some(error.to_string());
        }
    }
}

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::Utc;
use orbit_common::governance::authorization::agent_context_declared;
use orbit_common::protocol::tool_input::required_string;
use orbit_common::security::release::sha256_hex;
use orbit_common::{OrbitError, SourceRepairAuthorityRefusal, SourceRepairRunStateRefusal};
use orbit_engine::TaskAutomationUpdate;
use orbit_engine::{HostEnvironment, RunLifecycle};
use orbit_store::contract::JobRunQuery;
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::{
    self, JobRun, JobRunState, JobV2, PR_AUTO_FIX_BUDGET, PipelineState,
    RESIDENT_SOURCE_REPAIR_PROVENANCE, ReviewAdmission, SOURCE_REPAIR_KEY, SOURCE_REPAIR_LINKED,
    SOURCE_REPAIR_RESERVED, SourceRepairAdmission, SourceRepairBinding, pr_auto_fix_attempts,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::adoption_conflict::reservation_ended_in_blocked_adoption_conflict;
use super::{
    PublicationMode, RefusedRecovery, check_resident_delivery_recovery,
    held_completion_retry_lineage, observe_held_retry_source, observe_inline_repair_lineage,
    observe_published_source, observe_retained_patch, observe_source_successor,
    refuse_active_task_deliveries, refuse_unacknowledged_newer_deliveries,
    repairable_published_source, require_current_requeue_source, require_resident_review_conflict,
    resumed_recovery, retained_patch_unchanged, source_owner_unchanged, source_repair_linked_run,
    source_repair_reservation_digests, source_successor_unchanged,
    submit_resident_quota_completion,
};
use crate::app::run::PipelineSubmission;
use crate::app::run::ReviewAdmissionHook;
use crate::app::run::resume::plan::ResumePlan;
use crate::app::run::resume::resume_lineage_run_ids;
use crate::app::run::{RunOwnerLiveness, run_owner_liveness};
use crate::app::task;
use crate::app::task::{ConflictSourceRepairRoute, EngineHostPort};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run_input::carried_task_ids;

/// Longest `unmet_acceptance` evidence a submit accepts, in bytes.
const MAX_UNMET_ACCEPTANCE_BYTES: usize = 32768;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: String,
    task_id: String,
    request_key: Option<String>,
    binding: Option<SourceRepairBinding>,
    diagnosis: Option<String>,
    unmet_acceptance: Option<String>,
    policy_digest: Option<String>,
    reservation_digest: Option<String>,
    /// Inspect only: bind the uncommitted edits the stopped source's final
    /// recovery left in its retained checkout. Submit reads the choice from
    /// the binding's `retained_patch`.
    adopt_retained_edits: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RepairLink {
    pub(super) request_key: String,
    pub(super) run_id: String,
}

/// Who starts a delivery recovery leaf.
pub(crate) enum DeliveryRecoveryAuthority<'a> {
    /// The authenticated resident tool, which supplies the ledger key.
    Resident { action_key: &'a str, actor: &'a str },
    /// An operator holding the override, outside any resident cycle. The
    /// reservation records `actor` and `provenance`; the operator's
    /// diagnosis is the audited reason.
    Operator { actor: &'a str, provenance: &'a str },
}

struct NormalizedSubmitRequest<'a> {
    source_id: &'a str,
    task_id: &'a str,
    request_key: &'a str,
    binding: &'a SourceRepairBinding,
    diagnosis: String,
    unmet_acceptance: &'a Option<String>,
    policy_digest: &'a Option<String>,
    reconcile: bool,
    reservation_digest: Option<&'a str>,
    actor: &'a str,
    provenance: &'a str,
    allow_base_only_merge: bool,
}

enum ReservationDecision {
    New {
        existing: Vec<SourceRepairAdmission>,
    },
    Existing {
        effective: Box<SourceRepairAdmission>,
    },
    FreshAuthorization {
        original: Box<SourceRepairAdmission>,
        effective: Box<SourceRepairAdmission>,
    },
}

impl ReservationDecision {
    fn effective(&self) -> Option<&SourceRepairAdmission> {
        match self {
            Self::New { .. } => None,
            Self::Existing { effective } | Self::FreshAuthorization { effective, .. } => {
                Some(effective.as_ref())
            }
        }
    }
}

struct PreflightedSubmission {
    source: JobRun,
    task: Task,
    ancestors: BTreeSet<String>,
    lineage: BTreeSet<String>,
    current_review: ReviewAdmission,
    authorization: AuthorizedRepair,
}

enum AuthorizedRepair {
    New {
        attempt: u32,
    },
    Existing(Box<SourceRepairAdmission>),
    Reconcile {
        reservation: Box<SourceRepairAdmission>,
    },
}

struct SourceRepairSubmission<'a> {
    rt: &'a Run,
    request: NormalizedSubmitRequest<'a>,
}

impl SourceRepairSubmission<'_> {
    fn resolve_reservation_decision(&self) -> Result<ReservationDecision, OrbitError> {
        let reservations = history(self.rt.stored(), self.request.task_id)?;
        let prior = reservations
            .iter()
            .find(|record| record.request_key == self.request.request_key);
        let originals = orbit_types::workflow::source_repair_reservations(&task::get_task_history(
            self.rt.stored(),
            self.request.task_id,
        )?)
        .map_err(|err| refuse(err.to_string()))?;
        let original = originals
            .iter()
            .find(|record| record.request_key == self.request.request_key);
        if self.request.reconcile {
            let original = original
                .ok_or_else(|| refuse("reconciliation requires an existing reservation"))?;
            if self.request.reservation_digest != Some(digest(original)?.as_str()) {
                return Err(refuse(
                    "inspect and acknowledge the exact original reservation_digest",
                ));
            }
            if original.policy_digest.as_deref()
                != Some(
                    source_rework_policy(self.rt, self.request.actor, self.request.provenance)?
                        .as_str(),
                )
            {
                return Err(refuse("current policy changed after reservation"));
            }
        } else if self.request.reservation_digest.is_some() {
            return Err(refuse(
                "reservation_digest requires explicit reconcile action",
            ));
        }
        let fresh_authorization = match (prior, original) {
            (Some(prior), Some(original)) if self.request.reconcile => {
                digest(prior)? == digest(original)?
            }
            _ => false,
        };
        if prior.is_some_and(|record| {
            (!fresh_authorization && record.binding != *self.request.binding)
                || record.diagnosis != self.request.diagnosis
                || record.unmet_acceptance != *self.request.unmet_acceptance
                || record.policy_digest != *self.request.policy_digest
                || record.authorized_by != self.request.actor
                || record.authorizer_provenance != self.request.provenance
        }) {
            return Err(refuse("request_key already reserved different input"));
        }
        match (prior, original) {
            (Some(effective), Some(original)) if fresh_authorization => {
                Ok(ReservationDecision::FreshAuthorization {
                    original: Box::new(original.clone()),
                    effective: Box::new(effective.clone()),
                })
            }
            (Some(effective), _) => Ok(ReservationDecision::Existing {
                effective: Box::new(effective.clone()),
            }),
            (None, _) => Ok(ReservationDecision::New {
                existing: reservations,
            }),
        }
    }

    fn reconcile_linked_replay(
        &self,
        decision: &ReservationDecision,
    ) -> Result<Option<Value>, OrbitError> {
        // Reconcile lost answers before observing the task a worker may have
        // rebound. Explicit new consent is only possible when no run exists.
        let Some(record) = decision.effective() else {
            return Ok(None);
        };
        let Some(run) = source_repair_linked_run(
            self.rt.stored(),
            self.request.task_id,
            self.request.source_id,
            self.request.request_key,
        )?
        else {
            return Ok(None);
        };
        if matches!(decision, ReservationDecision::FreshAuthorization { .. }) {
            return Err(refuse(
                "reservation already has a run; replay its original submit payload",
            ));
        }
        if run.retry_source_run_id.as_deref() != Some(self.request.source_id)
            || run
                .input
                .as_ref()
                .and_then(|input| input.get(SOURCE_REPAIR_KEY))
                .map(digest)
                .transpose()?
                != Some(digest(record)?)
        {
            return Err(refuse("linked repair evidence changed"));
        }
        // A lost spawn reply can leave the durable run without its
        // post-insert link. Append the corroborated link, never start
        // another worker or rewrite the original receipt.
        if !task::get_task_history(self.rt.stored(), self.request.task_id)?
            .iter()
            .any(|entry| {
                entry.event == SOURCE_REPAIR_LINKED
                    && entry
                        .note
                        .as_deref()
                        .and_then(|note| serde_json::from_str::<RepairLink>(note).ok())
                        .is_some_and(|link| link.request_key == self.request.request_key)
            })
        {
            source_repair_event(
                self.rt,
                self.request.task_id,
                SOURCE_REPAIR_LINKED,
                json!({"request_key": self.request.request_key, "run_id": run.run_id}),
            )?;
        }
        Ok(Some(json!({
            "run_id": run.run_id,
            "retry_source_run_id": self.request.source_id,
            "state": run.state,
            "replayed": true,
        })))
    }

    fn preflight_no_run_submission(
        &self,
        decision: ReservationDecision,
    ) -> Result<PreflightedSubmission, OrbitError> {
        let reserved = decision.effective().is_some();
        let (source, task, observed) = observe_source_repair(
            self.rt,
            self.request.source_id,
            self.request.task_id,
            reserved,
            self.request.binding.retained_patch.is_some(),
            self.request.allow_base_only_merge,
        )?;
        if observed != *self.request.binding {
            return Err(refuse(
                "binding is stale; inspect the exact source, scope and lease again",
            ));
        }
        // Linked replays return above. A reservation without a run must still
        // respect a backlog hold before it can readmit the task or start work.
        if let Some(wait) = task::recovery_wait(self.rt, &task)? {
            return Err(OrbitError::InvalidInput(wait.detail()));
        }
        if let Some(hold) = task::schedule_hold(self.rt.stored(), &task)? {
            return Err(hold.refusal(&task.id));
        }
        let source_state =
            crate::app::run::read_run_state(self.rt.stored(), self.request.source_id)?
                .ok_or_else(|| refuse("source checkpoints missing"))?;
        if super::inline_publication::requires_fresh_rework_authority(&source, &source_state) {
            if self.request.unmet_acceptance.is_none()
                || self.request.policy_digest.as_deref()
                    != Some(
                        source_rework_policy(self.rt, self.request.actor, self.request.provenance)?
                            .as_str(),
                    )
            {
                return Err(refuse(
                    "publication requires unmet_acceptance evidence and the inspected current policy_digest",
                ));
            }
        } else if self.request.unmet_acceptance.is_some() || self.request.policy_digest.is_some() {
            return Err(refuse(
                "publication rework fields do not authorize this source state; resubmit without \
                     unmet_acceptance and policy_digest, which apply only to a successful or kept \
                     inline publication",
            ));
        }
        // The same lifecycle predicate as automation readmission, under the
        // same owning task lock, before any reservation, charge or task effect.
        if crate::app::task::in_progress_transition_requires_plan(task.status) {
            crate::app::task::ensure_task_has_execution_plan(&task.id, &task.plan)?;
        }
        if !crate::app::task::task_status_transition_allowed(task.status, TaskStatus::InProgress) {
            return Err(refuse("task lifecycle refuses source repair readmission"));
        }
        if let ReservationDecision::FreshAuthorization { original, .. } = &decision {
            super::reconciliation::validate_source_repair_plan_correction(
                &task,
                original,
                self.request.binding,
            )?;
        }
        // Resolve all deterministic lifecycle, lineage and policy prerequisites
        // before appending either reservation or fresh consent.
        let (ancestors, lineage) = resume_lineage_run_ids(self.rt.stored(), &source)?;
        let mut fresh = json!({"task_ids":[task.id]});
        crate::app::port::JobReview(self.rt.stored()).install_review_admission(
            workflow::TASK_PR_PIPELINE_JOB,
            &mut fresh,
            None,
            false,
        )?;
        let current_review: ReviewAdmission =
            serde_json::from_value(fresh[orbit_types::workflow::REVIEW_ADMISSION_KEY].clone())
                .map_err(|err| refuse(err.to_string()))?;
        // A resident repairing a blocked task's candidate needs a review layer
        // for the code it writes. A task in review is admitted only once the
        // forge confirms its published pull request conflicts on the recorded
        // head, and the leaf only reconciles that candidate with its base, so
        // a workspace with `review.timing = off` may still reach it instead of
        // stranding the pull request and its footprint locks. The repair
        // budget, binding, lease and fresh required checks apply unchanged.
        if self.request.provenance == RESIDENT_SOURCE_REPAIR_PROVENANCE
            && !current_review.gates_merge()
            && task.status != TaskStatus::Review
        {
            return Err(refuse(
                "resident recovery requires before-PR or before-landing review, except for a \
                 task in review whose pull request conflicts with its base",
            ));
        }
        // The crew the repair run will draw must be able to start here. Checked
        // before the reservation, repair-budget charge or task readmission, so
        // a missing credential source costs nothing.
        super::task_crew::TaskCrew {
            rt: self.rt,
            task: &task,
            fresh_input: &fresh,
        }
        .require_ready()?;
        if let Some(prior) = decision.effective() {
            let mut comparable = current_review.clone();
            comparable.captured_at = prior.review.captured_at;
            if digest(&comparable)? != digest(&prior.review)? {
                return Err(refuse(
                    "current review/validation policy changed after reservation",
                ));
            }
        }
        let authorization = match decision {
            ReservationDecision::New { existing } => {
                let spent = pr_auto_fix_attempts(
                    &task::get_task_history(self.rt.stored(), &task.id)?,
                    &self.request.binding.pull_request,
                )
                .len()
                    + existing
                        .iter()
                        .filter(|record| {
                            record.binding.pull_request_url == self.request.binding.pull_request_url
                        })
                        .count();
                if spent >= PR_AUTO_FIX_BUDGET as usize {
                    return Err(refuse("pull request repair budget exhausted"));
                }
                for record in &existing {
                    if record.binding.pull_request_url == self.request.binding.pull_request_url
                        && record.binding.head_sha == self.request.binding.head_sha
                        && !reservation_ended_in_blocked_adoption_conflict(
                            self.rt.host(),
                            &task,
                            record,
                        )?
                    {
                        return Err(refuse(
                            "this published head already has a repair reservation; replay its request_key",
                        ));
                    }
                }
                AuthorizedRepair::New {
                    attempt: spent as u32 + 1,
                }
            }
            ReservationDecision::Existing { effective } => AuthorizedRepair::Existing(effective),
            ReservationDecision::FreshAuthorization { effective, .. } => {
                AuthorizedRepair::Reconcile {
                    reservation: effective,
                }
            }
        };
        Ok(PreflightedSubmission {
            source,
            task,
            ancestors,
            lineage,
            current_review,
            authorization,
        })
    }

    fn commit_source_repair_submission(
        self,
        preflighted: PreflightedSubmission,
    ) -> Result<Value, OrbitError> {
        let PreflightedSubmission {
            source,
            task,
            ancestors,
            lineage,
            mut current_review,
            authorization,
        } = preflighted;
        let admission = match authorization {
            AuthorizedRepair::New { attempt } => {
                let record = SourceRepairAdmission {
                    request_key: self.request.request_key.into(),
                    binding: self.request.binding.clone(),
                    diagnosis: self.request.diagnosis,
                    unmet_acceptance: self.request.unmet_acceptance.clone(),
                    policy_digest: self.request.policy_digest.clone(),
                    authorized_by: self.request.actor.into(),
                    authorizer_provenance: self.request.provenance.into(),
                    authorized_at: Utc::now(),
                    attempt,
                    review: current_review,
                };
                source_repair_event(
                    self.rt,
                    &task.id,
                    SOURCE_REPAIR_RESERVED,
                    serde_json::to_value(&record).map_err(|err| refuse(err.to_string()))?,
                )?;
                record
            }
            AuthorizedRepair::Existing(record) => *record,
            AuthorizedRepair::Reconcile { reservation } => {
                let reservation = *reservation;
                let mut authorization = reservation.clone();
                authorization.binding = self.request.binding.clone();
                authorization.authorized_at = Utc::now();
                current_review.captured_at = authorization.authorized_at;
                authorization.review = current_review;
                source_repair_event(
                    self.rt,
                    &task.id,
                    orbit_types::workflow::SOURCE_REPAIR_RECONCILED,
                    serde_json::to_value(orbit_types::workflow::SourceRepairReconciliation {
                        reservation,
                        authorization: authorization.clone(),
                    })
                    .map_err(|err| refuse(err.to_string()))?,
                )?;
                authorization
            }
        };
        // Build new input from a small allowlist. No completion, auto-fix,
        // certification, crew draw or checkpoint from the old run survives.
        let input = json!({
            "task_ids": [task.id],
            "base_branch": self.request.binding.base_branch,
            "base_sync": "remote",
            "completion": "review",
            "auto_fix": false,
            orbit_types::workflow::REVIEW_ADMISSION_KEY: admission.review,
            SOURCE_REPAIR_KEY: admission,
        });
        // Normal admission resolves the current task crew with its original
        // assignment provenance. Copying task.crew into an explicit run override
        // would bypass provider holds and turn a pool/default into operator intent.
        let attempt = source.attempt.saturating_add(1);
        let plan = ResumePlan {
            source,
            input: input.clone(),
            attempt,
            resume_state: None,
            lineage,
            ancestors,
            review_checkpoints: BTreeMap::new(),
            checkpoint_batch_id: None,
            merge_quota_recovery: None,
            pinned_definition: None,
            completion_repair: false,
        };
        // Review -> in-progress is a new operator source decision, not restored
        // completion authority. Lifecycle was preflighted before persistence.
        if task.status != TaskStatus::InProgress {
            let authority = if self.request.provenance == RESIDENT_SOURCE_REPAIR_PROVENANCE {
                "resident"
            } else {
                "operator"
            };
            self.rt.engine_host().apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    expected_status: Some(task.status),
                    status_event: Some("source_repair_readmitted".into()),
                    status_note: Some(format!(
                        "{authority} source repair request {}; source={}; completion=review",
                        self.request.request_key, self.request.source_id
                    )),
                    ..Default::default()
                },
            )?;
        }
        let submitted = crate::app::run::submit_persisted_pipeline_run(
            self.rt,
            PipelineSubmission {
                resume: Some(&plan),
                ..PipelineSubmission::catalog(
                    workflow::TASK_PR_PIPELINE_JOB,
                    input,
                    Some(self.request.actor),
                )
            },
        )?;
        source_repair_event(
            self.rt,
            &task.id,
            SOURCE_REPAIR_LINKED,
            json!({"request_key": self.request.request_key, "run_id": submitted.run_id}),
        )?;
        Ok(json!({
            "run_id": submitted.run_id,
            "retry_source_run_id": self.request.source_id,
            "replayed": false,
            "completion": "review",
        }))
    }
}

/// Use the ordinary source-repair admission with the exact publication
/// observed by the owner. Source and decision checks share the owning task
/// lock.
///
/// A resident is held to its mandate's limits: one recovery per task per
/// rolling 24 hours, a review task only when its pull request conflicts with
/// its base, and a policy that gates merges. An operator is not; as with an
/// explicit `source_repair` submit, the operator decides. Its task must be
/// blocked or in review, and its request key is bound to the source run so
/// a repeated call replays the recorded run. An operator's call on a
/// successful owner-local publication also supplies the rework consent that
/// publication needs: its diagnosis as the evidence and the policy digest
/// inspected now. A claimed delivery is still refused.
pub(crate) fn submit_delivery_recovery(
    rt: &Run,
    task_id: &str,
    source_id: &str,
    diagnosis: &str,
    authority: DeliveryRecoveryAuthority<'_>,
) -> Result<Value, OrbitError> {
    rt.stored()
        .require_workspace_claim("orbit.task.resume_delivery", None)?;
    rt.stored().ensure_coordination_task_write_permitted()?;
    let mut response = None;
    // A refusal of a blocked task whose stopped run never published, or whose
    // failure handoff published an adoptable `[BLOCKED]` PR, names the requeue
    // route. Naming it asks git and the forge, so an observation refusal is
    // parked here and named only after the task write lock is released.
    let mut observation_refusal = None;
    rt.stored().stores().tasks().with_task_write_lock(task_id, &mut || {
        let (key, actor, provenance, binding, rework) = match authority {
            DeliveryRecoveryAuthority::Resident { action_key, actor } => {
                if let Some(resumed) =
                    submit_resident_quota_completion(rt, task_id, source_id, actor)?
                {
                    response = Some(resumed);
                    return Ok(());
                }
                check_resident_delivery_recovery(rt, task_id, action_key)?;
                let (source, task, binding) =
                    match observe_source_repair(rt, source_id, task_id, false, false, false) {
                        Ok(observed) => observed,
                        Err(refusal) => {
                            observation_refusal = Some(refusal);
                            return Ok(());
                        }
                    };
                if !matches!(source.state, JobRunState::Failed | JobRunState::Held) {
                    return Err(refuse(
                        "resident recovery requires a failed or held delivery run",
                    ));
                }
                if task.status == TaskStatus::Review {
                    require_resident_review_conflict(rt.host(), &binding)?;
                }
                (
                    action_key.to_string(),
                    actor,
                    RESIDENT_SOURCE_REPAIR_PROVENANCE,
                    binding,
                    (None, None),
                )
            }
            DeliveryRecoveryAuthority::Operator { actor, provenance } => {
                let key = format!("operator-resume:{source_id}");
                let prior = history(rt.stored(), task_id)?
                    .into_iter()
                    .find(|record| record.request_key == key);
                // A replay answers with its recorded run, even after the task
                // it readmitted has left these states and a newer run is
                // bound, so it resubmits the reserved binding and the rework
                // fields it reserved.
                let (binding, rework) = match prior {
                    Some(record) => (
                        record.binding,
                        (record.unmet_acceptance, record.policy_digest),
                    ),
                    None => {
                        if !matches!(
                            task::get_task(rt.stored(), task_id)?.status,
                            TaskStatus::Blocked | TaskStatus::Review
                        ) {
                            return Err(refuse(
                                "operator delivery recovery requires a blocked task or a task in review",
                            ));
                        }
                        match observe_source_repair(rt, source_id, task_id, false, false, false) {
                            Ok((source, _, binding)) => {
                                // The operator's explicit call is the consent a
                                // successful publication needs to be reworked: its
                                // diagnosis is the evidence and the policy digest is
                                // the one inspected now. Observation refused claimed
                                // and foreign runs above.
                                let rework = if source.state == JobRunState::Success {
                                    (
                                        Some(operator_rework_evidence(diagnosis)),
                                        Some(source_rework_policy(rt, actor, provenance)?),
                                    )
                                } else {
                                    (None, None)
                                };
                                (binding, rework)
                            }
                            Err(refusal) => {
                                observation_refusal = Some(refusal);
                                return Ok(());
                            }
                        }
                    }
                };
                (key, actor, provenance, binding, rework)
            }
        };
        let (unmet_acceptance, policy_digest) = rework;
        // A resident never mints the consent needed to rework an already
        // successful publication or a kept inline handoff; an operator's call
        // on a successful publication carries it above.
        let request = Request {
            action: "submit".into(),
            task_id: task_id.into(),
            request_key: Some(key),
            binding: Some(binding),
            diagnosis: Some(diagnosis.into()),
            unmet_acceptance,
            policy_digest,
            reservation_digest: None,
            adopt_retained_edits: None,
        };
        response = Some(submit_source_repair(
            rt, source_id, &request, actor, provenance, false,
        )?);
        Ok(())
    })?;
    if let Some(refusal) = observation_refusal {
        let refused = RefusedRecovery {
            rt,
            task_id,
            source_id,
        };
        return Err(refused.name_requeue_route(refusal));
    }
    response.ok_or_else(|| refuse("admission lock did not execute"))
}

/// The rework evidence an operator's call on a successful publication carries:
/// the consent statement followed by their diagnosis, cut at a character
/// boundary when the pair would pass the evidence limit. The full diagnosis
/// still travels in the request's own `diagnosis` field, so the limit a caller
/// can meet stays the diagnosis one.
fn operator_rework_evidence(diagnosis: &str) -> String {
    const LEAD: &str = "The operator chose to repair the published candidate: ";
    const CUT: &str = " [cut; the full diagnosis is recorded with the repair]";
    let room = MAX_UNMET_ACCEPTANCE_BYTES - LEAD.len();
    if diagnosis.len() <= room {
        return format!("{LEAD}{diagnosis}");
    }
    let mut end = room - CUT.len();
    while !diagnosis.is_char_boundary(end) {
        end -= 1;
    }
    format!("{LEAD}{}{CUT}", &diagnosis[..end])
}

/// How explicit source repair can resolve a conflicting pipeline
/// publication given `task`'s current status and bound source run.
pub(crate) fn pipeline_conflict_source_repair_route(
    rt: &Run,
    task: &Task,
) -> Result<ConflictSourceRepairRoute, OrbitError> {
    let Some(bound_id) = task.job_run_id.as_deref() else {
        return Ok(ConflictSourceRepairRoute::Unavailable { source_state: None });
    };
    let (source_id, source) = match crate::app::run::TaskPort(rt)
        .held_review_decision_completion_retry(task, bound_id)?
    {
        Some((retry_id, retry, _)) => (retry_id, retry),
        None => {
            let Some(source) = crate::app::run::get_job_run_backend(rt.stored(), bound_id)? else {
                return Ok(ConflictSourceRepairRoute::Unavailable { source_state: None });
            };
            (bound_id.to_string(), source)
        }
    };
    let source_id = source_id.as_str();
    let source_state = Some(source.state);
    let Some(state) = crate::app::run::read_run_state(rt.stored(), source_id)? else {
        return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
    };
    if !repairable_published_source(rt.host(), &source, &task.id)? {
        return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
    }
    if let Some(resumed) = resumed_recovery(rt.host(), &source, &task.id)?
        && resumed.owner.run_id != source_id
    {
        return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
    }
    let inline = source.state == JobRunState::Failed
        && super::inline_publication::kept_inline_publication(&state);
    let adopt_retained_edits = if inline {
        if observe_source_repair(rt, source_id, &task.id, false, false, false).is_ok() {
            false
        } else if observe_source_repair(rt, source_id, &task.id, false, true, false).is_ok() {
            true
        } else {
            return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
        }
    } else {
        false
    };
    let status_admitted = task.status == TaskStatus::Review
        || inline
        || matches!(
            (source.state, task.status),
            (
                JobRunState::Failed,
                TaskStatus::Backlog | TaskStatus::Blocked
            ) | (JobRunState::Held, TaskStatus::Blocked)
        );
    if !status_admitted {
        return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
    }
    if super::inline_publication::requires_fresh_rework_authority(&source, &state) {
        Ok(ConflictSourceRepairRoute::ReworkRequired {
            adopt_retained_edits,
        })
    } else {
        Ok(ConflictSourceRepairRoute::FieldFree)
    }
}

// Task meaning and the immutable publication are bound separately. Keeping
// policy independent of task selectors allows the host's recorded delivery
// widening while still refusing configuration changes before source effects.
fn source_rework_policy(rt: &Run, actor: &str, provenance: &str) -> Result<String, OrbitError> {
    let mut definition =
        crate::app::run::load_v2_job_asset_by_name(rt.host(), workflow::TASK_PR_PIPELINE_JOB)?.1;
    orbit_engine::resolve_job_catalog_refs_for_execution(
        &mut definition,
        &rt.host()
            .v2_activity_catalog()
            .map_err(|e| refuse(e.to_string()))?,
    )
    .map_err(|e| refuse(e.to_string()))?;
    let mut fresh = json!({"task_ids":[]});
    crate::app::port::JobReview(rt.stored()).install_review_admission(
        workflow::TASK_PR_PIPELINE_JOB,
        &mut fresh,
        None,
        false,
    )?;
    // Capture time is not policy; every inspection resolves it afresh.
    fresh[orbit_types::workflow::REVIEW_ADMISSION_KEY]
        .as_object_mut()
        .ok_or_else(|| refuse("current review admission unavailable"))?
        .remove("captured_at");
    let environment = rt.engine_host().validation_subprocess_environment();
    digest(&json!({
        "schema_version":1, "workspace":rt.base().workspace_id()?,
        "machine":rt.stored().automation_machine_identity(), "actor":actor, "provenance":provenance,
        "definition":definition, "review":fresh,
        "gates":crate::app::run::host_validation_gates(rt).gates,
        "operation":rt.base().operation_policy(), "crews":rt.base().settings().crews(),
        "validation_policy":format!("{:?}",rt.base().settings().validation_env()),
        "environment":format!("{environment:?}"),
    }))
}

pub(crate) fn validate_source_repair_admission(rt: &Run, run_id: &str) -> Result<(), OrbitError> {
    if rt.base().role().is_worker() {
        return Err(refuse(
            "claimed executions cannot apply operator source repair",
        ));
    }
    let run = crate::app::run::get_job_run_backend(rt.stored(), run_id)?
        .ok_or_else(|| refuse("repair run missing"))?;
    let record: SourceRepairAdmission = serde_json::from_value(
        run.input
            .as_ref()
            .and_then(|i| i.get(SOURCE_REPAIR_KEY))
            .cloned()
            .ok_or_else(|| refuse("admission missing"))?,
    )
    .map_err(|e| refuse(e.to_string()))?;
    let binding = &record.binding;
    let task = task::get_task(rt.stored(), &binding.task_id)?;
    let source = crate::app::run::get_job_run_backend(rt.stored(), &binding.source_run_id)?
        .ok_or_else(|| refuse("source disappeared"))?;
    let state = crate::app::run::read_run_state(rt.stored(), &binding.source_run_id)?
        .ok_or_else(|| refuse("source checkpoints disappeared"))?;
    let definition = source_repair_definition(rt.host(), &source)?;
    if super::inline_publication::requires_fresh_rework_authority(&source, &state)
        && (record
            .unmet_acceptance
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
            || record.policy_digest.as_deref()
                != Some(
                    source_rework_policy(rt, &record.authorized_by, &record.authorizer_provenance)?
                        .as_str(),
                ))
    {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::ReworkAuthorityChanged,
        ));
    }
    if source.state == JobRunState::Failed
        && super::inline_publication::kept_inline_publication(&state)
        && binding.superseded.is_none()
    {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::InlineLineageMissing,
        ));
    }
    retained_patch_unchanged(rt.host(), binding)?;
    super::base_only_merge::verify_bound_base_only_merge(&rt.base().paths().repo_root, binding)?;
    if !source_successor_unchanged(rt, binding, run_id)? {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::SuccessorChanged,
        ));
    }
    refuse_active_task_deliveries(rt.stored().stores().jobs(), &task.id, Some(run_id))?;
    if !source_owner_unchanged(rt.host(), &source, binding)? {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::CheckpointOwnerChanged,
        ));
    }
    if run_evidence_digest(&source, &state, &definition)? != binding.source_digest {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::SourceEvidenceChanged,
        ));
    }
    if !super::adoption::admitted_task_matches(
        &task,
        &task::get_task_history(rt.stored(), &task.id)?,
        run_id,
        record.authorized_at,
        &binding.task_digest,
        run.created_at,
        super::adoption::admitted_repair_crew(&run),
    )? {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::TaskMeaningChanged,
        ));
    }
    if binding.schema_version != 1
        || binding.workspace_id != rt.base().workspace_id()?
        || run
            .executed_on
            .as_ref()
            .is_none_or(|origin| origin.machine_id != binding.machine_id)
        || task
            .job_run_machine
            .as_ref()
            .is_none_or(|origin| origin.machine_id != binding.machine_id)
        || run.job_id != workflow::TASK_PR_PIPELINE_JOB
        || !matches!(run.state, JobRunState::Pending | JobRunState::Running)
        || run.retry_source_run_id.as_deref() != Some(binding.source_run_id.as_str())
        || task.job_run_id.as_deref() != Some(run_id)
        || task.status != TaskStatus::InProgress
        || rt.stored().automation_machine_identity() != Some(binding.machine_id.as_str())
        || !repairable_published_source(rt.host(), &source, &task.id)?
        || run_owner_liveness(&source) != RunOwnerLiveness::Stopped
        || rt
            .stored()
            .stores()
            .jobs()
            .local_pull_for_run(run_id)?
            .is_some()
        || !task::resolve_task_execution_claims(rt.stored(), &task.id)?.is_empty()
        || !history(rt.stored(), &task.id)?
            .iter()
            .any(|r| digest(r).ok() == digest(&record).ok())
    {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::BindingChanged,
        ));
    }
    task_pr_association(&task, &binding.pull_request, &binding.pull_request_url)?;
    Ok(())
}

pub(crate) fn source_repair_request(
    rt: &Run,
    session: &ToolSessionContext,
    input: &Value,
) -> Result<Value, OrbitError> {
    if agent_context_declared(&orbit_common::Env::capture()) || rt.base().role().is_worker() {
        return Err(OrbitError::CapabilityDenied(
            "source repair requires an operator on the owning host".into(),
        ));
    }
    let authority = rt
        .stored()
        .admit_operator_operation("orbit.workflow.run.resume", session)?;
    let actor = authority
        .remote_caller_machine_id
        .clone()
        .map_or_else(|| rt.base().actor().resolve_write_label(None, None), Ok)?;
    let source_id = required_string(input, &["id"], "id")?;
    let request: Request = serde_json::from_value(input["source_repair"].clone())
        .map_err(|error| OrbitError::InvalidInput(format!("invalid source_repair: {error}")))?;
    rt.stored().require_workspace_claim(
        "orbit.workflow.run.resume",
        input.get("claim_token").and_then(Value::as_str),
    )?;
    match request.action.as_str() {
        "inspect" => {
            let adopt = request.adopt_retained_edits == Some(true);
            let (source, _, binding) =
                observe_source_repair(rt, &source_id, &request.task_id, false, adopt, true)?;
            let retained = if adopt {
                retained_patch_unchanged(rt.host(), &binding)?
            } else {
                None
            };
            let mut fresh = json!({"task_ids":[request.task_id]});
            crate::app::port::JobReview(rt.stored()).install_review_admission(
                workflow::TASK_PR_PIPELINE_JOB,
                &mut fresh,
                None,
                false,
            )?;
            let source_state = crate::app::run::read_run_state(rt.stored(), &source_id)?
                .ok_or_else(|| refuse("source checkpoints missing"))?;
            let policy_digest = if super::inline_publication::requires_fresh_rework_authority(
                &source,
                &source_state,
            ) {
                Some(source_rework_policy(
                    rt,
                    &actor,
                    &authority.provenance.to_string(),
                )?)
            } else {
                None
            };
            let reservations = orbit_types::workflow::source_repair_reservations(
                &task::get_task_history(rt.stored(), &request.task_id)?,
            )
            .map_err(|e| refuse(e.to_string()))?;
            let mut inspection = json!({
                "binding":binding,
                "review":fresh[orbit_types::workflow::REVIEW_ADMISSION_KEY],
                "policy_digest":policy_digest,
                "reservations":reservations,
                "reservation_digests":
                    source_repair_reservation_digests(rt.stored(), &request.task_id)?,
            });
            // The exact bytes the binding's digest names, for the operator
            // to review before submitting: text when they are valid UTF-8,
            // else base64 so no byte is replaced.
            if let Some(patch) = retained {
                match String::from_utf8(patch) {
                    Ok(text) => inspection["retained_patch"] = json!(text),
                    Err(error) => {
                        inspection["retained_patch_base64"] =
                            json!(BASE64_STANDARD.encode(error.into_bytes()));
                    }
                }
            }
            Ok(inspection)
        }
        "submit" | "reconcile" => {
            rt.stored().ensure_coordination_task_write_permitted()?;
            let mut result = None;
            rt.stored()
                .stores()
                .tasks()
                .with_task_write_lock(&request.task_id, &mut || {
                    result = Some(submit_source_repair(
                        rt,
                        &source_id,
                        &request,
                        &actor,
                        &authority.provenance.to_string(),
                        true,
                    )?);
                    Ok(())
                })?;
            result.ok_or_else(|| refuse("admission lock did not execute"))
        }
        _ => Err(OrbitError::InvalidInput(
            "source_repair.action must be inspect, submit or reconcile".into(),
        )),
    }
}

fn submit_source_repair(
    rt: &Run,
    source_id: &str,
    request: &Request,
    actor: &str,
    provenance: &str,
    allow_base_only_merge: bool,
) -> Result<Value, OrbitError> {
    let normalized =
        validate_submit_request(source_id, request, actor, provenance, allow_base_only_merge)?;
    let submission = SourceRepairSubmission {
        rt,
        request: normalized,
    };
    let decision = submission.resolve_reservation_decision()?;
    if let Some(replayed) = submission.reconcile_linked_replay(&decision)? {
        return Ok(replayed);
    }
    let preflighted = submission.preflight_no_run_submission(decision)?;
    submission.commit_source_repair_submission(preflighted)
}

fn validate_submit_request<'a>(
    source_id: &'a str,
    request: &'a Request,
    actor: &'a str,
    provenance: &'a str,
    allow_base_only_merge: bool,
) -> Result<NormalizedSubmitRequest<'a>, OrbitError> {
    let request_key = request
        .request_key
        .as_deref()
        .ok_or_else(|| refuse("request_key is required"))?;
    if request_key.is_empty()
        || request_key.len() > 128
        || !request_key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte))
    {
        return Err(refuse(
            "request_key must be 1-128 ASCII letters, digits, '-', '_', '.' or ':'",
        ));
    }
    let binding = request
        .binding
        .as_ref()
        .ok_or_else(|| refuse("inspect and supply the exact binding"))?;
    if request.adopt_retained_edits.is_some() {
        return Err(refuse(
            "adopt_retained_edits applies to inspect; submit the inspected binding with its retained_patch",
        ));
    }
    if binding.source_run_id != source_id || binding.task_id != request.task_id {
        return Err(refuse(
            "request and binding identify different source or task",
        ));
    }
    let raw_diagnosis = request
        .diagnosis
        .as_deref()
        .filter(|text| !text.trim().is_empty() && text.len() <= 32768)
        .ok_or_else(|| {
            refuse(
                "diagnosis must name observed failures and remaining source work (1-32768 bytes)",
            )
        })?;
    if request
        .unmet_acceptance
        .as_deref()
        .is_some_and(|text| text.trim().is_empty() || text.len() > MAX_UNMET_ACCEPTANCE_BYTES)
    {
        return Err(refuse(
            "unmet_acceptance must identify unmet criteria and evidence on this published candidate (1-32768 bytes)",
        ));
    }
    let diagnosis = match &request.unmet_acceptance {
        Some(evidence) => format!("{raw_diagnosis}\n\nUnmet acceptance evidence:\n{evidence}"),
        None => raw_diagnosis.to_string(),
    };
    Ok(NormalizedSubmitRequest {
        source_id,
        task_id: &request.task_id,
        request_key,
        binding,
        diagnosis,
        unmet_acceptance: &request.unmet_acceptance,
        policy_digest: &request.policy_digest,
        reconcile: request.action == "reconcile",
        reservation_digest: request.reservation_digest.as_deref(),
        actor,
        provenance,
        allow_base_only_merge,
    })
}

fn source_repair_event(rt: &Run, task: &str, event: &str, value: Value) -> Result<(), OrbitError> {
    rt.engine_host().apply_task_automation_update(
        task,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(Utc::now(), "system", event)
                    .with_note(Some(value.to_string())),
            ],
            ..Default::default()
        },
    )
}

pub(super) fn source_repair_definition(rt: &Host, source: &JobRun) -> Result<JobV2, OrbitError> {
    let mut job = match crate::app::run::read_run_definition_snapshot(rt.base(), &source.run_id)? {
        Some((job, _)) => job,
        None => crate::app::run::load_v2_job_asset_by_name(rt, &source.job_id)?.1,
    };
    if !job.holds_task_delivery() {
        return Err(refuse("source definition is not a task delivery"));
    }
    orbit_engine::resolve_job_catalog_refs_for_execution(
        &mut job,
        &rt.v2_activity_catalog()
            .map_err(|e| refuse(e.to_string()))?,
    )
    .map_err(|e| refuse(e.to_string()))?;
    Ok(job)
}

fn observe_source_repair(
    rt: &Run,
    source_id: &str,
    task_id: &str,
    reserved: bool,
    adopt_retained: bool,
    allow_base_only_merge: bool,
) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
    let source = crate::app::run::get_job_run_backend(rt.stored(), source_id)?
        .ok_or_else(|| refuse("source run missing"))?;
    let task = task::get_task(rt.stored(), task_id)?;
    let local = rt
        .stored()
        .automation_machine_identity()
        .ok_or_else(|| refuse("local machine identity unavailable"))?;
    if !repairable_published_source(rt.host(), &source, task_id)?
        || source.finished_at.is_none()
        || source.job_id != workflow::TASK_PR_PIPELINE_JOB
        || run_owner_liveness(&source) != RunOwnerLiveness::Stopped
    {
        return Err(refuse(
            "requires a conclusively stopped task PR pipeline in held, successful, cancelled or final-recovery-settled failed state",
        ));
    }
    if source
        .executed_on
        .as_ref()
        .is_none_or(|origin| origin.machine_id != local)
        || task
            .job_run_machine
            .as_ref()
            .is_none_or(|origin| origin.machine_id != local)
        || rt
            .stored()
            .stores()
            .jobs()
            .local_pull_for_run(source_id)?
            .is_some()
        || !task::resolve_task_execution_claims(rt.stored(), task_id)?.is_empty()
        || source.input.as_ref().is_none_or(|input| {
            input.get("claimed").and_then(Value::as_bool) == Some(true)
                || carried_task_ids(input) != BTreeSet::from([task_id.to_string()])
        })
    {
        return Err(refuse(
            "requires the exact owner-local single-task run; foreign, rebound and claimed deliveries are refused",
        ));
    }
    if source.state == JobRunState::Success && task.job_run_id.as_deref() != Some(source_id) {
        return Err(refuse(
            "successful publication is superseded by a newer task binding",
        ));
    }
    let mut held_retry_lineage = None;
    if source.state == JobRunState::Held {
        if task.job_run_id.as_deref() != Some(source_id) {
            held_retry_lineage = held_completion_retry_lineage(rt.stored(), &source, &task, None)?;
            if held_retry_lineage.is_none() {
                return Err(refuse("held publication is no longer the task's bound run"));
            }
        }
        require_current_requeue_source(
            rt.stored(),
            &task,
            &source,
            source_id,
            &task::get_task_history(rt.stored(), task_id)?,
        )?;
    } else if task.job_run_id.as_deref() == Some(source_id)
        && !(source.state == JobRunState::Failed
            && crate::app::run::read_run_state(rt.stored(), source_id)?
                .as_ref()
                .is_some_and(super::inline_publication::kept_inline_publication))
    {
        // When a held completion-retry successor (such as an out-of-run
        // auto-fix hold) follows the bound publisher, that held successor owns
        // source repair; refuse the bound run with the same direction
        // `require_current_requeue_source` gives.
        let newest = rt
            .stored()
            .stores()
            .jobs()
            .list_job_runs_filtered(&JobRunQuery {
                job_id: Some(workflow::TASK_PR_PIPELINE_JOB.into()),
                task_id: Some(task.id.clone()),
                limit: Some(1),
                include_steps: false,
                ..Default::default()
            })?;
        if let Some(listed) = newest
            .first()
            .filter(|run| run.run_id != source_id && run.state == JobRunState::Held)
            && let Some(held) = crate::app::run::get_job_run_backend(rt.stored(), &listed.run_id)?
            && (held.retry_source_run_id.as_deref() == Some(source_id)
                || held_completion_retry_lineage(rt.stored(), &held, &task, Some(source_id))?
                    .is_some())
        {
            require_current_requeue_source(
                rt.stored(),
                &task,
                &source,
                source_id,
                &task::get_task_history(rt.stored(), task_id)?,
            )?;
        }
    }
    // A generic resume leaves the task bound to the checkpoint owner, so a
    // resumed source is that owner's continuation. Any other binding,
    // including one naming the resumed run itself, grants it nothing.
    let resumed_owner =
        resumed_recovery(rt.host(), &source, task_id)?.map(|resumed| resumed.owner.run_id);
    if resumed_owner.is_some() && task.job_run_id != resumed_owner {
        return Err(refuse(
            "a resumed source's task must remain bound to its original checkpoint owner",
        ));
    }
    let state = crate::app::run::read_run_state(rt.stored(), source_id)?
        .ok_or_else(|| refuse("source checkpoints missing"))?;
    let inline = source.state == JobRunState::Failed
        && super::inline_publication::kept_inline_publication(&state);
    let superseded = if inline {
        Some(observe_inline_repair_lineage(
            rt,
            &source,
            &task,
            None,
            adopt_retained,
        )?)
    } else if resumed_owner.is_none()
        && held_retry_lineage.is_none()
        && task.job_run_id.as_deref() != Some(source_id)
    {
        Some(observe_source_successor(rt, &source, &task, None)?)
    } else {
        None
    };
    refuse_active_task_deliveries(rt.stored().stores().jobs(), task_id, Some(source_id))?;
    if task.status != TaskStatus::Review
        && !(reserved && task.status == TaskStatus::InProgress)
        && !(superseded.is_some()
            && matches!(
                task.status,
                TaskStatus::InProgress | TaskStatus::Blocked | TaskStatus::Backlog
            ))
        && !matches!(
            (source.state, task.status),
            (
                JobRunState::Failed,
                TaskStatus::Backlog | TaskStatus::Blocked
            ) | (JobRunState::Held, TaskStatus::Blocked)
        )
    {
        return Err(refuse(
            "task status does not allow source repair for this run; inspect the task's current status and run binding",
        ));
    }
    let (source, task, mut binding) = match held_retry_lineage.as_deref() {
        Some(lineage) => {
            observe_held_retry_source(rt, source, task, lineage, allow_base_only_merge)?
        }
        None => observe_published_source(
            rt,
            source,
            task,
            PublicationMode::Explicit {
                allow_base_only_merge,
            },
            None,
        )?,
    };
    if binding.base_only_merge.is_some()
        && superseded.is_none()
        && held_retry_lineage.is_none()
        && !inline
    {
        refuse_unacknowledged_newer_deliveries(
            rt.stored().stores().jobs(),
            &source,
            task_id,
            None,
        )?;
    }
    binding.superseded = superseded;
    if adopt_retained {
        binding.retained_patch = Some(observe_retained_patch(rt.host(), &source, &binding)?.0);
    }
    Ok((source, task, binding))
}

pub(super) fn refuse(message: impl Into<String>) -> OrbitError {
    OrbitError::JobValidation(format!("source repair refused: {}", message.into()))
}

/// A refusal that waits on an operator decision (discard the candidate or
/// select an explicit source). Reports exactly as the [`refuse`] text it
/// carries; only [`hold_operator_source_repair_refusal`] classifies it.
/// Integrity and authority refusals use [`refuse`] and stay failures, except
/// a pushed head that is not the reviewed publication head, which is an
/// operator decision in `published_head` [ORB-29909].
pub(super) fn refuse_operator_decision(message: impl Into<String>) -> OrbitError {
    OrbitError::SourceRepairOperatorDecisionRefused {
        message: format!("source repair refused: {}", message.into()),
    }
}

/// Hold an operator-decision source-repair refusal without changing its text.
///
/// Only `owner_published_candidate` applies this. Shared helpers keep the
/// refusal reporting as a job-validation error, so requeue, explicit source
/// repair, handoff and completion stay failures.
pub(super) fn hold_operator_source_repair_refusal(error: OrbitError) -> OrbitError {
    match error {
        OrbitError::SourceRepairOperatorDecisionRefused { message } => {
            OrbitError::DeliveryRefused {
                refusal: workflow::DeliveryRefusal::SourceRepairDecision,
                message,
            }
        }
        other => other,
    }
}

/// A refusal caused by the run's state; reports exactly as the [`refuse`] text
/// it carries, with the reason attached for callers to classify.
pub(super) fn refuse_run_state(
    reason: SourceRepairRunStateRefusal,
    message: impl Into<String>,
) -> OrbitError {
    OrbitError::SourceRepairRunStateRefused {
        reason,
        message: format!("source repair refused: {}", message.into()),
    }
}

/// A named authority refusal; reports exactly as the [`refuse`] text it replaced.
pub(super) fn refuse_authority(code: SourceRepairAuthorityRefusal) -> OrbitError {
    OrbitError::SourceRepairAuthorityRefused(code)
}

pub(super) fn digest(value: &impl serde::Serialize) -> Result<String, OrbitError> {
    serde_json::to_vec(value)
        .map(|bytes| sha256_hex(&bytes))
        .map_err(|error| refuse(format!("unreadable evidence: {error}")))
}

/// The persisted evidence digest of a repair source run. Its key order is part
/// of the digest bytes (`serde_json/preserve_order`), so changing it would
/// refuse every repair whose binding was written under the old order.
pub(super) fn run_evidence_digest(
    run: &JobRun,
    checkpoints: &PipelineState,
    definition: &JobV2,
) -> Result<String, OrbitError> {
    digest(&json!({"run":run,"steps":run.steps,"checkpoints":checkpoints,"definition":definition}))
}

pub(super) fn task_digest(task: &Task) -> Result<String, OrbitError> {
    digest(&json!({
        "meaning": orbit_automation::review::task_meaning_digest(task)
            .map_err(|e| refuse(e.to_string()))?,
        "required_tools": task.required_tools,
        "crew": task.crew,
        "crew_source": task.crew_source,
        "complexity": task.complexity,
    }))
}

pub(super) fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str, OrbitError> {
    value
        .get(name)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| refuse(format!("missing checkpoint field {name}")))
}

/// Corroborate an authenticated publication without selecting authority from
/// reference order. Historical PRs remain intact; contradictory identities do
/// not become valid merely because another reference matches.
pub(super) fn task_pr_association(task: &Task, number: &str, url: &str) -> Result<(), OrbitError> {
    let mut associated = false;
    for reference in task
        .external_refs
        .iter()
        .filter(|reference| reference.system == orbit_types::task::GITHUB_PR_EXTERNAL_REF_SYSTEM)
    {
        if reference.id == number {
            // Key-only references are a supported persisted format. Repository
            // authority comes from the host checkpoints, origin and provider.
            if reference.url.as_deref().is_some_and(|value| value != url) {
                return Err(refuse_authority(
                    SourceRepairAuthorityRefusal::PrAssociationRepositoryConflict,
                ));
            }
            associated = true;
        } else if reference.url.as_deref() == Some(url) {
            return Err(refuse_authority(
                SourceRepairAuthorityRefusal::PrAssociationNumberConflict,
            ));
        }
    }
    if !associated {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::PrAssociationMissing,
        ));
    }
    Ok(())
}

fn history(runtime: &Stored, task: &str) -> Result<Vec<SourceRepairAdmission>, OrbitError> {
    orbit_types::workflow::source_repair_authorizations(&task::get_task_history(runtime, task)?)
        .map_err(|error| refuse(format!("unreadable repair reservation: {error}")))
}

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::Utc;
use orbit_common::protocol::tool_input::required_string;
use orbit_common::security::release::sha256_hex;
use orbit_common::{OrbitError, SourceRepairAuthorityRefusal, SourceRepairRunStateRefusal};
use orbit_engine::TaskAutomationUpdate;
use orbit_engine::{HostEnvironment, RunLifecycle};
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::{
    self, JobRun, JobRunState, JobV2, PR_AUTO_FIX_BUDGET, PipelineState,
    RESIDENT_SOURCE_REPAIR_PROVENANCE, ReviewAdmission, SOURCE_REPAIR_KEY, SOURCE_REPAIR_LINKED,
    SOURCE_REPAIR_RESERVED, SourceRepairAdmission, SourceRepairBinding, pr_auto_fix_attempts,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::plan::ResumePlan;
use crate::OrbitRuntime;
use crate::app::run::PipelineSubmission;
use crate::application::contracts::{ConflictSourceRepairRoute, EngineHostPort};
use crate::application::job::{ReviewAdmissionHook, RunOwnerLiveness, run_owner_liveness};
use crate::runtime::run_input::carried_task_ids;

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

impl OrbitRuntime {
    /// Use the ordinary source-repair admission with the exact publication
    /// observed by the owner. Only the authenticated resident tool supplies
    /// the ledger key. Source and decision checks share the owning task lock.
    pub(crate) fn submit_resident_delivery_recovery(
        &self,
        task_id: &str,
        source_id: &str,
        diagnosis: &str,
        action_key: &str,
        actor: &str,
    ) -> Result<Value, OrbitError> {
        self.require_workspace_claim("orbit.task.resume_delivery", None)?;
        self.ensure_coordination_task_write_permitted()?;
        let mut response = None;
        self.stores()
            .tasks()
            .with_task_write_lock(task_id, &mut || {
                if let Some(resumed) =
                    self.submit_resident_quota_completion(task_id, source_id, actor)?
                {
                    response = Some(resumed);
                    return Ok(());
                }
                self.check_resident_delivery_recovery(task_id, action_key)?;
                let (source, task, binding) =
                    self.observe_source_repair(source_id, task_id, false, false)?;
                if !matches!(source.state, JobRunState::Failed | JobRunState::Held) {
                    return Err(refuse(
                        "resident recovery requires a failed or held delivery run",
                    ));
                }
                if task.status == TaskStatus::Review {
                    self.require_resident_review_conflict(&binding)?;
                }
                // Do not mint the additional operator consent needed to rework an
                // already successful publication or a kept inline handoff.
                let request = Request {
                    action: "submit".into(),
                    task_id: task_id.into(),
                    request_key: Some(action_key.into()),
                    binding: Some(binding),
                    diagnosis: Some(diagnosis.into()),
                    unmet_acceptance: None,
                    policy_digest: None,
                    reservation_digest: None,
                    adopt_retained_edits: None,
                };
                response = Some(self.submit_source_repair(
                    source_id,
                    &request,
                    actor,
                    RESIDENT_SOURCE_REPAIR_PROVENANCE,
                )?);
                Ok(())
            })?;
        response.ok_or_else(|| refuse("admission lock did not execute"))
    }

    /// How explicit source repair can resolve a conflicting pipeline
    /// publication given `task`'s current status and bound source run.
    pub(crate) fn pipeline_conflict_source_repair_route(
        &self,
        task: &Task,
    ) -> Result<ConflictSourceRepairRoute, OrbitError> {
        let Some(source_id) = task.job_run_id.as_deref() else {
            return Ok(ConflictSourceRepairRoute::Unavailable { source_state: None });
        };
        let Some(source) = self.get_job_run_backend(source_id)? else {
            return Ok(ConflictSourceRepairRoute::Unavailable { source_state: None });
        };
        let source_state = Some(source.state);
        let Some(state) = self.read_run_state(source_id)? else {
            return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
        };
        if !self.repairable_published_source(&source, &task.id)? {
            return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
        }
        if let Some(resumed) = self.resumed_recovery(&source, &task.id)?
            && resumed.owner.run_id != source_id
        {
            return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
        }
        let inline = source.state == JobRunState::Failed
            && super::inline_publication::kept_inline_publication(&state);
        let adopt_retained_edits = if inline {
            if self
                .observe_source_repair(source_id, &task.id, false, false)
                .is_ok()
            {
                false
            } else if self
                .observe_source_repair(source_id, &task.id, false, true)
                .is_ok()
            {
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
    fn source_rework_policy(&self, actor: &str, provenance: &str) -> Result<String, OrbitError> {
        let mut definition =
            crate::app::run::load_v2_job_asset_by_name(self, workflow::TASK_PR_PIPELINE_JOB)?.1;
        orbit_engine::resolve_job_catalog_refs_for_execution(
            &mut definition,
            &self
                .v2_activity_catalog()
                .map_err(|e| refuse(e.to_string()))?,
        )
        .map_err(|e| refuse(e.to_string()))?;
        let mut fresh = json!({"task_ids":[]});
        crate::app::port::JobReview(self).install_review_admission(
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
        let environment = self.engine_host().validation_subprocess_environment();
        digest(&json!({
            "schema_version":1, "workspace":self.workspace_id()?,
            "machine":self.automation_machine_identity(), "actor":actor, "provenance":provenance,
            "definition":definition, "review":fresh,
            "gates":self.host_validation_gates().gates,
            "operation":self.operation_policy(), "crews":self.settings().crews(),
            "validation_policy":format!("{:?}",self.settings().validation_env()),
            "environment":format!("{environment:?}"),
        }))
    }

    pub(crate) fn validate_source_repair_admission(&self, run_id: &str) -> Result<(), OrbitError> {
        if self.role().is_worker() {
            return Err(refuse(
                "claimed executions cannot apply operator source repair",
            ));
        }
        let run = self
            .get_job_run_backend(run_id)?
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
        let task = self.get_task(&binding.task_id)?;
        let source = self
            .get_job_run_backend(&binding.source_run_id)?
            .ok_or_else(|| refuse("source disappeared"))?;
        let state = self
            .read_run_state(&binding.source_run_id)?
            .ok_or_else(|| refuse("source checkpoints disappeared"))?;
        let definition = self.source_repair_definition(&source)?;
        if super::inline_publication::requires_fresh_rework_authority(&source, &state)
            && (record
                .unmet_acceptance
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
                || record.policy_digest.as_deref()
                    != Some(
                        self.source_rework_policy(
                            &record.authorized_by,
                            &record.authorizer_provenance,
                        )?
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
        self.retained_patch_unchanged(binding)?;
        if !self.source_successor_unchanged(binding, run_id)? {
            return Err(refuse_authority(
                SourceRepairAuthorityRefusal::SuccessorChanged,
            ));
        }
        if !self.source_owner_unchanged(&source, binding)? {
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
            &self.get_task_history(&task.id)?,
            run_id,
            record.authorized_at,
            &binding.task_digest,
        )? {
            return Err(refuse_authority(
                SourceRepairAuthorityRefusal::TaskMeaningChanged,
            ));
        }
        if binding.schema_version != 1
            || binding.workspace_id != self.workspace_id()?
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
            || self.automation_machine_identity() != Some(binding.machine_id.as_str())
            || !self.repairable_published_source(&source, &task.id)?
            || run_owner_liveness(&source) != RunOwnerLiveness::Stopped
            || self.stores().jobs().local_pull_for_run(run_id)?.is_some()
            || !self.resolve_task_execution_claims(&task.id)?.is_empty()
            || !history(self, &task.id)?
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
        &self,
        session: &ToolSessionContext,
        input: &Value,
    ) -> Result<Value, OrbitError> {
        if orbit_common::governance::authorization::agent_context_declared(
            &orbit_common::Env::capture(),
        ) || self.role().is_worker()
        {
            return Err(OrbitError::CapabilityDenied(
                "source repair requires an operator on the owning host".into(),
            ));
        }
        let authority = self.admit_operator_operation("orbit.workflow.run.resume", session)?;
        let actor = authority
            .remote_caller_machine_id
            .clone()
            .map_or_else(|| self.actor().resolve_write_label(None, None), Ok)?;
        let source_id = required_string(input, &["id"], "id")?;
        let request: Request = serde_json::from_value(input["source_repair"].clone())
            .map_err(|error| OrbitError::InvalidInput(format!("invalid source_repair: {error}")))?;
        self.require_workspace_claim(
            "orbit.workflow.run.resume",
            input.get("claim_token").and_then(Value::as_str),
        )?;
        match request.action.as_str() {
            "inspect" => {
                let adopt = request.adopt_retained_edits == Some(true);
                let (source, _, binding) =
                    self.observe_source_repair(&source_id, &request.task_id, false, adopt)?;
                let retained = if adopt {
                    self.retained_patch_unchanged(&binding)?
                } else {
                    None
                };
                let mut fresh = json!({"task_ids":[request.task_id]});
                crate::app::port::JobReview(self).install_review_admission(
                    workflow::TASK_PR_PIPELINE_JOB,
                    &mut fresh,
                    None,
                    false,
                )?;
                let source_state = self
                    .read_run_state(&source_id)?
                    .ok_or_else(|| refuse("source checkpoints missing"))?;
                let policy_digest = if super::inline_publication::requires_fresh_rework_authority(
                    &source,
                    &source_state,
                ) {
                    Some(self.source_rework_policy(&actor, &authority.provenance.to_string())?)
                } else {
                    None
                };
                let reservations = orbit_types::workflow::source_repair_reservations(
                    &self.get_task_history(&request.task_id)?,
                )
                .map_err(|e| refuse(e.to_string()))?;
                let mut inspection = json!({
                    "binding":binding,
                    "review":fresh[orbit_types::workflow::REVIEW_ADMISSION_KEY],
                    "policy_digest":policy_digest,
                    "reservations":reservations,
                    "reservation_digests":self.source_repair_reservation_digests(&request.task_id)?,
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
                self.ensure_coordination_task_write_permitted()?;
                let mut result = None;
                self.stores()
                    .tasks()
                    .with_task_write_lock(&request.task_id, &mut || {
                        result = Some(self.submit_source_repair(
                            &source_id,
                            &request,
                            &actor,
                            &authority.provenance.to_string(),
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
        &self,
        source_id: &str,
        request: &Request,
        actor: &str,
        provenance: &str,
    ) -> Result<Value, OrbitError> {
        let key = request
            .request_key
            .as_deref()
            .ok_or_else(|| refuse("request_key is required"))?;
        if key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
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
        let diagnosis = request.diagnosis.as_deref().filter(|s| !s.trim().is_empty() && s.len() <= 32768)
            .ok_or_else(|| refuse("diagnosis must name observed failures and remaining source work (1-32768 bytes)"))?;
        if request
            .unmet_acceptance
            .as_deref()
            .is_some_and(|s| s.trim().is_empty() || s.len() > 32768)
        {
            return Err(refuse(
                "unmet_acceptance must identify unmet criteria and evidence on this published candidate (1-32768 bytes)",
            ));
        }
        let diagnosis = match &request.unmet_acceptance {
            Some(evidence) => format!("{diagnosis}\n\nUnmet acceptance evidence:\n{evidence}"),
            None => diagnosis.to_string(),
        };
        let reservations = history(self, &request.task_id)?;
        let prior = reservations.iter().find(|record| record.request_key == key);
        let originals = orbit_types::workflow::source_repair_reservations(
            &self.get_task_history(&request.task_id)?,
        )
        .map_err(|e| refuse(e.to_string()))?;
        let original = originals.iter().find(|record| record.request_key == key);
        let reconcile = request.action == "reconcile";
        if reconcile {
            let original = original
                .ok_or_else(|| refuse("reconciliation requires an existing reservation"))?;
            if request.reservation_digest.as_deref() != Some(digest(original)?.as_str()) {
                return Err(refuse(
                    "inspect and acknowledge the exact original reservation_digest",
                ));
            }
            if original.policy_digest.as_deref()
                != Some(self.source_rework_policy(actor, provenance)?.as_str())
            {
                return Err(refuse("current policy changed after reservation"));
            }
        } else if request.reservation_digest.is_some() {
            return Err(refuse(
                "reservation_digest requires explicit reconcile action",
            ));
        }
        let fresh_authorization = match (prior, original) {
            (Some(prior), Some(original)) if reconcile => digest(prior)? == digest(original)?,
            _ => false,
        };
        if prior.is_some_and(|record| {
            (!fresh_authorization && record.binding != *binding)
                || record.diagnosis != diagnosis
                || record.unmet_acceptance != request.unmet_acceptance
                || record.policy_digest != request.policy_digest
                || record.authorized_by != actor
                || record.authorizer_provenance != provenance
        }) {
            return Err(refuse("request_key already reserved different input"));
        }
        // Reconcile lost answers before observing the task a worker may have
        // rebound. Explicit new consent is only possible when no run exists.
        if let Some(record) = prior
            && let Some(run) = self.source_repair_linked_run(&request.task_id, source_id, key)?
        {
            if fresh_authorization {
                return Err(refuse(
                    "reservation already has a run; replay its original submit payload",
                ));
            }
            if run.retry_source_run_id.as_deref() != Some(source_id)
                || run
                    .input
                    .as_ref()
                    .and_then(|i| i.get(SOURCE_REPAIR_KEY))
                    .map(digest)
                    .transpose()?
                    != Some(digest(record)?)
            {
                return Err(refuse("linked repair evidence changed"));
            }
            // A lost spawn reply can leave the durable run without its
            // post-insert link. Append the corroborated link, never start
            // another worker or rewrite the original receipt.
            if !self
                .get_task_history(&request.task_id)?
                .iter()
                .any(|entry| {
                    entry.event == SOURCE_REPAIR_LINKED
                        && entry
                            .note
                            .as_deref()
                            .and_then(|note| serde_json::from_str::<RepairLink>(note).ok())
                            .is_some_and(|link| link.request_key == key)
                })
            {
                self.source_repair_event(
                    &request.task_id,
                    SOURCE_REPAIR_LINKED,
                    json!({"request_key":key,"run_id":run.run_id}),
                )?;
            }
            return Ok(
                json!({"run_id":run.run_id,"retry_source_run_id":source_id,"state":run.state,"replayed":true}),
            );
        }
        let (source, task, observed) = self.observe_source_repair(
            source_id,
            &request.task_id,
            prior.is_some(),
            binding.retained_patch.is_some(),
        )?;
        if observed != *binding {
            return Err(refuse(
                "binding is stale; inspect the exact source, scope and lease again",
            ));
        }
        // Linked replays return above. A reservation without a run must still
        // respect a backlog hold before it can readmit the task or start work.
        if let Some(hold) = self.schedule_hold(&task)? {
            return Err(hold.refusal(&task.id));
        }
        let source_state = self
            .read_run_state(source_id)?
            .ok_or_else(|| refuse("source checkpoints missing"))?;
        if super::inline_publication::requires_fresh_rework_authority(&source, &source_state) {
            if request.unmet_acceptance.is_none()
                || request.policy_digest.as_deref()
                    != Some(self.source_rework_policy(actor, provenance)?.as_str())
            {
                return Err(refuse(
                    "publication requires unmet_acceptance evidence and the inspected current policy_digest",
                ));
            }
        } else if request.unmet_acceptance.is_some() || request.policy_digest.is_some() {
            return Err(refuse(
                "publication rework fields do not authorize this source state; resubmit without \
                 unmet_acceptance and policy_digest, which apply only to a successful or kept \
                 inline publication",
            ));
        }
        // The same lifecycle predicate as automation readmission, under the
        // same owning task lock, before any reservation, charge or task effect.
        if crate::application::task::in_progress_transition_requires_plan(task.status) {
            crate::application::task::ensure_task_has_execution_plan(&task.id, &task.plan)?;
        }
        if !crate::application::task::task_status_transition_allowed(
            task.status,
            TaskStatus::InProgress,
        ) {
            return Err(refuse("task lifecycle refuses source repair readmission"));
        }
        if fresh_authorization {
            super::reconciliation::validate_source_repair_plan_correction(
                &task,
                original.ok_or_else(|| refuse("original reservation missing"))?,
                binding,
            )?;
        }
        // Resolve all deterministic lifecycle, lineage and policy prerequisites
        // before appending either reservation or fresh consent.
        let (ancestors, lineage) = self.resume_lineage_run_ids(&source)?;
        let mut fresh = json!({"task_ids":[task.id]});
        crate::app::port::JobReview(self).install_review_admission(
            workflow::TASK_PR_PIPELINE_JOB,
            &mut fresh,
            None,
            false,
        )?;
        let mut current: ReviewAdmission =
            serde_json::from_value(fresh[orbit_types::workflow::REVIEW_ADMISSION_KEY].clone())
                .map_err(|e| refuse(e.to_string()))?;
        if provenance == RESIDENT_SOURCE_REPAIR_PROVENANCE && !current.gates_merge() {
            return Err(refuse(
                "resident recovery requires before-PR or before-landing review",
            ));
        }
        if let Some(prior) = prior {
            let mut comparable = current.clone();
            comparable.captured_at = prior.review.captured_at;
            if digest(&comparable)? != digest(&prior.review)? {
                return Err(refuse(
                    "current review/validation policy changed after reservation",
                ));
            }
        }
        let mut admission = match prior {
            Some(record) => record.clone(),
            None => {
                let spent =
                    pr_auto_fix_attempts(&self.get_task_history(&task.id)?, &binding.pull_request)
                        .len()
                        + reservations
                            .iter()
                            .filter(|r| r.binding.pull_request_url == binding.pull_request_url)
                            .count();
                if spent >= PR_AUTO_FIX_BUDGET as usize {
                    return Err(refuse("pull request repair budget exhausted"));
                }
                if reservations.iter().any(|r| {
                    r.binding.pull_request_url == binding.pull_request_url
                        && r.binding.head_sha == binding.head_sha
                }) {
                    return Err(refuse(
                        "this published head already has a repair reservation; replay its request_key",
                    ));
                }
                let record = SourceRepairAdmission {
                    request_key: key.into(),
                    binding: binding.clone(),
                    diagnosis,
                    unmet_acceptance: request.unmet_acceptance.clone(),
                    policy_digest: request.policy_digest.clone(),
                    authorized_by: actor.into(),
                    authorizer_provenance: provenance.into(),
                    authorized_at: Utc::now(),
                    attempt: spent as u32 + 1,
                    review: current.clone(),
                };
                self.source_repair_event(
                    &task.id,
                    SOURCE_REPAIR_RESERVED,
                    serde_json::to_value(&record).map_err(|e| refuse(e.to_string()))?,
                )?;
                record
            }
        };
        if fresh_authorization {
            let reservation = admission.clone();
            admission.binding = binding.clone();
            admission.authorized_at = Utc::now();
            current.captured_at = admission.authorized_at;
            admission.review = current;
            self.source_repair_event(
                &task.id,
                orbit_types::workflow::SOURCE_REPAIR_RECONCILED,
                serde_json::to_value(orbit_types::workflow::SourceRepairReconciliation {
                    reservation,
                    authorization: admission.clone(),
                })
                .map_err(|e| refuse(e.to_string()))?,
            )?;
        }
        // Build new input from a small allowlist. No completion, auto-fix,
        // certification, crew draw or checkpoint from the old run survives.
        let input = json!({"task_ids":[task.id],"base_branch":binding.base_branch,"base_sync":"remote",
            "completion":"review","auto_fix":false,orbit_types::workflow::REVIEW_ADMISSION_KEY:admission.review,SOURCE_REPAIR_KEY:admission});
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
            pinned_definition: None,
            completion_repair: false,
        };
        // Review -> in-progress is a new operator source decision, not restored
        // completion authority. Lifecycle was preflighted before persistence.
        if task.status != TaskStatus::InProgress {
            let authority = if provenance == RESIDENT_SOURCE_REPAIR_PROVENANCE {
                "resident"
            } else {
                "operator"
            };
            self.engine_host().apply_task_automation_update(&task.id, TaskAutomationUpdate {
                status:Some(TaskStatus::InProgress),expected_status:Some(task.status),
                status_event:Some("source_repair_readmitted".into()),status_note:Some(format!("{authority} source repair request {key}; source={source_id}; completion=review")),
                ..Default::default()
            })?;
        }
        let submitted = crate::app::run::submit_persisted_pipeline_run(
            self,
            PipelineSubmission {
                resume: Some(&plan),
                ..PipelineSubmission::catalog(workflow::TASK_PR_PIPELINE_JOB, input, Some(actor))
            },
        )?;
        self.source_repair_event(
            &task.id,
            SOURCE_REPAIR_LINKED,
            json!({"request_key":key,"run_id":submitted.run_id}),
        )?;
        Ok(
            json!({"run_id":submitted.run_id,"retry_source_run_id":source_id,"replayed":false,"completion":"review"}),
        )
    }

    fn source_repair_event(&self, task: &str, event: &str, value: Value) -> Result<(), OrbitError> {
        self.engine_host().apply_task_automation_update(
            task,
            TaskAutomationUpdate {
                append_history: vec![TaskHistoryEntry {
                    at: Utc::now(),
                    by: "system".into(),
                    event: event.into(),
                    note: Some(value.to_string()),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        )
    }

    pub(super) fn source_repair_definition(&self, source: &JobRun) -> Result<JobV2, OrbitError> {
        let mut job = match self.read_run_definition_snapshot(&source.run_id)? {
            Some((job, _)) => job,
            None => crate::app::run::load_v2_job_asset_by_name(self, &source.job_id)?.1,
        };
        if !job.holds_task_delivery() {
            return Err(refuse("source definition is not a task delivery"));
        }
        orbit_engine::resolve_job_catalog_refs_for_execution(
            &mut job,
            &self
                .v2_activity_catalog()
                .map_err(|e| refuse(e.to_string()))?,
        )
        .map_err(|e| refuse(e.to_string()))?;
        Ok(job)
    }

    fn observe_source_repair(
        &self,
        source_id: &str,
        task_id: &str,
        reserved: bool,
        adopt_retained: bool,
    ) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
        let source = self
            .get_job_run_backend(source_id)?
            .ok_or_else(|| refuse("source run missing"))?;
        let task = self.get_task(task_id)?;
        let local = self
            .automation_machine_identity()
            .ok_or_else(|| refuse("local machine identity unavailable"))?;
        if !self.repairable_published_source(&source, task_id)?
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
            || self
                .stores()
                .jobs()
                .local_pull_for_run(source_id)?
                .is_some()
            || !self.resolve_task_execution_claims(task_id)?.is_empty()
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
                held_retry_lineage = self.held_completion_retry_lineage(&source, &task)?;
                if held_retry_lineage.is_none() {
                    return Err(refuse("held publication is no longer the task's bound run"));
                }
            }
            self.require_current_requeue_source(
                &task,
                &source,
                source_id,
                &self.get_task_history(task_id)?,
            )?;
        }
        // A generic resume leaves the task bound to the checkpoint owner, so a
        // resumed source is that owner's continuation. Any other binding,
        // including one naming the resumed run itself, grants it nothing.
        let resumed_owner = self
            .resumed_recovery(&source, task_id)?
            .map(|resumed| resumed.owner.run_id);
        if resumed_owner.is_some() && task.job_run_id != resumed_owner {
            return Err(refuse(
                "a resumed source's task must remain bound to its original checkpoint owner",
            ));
        }
        let state = self
            .read_run_state(source_id)?
            .ok_or_else(|| refuse("source checkpoints missing"))?;
        let inline = source.state == JobRunState::Failed
            && super::inline_publication::kept_inline_publication(&state);
        let superseded = if inline {
            Some(self.observe_inline_repair_lineage(&source, &task, None, adopt_retained)?)
        } else if resumed_owner.is_none()
            && held_retry_lineage.is_none()
            && task.job_run_id.as_deref() != Some(source_id)
        {
            Some(self.observe_source_successor(&source, &task)?)
        } else {
            None
        };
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
            Some(lineage) => self.observe_held_retry_source(source, task, lineage)?,
            None => self.observe_published_source(source, task, true)?,
        };
        binding.superseded = superseded;
        if adopt_retained {
            binding.retained_patch = Some(self.observe_retained_patch(&source, &binding)?.0);
        }
        Ok((source, task, binding))
    }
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

fn history(runtime: &OrbitRuntime, task: &str) -> Result<Vec<SourceRepairAdmission>, OrbitError> {
    orbit_types::workflow::source_repair_authorizations(&runtime.get_task_history(task)?)
        .map_err(|error| refuse(format!("unreadable repair reservation: {error}")))
}

use super::*;
use crate::app::port::JobReview;
use crate::app::run::read_run_state;
use crate::app::run::resume::source_repair::task_crew::TaskCrew;
use crate::app::run::resume::source_repair::{inline_publication, reconciliation};
use crate::app::run::submit_persisted_pipeline_run;
use crate::app::task::ensure_task_has_execution_plan;
use crate::app::task::in_progress_transition_requires_plan;
use crate::app::task::task_status_transition_allowed;

/// Longest `unmet_acceptance` evidence a submit accepts, in bytes.
pub(in crate::app::run::resume::source_repair) const MAX_UNMET_ACCEPTANCE_BYTES: usize = 32768;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::app::run::resume::source_repair) struct Request {
    pub(in crate::app::run::resume::source_repair) action: String,
    pub(in crate::app::run::resume::source_repair) task_id: String,
    pub(in crate::app::run::resume::source_repair) request_key: Option<String>,
    pub(in crate::app::run::resume::source_repair) binding: Option<SourceRepairBinding>,
    pub(in crate::app::run::resume::source_repair) diagnosis: Option<String>,
    pub(in crate::app::run::resume::source_repair) unmet_acceptance: Option<String>,
    pub(in crate::app::run::resume::source_repair) policy_digest: Option<String>,
    pub(in crate::app::run::resume::source_repair) reservation_digest: Option<String>,
    /// Inspect only: bind the uncommitted edits the stopped source's final
    /// recovery left in its retained checkout. Submit reads the choice from
    /// the binding's `retained_patch`.
    pub(in crate::app::run::resume::source_repair) adopt_retained_edits: Option<bool>,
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
            let reserved = original.policy_digest.as_deref().ok_or_else(|| refuse(
                "this reservation recorded no policy digest and cannot be reconciled. To recover a lost reply, replay the original submit request unchanged"
            ))?;
            if reserved
                != source_rework_policy(self.rt, self.request.actor, self.request.provenance)?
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
                    && entry.by == "system"
                    && SourceRepairLink::from_history_entry(entry)
                        .is_ok_and(|link| link.request_key == self.request.request_key)
            })
        {
            append_source_repair_link(
                self.rt,
                self.request.task_id,
                self.request.request_key,
                &run.run_id,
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
        let source_state = read_run_state(self.rt.stored(), self.request.source_id)?
            .ok_or_else(|| refuse("source checkpoints missing"))?;
        if inline_publication::requires_fresh_rework_authority(&source, &source_state) {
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
        if in_progress_transition_requires_plan(task.status) {
            ensure_task_has_execution_plan(&task.id, &task.plan)?;
        }
        if !task_status_transition_allowed(task.status, TaskStatus::InProgress) {
            return Err(refuse("task lifecycle refuses source repair readmission"));
        }
        if let ReservationDecision::FreshAuthorization { original, .. } = &decision {
            reconciliation::validate_source_repair_plan_correction(
                &task,
                original,
                self.request.binding,
            )?;
        }
        // Resolve all deterministic lifecycle, lineage and policy prerequisites
        // before appending either reservation or fresh consent.
        let (ancestors, lineage) = resume_lineage_run_ids(self.rt.stored(), &source)?;
        let mut fresh = json!({"task_ids":[task.id]});
        JobReview(self.rt.stored()).install_review_admission(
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
        TaskCrew {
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
                )?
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
                let note = serde_json::to_string(&record).map_err(|err| refuse(err.to_string()))?;
                super::observe::source_repair_decision_event(
                    self.rt,
                    &task.id,
                    SOURCE_REPAIR_RESERVED,
                    note,
                    orbit_types::task::TaskDecision::SourceRepairReserved(Box::new(record.clone())),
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
                let reconciliation = orbit_types::workflow::SourceRepairReconciliation {
                    reservation,
                    authorization: authorization.clone(),
                };
                let note = serde_json::to_string(&reconciliation)
                    .map_err(|err| refuse(err.to_string()))?;
                super::observe::source_repair_decision_event(
                    self.rt,
                    &task.id,
                    orbit_types::workflow::SOURCE_REPAIR_RECONCILED,
                    note,
                    orbit_types::task::TaskDecision::SourceRepairReconciled(Box::new(
                        reconciliation,
                    )),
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
            first_retry_only: false,
            resume_state: None,
            lineage,
            ancestors,
            review_checkpoints: BTreeMap::new(),
            checkpoint_batch_id: None,
            quota_delivery_task_ids: Default::default(),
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
        let submitted = submit_persisted_pipeline_run(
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
        append_source_repair_link(
            self.rt,
            &task.id,
            self.request.request_key,
            &submitted.run_id,
        )?;
        Ok(json!({
            "run_id": submitted.run_id,
            "retry_source_run_id": self.request.source_id,
            "replayed": false,
            "completion": "review",
        }))
    }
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
            JobReview(rt.stored()).install_review_admission(
                workflow::TASK_PR_PIPELINE_JOB,
                &mut fresh,
                None,
                false,
            )?;
            let source_state = read_run_state(rt.stored(), &source_id)?
                .ok_or_else(|| refuse("source checkpoints missing"))?;
            let policy_digest =
                if inline_publication::requires_fresh_rework_authority(&source, &source_state) {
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

pub(in crate::app::run::resume::source_repair) fn submit_source_repair(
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

fn append_source_repair_link(
    rt: &Run,
    task_id: &str,
    request_key: &str,
    run_id: &str,
) -> Result<(), OrbitError> {
    let link = SourceRepairLink {
        request_key: request_key.into(),
        run_id: run_id.into(),
    };
    let note = serde_json::to_string(&link).map_err(|err| refuse(err.to_string()))?;
    super::observe::source_repair_decision_event(
        rt,
        task_id,
        SOURCE_REPAIR_LINKED,
        note,
        orbit_types::task::TaskDecision::SourceRepairLinked(link),
    )
}

//! Admission for resident recovery of an owner-local published delivery.

use std::path::Path;

use chrono::{Duration, Utc};
use orbit_common::{GithubCoreQuotaHold, OrbitError};
use orbit_types::task::{DecisionRequest, DecisionRequestState, TaskStatus};
use orbit_types::workflow::{
    DeliveryRefusal, JobRun, JobRunState, JobV2, PipelineState, RESIDENT_SOURCE_REPAIR_PROVENANCE,
    SOURCE_REPAIR_KEY, TASK_PR_PIPELINE_JOB, pr_completion_has_mutation_provenance,
    source_repair_reservations,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::admission::{digest, field, refuse};
use crate::OrbitRuntime;
use crate::application::task::resident_triage_refusal;
use crate::runtime::recovery_authority::RecoveryAuthority;
use crate::runtime::run_input::carried_task_ids;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionQuotaEvidence {
    task_id: String,
    step_id: String,
    prefix_digest: String,
    quota: GithubCoreQuotaHold,
}

impl OrbitRuntime {
    pub(crate) fn record_completion_core_quota_hold(
        &self,
        run_id: &str,
        step_id: &str,
        quota: &GithubCoreQuotaHold,
    ) -> Result<bool, OrbitError> {
        let Some(run) = self.get_job_run_backend(run_id)? else {
            return Ok(false);
        };
        let Some(input) = run.input.as_ref() else {
            return Ok(false);
        };
        let tasks = carried_task_ids(input);
        let Some(task_id) = tasks.first().filter(|_| tasks.len() == 1) else {
            return Ok(false);
        };
        if run.job_id != TASK_PR_PIPELINE_JOB
            || run.state != JobRunState::Running
            || run.pid != Some(std::process::id())
            || run.finished_at.is_some()
            || run.retry_source_run_id.is_some()
            || input["completion"] != "done"
            || input.get(SOURCE_REPAIR_KEY).is_some()
        {
            return Ok(false);
        }
        let task = self.get_task(task_id)?;
        self.owner_source_identity(&run, &task)?;
        if task.status != TaskStatus::Review || task.job_run_id.as_deref() != Some(run_id) {
            return Ok(false);
        }
        let history = self.get_task_history(task_id)?;
        if pr_completion_has_mutation_provenance(&history) {
            return Ok(false);
        }
        let state = self
            .read_run_state(run_id)?
            .ok_or_else(|| refuse("completion state missing"))?;
        let job = self.source_repair_definition(&run)?;
        if !is_completion_prefix(&job, &state, step_id) {
            return Ok(false);
        }
        let checkout = Path::new(field(&state.pipeline["worktree"], "workspace_path")?);
        let Some(quota) = orbit_engine::bind_completion_core_hold(self.env(), checkout, quota)
        else {
            return Ok(false);
        };
        let evidence = CompletionQuotaEvidence {
            task_id: task_id.clone(),
            step_id: step_id.into(),
            prefix_digest: prefix_digest(&run, &job, &state)?,
            quota,
        };
        let evidence =
            serde_json::to_string(&evidence).map_err(|error| refuse(error.to_string()))?;
        RecoveryAuthority::open(&self.global_root())?
            .record_completion_core_quota_hold(run_id, &evidence)
    }

    /// A resident can continue this exact stopped publication through the
    /// ordinary resume path once the account can read GitHub again.
    pub(super) fn submit_resident_quota_completion(
        &self,
        task_id: &str,
        source_id: &str,
        actor: &str,
    ) -> Result<Option<Value>, OrbitError> {
        let Some(raw) =
            RecoveryAuthority::open(&self.global_root())?.completion_core_quota_hold(source_id)?
        else {
            return Ok(None);
        };
        let evidence: CompletionQuotaEvidence =
            serde_json::from_str(&raw).map_err(|error| refuse(error.to_string()))?;
        if evidence.task_id != task_id {
            return Err(refuse("completion quota hold belongs to a different task"));
        }
        self.check_resident_quota_decisions(task_id)?;
        if !self
            .stores()
            .jobs()
            .job_run_retries(source_id, 1)?
            .is_empty()
        {
            return Err(refuse("completion quota hold already has a resumed run"));
        }
        let mut plan = self.plan_job_run_resume(source_id)?;
        if plan.source.state != JobRunState::Held
            || !matches!(
                plan.source
                    .steps
                    .last()
                    .and_then(|step| step.error_code.as_deref())
                    .and_then(DeliveryRefusal::from_error_code),
                Some(
                    DeliveryRefusal::ForgeObservationUnavailable
                        | DeliveryRefusal::MergeQuotaUnsent
                )
            )
            || plan.checkpoint_batch_id.as_deref() != Some(source_id)
        {
            return Err(refuse(
                "completion quota hold no longer describes the stopped run",
            ));
        }
        let state = plan
            .resume_state
            .as_mut()
            .ok_or_else(|| refuse("completion state missing"))?;
        let job = self.source_repair_definition(&plan.source)?;
        if !is_completion_prefix(&job, state, &evidence.step_id)
            || prefix_digest(&plan.source, &job, state)? != evidence.prefix_digest
        {
            return Err(refuse("completion quota hold checkpoints changed"));
        }
        let checkout = Path::new(field(&state.pipeline["worktree"], "workspace_path")?);
        if !orbit_engine::completion_core_capacity_restored(self.env(), checkout, &evidence.quota) {
            return Err(refuse(
                "GitHub core quota remains exhausted or cannot be verified for the held account",
            ));
        }
        if !self.authenticate_quota_completion(source_id, task_id, &evidence.step_id, state)? {
            return Err(refuse("held completion could not be authenticated"));
        }
        // This is a fresh watch after a verified reset. Other completion
        // budgets and all publication, validation and review receipts stay
        // bound to their original checkpoint.
        let pr = self.get_task(task_id)?;
        let number = pr
            .github_pr_number()
            .ok_or_else(|| refuse("completion PR missing"))?;
        state.completion_deadlines.remove(number);
        let resumed = self.submit_planned_resume(&plan, Some(actor))?;
        Ok(Some(json!({
            "run_id": resumed.run_id,
            "retry_source_run_id": source_id,
            "replayed": false,
            "completion": "done",
        })))
    }

    pub(super) fn check_resident_quota_decisions(&self, task_id: &str) -> Result<(), OrbitError> {
        let task = self.get_task(task_id)?;
        let history = self.get_task_history(task_id)?;
        self.refuse_open_resident_decisions(&task, &history, Utc::now(), |_| false)?;
        if task.status != TaskStatus::Review
            || task
                .tags
                .iter()
                .any(|tag| matches!(tag.as_str(), "security" | "security-review"))
        {
            return Err(refuse(
                "resident quota recovery requires an ordinary task in review",
            ));
        }
        Ok(())
    }

    pub(super) fn check_resident_delivery_recovery(
        &self,
        task_id: &str,
        action_key: &str,
    ) -> Result<(), OrbitError> {
        let task = self.get_task(task_id)?;
        // A review task is admitted here only provisionally: the caller must
        // still prove its published pull request conflicts with its base
        // ([`Self::require_resident_review_conflict`]).
        if !matches!(task.status, TaskStatus::Blocked | TaskStatus::Review) {
            return Err(refuse(
                "resident recovery requires a blocked task, or a task in review whose published \
                 pull request conflicts with its base",
            ));
        }
        if task
            .tags
            .iter()
            .any(|tag| matches!(tag.as_str(), "security" | "security-review"))
        {
            return Err(refuse(
                "a security task requires an operator to authorize source repair",
            ));
        }
        let entries = self.get_task_history(task_id)?;
        let now = Utc::now();
        let reservations = source_repair_reservations(&entries)
            .map_err(|error| refuse(format!("unreadable repair reservation: {error}")))?;
        if reservations.iter().any(|record| {
            record.authorizer_provenance == RESIDENT_SOURCE_REPAIR_PROVENANCE
                && record.request_key != action_key
                && record.authorized_at > now - Duration::hours(24)
        }) {
            return Err(OrbitError::PolicyDenied(
                "resident_recovery_limit: this task already reserved recovery in the last 24 hours"
                    .into(),
            ));
        }
        self.refuse_open_resident_decisions(&task, &entries, now, permits_resident_recovery)
    }

    /// A resident may repair a delivery that is still in review only when the
    /// forge reports its published pull request conflicting with its base at
    /// exactly the head the binding authenticated. Waiting never clears a
    /// conflict, so this is the one review-state stop a resident can resume;
    /// every other review-state stop stays the operator's.
    pub(super) fn require_resident_review_conflict(
        &self,
        binding: &orbit_types::workflow::SourceRepairBinding,
    ) -> Result<(), OrbitError> {
        let number = binding
            .pull_request
            .parse::<u64>()
            .map_err(|_| refuse("published pull request number is not exact"))?;
        let blockers = self
            .task_pr_forge()
            .pull_request_blockers(&self.paths().repo_root, number)
            .map_err(|error| refuse(format!("pull request conflict state unreadable: {error}")))?
            .ok_or_else(|| {
                refuse(format!(
                    "pull request #{number} is not open, or the forge cannot report whether it \
                     conflicts with its base"
                ))
            })?;
        if blockers.head_sha != binding.head_sha {
            return Err(refuse(format!(
                "the forge reports pull request #{number} at head {}, not the recorded head {}",
                blockers.head_sha, binding.head_sha
            )));
        }
        if !blockers.conflicting {
            return Err(refuse(format!(
                "resident recovery of a task in review requires its pull request to conflict \
                 with its base, and pull request #{number} does not"
            )));
        }
        Ok(())
    }

    fn refuse_open_resident_decisions(
        &self,
        task: &orbit_types::task::Task,
        history: &[orbit_types::task::TaskHistoryEntry],
        now: chrono::DateTime<Utc>,
        permits: impl Fn(&DecisionRequest) -> bool,
    ) -> Result<(), OrbitError> {
        let requests =
            self.task_decision_requests_in(task, history, &self.get_task_comments(&task.id)?, now)?;
        if let Some(request) = requests
            .iter()
            .find(|request| request.state == DecisionRequestState::Open && !permits(request))
        {
            return Err(OrbitError::PolicyDenied(format!(
                "resident_recovery_decision_refused: decision {} requires the operator",
                request.id
            )));
        }
        Ok(())
    }
}

fn permits_resident_recovery(request: &DecisionRequest) -> bool {
    resident_triage_refusal(request).is_none()
}

fn is_completion_prefix(job: &JobV2, state: &PipelineState, step_id: &str) -> bool {
    state.final_recovery.is_none()
        && state.failure_activity_checkpoint.is_none()
        && super::completion::completion_prefix_end(job, state, step_id)
            .is_some_and(|index| state.step_states.keys().all(|step| *step < index))
}

fn prefix_digest(run: &JobRun, job: &JobV2, state: &PipelineState) -> Result<String, OrbitError> {
    // Finalization can update the checkpoint timestamp without changing what
    // the next attempt executes. Every other input to the replay is bound.
    let mut state = serde_json::to_value(state).map_err(|error| refuse(error.to_string()))?;
    if let Some(object) = state.as_object_mut() {
        object.remove("updated_at");
    }
    digest(&json!({"run_input": run.input, "job": job, "checkpoint": state}))
}

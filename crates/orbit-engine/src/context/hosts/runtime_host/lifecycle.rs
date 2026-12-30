use orbit_common::OrbitError;
use orbit_store::contract::JobRunStepParams;
use orbit_types::task::{
    ContextWideningStep, ExternalRef, Task, TaskArtifact, TaskComment, TaskHistoryEntry,
    TaskPriority, TaskStatus,
};
use orbit_types::workflow::{JobRun, JobRunStartOutcome, JobRunState, PipelineState};

use crate::context::hosts::{
    PluginBrokerHandle, PluginBrokerRun, TaskActivityUpdate, TaskAutomationUpdate, WorkerClaim,
};

/// Run, job-run and task records: plugin broker and worker registration,
/// direct landings, job-run persistence, and task reads and writes.
pub trait RunLifecycle: Send + Sync {
    /// Record a resident provider launch after its process is spawned.
    fn record_resident_model_launch(&self, _run_id: &str) -> Result<(), OrbitError> {
        Ok(())
    }

    /// Start this run's plugin broker before a sandboxed provider is spawned.
    ///
    /// `Ok(None)` means the host has no broker to offer, which no host that
    /// owns Orbit stores returns for a sandboxed provider. An error names why
    /// a broker-capable host could not bind one; the provider is then not
    /// started.
    fn start_plugin_broker(
        &self,
        run: &PluginBrokerRun,
    ) -> Result<Option<Box<dyn PluginBrokerHandle>>, OrbitError>;

    fn register_worker_pid_namespace(&self, pid: u32) -> Result<(), OrbitError>;

    fn register_worker_process(&self, pid: u32) -> Result<(), OrbitError>;

    /// The claim this process executes when it is a claimed worker,
    /// resolved from its role. `None` for an operator or drain owner.
    fn worker_claim(&self) -> Option<WorkerClaim>;

    /// Record a direct landing's intent before it lands. A host without a
    /// scheduler store observes nothing.
    fn record_direct_landing_intent(
        &self,
        request: &orbit_types::workflow::automation::DirectLandingRequest,
    ) -> Result<(), OrbitError>;
    /// Take back the intent of a direct landing that was refused before the
    /// branch moved, so a later landing of the same work records its own.
    fn withdraw_direct_landing_intent(
        &self,
        request: &orbit_types::workflow::automation::DirectLandingRequest,
    ) -> Result<(), OrbitError>;
    /// Record a direct landing after its branch moved from `before_commit`
    /// to `after_commit`: the per-task diff stats of the landed change. A
    /// host without a store records nothing.
    fn record_direct_landing(
        &self,
        request: &orbit_types::workflow::automation::DirectLandingRequest,
    ) -> Result<(), OrbitError>;
    /// Coverage evidence `task_id` submitted as a delivery automation action,
    /// when the automation's own settlement accepts or would accept it for the
    /// frozen batch [ORB-14837]. A host without delivery automation has none.
    fn accepted_automation_coverage(
        &self,
        task_id: &str,
    ) -> Result<Option<orbit_types::workflow::automation::CoverageEvidence>, OrbitError>;

    fn insert_job_run(
        &self,
        job_id: &str,
        attempt: u32,
        scheduled_at: chrono::DateTime<chrono::Utc>,
        input: Option<serde_json::Value>,
        retry_source_run_id: Option<String>,
    ) -> Result<JobRun, OrbitError>;
    fn mark_job_run_running(
        &self,
        run_id: &str,
        started_at: chrono::DateTime<chrono::Utc>,
        pid: u32,
    ) -> Result<JobRunStartOutcome, OrbitError>;
    fn complete_job_run_step(
        &self,
        run_id: &str,
        params: &JobRunStepParams,
    ) -> Result<bool, OrbitError>;
    fn finalize_job_run(
        &self,
        run_id: &str,
        state: JobRunState,
        finished_at: chrono::DateTime<chrono::Utc>,
        duration_ms: Option<u64>,
    ) -> Result<bool, OrbitError>;
    /// The persisted execution bound by the scheduler. Direct invocations
    /// can execute without a scheduler record.
    fn admitted_run_id(&self) -> Option<&str> {
        None
    }

    fn get_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError>;
    /// Current lifecycle state of `run_id`, observed without triggering
    /// stale-run reconciliation. `Ok(None)` when the host has no persisted
    /// record for `run_id`.
    fn job_run_state(&self, run_id: &str) -> Result<Option<JobRunState>, OrbitError> {
        match self.get_job_run(run_id) {
            Ok(run) => Ok(run.map(|run| run.state)),
            Err(OrbitError::Execution(message))
                if message == "runtime host capability 'get_job_run' is unavailable" =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
    fn read_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError>;
    /// This run's successful checkpoint of the `git_push` step its own PR
    /// pipeline names `push`, with that step's index. Another step's output,
    /// or a checkpoint its pipeline entry disagrees with, is `None`.
    fn recorded_push(&self, run_id: &str) -> Result<Option<(u32, serde_json::Value)>, OrbitError>;

    fn get_task(&self, task_id: &str) -> Result<Task, OrbitError>;
    /// Retrieve only one named, complete inline evidence payload. Implementations
    /// enforce the existing artifact read bound and owning task/path authority.
    fn get_task_artifact(
        &self,
        task_id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError>;
    /// [`Self::get_task_artifact`] for a best-effort diagnostic read
    /// that decides nothing. Its task-store sections pass queued
    /// admissions instead of waiting behind them, and still wait for a
    /// section that holds the store exclusively.
    fn observe_task_artifact(
        &self,
        task_id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError>;
    fn get_task_artifacts(&self, task_id: &str) -> Result<Vec<TaskArtifact>, OrbitError>;
    fn get_task_comments(&self, task_id: &str) -> Result<Vec<TaskComment>, OrbitError>;
    fn get_task_history(&self, task_id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError>;
    /// A dependency's body read through its registered owner, as
    /// `resolved_dependencies` resolves it. `None` when no workspace
    /// registered on this machine owns it (dangling or foreign), never a
    /// `not_found` error for that case.
    fn get_dependency_task(&self, task_id: &str) -> Result<Option<Task>, OrbitError>;
    /// A dependency's history through its registered owner. `None` when
    /// no workspace registered on this machine owns it.
    fn get_dependency_history(
        &self,
        task_id: &str,
    ) -> Result<Option<Vec<TaskHistoryEntry>>, OrbitError>;
    fn list_tasks_filtered(
        &self,
        status: Option<TaskStatus>,
        priority: Option<TaskPriority>,
        parent_id: Option<&str>,
        job_run_id: Option<&str>,
        external_ref: Option<&ExternalRef>,
        has_external_ref_system: Option<&str>,
    ) -> Result<Vec<Task>, OrbitError>;
    /// The tasks run `run_id` bound on the machine that executes it.
    ///
    /// A run id is unique only within one machine's store, so two machines'
    /// runs can share one [ORB-13649]. A runtime that records where each
    /// binding executed scopes this lookup to the executing machine; one
    /// that does not reads by run id alone.
    fn list_run_tasks(&self, run_id: &str) -> Result<Vec<Task>, OrbitError>;

    fn admit_task_for_workflow(&self, task_id: &str, workflow: &str) -> Result<Task, OrbitError>;
    fn update_task_from_activity(
        &self,
        task_id: &str,
        update: TaskActivityUpdate,
    ) -> Result<Task, OrbitError>;
    fn apply_task_automation_update(
        &self,
        task_id: &str,
        update: TaskAutomationUpdate,
    ) -> Result<(), OrbitError>;
    /// Record a verified implementer report that the review finding
    /// `report.task_id` names does not exist at `report.tested_head`: a
    /// REJECTED finding verdict that moves the task to `rejected`.
    /// Refused for a task that is not a review-filed bug, and when the
    /// verdict could not be recorded. A replay of this run's own recorded
    /// rejection succeeds. Hosts without task records refuse.
    fn reject_invalid_finding(
        &self,
        report: &orbit_types::workflow::handoff::FindingInvalidReport,
        base_branch: &str,
    ) -> Result<(), OrbitError>;

    /// Append an exact `file:` selector to `task_id` for each of `paths` its
    /// selectors do not cover, recording `step` and `activity` as the
    /// provenance in task history, and return the selectors appended.
    ///
    /// Agents may change any path the work requires; delivery widens the
    /// task's declaration rather than refusing the change. A claimed leaf
    /// widens nothing here: the owner widens at handoff acceptance. Hosts
    /// without task records widen nothing.
    fn widen_task_context_files(
        &self,
        task_id: &str,
        run_id: &str,
        step: ContextWideningStep,
        activity: &str,
        paths: &[String],
    ) -> Result<Vec<String>, OrbitError>;
}

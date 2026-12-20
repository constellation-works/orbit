//! [`RunLifecycle`] for [`EngineHost`]: each method delegates to a sibling
//! helper grouped by concern, or adapts a type on the way through.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_engine::{
    PluginBrokerHandle, PluginBrokerRun, RunLifecycle, TaskActivityUpdate, TaskAutomationUpdate,
};
use orbit_store::contract::JobRunStepParams;
use orbit_types::task::{
    ContextWideningStep, ExternalRef, Task, TaskComment, TaskHistoryEntry, TaskPriority, TaskStatus,
};
use orbit_types::workflow::{JobRun, JobRunStartOutcome, JobRunState};

use super::EngineHost;
use crate::adapter::engine_host::runtime_host::{claims, executors, task_automation};
use crate::app::automation::{accepted_action_coverage, record_direct_landing_intent};
use crate::app::resident::ResidentCycleEvent::ModelLaunched;
use crate::app::resident::record_resident_cycle_event_for_run;
use crate::app::task;

impl EngineHost<'_> {
    fn with_task_run_provenance<T>(&self, write: impl FnOnce() -> T) -> T {
        let actor = self
            .runtime
            .host()
            .automated_record_actor(self.bound_run_id());
        if actor.job_run_id.is_none() {
            return write();
        }
        let mut provenance = task::current_task_write_provenance().unwrap_or_default();
        provenance.actor = Some(Box::new(actor));
        task::with_task_write_provenance(provenance, write)
    }
}

impl RunLifecycle for EngineHost<'_> {
    fn record_resident_model_launch(&self, run_id: &str) -> Result<(), OrbitError> {
        record_resident_cycle_event_for_run(self.runtime, run_id, ModelLaunched)
    }

    fn start_plugin_broker(
        &self,
        run: &PluginBrokerRun,
    ) -> Result<Option<Box<dyn PluginBrokerHandle>>, OrbitError> {
        executors::start_plugin_broker(self.runtime, run)
    }

    fn register_worker_pid_namespace(&self, pid: u32) -> Result<(), OrbitError> {
        executors::register_worker_pid_namespace(self.runtime, pid)
    }

    fn register_worker_process(&self, pid: u32) -> Result<(), OrbitError> {
        self.runtime.stored().register_worker_process(pid)
    }

    fn worker_claim(&self) -> Option<orbit_engine::WorkerClaim> {
        let role = self.runtime.base().role();
        Some(orbit_engine::WorkerClaim {
            run_id: role.claimed_run()?.to_owned(),
            task_id: role.claimed_task()?.to_owned(),
        })
    }

    fn record_direct_landing_intent(
        &self,
        request: &orbit_types::workflow::automation::DirectLandingRequest,
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        record_direct_landing_intent(self.runtime, request)
    }

    fn record_direct_landing(
        &self,
        request: &orbit_types::workflow::automation::DirectLandingRequest,
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        claims::record_direct_landing(self.runtime, request)
    }

    fn accepted_automation_coverage(
        &self,
        task_id: &str,
    ) -> Result<Option<orbit_types::workflow::automation::CoverageEvidence>, OrbitError> {
        accepted_action_coverage(self.runtime, task_id, Utc::now())
    }

    fn insert_job_run(
        &self,
        job_id: &str,
        attempt: u32,
        scheduled_at: DateTime<Utc>,
        input: Option<serde_json::Value>,
        retry_source_run_id: Option<String>,
    ) -> Result<JobRun, OrbitError> {
        claims::insert_job_run(
            self.runtime.host(),
            job_id,
            attempt,
            scheduled_at,
            input,
            retry_source_run_id,
        )
    }

    fn mark_job_run_running(
        &self,
        run_id: &str,
        started_at: DateTime<Utc>,
        pid: u32,
    ) -> Result<JobRunStartOutcome, OrbitError> {
        claims::mark_job_run_running(self.runtime.stored(), run_id, started_at, pid)
    }

    fn complete_job_run_step(
        &self,
        run_id: &str,
        params: &JobRunStepParams,
    ) -> Result<bool, OrbitError> {
        claims::complete_job_run_step(self.runtime.stored(), run_id, params)
    }

    fn finalize_job_run(
        &self,
        run_id: &str,
        state: JobRunState,
        finished_at: DateTime<Utc>,
        duration_ms: Option<u64>,
    ) -> Result<bool, OrbitError> {
        claims::finalize_job_run(self.runtime, run_id, state, finished_at, duration_ms)
    }

    fn get_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError> {
        claims::get_job_run(self.runtime, run_id)
    }

    fn job_run_state(&self, run_id: &str) -> Result<Option<JobRunState>, OrbitError> {
        self.runtime
            .stored()
            .stores()
            .jobs()
            .get_job_run_state(run_id)
    }

    fn read_run_state(
        &self,
        run_id: &str,
    ) -> Result<Option<orbit_types::workflow::PipelineState>, OrbitError> {
        claims::read_run_state(self.runtime.stored(), run_id)
    }

    fn write_run_state(
        &self,
        run_id: &str,
        state: &orbit_types::workflow::PipelineState,
    ) -> Result<(), OrbitError> {
        claims::write_run_state(self.runtime.stored(), run_id, state)
    }

    fn get_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        task::get_task(self.runtime.stored(), task_id)
    }

    fn get_task_artifact(
        &self,
        task_id: &str,
        path: &str,
    ) -> Result<Option<orbit_types::task::TaskArtifact>, OrbitError> {
        task::get_task_artifact_inline(self.runtime.stored(), task_id, path)
    }

    fn observe_task_artifact(
        &self,
        task_id: &str,
        path: &str,
    ) -> Result<Option<orbit_types::task::TaskArtifact>, OrbitError> {
        // A best-effort diagnostic read decides nothing, so it must not queue
        // behind every admission waiting on the partition. One queued behind
        // dashboard reads stalled a PR completion's CI poll for 62 s.
        orbit_store::TaskCommitBoundary::observe_for_status(|| {
            task::get_task_artifact_inline(self.runtime.stored(), task_id, path)
        })
    }

    fn get_task_artifacts(
        &self,
        task_id: &str,
    ) -> Result<Vec<orbit_types::task::TaskArtifact>, OrbitError> {
        task::get_task_artifacts(self.runtime.stored(), task_id)
    }

    fn get_task_comments(&self, task_id: &str) -> Result<Vec<TaskComment>, OrbitError> {
        task::get_task_comments(self.runtime.stored(), task_id)
    }

    fn get_task_history(&self, task_id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
        task::get_task_history(self.runtime.stored(), task_id)
    }

    fn get_dependency_task(&self, task_id: &str) -> Result<Option<Task>, OrbitError> {
        task::get_dependency_task(self.runtime.stored(), task_id)
    }

    fn get_dependency_history(
        &self,
        task_id: &str,
    ) -> Result<Option<Vec<TaskHistoryEntry>>, OrbitError> {
        task::get_dependency_history(self.runtime.stored(), task_id)
    }

    fn list_tasks_filtered(
        &self,
        status: Option<TaskStatus>,
        priority: Option<TaskPriority>,
        parent_id: Option<&str>,
        job_run_id: Option<&str>,
        external_ref: Option<&ExternalRef>,
        has_external_ref_system: Option<&str>,
    ) -> Result<Vec<Task>, OrbitError> {
        task::list_tasks_filtered(
            self.runtime.stored(),
            status,
            priority,
            parent_id,
            job_run_id,
            external_ref,
            has_external_ref_system,
        )
    }

    fn list_run_tasks(&self, run_id: &str) -> Result<Vec<Task>, OrbitError> {
        task::list_run_tasks(self.runtime.stored(), run_id)
    }

    fn start_task(
        &self,
        task_id: &str,
        note: Option<String>,
        comment: Option<String>,
    ) -> Result<Task, OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        self.with_task_run_provenance(|| {
            task::start_task_as_system(self.runtime, task_id, note, comment)
        })
    }

    /// Admit a task into a pipeline that is about to build its worktree.
    ///
    /// A claimed leaf takes the bound branch [ORB-12616]: the owner already
    /// admitted this task inside the pull transaction, so re-admitting it
    /// locally would either be a no-op on a replica read or, worse, a second
    /// authority for the same work. Instead the trusted worker binding fixes
    /// which task this run may touch, and the owner's own copy of that task is
    /// read back to confirm it is still the admitted, in-progress one. No
    /// binding means no claimed admission: a bound-less process reaching a
    /// claimed leaf has already been refused upstream, and an unbound ordinary
    /// run keeps the pre-existing local admission unchanged.
    fn admit_task_for_workflow(&self, task_id: &str, workflow: &str) -> Result<Task, OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        self.with_task_run_provenance(|| {
            claims::admit_task_for_workflow(self.runtime, task_id, workflow)
        })
    }

    fn update_task_from_activity(
        &self,
        task_id: &str,
        update: TaskActivityUpdate,
    ) -> Result<Task, OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        self.with_task_run_provenance(|| {
            claims::update_task_from_activity(self.runtime, task_id, update)
        })
    }

    fn reject_invalid_finding(
        &self,
        report: &orbit_types::workflow::handoff::FindingInvalidReport,
        base_branch: &str,
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        task_automation::reject_invalid_finding(self.runtime, report, base_branch)
    }

    fn widen_task_context_files(
        &self,
        task_id: &str,
        run_id: &str,
        step: ContextWideningStep,
        activity: &str,
        paths: &[String],
    ) -> Result<Vec<String>, OrbitError> {
        // Fence on the executing run, not the `run_id` parameter: on a resumed
        // run, `run_id` is the worktree batch owner from the terminal source run.
        self.ensure_bound_run_not_terminal()?;
        claims::widen_task_context_files(
            self.runtime.stored(),
            task_id,
            run_id,
            step,
            activity,
            paths,
        )
    }

    fn apply_task_automation_update(
        &self,
        task_id: &str,
        update: TaskAutomationUpdate,
    ) -> Result<(), OrbitError> {
        self.with_task_run_provenance(|| {
            task_automation::apply_task_automation_update(
                self.runtime,
                task_id,
                update,
                self.bound_run_id(),
            )
        })
    }
}

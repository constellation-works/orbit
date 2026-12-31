//! Job dispatch's side of the task-owned publication port [ORB-17936].

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::{JobRun, SourceRepairBinding};

use super::TaskPort;
use crate::app::run::desktop_native_publication_proof;
use crate::app::run::escalated_publication_local_gate;
use crate::app::run::escalated_publication_local_gate_with;
use crate::app::run::escalated_publication_requeue_record_with;
use crate::app::run::failure_handoff_local_gate;
use crate::app::run::failure_handoff_requeue_record_with;
use crate::app::run::footprint_held_settlement_source;
use crate::app::run::get_job_run_backend;
use crate::app::run::held_forge_observation_source;
use crate::app::run::observe_job_run_resumable;
use crate::app::run::observe_job_run_resumable_for_final_recovery;
use crate::app::run::pipeline_conflict_source_repair_route;
use crate::app::run::preservation_to_append_with;
use crate::app::run::published_owner_requeue_record;
use crate::app::run::published_owner_requeue_refusal;
use crate::app::run::published_resume_for_settlement;
use crate::app::run::reconcile_stale_job_run;
use crate::app::run::stopped_native_settlement_proof;
use crate::app::run::unbound_publication_on_record_with;
use crate::app::task::{
    ConflictSourceRepairRoute, OwnerSourceIdentityRefusal, PipelineWaitPublication,
};
use crate::app::task::{
    NativePublicationIdentity, PublicationAct, RunResumableCheck, TaskPublicationPort,
};

impl TaskPublicationPort for TaskPort<'_> {
    fn reconcile_delivery_owner(&self, run: &JobRun) -> Result<bool, OrbitError> {
        reconcile_stale_job_run(self.0, run)
    }

    fn unbound_publication(&self, task: &Task) -> Result<bool, OrbitError> {
        unbound_publication_on_record_with(self.0.stored(), task, None)
    }

    fn observe_unbound_publication(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<bool, OrbitError> {
        unbound_publication_on_record_with(self.0.stored(), task, Some(history))
    }

    fn check_failure_handoff_requeue(&self, task: &Task) -> Result<(), OrbitError> {
        failure_handoff_local_gate(self.0.stored(), task).map(|_| ())
    }

    fn check_escalated_publication_requeue(&self, task: &Task) -> Result<(), OrbitError> {
        escalated_publication_local_gate(self.0, task).map(|_| ())
    }

    fn check_escalated_publication_requeue_observed(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<(), OrbitError> {
        escalated_publication_local_gate_with(self.0, task, Some(history), true).map(|_| ())
    }

    fn observe_run_resumable(&self, run_id: &str) -> RunResumableCheck {
        observe_job_run_resumable(self.0, run_id)
    }

    fn observe_run_resumable_for_final_recovery(&self, run_id: &str) -> RunResumableCheck {
        observe_job_run_resumable_for_final_recovery(self.0, run_id)
    }

    fn held_forge_observation_resume(&self, task: &Task) -> Result<Option<String>, OrbitError> {
        held_forge_observation_source(self.0.stored(), task)
    }

    fn published_owner_preservation(
        &self,
        task: &Task,
        run_id: &str,
    ) -> Result<Option<TaskHistoryEntry>, OrbitError> {
        published_owner_requeue_record(self.0.host(), task, run_id)
    }

    fn published_requeue_identity_refusal(
        &self,
        task: &Task,
        run_id: &str,
    ) -> Result<Option<OwnerSourceIdentityRefusal>, OrbitError> {
        published_owner_requeue_refusal(self.0.host(), task, run_id)
    }

    fn pipeline_wait_publication(
        &self,
        task: &Task,
    ) -> Result<Option<PipelineWaitPublication>, OrbitError> {
        self.pipeline_wait_publication_impl(task)
    }

    fn failure_handoff_preservation(
        &self,
        task: &Task,
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError> {
        failure_handoff_requeue_record_with(self.0, task, None, false)
    }

    fn observe_failure_handoff_preservation(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError> {
        failure_handoff_requeue_record_with(self.0, task, Some(history), true)
    }

    fn escalated_publication_preservation(
        &self,
        task: &Task,
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError> {
        escalated_publication_requeue_record_with(self.0, task, None, false)
    }

    fn observe_escalated_publication_preservation(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError> {
        escalated_publication_requeue_record_with(self.0, task, Some(history), true)
    }

    fn conflict_source_repair_route(
        &self,
        task: &Task,
    ) -> Result<ConflictSourceRepairRoute, OrbitError> {
        pipeline_conflict_source_repair_route(self.0, task)
    }

    fn preservation_append(
        &self,
        task: &Task,
        entry: TaskHistoryEntry,
    ) -> Result<Option<TaskHistoryEntry>, OrbitError> {
        preservation_to_append_with(self.0.stored(), task, entry, None)
    }

    fn observe_preservation_append(
        &self,
        task: &Task,
        entry: TaskHistoryEntry,
        history: &[TaskHistoryEntry],
    ) -> Result<Option<TaskHistoryEntry>, OrbitError> {
        preservation_to_append_with(self.0.stored(), task, entry, Some(history))
    }

    fn native_publication_identity(
        &self,
        task: &Task,
    ) -> Result<NativePublicationIdentity, OrbitError> {
        desktop_native_publication_proof(self.0, task).map(Into::into)
    }

    fn stopped_publication_identity(
        &self,
        task: &Task,
    ) -> Result<Option<NativePublicationIdentity>, OrbitError> {
        Ok(stopped_native_settlement_proof(self.0, task, true)?.map(Into::into))
    }

    fn stopped_publication_for_settlement(
        &self,
        task: &Task,
    ) -> Result<Option<NativePublicationIdentity>, OrbitError> {
        Ok(stopped_native_settlement_proof(self.0, task, false)?.map(Into::into))
    }

    fn preserved_owner_settlement_pr(&self, task: &Task) -> Result<Option<u64>, OrbitError> {
        let Some(resume) = published_resume_for_settlement(self.0, task)? else {
            return Ok(None);
        };
        let matches_bound = task.job_run_id.as_deref() == Some(resume.source_run_id.as_str())
            || self
                .held_completion_retry_keeps_publication_impl(task)
                .unwrap_or(false)
            || match task.job_run_id.as_deref() {
                Some(bound_id) => match get_job_run_backend(self.0.stored(), bound_id)? {
                    Some(run) => {
                        footprint_held_settlement_source(self.0.host(), &run)?.as_deref()
                            == Some(resume.source_run_id.as_str())
                    }
                    None => false,
                },
                None => false,
            };
        Ok(matches_bound
            .then_some(resume.pull_request)
            .flatten()
            .and_then(|number| number.parse().ok()))
    }

    fn held_completion_retry_keeps_publication(&self, task: &Task) -> Result<bool, OrbitError> {
        self.held_completion_retry_keeps_publication_impl(task)
    }

    fn unrequeueable_published_recovery_action(
        &self,
        task: &Task,
        run_id: &str,
    ) -> Result<Option<PublicationAct>, OrbitError> {
        self.unrequeueable_published_recovery_action_impl(task, run_id)
    }
}

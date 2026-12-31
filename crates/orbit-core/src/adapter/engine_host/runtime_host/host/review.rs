//! [`ReviewGate`] for [`EngineHost`]: each method delegates to a sibling
//! helper grouped by concern, or adapts a type on the way through.

use orbit_common::OrbitError;
use orbit_engine::{
    ReviewGate, StepRecoveryDecisionRead, StepRecoveryDecisionRequest, StepRecoveryDecisionSlot,
};

use super::EngineHost;
use crate::adapter::engine_host::runtime_host::{claims, recovery, validation};
use crate::app::review::gate::{
    record_reviewer_invocation, release_review_attempt, review_report_correction,
    review_report_evidence_hold,
};
use crate::app::review::{record_review_landing, security_state_review_ready};
use crate::app::run::{
    admit_ci_rerun, admit_handoff_base_update, admit_pr_auto_fix, admit_pr_base_update,
    admit_pr_infrastructure, source_repair_retained_patch,
};
use crate::app::task::{audited_delivery_refreshes, refresh_run_delivery_pull_request};
use crate::unit::landing;

impl ReviewGate for EngineHost<'_> {
    fn validate_step_recovery_mutation(
        &self,
        run_id: &str,
        step_id: &str,
        task_ids: &[String],
        workspace_path: &std::path::Path,
    ) -> Result<(), OrbitError> {
        recovery::validate_step_recovery_mutation(
            self.runtime.stored(),
            run_id,
            step_id,
            task_ids,
            workspace_path,
        )
    }

    fn security_state_review_ready(
        &self,
        task: &orbit_types::task::Task,
        head: &str,
    ) -> Result<bool, OrbitError> {
        security_state_review_ready(self.runtime, task, head)
    }

    fn record_review_landing(
        &self,
        request: &orbit_engine::ReviewLandingRequest,
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        record_review_landing(self.runtime.stored(), request)
    }

    fn release_review_attempt(
        &self,
        request: &orbit_engine::ReviewReleaseRequest,
    ) -> Result<(), OrbitError> {
        release_review_attempt(self.runtime.stored(), request)
    }

    fn record_reviewer_invocation(
        &self,
        request: &orbit_engine::ReviewerInvocationRequest,
    ) -> Result<Option<u64>, OrbitError> {
        record_reviewer_invocation(self.runtime.stored(), request)
    }

    fn review_report_correction(
        &self,
        request: &orbit_engine::ReviewReportCorrectionRequest,
    ) -> Result<Option<String>, OrbitError> {
        review_report_correction(self.runtime, request)
    }

    fn review_report_evidence_hold(
        &self,
        request: &orbit_engine::ReviewReportCorrectionRequest,
    ) -> Result<Option<String>, OrbitError> {
        review_report_evidence_hold(self.runtime, request)
    }

    fn handoff_landing_context(
        &self,
        handoff_id: &str,
    ) -> Result<orbit_engine::HandoffLandingContext, OrbitError> {
        landing::handoff_landing_context(self.runtime.stored(), handoff_id)
    }

    fn record_handoff_landing(
        &self,
        update: &orbit_engine::HandoffLandingUpdate,
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        landing::record_handoff_landing(self.runtime, update)
    }

    fn record_handoff_landing_wait(
        &self,
        handoff_id: &str,
        reason: &str,
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        landing::record_handoff_landing_wait(self.runtime.host(), handoff_id, reason)
    }

    fn record_handoff_landing_history(
        &self,
        handoff_id: &str,
        event: &str,
        note: &str,
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        landing::record_handoff_landing_history(self.runtime.host(), handoff_id, event, note)
    }

    fn record_handoff_landing_completion_hold(
        &self,
        handoff_id: &str,
        history: &orbit_types::task::TaskHistoryEntry,
        comment: &str,
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        landing::record_handoff_landing_completion_hold(
            self.runtime.host(),
            handoff_id,
            history,
            comment,
        )
    }

    fn local_machine_id(&self) -> Option<String> {
        self.runtime
            .stored()
            .automation_machine_identity()
            .map(str::to_string)
    }

    fn kept_claim_candidate(
        &self,
        task_id: &str,
    ) -> Result<Option<orbit_store::contract::KeptClaimCandidate>, OrbitError> {
        claims::kept_claim_candidate(self.runtime.stored(), task_id)
    }

    fn claim_execution_context(&self) -> Result<orbit_engine::ClaimExecutionContext, OrbitError> {
        claims::claim_execution_context(self.runtime)
    }

    fn attach_claim_validation_log(&self, path: &str, content: Vec<u8>) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        validation::attach_claim_validation_log(self.runtime, path, content)
    }

    fn attach_task_validation_log(
        &self,
        task_id: &str,
        run_id: &str,
        path: &str,
        content: Vec<u8>,
    ) -> Result<(), OrbitError> {
        // Fence on the executing run, not the `run_id` parameter: on a resumed
        // run, `run_id` is the worktree batch owner from the terminal source run.
        self.ensure_bound_run_not_terminal()?;
        validation::attach_task_validation_log(self.runtime, task_id, run_id, path, content)
    }

    fn record_flaky_validation(
        &self,
        task_id: &str,
        record: &orbit_types::workflow::FlakyValidation,
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        validation::record_flaky_validation(self.runtime, task_id, record, self.bound_run_id())
    }

    fn record_claim_handoff(
        &self,
        handoff: &orbit_types::workflow::handoff::TaskHandoff,
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        claims::record_claim_handoff(self.runtime, handoff)
    }

    fn allocate_step_recovery_decision(
        &self,
        request: &StepRecoveryDecisionRequest,
    ) -> Result<Option<StepRecoveryDecisionSlot>, OrbitError> {
        recovery::allocate_step_recovery_decision(self.runtime.base(), request)
    }

    fn read_step_recovery_decision(
        &self,
        slot: &StepRecoveryDecisionSlot,
    ) -> Result<StepRecoveryDecisionRead, OrbitError> {
        recovery::read_step_recovery_decision(self.runtime.base(), slot)
    }

    fn source_repair_admission(
        &self,
        run_id: &str,
    ) -> Result<Option<orbit_types::workflow::SourceRepairAdmission>, OrbitError> {
        recovery::source_repair_admission(self.runtime.stored(), run_id)
    }

    fn owner_published_candidate(
        &self,
        task_id: &str,
        source_run_id: Option<&str>,
    ) -> Result<Option<orbit_types::workflow::SourceRepairBinding>, OrbitError> {
        recovery::owner_published_candidate(self.runtime, task_id, source_run_id)
    }

    fn owner_publication_binding(
        &self,
        run_id: &str,
    ) -> Result<Option<orbit_types::workflow::SourceRepairBinding>, OrbitError> {
        recovery::owner_publication_binding(self.runtime.host(), run_id)
    }

    fn validate_source_repair(&self, run_id: &str) -> Result<(), OrbitError> {
        recovery::validate_source_repair(self.runtime, run_id)
    }

    fn source_repair_retained_patch(&self, run_id: &str) -> Result<Option<Vec<u8>>, OrbitError> {
        source_repair_retained_patch(self.runtime, run_id)
    }

    fn admit_pr_auto_fix(
        &self,
        request: &orbit_engine::PrAutoFixRequest,
    ) -> Result<orbit_engine::PrAutoFixAdmission, OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        admit_pr_auto_fix(self.runtime, self.bound_run_id(), request)
    }

    fn admit_handoff_base_update(
        &self,
        handoff_id: &str,
        request: &orbit_types::workflow::PrBaseUpdateReservation,
    ) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        admit_handoff_base_update(self.runtime, handoff_id, request)
    }

    fn admit_pr_base_update(
        &self,
        task_ids: &[String],
        request: &orbit_types::workflow::PrBaseUpdateReservation,
    ) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        admit_pr_base_update(self.runtime, self.bound_run_id(), task_ids, request)
    }

    fn refresh_delivery_pull_request(
        &self,
        request: &orbit_types::workflow::DeliveryRefreshRequest,
    ) -> Result<orbit_types::workflow::PullRequestRefreshOutcome, OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        refresh_run_delivery_pull_request(self.runtime.host(), request)
    }

    fn audited_delivery_refreshes(
        &self,
        task_id: &str,
        pr_number: &str,
        head_branch: &str,
        base_branch: &str,
        published: &str,
        reported: &str,
    ) -> Result<Vec<String>, OrbitError> {
        audited_delivery_refreshes(
            self.runtime.stored(),
            task_id,
            pr_number,
            head_branch,
            base_branch,
            published,
            reported,
        )
    }

    fn admit_ci_rerun(
        &self,
        task_ids: &[String],
        handoff_id: Option<&str>,
        plan: &orbit_types::workflow::CiRerunPlan,
        now_ms: u64,
    ) -> Result<orbit_types::workflow::CiRerunAdmission, OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        admit_ci_rerun(
            self.runtime,
            self.bound_run_id(),
            task_ids,
            handoff_id,
            plan,
            now_ms,
            false,
        )
    }

    fn claim_ci_rerun_second_send(
        &self,
        task_ids: &[String],
        handoff_id: Option<&str>,
        plan: &orbit_types::workflow::CiRerunPlan,
        now_ms: u64,
    ) -> Result<bool, OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        Ok(matches!(
            admit_ci_rerun(
                self.runtime,
                self.bound_run_id(),
                task_ids,
                handoff_id,
                plan,
                now_ms,
                true
            )?,
            orbit_types::workflow::CiRerunAdmission::Reserved
        ))
    }

    fn admit_pr_infrastructure(
        &self,
        execution: &str,
        task_ids: &[String],
        evidence: &orbit_types::workflow::PrInfrastructureEvidence,
    ) -> Result<orbit_types::workflow::PrInfrastructureAdmission, OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        admit_pr_infrastructure(
            self.runtime,
            self.bound_run_id(),
            execution,
            task_ids,
            evidence,
        )
    }
}

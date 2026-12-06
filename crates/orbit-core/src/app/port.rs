//! Port bindings between apps and lower modules.
//!
//! This is the one file that names both the lower module owning a port trait
//! and the higher app implementing it. Each binding exposes the implementor
//! under its port name and asserts at compile time that it satisfies the trait.

use orbit_engine::WorktreeGcResult;
use orbit_types::workflow::handoff::LandingRetryRequest;
use serde_json::Value;

use crate::app::automation::{
    AutomationAutoTaskPort, AutomationBoardPort, AutomationNoticePort, AutomationResidentPort,
    AutomationReviewPort,
};
use crate::app::crew_memory::CrewMemoryExperimentPort;
use crate::app::notice::NoticeResidentPort;
use crate::app::resident::{
    ResidentActionTicket, ResidentAttentionPort, ResidentRoutineStatusPort,
};
use crate::app::review::{
    ReviewCandidateSizePort, ReviewDistributedPort, ReviewLandingDispatchPort,
};
use crate::app::run::{
    JobAdmissionPort, JobAutoConcurrencyPort, JobAutoTaskPort, JobAutomationPort, JobDrainLeafPort,
    JobDrainPort, JobExperimentPort, JobGcPort, JobPullSettlementPort, ReviewAdmissionHook,
};
use crate::app::task::{
    TaskAgentPort, TaskAutomationPort, TaskCodebasePort, TaskCrewPoolPort, TaskDispatchPort,
    TaskDistributedPort, TaskEvolutionPort, TaskExperimentPort, TaskNoticePort,
    TaskPluginApplyPort, TaskPublicationPort, TaskResidentPort, TaskResidentTicket, TaskReviewPort,
    TaskRiskinessEstimator, TaskRunReadPort, TaskSweepFilingPort, TaskWorkspaceAutoPort,
};
use crate::app::{codebase, gc};
use crate::application::tag_instructions::TagInstructionExperimentPort;
use crate::unit::distributed::{
    DistributedAdmissionPort, DistributedAutoTaskPort, DistributedExperimentPort,
};
use crate::unit::landing;
use crate::{OrbitError, OrbitRuntime};

pub(crate) use super::agent::TaskPort as TaskAgent;
pub(crate) use super::auto_task::{
    AutomationPort as AutomationAutoTask, DistributedPort as DistributedAutoTask,
    JobPort as JobAutoTask,
};
pub(crate) use super::automation::{JobPort as JobAutomation, TaskPort as TaskAutomation};
pub(crate) use super::evolution::TaskPort as TaskEvolution;
pub(crate) use super::experiment::{
    DistributedPort as DistributedExperiment, JobPort as JobExperiment,
    TagInstructionPort as TagInstructionExperiment, TaskPort as TaskExperiment,
};
pub(crate) use super::notice::AutomationPort as AutomationNotice;
pub(crate) use super::notice::TaskPort as TaskNotice;
pub(crate) use super::notice::{
    NoticeListFilter, NoticeStatusFilter, list_notices, select_standing_notices,
};
pub(crate) use super::plugin::PluginContext;
pub(crate) use super::plugin::TaskPort as TaskPluginApply;
pub(crate) use super::resident::AutomationPort as AutomationResident;
pub(crate) use super::resident::NoticePort as NoticeResident;
pub(crate) use super::resident::TaskPort as TaskResident;
pub(crate) use super::review::{
    AutomationPort as AutomationReview, JobPort as JobReview, TaskPort as TaskReview,
};
pub(crate) use super::routine::ResidentRoutineStatus;
pub(crate) use super::run::TaskPort as TaskJob;
pub(crate) use super::workspace::DoctorWorkspaceConvergence;
pub(crate) use crate::unit::admission::{
    DistributedPort as DistributedAdmission, JobPort as JobAdmission,
};
pub(crate) use crate::unit::distributed::{
    JobPort as JobDrain, ReviewPort as ReviewDistributed, TaskPort as TaskDistributed,
};
pub(crate) use crate::unit::landing::ReviewPort as ReviewLandingDispatch;
pub(crate) use crate::unit::pull_drain::JobPort as JobPullSettlement;
pub(crate) use crate::unit::sweep_filing::TaskPort as TaskSweepFiling;
pub(crate) use crate::unit::workspace_auto::{
    AutomationPort as AutomationBoard, DrainLeafPort as JobDrainLeaf,
    JobPort as JobAutoConcurrency, TaskPort as TaskWorkspaceAuto,
};

const _: () = {
    const fn binds_distributed_admission<T: DistributedAdmissionPort>() {}
    const fn binds_job_admission<T: JobAdmissionPort>() {}

    binds_distributed_admission::<DistributedAdmission<'_>>();
    binds_job_admission::<JobAdmission<'_>>();
};

const _: () = {
    const fn binds_notice_resident<T: NoticeResidentPort>() {}

    binds_notice_resident::<NoticeResident<'_>>();
};

const _: () = {
    const fn binds_task_agent<T: TaskAgentPort>() {}
    const fn binds_task_automation<T: TaskAutomationPort>() {}
    const fn binds_task_distributed<T: TaskDistributedPort>() {}
    const fn binds_task_evolution<T: TaskEvolutionPort>() {}
    const fn binds_task_crew_pool<T: TaskCrewPoolPort>() {}
    const fn binds_task_dispatch<T: TaskDispatchPort>() {}
    const fn binds_task_notice<T: TaskNoticePort>() {}
    const fn binds_task_plugin_apply<T: TaskPluginApplyPort>() {}
    const fn binds_task_publication<T: TaskPublicationPort>() {}
    const fn binds_task_resident<T: TaskResidentPort>() {}
    const fn binds_task_review<T: TaskReviewPort>() {}
    const fn binds_task_run_read<T: TaskRunReadPort>() {}
    const fn binds_task_sweep_filing<T: TaskSweepFilingPort>() {}
    const fn binds_task_workspace_auto<T: TaskWorkspaceAutoPort>() {}

    binds_task_agent::<TaskAgent<'_>>();
    binds_task_automation::<TaskAutomation<'_>>();
    binds_task_distributed::<TaskDistributed<'_>>();
    binds_task_evolution::<TaskEvolution<'_>>();
    binds_task_crew_pool::<TaskJob<'_>>();
    binds_task_dispatch::<TaskJob<'_>>();
    binds_task_notice::<TaskNotice<'_>>();
    binds_task_plugin_apply::<TaskPluginApply<'_>>();
    binds_task_publication::<TaskJob<'_>>();
    binds_task_resident::<TaskResident<'_>>();
    binds_task_review::<TaskReview<'_>>();
    binds_task_run_read::<TaskJob<'_>>();
    binds_task_sweep_filing::<TaskSweepFiling<'_>>();
    binds_task_workspace_auto::<TaskWorkspaceAuto<'_>>();
};

const _: () = {
    const fn binds_automation_board<T: AutomationBoardPort>() {}
    const fn binds_automation_notice<T: AutomationNoticePort>() {}
    const fn binds_automation_resident<T: AutomationResidentPort>() {}
    const fn binds_automation_review<T: AutomationReviewPort>() {}
    const fn binds_job_auto_concurrency<T: JobAutoConcurrencyPort>() {}
    const fn binds_job_automation<T: JobAutomationPort>() {}
    const fn binds_crew_pool_drain<T: crate::unit::crew_pool::CrewPoolDrainPort>() {}
    const fn binds_crew_pool_experiment<T: crate::unit::crew_pool::CrewPoolExperimentPort>() {}
    const fn binds_job_drain<T: JobDrainPort>() {}
    const fn binds_job_drain_leaf<T: JobDrainLeafPort>() {}
    const fn binds_job_pull_settlement<T: JobPullSettlementPort>() {}
    const fn binds_job_review<T: ReviewAdmissionHook>() {}
    const fn binds_review_distributed<T: ReviewDistributedPort>() {}

    binds_automation_board::<AutomationBoard<'_>>();
    binds_automation_notice::<AutomationNotice<'_>>();
    binds_automation_resident::<AutomationResident<'_>>();
    binds_automation_review::<AutomationReview<'_>>();
    binds_job_auto_concurrency::<JobAutoConcurrency<'_>>();
    binds_job_automation::<JobAutomation<'_>>();
    binds_crew_pool_drain::<JobDrain<'_>>();
    binds_crew_pool_experiment::<JobExperiment<'_>>();
    binds_job_drain::<JobDrain<'_>>();
    binds_job_drain_leaf::<JobDrainLeaf<'_>>();
    binds_job_pull_settlement::<JobPullSettlement<'_>>();
    binds_job_review::<JobReview<'_>>();
    binds_review_distributed::<ReviewDistributed<'_>>();
};

const _: () = {
    const fn binds_distributed_experiment<T: DistributedExperimentPort>() {}
    const fn binds_job_experiment<T: JobExperimentPort>() {}
    const fn binds_tag_instruction_experiment<T: TagInstructionExperimentPort>() {}
    const fn binds_task_experiment<T: TaskExperimentPort>() {}

    binds_distributed_experiment::<DistributedExperiment<'_>>();
    binds_job_experiment::<JobExperiment<'_>>();
    binds_tag_instruction_experiment::<TagInstructionExperiment<'_>>();
    binds_task_experiment::<TaskExperiment<'_>>();
};

const _: () = {
    const fn binds_crew_pool_plugin_context<
        T: crate::unit::crew_pool::CrewPoolPluginContextPort,
    >() {
    }
    const fn binds_distributed_plugin_context<
        T: crate::unit::distributed::DistributedPluginContextPort,
    >() {
    }

    binds_crew_pool_plugin_context::<PluginContext<'_>>();
    binds_distributed_plugin_context::<PluginContext<'_>>();
};

const _: () = {
    const fn binds_automation_auto_task<T: AutomationAutoTaskPort>() {}
    const fn binds_distributed_auto_task<T: DistributedAutoTaskPort>() {}
    const fn binds_job_auto_task<T: JobAutoTaskPort>() {}

    binds_automation_auto_task::<AutomationAutoTask<'_>>();
    binds_distributed_auto_task::<DistributedAutoTask<'_>>();
    binds_job_auto_task::<JobAutoTask<'_>>();
};

// Compile-time proof that each bound implementor satisfies its port trait.
const _: for<'a> fn(&'a TaskCodebase<'a>) -> &'a dyn TaskCodebasePort = |port| port;

const _: for<'a> fn(&'a ReviewCandidateSize<'a>) -> &'a dyn ReviewCandidateSizePort = |port| port;

/// `task`'s dashboard reads hold the riskiness model a caller lends as
/// [`TaskRiskinessEstimator`]; `app::codebase` builds it.
const _: fn(&codebase::TaskRiskinessModel) -> &dyn TaskRiskinessEstimator = |model| model;

/// A tool call carries `resident`'s ledger ticket as `task`'s
/// [`TaskResidentTicket`].
const _: fn(&ResidentActionTicket) -> &dyn TaskResidentTicket = |ticket| ticket;

/// Binds `resident`'s read-only due-check attention query to `app::attention`.
pub(crate) struct ResidentAttention<'a>(pub(crate) &'a OrbitRuntime);

impl ResidentAttentionPort for ResidentAttention<'_> {
    fn resident_due_attention(
        &self,
        input: Value,
        covered_workspaces: &std::collections::BTreeSet<String>,
    ) -> Result<Vec<orbit_types::tool::AttentionItem>, OrbitError> {
        super::attention::query::ResidentDueAttention(self.0).query(input, covered_workspaces)
    }
}

impl ResidentRoutineStatusPort for ResidentRoutineStatus<'_> {
    fn disabled_resident_cycle_routine_name(&self) -> Option<String> {
        self.disabled_cycle_routine_name()
    }

    fn disabled_resident_cycle_for_cards(&self) -> Option<String> {
        self.disabled_cycle_for_cards()
    }
}

impl ReviewLandingDispatchPort for ReviewLandingDispatch<'_> {
    fn dispatch_recorded_landing_authority(&self) {
        landing::dispatch_recorded_authority(self.0);
    }

    fn retry_handoff_as_operator(
        &self,
        owner_workspace_id: &str,
        request: &LandingRetryRequest,
        actor: &str,
    ) -> Result<(Value, String), OrbitError> {
        let dispatch =
            landing::retry_handoff_as_operator(self.0, owner_workspace_id, request, actor)?;
        let response = serde_json::to_value(&dispatch).map_err(
            super::tool_fields::serialize_error("serialize landing retry"),
        )?;
        Ok((response, dispatch.task_id))
    }
}

/// Binds run lifecycle hooks to the worktree collector in `gc`.
pub(crate) struct JobGc<'a>(pub(crate) &'a OrbitRuntime);

impl JobGcPort for JobGc<'_> {
    fn reclaim_worktrees_on_admission(&self) {
        gc::reclaim_worktrees_on_admission(self.0);
    }

    fn cleanup_delivered_worktree(
        &self,
        run_id: &str,
    ) -> Result<Option<WorktreeGcResult>, OrbitError> {
        gc::cleanup_delivered_worktree(self.0, run_id)
    }
}

/// Binds `task`'s [`TaskCodebasePort`] to `app::codebase`'s implementation.
pub(crate) type TaskCodebase<'a> = codebase::TaskPort<'a>;

/// Binds `review`'s [`ReviewCandidateSizePort`] to `app::codebase`'s
/// implementation.
pub(crate) type ReviewCandidateSize<'a> = codebase::ReviewPort<'a>;

/// Binds crew memory's experiment queries to the experiment app.
pub(crate) struct CrewMemoryExperiment<'a>(pub(crate) &'a crate::OrbitRuntime);

impl CrewMemoryExperimentPort for CrewMemoryExperiment<'_> {
    fn running_memory_experiments(&self) -> Result<Vec<String>, orbit_common::OrbitError> {
        super::experiment::running_memory_experiments(self.0)
    }

    fn crew_memory_experiment_running(&self) -> bool {
        super::experiment::crew_memory_experiment_running(self.0)
    }

    fn task_in_memory_arm(&self, task_id: &str) -> Result<bool, orbit_common::OrbitError> {
        super::experiment::task_in_memory_arm(self.0, task_id)
    }
}

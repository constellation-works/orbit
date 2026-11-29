mod activity_tool_requirements;
mod admission_port;
mod agent;
mod auto_concurrency_port;

mod auto_task_port;
mod automation_port;
pub(crate) mod claimed;
pub(crate) mod delivery;
pub mod delivery_attention;
mod drain_leaf_port;
mod drain_port;
pub(crate) mod exec;
mod experiment_port;
mod final_recovery;
mod forge_hold_resume;
mod orphan_adoption;
mod pilot_submit;
mod review_hold;
mod review_hook;
mod run_stage;
mod run_worktree;
pub(crate) mod scripts;
mod standing_drain_keeper;
mod task_port;
mod triage_submit;
mod upgrade_resume;

#[cfg(test)]
pub(crate) use activity_tool_requirements::set_grant_classification_override;
pub(crate) use activity_tool_requirements::{
    DisallowGrant, IMPLEMENTING_ACTIVITY, agent_tool_grant_classification, classify_disallow_grant,
    drops_disallowed_requirements, granted_tool_refusal, implementing_activity_disallow_list,
    unliftable_required_tool_error,
};
pub(crate) use admission_port::JobAdmissionPort;
pub(crate) use admission_port::OPERATOR_READINESS_OVERRIDE_INPUT;
pub use agent::{AgentInvokeResult, agent_invoke_result};
pub(crate) use auto_concurrency_port::JobAutoConcurrencyPort;
pub(crate) use auto_task_port::JobAutoTaskPort;
pub(crate) use automation_port::JobAutomationPort;
pub(crate) use drain_leaf_port::JobDrainLeafPort;
pub(crate) use drain_port::JobDrainPort;
pub(crate) use drain_port::JobPullSettlementPort;
pub use exec::V2JobRunResult;
pub(crate) use experiment_port::JobExperimentPort;
pub(crate) use orphan_adoption::AdoptionAuthority;
pub use pilot_submit::{
    TaskPilotRefusal, TaskPilotSubmission, TaskPilotSubmissionDashboardView, TaskPilotSubmitError,
};
pub use review_hold::{ReviewHold, ReviewHoldKind};
pub(crate) use review_hook::ReviewAdmissionHook;
pub(crate) use scripts::{attach as script_attach, outputs as script_outputs, step as script_step};
pub(crate) use standing_drain_keeper::KeeperDecision;
pub use triage_submit::{EscalationTriageRefusal, EscalationTriageSubmitError};

/// Report a failed follow-up (diagnostic step, audit row, cancellation) that
/// must not replace the outcome the caller is already returning. Discarding
/// the result would leave the run without the record and without a trace of
/// why.
pub(crate) fn log_best_effort<T>(
    operation: &'static str,
    run_id: &str,
    result: Result<T, orbit_common::OrbitError>,
) {
    if let Err(error) = result {
        tracing::warn!(
            target: "orbit.core.job_run",
            run_id,
            operation,
            error = %error,
            "best-effort run bookkeeping failed",
        );
    }
}

#[cfg(test)]
mod tests;

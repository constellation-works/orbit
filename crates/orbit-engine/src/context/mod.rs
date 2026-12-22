//! Execution-context primitives shared by the engine flows.
//!
//! Split by concern; existing `crate::context::X` paths (and the crate-root
//! re-exports in `lib.rs`) stay stable. Dispatch contracts are read through
//! their leaf module:
//! - [`outcome`] — run outcome types, error-code constants, and
//!   workflow-failure/interruption helpers.
//! - [`dispatch_contract`] — executor, sandbox, outcome and error contracts for the port.
//! - [`hosts`] — the unified [`RuntimeHost`] boundary and task-update types.
//! - [`env`] — subprocess provenance environment variables shared by every
//!   engine spawn path.

pub(crate) mod dispatch_contract;
mod env;
mod execution_environment;
pub(crate) mod git;
mod hosts;
mod outcome;
pub(crate) mod pr_observation;
pub(crate) mod retry_wait;
mod run_config;
pub(crate) mod validation_command;

pub(crate) use env::{ProvenanceEnv, default_python_cache_prefix, provenance_env};
pub(crate) use execution_environment::LauncherSettings;
pub use execution_environment::{
    DeliverySettings, ExecutionSettings, SUPERVISION_VARIABLES, VcsEnvironment,
};
pub use hosts::{
    AGENT_STALL_MINUTES, AutoTaskAdmission, AutoTaskObservation, AutoTaskReadiness,
    AutoTaskStepRequest, ClaimExecutionContext, CompletionObservationAdmission,
    CompletionOwnerLiveness, CompletionPollWait, CrewConfig, Dispatch, FinalRecoveryAdmission,
    FinalRecoveryAdmissionRequest, FinalRecoveryApplication, FinalRecoveryApplied, GeneratedPath,
    HandoffLandingContext, HandoffLandingStep, HandoffLandingUpdate, HostEnvironment,
    PLUGIN_BROKER_ENV, PluginBrokerHandle, PluginBrokerRun, PrAutoFixAdmission, PrAutoFixRequest,
    PrConfig, PublishedCompletionObservation, RebaseRecoveryAttemptScope, Recovery,
    ResolvedActivityTools, ReviewGate, ReviewLandingRequest, ReviewReleaseRequest,
    ReviewReportCorrectionRequest, ReviewerInvocationRequest, RunLifecycle, RuntimeHost,
    RuntimeHostRunSettings, STEP_RECOVERY_DECISION_SCHEMA_VERSION, ScratchGcEntry, ScratchGcReport,
    ScriptActEnd, ScriptActLoaded, ScriptActRefusal, ScriptStepEnd, ScriptStepLine,
    ScriptStepOutputs, ScriptStepRan, ScriptStepRequest, ScriptStepRun, SteeringGateReading,
    SteeringRoundAdmission, StepRecoveryDecisionRead, StepRecoveryDecisionRequest,
    StepRecoveryDecisionSlot, StepRecoveryVerdict, TaskActivityUpdate, TaskAutomationUpdate,
    UnlockedPathValidation, ValidatedTree, WORKTREE_PARKED_RECLAIM_AFTER_HOURS, WorkerClaim,
    WorktreeGcTaskLookup, admit_published_completion_observation,
};
pub use outcome::{
    WORKFLOW_RUN_FAILED_EVENT, WORKFLOW_RUN_INTERRUPTED_EVENT, baseline_red_hold_update,
    blocked_workflow_failure_update, blocked_workflow_interruption_update,
    blocked_workflow_owner_signoff_update,
};
pub use run_config::RunSettings;

#[cfg(test)]
mod tests;

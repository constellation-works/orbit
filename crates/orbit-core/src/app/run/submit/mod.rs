//! Commands that start, stop or steer job runs: ship, the auto drain, pilot and triage
//! submission, and cancel.

mod auto;
mod cancel_request;
mod job;
mod pilot_submit;
mod pipeline_command;
mod script;
mod standing_drain_keeper;
mod submission;
mod triage_submit;
mod workflow;

pub use cancel_request::{JobRunCancelOptions, JobRunCancelRequest};
pub use job::{PilotDispatch, PilotRequest, SubmittedJob, WorkflowDispatchResult, wait_timeout};
pub use pilot_submit::submit_explicit_task_pilot;
pub(crate) use pilot_submit::{
    check_decision_task_pilot, check_explicit_task_pilot, live_task_pilot_run,
    submit_explicit_task_pilot_in_mode, validate_pilot_string_task_ids_input,
};
pub(crate) use pipeline_command::{answer_pipeline_wait_check, validate_resident_job_call};
pub use script::DashboardScriptGrant;
pub use standing_drain_keeper::StandingDrainKeeperView;
pub use standing_drain_keeper::standing_drain_keeper_view;
pub(crate) use standing_drain_keeper::{
    KeeperDecision, run_standing_drain_keeper_tick, standing_drain_keeper_breaker,
    standing_drain_work_waiting,
};
pub(in crate::app::run) use submission::submit_auto;
pub use triage_submit::{
    EscalationTriageRefusal, EscalationTriageSubmitError, escalation_triage_eligibility_json,
    submit_explicit_escalation_triage,
};

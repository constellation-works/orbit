//! Ship, catalog pipeline and auto-drain receipt submission.

mod auto_drain_receipt;
mod pipeline_run;
mod ship;
mod ship_receipt;

#[cfg(not(feature = "test-support"))]
pub(crate) use auto_drain_receipt::auto_drain_submission_receipt;
pub use auto_drain_receipt::{
    AutoDrainRequest, AutoDrainSubmissionProfile, AutoDrainSubmissionReceipt,
    AutoDrainSubmissionSource,
};
pub(crate) use pipeline_run::{
    ChildPipelineAdmission, ChildSubmission, PipelineSubmission, SubmittedDefinition,
    submit_automation_pipeline_run, submit_catalog_job_run, submit_catalog_job_run_with_priority,
    submit_child_pipeline_run, submit_job_run_with_binding, submit_no_input_catalog_job_run,
    submit_pipeline_run_with_trigger, submit_shipped_keyed_run,
};
pub use pipeline_run::{submit_job_run, submit_pipeline_run};
pub use ship::{
    ShipModeResolutionProfile, ShipRunRequest, submit_ship_run, submit_workspace_auto_run,
};
pub(crate) use ship::{canonical_allowed_crews, in_flight_ship_run_for_tasks, resolve_ship_mode};
pub(crate) use ship_receipt::ship_submission_receipt;
pub use ship_receipt::{ShipSubmissionProfile, ShipSubmissionReceipt};

#[cfg(feature = "test-support")]
pub use auto_drain_receipt::auto_drain_submission_receipt;

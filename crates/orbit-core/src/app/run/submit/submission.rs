use crate::app::run::auto_drain_submission_receipt;
use crate::app::run::extend_drain_window;
use crate::app::run::list_job_catalog_with_last_run;
use crate::app::run::resolve_ship_mode;
use crate::app::run::set_drain_worker_limit;
use crate::app::run::ship_submission_receipt;
use crate::app::run::show_job_catalog_entry;
use crate::app::run::stop_workspace_auto_admissions;
use crate::app::run::submit_ship_run;
use crate::app::run::submit_workspace_auto_run;
use crate::app::run::{
    AutoDrainSubmissionProfile, AutoDrainSubmissionReceipt, AutoDrainSubmissionSource,
    JobCatalogEntry, JobCatalogFilter, ShipSubmissionProfile, ShipSubmissionReceipt,
};
use crate::app::run::{Command, Operation, Outcome, RowDue};
use crate::app::run::{
    DrainAdmissionsStopResult, DrainWindowExtensionChange, DrainWorkerLimitChange,
    JobRunCancelOptions, JobRunCancelRequest, JobRunCancelResult,
};
use crate::{
    AutoDrainRequest, DrainAdmissionsStopRequest, DrainWindowExtensionRequest,
    DrainWorkerLimitRequest, JobRun, OrbitError, ShipMode, ShipModeResolutionProfile,
    ShipRunRequest,
};

impl<'a> Command<'a, Vec<(JobCatalogEntry, Option<JobRun>)>> {
    /// List catalog entries and the most recent run of each.
    pub fn jobs(all: bool, filter: JobCatalogFilter) -> Self {
        Self::new(
            Operation::command("job", "list").target(Some("job"), None),
            move |core| list_job_catalog_with_last_run(core.host()?, all, filter),
        )
    }
}

impl<'a> Command<'a, JobCatalogEntry> {
    /// Load a catalog entry.
    pub fn job(id: &'a str) -> Self {
        Self::new(
            Operation::command("job", "show").target(Some("job"), Some(id.to_owned())),
            move |core| show_job_catalog_entry(core.host()?, id),
        )
    }
}

impl<'a> Command<'a, JobRunCancelResult> {
    /// Cancel a run from the command line.
    pub fn cancel(id: &'a str, reason: Option<&'a str>, force: bool, block: bool) -> Self {
        Self {
            operation: Operation::command("run", "cancel")
                .target(Some("job_run"), Some(id.to_owned())),
            flow: Box::new(move |core| {
                let result = JobRunCancelRequest::new(JobRunCancelOptions {
                    reason,
                    force,
                    block,
                    queued_only: false,
                })?
                .run(core.run()?, id, "cli", "run_cancel")?;
                let exit_code = i32::from(
                    !result.unstopped_leaves.is_empty() || !result.unstopped_children.is_empty(),
                );
                Ok(Outcome {
                    value: result,
                    exit_code,
                    row: RowDue::Declared,
                })
            }),
        }
    }
}

impl<'a> Command<'a, DrainWorkerLimitChange> {
    /// Change a drain worker ceiling.
    pub fn concurrency(request: DrainWorkerLimitRequest<'a>) -> Self {
        Self::new(
            Operation::command("run", "concurrency")
                .target(Some("job_run"), Some(request.run_id.to_owned())),
            move |core| set_drain_worker_limit(core.host()?, request),
        )
    }
}

impl<'a> Command<'a, DrainWindowExtensionChange> {
    /// Extend a drain window.
    pub fn extend(request: DrainWindowExtensionRequest<'a>) -> Self {
        Self::new(
            Operation::command("run", "extend")
                .target(Some("job_run"), Some(request.run_id.to_owned())),
            move |core| extend_drain_window(core.host()?, request),
        )
    }
}

impl<'a> Command<'a, DrainAdmissionsStopResult> {
    /// Stop admitting work.
    pub fn stop(request: DrainAdmissionsStopRequest<'a>) -> Self {
        Self::new(
            Operation::command("run", "auto").target(Some("workflow"), Some("auto".into())),
            move |core| stop_workspace_auto_admissions(core.run()?, request),
        )
    }
}

impl<'a> Command<'a, AutoDrainSubmissionReceipt> {
    /// Submit a local drain and read its receipt.
    pub fn auto(request: AutoDrainRequest<'a>, profile: AutoDrainSubmissionProfile) -> Self {
        Self::new(
            Operation::command("run", "auto").target(Some("workflow"), Some("auto".into())),
            move |core| submit_auto(core.run()?, request, profile),
        )
    }
}

impl<'a> Command<'a, ShipSubmissionReceipt> {
    /// Resolve the ship mode, submit selected work, and collect its receipt.
    pub fn ship(
        explicit: Option<ShipMode>,
        request: ShipRunRequest<'a>,
        profile: ShipSubmissionProfile,
    ) -> Self {
        Self::new(
            Operation::command("run", "ship").target(Some("workflow"), Some("ship".into())),
            move |core| {
                let rt = core.run()?;
                let mode_profile = if profile == ShipSubmissionProfile::Cli {
                    ShipModeResolutionProfile::NativeCliLegacyRoot
                } else {
                    ShipModeResolutionProfile::BoundRuntimeOnly
                };
                let mode = resolve_ship_mode(rt.base(), explicit, mode_profile)?;
                if profile == ShipSubmissionProfile::Cli {
                    crate::find_workflow("ship").ok_or_else(|| {
                        OrbitError::InvalidInput("unknown workflow 'ship'".into())
                    })?;
                }
                submit_ship(rt, ShipRunRequest { mode, ..request }, profile)
            },
        )
    }
}

pub(in crate::app::run) fn submit_auto(
    rt: &crate::runtime::Run,
    request: AutoDrainRequest<'_>,
    profile: AutoDrainSubmissionProfile,
) -> Result<AutoDrainSubmissionReceipt, OrbitError> {
    let invoke = submit_workspace_auto_run(rt, request)?;
    auto_drain_submission_receipt(rt, &invoke, AutoDrainSubmissionSource::Local, profile)
}

pub(in crate::app::run) fn submit_ship(
    runtime: &crate::runtime::Run,
    request: ShipRunRequest<'_>,
    profile: ShipSubmissionProfile,
) -> Result<ShipSubmissionReceipt, OrbitError> {
    let named = !request.task_ids.is_empty();
    let invoke = submit_ship_run(runtime, request)?;
    ship_submission_receipt(runtime, &invoke, named, profile)
}

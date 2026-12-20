//! Submitting a pull drain from this checkout's owner.

use orbit_types::workflow::JobRunTrigger;

use crate::app::exec::Operation;
use crate::app::run::auto_drain_submission_receipt;
use crate::app::run::{
    AutoDrainSubmissionProfile, AutoDrainSubmissionReceipt, AutoDrainSubmissionSource, Command,
};
use crate::unit::distributed::WorkspacePullRequest;
use crate::unit::distributed::submit_workspace_pull_run;

/// Submit a pull drain and read its receipt.
pub fn pull<'a>(
    request: WorkspacePullRequest<'a>,
    trigger: JobRunTrigger,
    profile: AutoDrainSubmissionProfile,
) -> Command<'a, AutoDrainSubmissionReceipt> {
    Command::new(
        Operation::command("run", "auto").target(Some("workflow"), Some("auto".into())),
        move |core| {
            let rt = core.run()?;
            let selector = request.selector;
            let invoke = submit_workspace_pull_run(rt, request, trigger)?;
            auto_drain_submission_receipt(
                rt,
                &invoke,
                AutoDrainSubmissionSource::Pull { selector },
                profile,
            )
        },
    )
}

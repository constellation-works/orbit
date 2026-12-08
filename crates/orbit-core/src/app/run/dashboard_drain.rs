use orbit_common::governance::authorization::{
    DASHBOARD_AUTO_DRAIN_APPROVE_PROPOSED, DASHBOARD_AUTO_DRAIN_AUTO_FIX,
    DASHBOARD_AUTO_DRAIN_COMPLETE, DASHBOARD_AUTO_DRAIN_MODE, DASHBOARD_AUTO_DRAIN_STOP,
};

use super::{Command, Operation};
use crate::app::run::DrainAdmissionsStopResult;
use crate::app::run::{AutoDrainSubmissionProfile, AutoDrainSubmissionReceipt};
use crate::{AutoDrainRequest, CompletionPolicy, DrainAdmissionsStopRequest};

impl<'a> Command<'a, AutoDrainSubmissionReceipt> {
    /// Submit the local drain. Each control the request asks for is a
    /// requirement, in this order, so the first refusal is the one reported.
    pub fn dashboard_auto(request: AutoDrainRequest<'a>) -> Self {
        let operation = Operation::command("run", "auto")
            .target(Some("workflow"), Some("auto".into()))
            .requires_if(
                request.completion == CompletionPolicy::Done,
                &DASHBOARD_AUTO_DRAIN_COMPLETE,
            )
            .requires_if(
                request.approve_proposed,
                &DASHBOARD_AUTO_DRAIN_APPROVE_PROPOSED,
            )
            .requires_if(request.auto_fix, &DASHBOARD_AUTO_DRAIN_AUTO_FIX)
            .requires_if(
                request.auto_concurrency.is_some(),
                &DASHBOARD_AUTO_DRAIN_MODE,
            );
        Self::new(operation, move |core| {
            super::submission::submit_auto(
                core.runtime(),
                request,
                AutoDrainSubmissionProfile::Http,
            )
        })
    }
}

impl<'a, E: 'a> Command<'a, Result<DrainAdmissionsStopResult, E>> {
    /// Stop the drain's admissions. A malformed body, the inner error, is
    /// reported only to a session admitted to stop the drain.
    pub fn dashboard_stop(input: Result<(Option<String>, Option<String>), E>) -> Self {
        Self::new(
            Operation::command("run", "auto").requires(&DASHBOARD_AUTO_DRAIN_STOP),
            move |core| {
                let (reason, claim) = match input {
                    Ok(fields) => fields,
                    Err(error) => return Ok(Err(error)),
                };
                let result = crate::app::run::stop_workspace_auto_admissions(
                    core.runtime(),
                    DrainAdmissionsStopRequest {
                        actor: "dashboard",
                        source: "dashboard",
                        reason: reason.as_deref(),
                        claim_token: claim.as_deref(),
                        force: false,
                    },
                )?;
                Ok(Ok(result))
            },
        )
    }
}

//! Mutation ports remain distinct even when a legacy host implements both.

use orbit_common::OrbitError;
use serde_json::Value;

use super::{Binding, MergeRequest, Publication};
use crate::context::HostEnvironment;
use crate::executor::automation::merge_clearance::MergeClearance;
use crate::executor::automation::vcs::operations;

impl Publication {
    pub fn operation(&self) -> &'static str {
        match self {
            Self::Create(_) => operations::PR_CREATE,
            Self::EditBody(_) => operations::PR_EDIT_BODY,
            Self::Ready(_) => operations::PR_READY,
            Self::AddLabels(_) => operations::PR_ADD_LABELS,
            Self::Close(_) => operations::PR_CLOSE,
        }
    }

    pub fn into_operation(self) -> (&'static str, Value) {
        let operation = self.operation();
        let input = match self {
            Self::Create(input)
            | Self::EditBody(input)
            | Self::Ready(input)
            | Self::AddLabels(input)
            | Self::Close(input) => input,
        };
        (operation, input)
    }
}

pub(in crate::executor::automation::vcs) fn publish<H: HostEnvironment + ?Sized>(
    host: &H,
    publication: Publication,
) -> Result<Value, OrbitError> {
    let send = prepare_publication(host, publication)?;
    send()
}

/// Check the exact publication before reserving its body. The returned send
/// uses that publisher once, with authorization checked again at use.
pub(in crate::executor::automation::vcs) fn prepare_publication<H: HostEnvironment + ?Sized>(
    host: &H,
    publication: Publication,
) -> Result<impl FnOnce() -> Result<Value, OrbitError> + '_, OrbitError> {
    let publisher = match host.pr_publisher() {
        Binding::Bound(port) => {
            port.authorize(&publication)?;
            Some(port)
        }
        Binding::Private => None,
        Binding::Unavailable => {
            return Err(OrbitError::JobValidation(
                "PR publication capability unavailable".into(),
            ));
        }
    };
    Ok(move || match publisher {
        Some(port) => port.publish(publication),
        None => {
            let (operation, input) = publication.into_operation();
            host.run_private_vcs_operation(operation, input)
        }
    })
}

/// Select before writing the merge intent. Only an explicitly private host
/// may route a merge through the legacy dispatcher. The sender takes the
/// clearance with the request, so the hold is asked after the intent is written.
pub(in crate::executor::automation::vcs) fn merger<H: HostEnvironment + ?Sized>(
    host: &H,
) -> Result<impl FnOnce(Value, MergeClearance) -> Result<Value, OrbitError> + '_, OrbitError> {
    let merger = match host.pr_merger() {
        Binding::Bound(port) => {
            port.authorize()?;
            Some(port)
        }
        Binding::Private => None,
        Binding::Unavailable => {
            return Err(OrbitError::JobValidation(
                "PR merge requires an owner merger".into(),
            ));
        }
    };
    Ok(move |request, _clearance| match merger {
        Some(port) => port.merge(MergeRequest(request)),
        None => host.run_private_vcs_operation(operations::PR_MERGE, request),
    })
}

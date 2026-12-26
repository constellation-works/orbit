//! Execution of an admitted run through the application-owned engine port.

mod port;
mod target;

pub(crate) use port::{AdmittedInvocation, ExecutionPort};
pub(in crate::app::run) use target::ExecutionTarget;

//! Application consent validation, host authority and constrained call admission.

mod admission;
mod authority;
mod invocation;
mod validation;

pub use invocation::{finish_application_dispatch, take_application_audit};

/// Relative path to the host-owned application consent witnesses.
pub(crate) const APPLICATION_CONSENT_PATH: &str = "state/application-consents";

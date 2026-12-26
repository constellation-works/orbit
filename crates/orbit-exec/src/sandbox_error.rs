//! Reporting a refusal of the `cw-sandbox` crate as an Orbit error.

use cw_sandbox::Error;
use orbit_common::OrbitError;
use std::error::Error as _;

/// The Orbit error for a confinement that could not be compiled or applied.
///
/// The crate's own sentence leaves the operating-system cause on `source`;
/// Orbit's errors are text, so it is written behind that sentence here.
pub(crate) fn sandbox_error(error: Error) -> OrbitError {
    let message = message(&error);
    match error {
        Error::Io { .. } => OrbitError::Io(message),
        Error::Kernel { .. }
        | Error::AddRule { .. }
        | Error::Unsupported { .. }
        | Error::UnconfinedWrite { .. } => OrbitError::PolicyDenied(message),
        Error::Escaped { .. } => OrbitError::Execution(message),
        _ => OrbitError::InvalidInput(message),
    }
}

/// [`sandbox_error`] for expanding rules, where a directory that cannot be
/// read fails the run and is not reported as a store or file error.
pub(crate) fn expansion_error(error: Error) -> OrbitError {
    match error {
        Error::Io { .. } => OrbitError::Execution(message(&error)),
        other => sandbox_error(other),
    }
}

fn message(error: &Error) -> String {
    match error.source() {
        Some(source) => format!("{error}: {source}"),
        None => error.to_string(),
    }
}

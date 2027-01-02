//! Reporting a refusal of the `cw-sandbox` crate as an Orbit error.

use cw_sandbox::Error;
use orbit_common::OrbitError;
use std::error::Error as _;

/// The Orbit error for a confinement that could not be compiled or applied.
///
/// The crate's own sentence leaves the operating-system cause on `source`;
/// Orbit's errors are text, so it is written behind that sentence here. Every
/// variant is named: a new one in a later version must be placed by hand.
pub(crate) fn sandbox_error(error: Error) -> OrbitError {
    let message = message(&error);
    match error {
        Error::Io { .. } => OrbitError::Io(message),
        Error::Kernel { .. }
        | Error::AddRule { .. }
        | Error::Unsupported { .. }
        | Error::UnconfinedWrite { .. }
        | Error::NotLinux { .. } => OrbitError::PolicyDenied(message),
        Error::Escaped { .. } | Error::Unexpanded { .. } => OrbitError::Execution(message),
        Error::Glob { .. }
        | Error::NoAncestor { .. }
        | Error::Unresolved { .. }
        | Error::Nul { .. }
        | Error::Relative { .. }
        | Error::Link { .. }
        | Error::NotDirectory { .. }
        | Error::Moved { .. }
        | Error::Parent { .. }
        | Error::SocketPath { .. }
        | Error::Anchor { .. }
        | Error::Limits { .. }
        | Error::Scope { .. }
        | Error::NotText { .. }
        | Error::Wrapper { .. }
        | Error::Untrusted { .. }
        | Error::HostRoot { .. }
        | Error::Deny { .. }
        | Error::NoMount { .. }
        | Error::Mask { .. }
        | Error::Git { .. }
        | Error::Descriptor { .. }
        | Error::NoBind { .. }
        | Error::Changed { .. }
        | Error::WritePath { .. }
        | Error::RenderOnly => OrbitError::InvalidInput(message),
    }
}

/// The refusal of a confinement that exists only on Unix. The caller returns
/// it before it starts anything.
#[cfg(not(unix))]
pub(crate) fn unsupported_platform(confinement: &str) -> OrbitError {
    OrbitError::PolicyDenied(format!(
        "{confinement} confinement is not available on {}; the program was not started",
        std::env::consts::OS
    ))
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

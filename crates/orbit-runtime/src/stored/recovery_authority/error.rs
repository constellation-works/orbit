//! Error context for authority filesystem operations.

use orbit_common::OrbitError;
use std::path::Path;

pub(super) fn path_error(action: &str, path: &Path, error: std::io::Error) -> OrbitError {
    OrbitError::Execution(format!("{action} `{}`: {error}", path.display()))
}

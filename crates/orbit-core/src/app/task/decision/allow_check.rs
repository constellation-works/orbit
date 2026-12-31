//! `orbit act show` and `orbit act check`: read-only inspection of the host's
//! effective `[acts]` settings and admitted `[[acts.allow]]` entries from its
//! global configuration (operator acts §5.1). Neither changes anything.

use orbit_common::OrbitError;
use orbit_config::{ActAllowCheck, ActsPolicy};
use std::path::Path;

use super::approval::{host_acts, host_acts_policy};
use crate::runtime::Base;

/// The effective `[acts]` settings and every admitted `[[acts.allow]]` entry
/// on this host. It changes nothing.
pub(crate) fn show_acts_policy(rt: &Base) -> Result<ActsPolicy, OrbitError> {
    host_acts_policy(rt)
}

/// The entry `line`, run in `cwd`, would match on this host, or why it
/// matches none. `cwd` must be absolute; it is compared as the physical path
/// an act's raise records, so a directory that exists has its symlinks
/// resolved first.
pub(crate) fn check_allowed_line(
    rt: &Base,
    line: &str,
    cwd: &Path,
) -> Result<ActAllowCheck, OrbitError> {
    if !cwd.is_absolute() {
        return Err(OrbitError::InvalidInput(format!(
            "`cwd` must be an absolute path; got '{}'",
            cwd.display()
        )));
    }
    let acts = host_acts(rt)?;
    let physical = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    Ok(acts.allow.check(line, &physical))
}

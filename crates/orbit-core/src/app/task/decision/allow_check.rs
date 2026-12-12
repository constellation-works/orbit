//! `orbit act check`: the `[[acts.allow]]` entry a command line would match
//! in a directory, read from the host's global configuration (operator acts
//! §5.1). It changes nothing.

use orbit_common::OrbitError;
use orbit_config::ActAllowCheck;
use std::path::Path;

use super::approval::host_acts;
use crate::runtime::Base;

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

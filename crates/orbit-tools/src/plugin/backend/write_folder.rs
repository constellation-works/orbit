//! The write folders of one backend start.

use super::*;

/// One granted write folder: the path the grant names, and the folder it led
/// to when it was checked. Every check reads that one result and the sandbox
/// rule is written from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriteFolder {
    pub(crate) requested: PathBuf,
    /// For a folder that did not exist yet, its existing ancestors resolved
    /// and the missing names behind them.
    pub(crate) granted: PathBuf,
}

impl WriteFolder {
    /// Refuse the start when the path leads somewhere else than when it was
    /// checked.
    pub(super) fn refuse_moved(&self) -> Result<(), OrbitError> {
        let now = physical_with_missing_tail(&self.requested);
        if now == self.granted {
            return Ok(());
        }
        Err(moved("write", &self.requested, &now, &self.granted))
    }
}

/// `requested` led to `granted` when it was checked, and leads to `now`.
pub(super) fn moved(kind: &str, requested: &Path, now: &Path, granted: &Path) -> OrbitError {
    OrbitError::PolicyDenied(format!(
        "spec.permissions.fs.{kind}: `{}` now resolves to `{}` rather than the granted `{}`; the \
         plugin was not started. Start it again to have the new path checked",
        requested.display(),
        now.display(),
        granted.display()
    ))
}

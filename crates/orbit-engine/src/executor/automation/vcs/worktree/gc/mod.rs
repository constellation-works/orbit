mod classify;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod held;
// Native Linux and macOS collection uses held no-follow directories.
// Other platforms retain configured host output.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod host_targets;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod host_targets {
    use orbit_types::workflow::JobRun;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use super::sweep::{WorktreeGcOptions, WorktreeGcReport};
    use crate::context::VcsEnvironment;

    pub(super) fn run_has_host_target(
        _process_env: &dyn VcsEnvironment,
        _repo_root: &Path,
        _run: &JobRun,
    ) -> bool {
        false
    }

    pub(super) fn collect_host_targets(
        _process_env: &dyn VcsEnvironment,
        _repo_root: &Path,
        _run_paths: &[(&JobRun, Vec<PathBuf>)],
        _options: &WorktreeGcOptions,
        _removed_worktrees: &BTreeSet<PathBuf>,
    ) -> Vec<WorktreeGcReport> {
        Vec::new()
    }
}

mod leftovers;
mod parked;
mod paths;
mod reclaim;
mod rescue;
mod sweep;
mod workers;

pub use paths::run_worktree_paths;
pub use reclaim::run_worktree_has_reclaim_output;
pub use sweep::{WorktreeGcOptions, WorktreeGcResult, collect_worktrees};

#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    feature = "test-support"
))]
pub use host_targets::with_host_target_removal_hook;

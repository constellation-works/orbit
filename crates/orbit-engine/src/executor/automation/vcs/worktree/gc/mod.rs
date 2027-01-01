mod autostash;
mod classify;
mod collector;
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

    pub(in crate::executor::automation::vcs) trait HostOutput:
        Sync
    {
    }

    pub(super) fn run_has_host_target(
        _process_env: &dyn VcsEnvironment,
        _repo_root: &Path,
        _output: &dyn HostOutput,
        _run: &JobRun,
    ) -> bool {
        false
    }

    pub(super) fn collect_host_targets(
        _process_env: &dyn VcsEnvironment,
        _repo_root: &Path,
        _output: &dyn HostOutput,
        _run_paths: &[(&JobRun, Vec<PathBuf>)],
        _options: &WorktreeGcOptions,
        _removed_worktrees: &BTreeSet<PathBuf>,
    ) -> Vec<WorktreeGcReport> {
        Vec::new()
    }
}

mod leftovers;
mod missing_checkout;
mod parked;
mod paths;
mod rebase;
mod reclaim;
mod rescue;
mod state_file;
mod sweep;
mod workers;

pub(in crate::executor::automation::vcs) use collector::Collector;
pub(in crate::executor::automation::vcs) use host_targets::HostOutput;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::executor::automation::vcs) use host_targets::ScratchOwner;
pub use missing_checkout::prune_worktrees;
pub use paths::run_worktree_paths;
pub use sweep::{WorktreeGcOptions, WorktreeGcResult};

#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    feature = "test-support"
))]
pub use host_targets::with_host_target_removal_hook;
#[cfg(all(unix, feature = "test-support"))]
pub use state_file::{StateReadBoundary, with_state_read_hook};

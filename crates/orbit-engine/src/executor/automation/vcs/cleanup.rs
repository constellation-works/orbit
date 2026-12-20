//! Bind validation output to worktree collection. Only this adapter knows
//! how validation identifies a target and where it records scratch users.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod validation {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{VcsEnvironment, gc};
    use crate::executor::automation::vcs::baseline::recorded_base_runs;
    use crate::executor::automation::vcs::build_output::{
        HOST_VALIDATION_TARGETS_DIR, host_validation_source, host_validation_target_key,
    };
    use crate::executor::automation::vcs::scratch_target::{LEASE_LABEL, leased_target};

    pub(super) struct Output;

    impl gc::HostOutput for Output {
        fn directory(&self) -> &[&str] {
            &HOST_VALIDATION_TARGETS_DIR
        }

        // A replica may itself be a linked checkout. Its output is under
        // the primary checkout that owns the common Git directory.
        fn primary(&self, process_env: &dyn VcsEnvironment, repo_root: &Path) -> Option<PathBuf> {
            let checkout = fs::canonicalize(repo_root).ok()?;
            if fs::symlink_metadata(checkout.join(".git")).is_ok_and(|meta| meta.is_dir()) {
                return Some(checkout);
            }
            let (primary, _) = host_validation_source(process_env, &checkout).ok()?;
            fs::canonicalize(primary).ok()
        }

        fn key(&self, source: &Path) -> String {
            host_validation_target_key(source)
        }

        fn recorded(
            &self,
            process_env: &dyn VcsEnvironment,
            repo_root: &Path,
        ) -> BTreeMap<String, gc::ScratchOwner> {
            recorded_base_runs(process_env, repo_root)
                .into_iter()
                .filter_map(|run| {
                    let owner = gc::ScratchOwner::from_checkout(
                        "base-rerun",
                        &run.worktree,
                        run.lock,
                        "base run cache",
                    )?;
                    Some((self.key(&owner.source), owner))
                })
                .collect()
        }

        fn leased(&self, primary: &Path, key: &str) -> Option<gc::ScratchOwner> {
            leased_target(primary, key).map(|leased| gc::ScratchOwner {
                kind: leased.record.kind.label(),
                source: leased.record.source,
                lock: leased.lock,
                lock_label: LEASE_LABEL,
                record: Some(leased.record_path),
            })
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod validation {
    pub(super) struct Output;

    impl super::gc::HostOutput for Output {}
}

use orbit_common::OrbitError;
use orbit_types::workflow::JobRun;
use std::path::Path;

use super::worktree::gc::{self, WorktreeGcOptions, WorktreeGcResult};
use crate::context::{HostEnvironment, VcsEnvironment};

/// Inspect or reclaim worktrees and their attributed host validation output.
pub fn collect_worktrees<H: HostEnvironment + ?Sized>(
    repo_root: &Path,
    runs: &[JobRun],
    task_host: &H,
    options: &WorktreeGcOptions,
) -> Result<WorktreeGcResult, OrbitError> {
    collector(repo_root).collect(runs, task_host, options)
}

/// Whether any of this run's checkouts contains a declared output match or
/// has host validation output. Collection still applies all deletion gates.
pub fn run_worktree_has_reclaim_output(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    run: &JobRun,
    patterns: &[String],
) -> bool {
    collector(repo_root).inspect(process_env, run, patterns)
}

fn collector(repo_root: &Path) -> gc::Collector<'_> {
    gc::Collector {
        repo_root,
        output: &validation::Output,
    }
}

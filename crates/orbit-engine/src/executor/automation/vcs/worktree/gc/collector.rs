//! One repository's cleanup boundary. The supplied host output describes
//! ownership. The collector decides eligibility and performs removals.

use orbit_common::OrbitError;
use orbit_types::workflow::JobRun;
use std::path::Path;

use super::paths::run_worktree_paths;
use super::sweep::{self, WorktreeGcOptions, WorktreeGcResult};
use crate::context::{HostEnvironment, VcsEnvironment};
use crate::executor::automation::vcs::worktree::reclaim;

pub(in crate::executor::automation::vcs) struct Collector<'a> {
    pub(in crate::executor::automation::vcs) repo_root: &'a Path,
    pub(in crate::executor::automation::vcs) output: &'a dyn super::HostOutput,
}

impl Collector<'_> {
    /// Prefilter only. Collection still enforces registration, worker,
    /// containment and Git gates.
    pub(in crate::executor::automation::vcs) fn inspect(
        &self,
        process_env: &dyn VcsEnvironment,
        run: &JobRun,
        patterns: &[String],
    ) -> bool {
        run_worktree_paths(process_env, self.repo_root, run).is_ok_and(|paths| {
            paths
                .iter()
                .any(|path| reclaim::has_matches(path, patterns))
        }) || super::host_targets::run_has_host_target(
            process_env,
            self.repo_root,
            self.output,
            run,
        )
    }

    pub(in crate::executor::automation::vcs) fn collect<H: HostEnvironment + ?Sized>(
        &self,
        runs: &[JobRun],
        task_host: &H,
        options: &WorktreeGcOptions,
    ) -> Result<WorktreeGcResult, OrbitError> {
        sweep::collect(self.repo_root, self.output, runs, task_host, options)
    }
}

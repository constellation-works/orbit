use orbit_common::OrbitError;
use orbit_types::workflow::JobRun;
use orbit_types::workspace::DEFAULT_WORKTREE_RECLAIM_PATTERNS;
use std::path::Path;

use super::leftovers::worker_may_be_alive;
use super::sweep::{WorktreeGcOptions, WorktreeGcReport};
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::worktree::reclaim;

/// Reclaim only declared output, keeping committed and unmatched work.
pub(super) fn collect_build_output(
    process_env: &dyn VcsEnvironment,
    worktree: &Path,
    run: &JobRun,
    options: &WorktreeGcOptions,
    mut report: WorktreeGcReport,
) -> Result<WorktreeGcReport, OrbitError> {
    if worker_may_be_alive(run) {
        report.action = "skipped:worker_alive".to_string();
        return Ok(report);
    }
    report.reclaim = reclaim::collect(
        process_env,
        worktree,
        reclaim_patterns(options),
        options.delete,
    )?;
    report.bytes_reclaimed = report.reclaim.iter().map(|path| path.bytes_reclaimed).sum();
    report.action = if report
        .reclaim
        .iter()
        .any(|path| matches!(path.action.as_str(), "removed" | "would_remove"))
    {
        if options.delete {
            "reclaimed"
        } else {
            "would_reclaim"
        }
    } else {
        "skipped:no_reclaimable_paths"
    }
    .to_string();
    Ok(report)
}

pub(super) fn reclaim_patterns(options: &WorktreeGcOptions) -> &[String] {
    // The shared config-admission default for hosts without configuration.
    static DEFAULT: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
        DEFAULT_WORKTREE_RECLAIM_PATTERNS
            .iter()
            .map(|pattern| (*pattern).to_string())
            .collect()
    });
    options.reclaim_patterns.as_deref().unwrap_or(&DEFAULT)
}

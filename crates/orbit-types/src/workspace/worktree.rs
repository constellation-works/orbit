//! Worktree housekeeping defaults shared by config admission and engine GC.
//!
//! Single source of truth for the default `worktree.reclaim` table
//! (STD-02 R24): config admission, engine run defaults and engine GC
//! fall back to this table when a host carries no explicit configuration.

/// Default `worktree.reclaim` patterns: Cargo output, and the build
/// directories and base checkouts agents leave under run scratch
/// [ORB-15613].
pub const DEFAULT_WORKTREE_RECLAIM_PATTERNS: &[&str] =
    &["target", ".orbit/tmp/*-target", ".orbit/tmp/base-wt"];

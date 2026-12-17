//! The managed worktree a resident cycle's agent launches in.
//!
//! The cycle is a reviewer-profile activity that acts through Orbit tools,
//! never through files, so it used to launch in the registered checkout.
//! On Linux that direct launch cannot enforce a non-subtree `denyModify`
//! such as `**/.env`: Bubblewrap can only mount the matches that exist at
//! spawn, and a post-run guard is what catches a match created afterwards.
//! The sandbox only carries that guard for a managed worktree, so a direct
//! resident launch was refused before the agent ran [ORB-24301].
//!
//! `resident_observe` therefore creates a detached worktree of the
//! workspace integration base under `.orbit/state/worktrees/resident-<run_id>` — the
//! root sandbox resolution already recognizes as a managed worktree — and
//! the brief names it as the cycle's `workspace_path`. The checkout uses
//! Git's parallel checkout workers: on a representative checkout that is
//! most of observe's cost, and the files written are identical.
//! `resident_finalize` removes it when Git accepts the removal. For an
//! unlocked registered worktree it first clears the contents in parallel
//! (Git's own deletion walks the tree serially) and then lets
//! `git worktree remove --force` unregister and remove the directory, so
//! Git remains the arbiter of the removal. A locked worktree is never
//! cleared first: it goes straight to Git, whose refusal stays in place
//! and is reported. A directory that is not a registered worktree is removed only
//! when this run's owner record proves the run created it [ORB-24317]; the
//! directory name is not that proof. Nothing the agent writes in the
//! worktree is committed or delivered.

mod lifecycle;
mod ownership;
mod porcelain;

pub(crate) use lifecycle::{create_resident_cycle_worktree, discard_resident_cycle_worktree};

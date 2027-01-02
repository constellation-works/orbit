//! Bounded continuation of an implementer that declared its authorized work
//! unfinished [ORB-21837].
//!
//! An activity that declares `incomplete_continuation` may get a fresh
//! provider invocation in the same worktree when its invocation ended with
//! the typed `implementation_incomplete` signal (see
//! `orbit_agent::IncompleteContinuationRequest`) and nothing else failed.
//! Each continuation re-runs the ordinary per-invocation dispatch: the same
//! crew, tool grant, sandbox, worktree boundary and task authority. Its wall
//! clock is the unspent part of the activity's budget, never more. Orbit
//! commits nothing here, and the step succeeds only when a continuation
//! itself completes; a refused or exhausted continuation returns the latest
//! declared failure with the original one attached, and the worktree keeps
//! the candidate.
//!
//! `max_rounds` bounds rounds that make no progress. A round that left
//! strictly fewer `remaining_work` items than the request before it, or added
//! or modified a task artifact since the prior round, earns a further round,
//! up to `PROGRESS_ROUND_CEILING` rounds in all when `max_rounds` is
//! smaller; a policy of six or more stops at its own `max_rounds` as
//! `rounds_exhausted` even while the chain keeps progressing.

mod clock;
mod run;

pub(super) use run::REQUEST_OUTPUT_KEY;
pub(crate) use run::run_cli_backend_for_step;

#[cfg(feature = "test-support")]
pub use clock::with_cli_continuation_clock;

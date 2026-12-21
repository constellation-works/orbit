//! Telling a red base and a network flake apart from a candidate's own
//! failure [ORB-14258].
//!
//! The integration branch has no merge gates, so a required command can be
//! red on the very base every candidate starts from, and a check that calls
//! out to the network can fail for a reason no commit controls. Neither says
//! anything about the candidate. Both validation steps therefore run each
//! required command through `Command::run_validation_command`, which reruns a
//! network-inconclusive failure (curl status `000`, DNS, a TLS timeout) up to
//! two times with backoff, and judge a failure that survives
//! through [`compare_candidate_with_base`]:
//!
//! - the command is rerun on the candidate's synchronized base in a clean,
//!   detached worktree of that commit (a conclusive comparable full cache
//!   is reused first; otherwise identified non-timeout test failures replay
//!   alone with executed-identity proof), under the managed worktree root and
//!   never inside the Git common directory, whose Linux protection scan
//!   refuses the symlinks a checkout can hold;
//! - the base result is cached in the repository's Git common directory per
//!   `(base, command)` behind an exclusive file lock, so concurrent
//!   candidates on one host share a single base run. That lock's file also
//!   records the run's scratch checkout, so worktree GC can reclaim the
//!   checkout's host validation target while holding it;
//! - a comparable completed base failure with the same exit status and
//!   every candidate failure identity (or equal diagnostic fingerprints when
//!   neither run names identities) makes the
//!   failure typed `[baseline_red]`: no recovery repairs it, and the
//!   task is held until the base moves to a commit where the command passes
//!   ([`baseline_hold_status`]);
//! - unless every failure the candidate names is a test that also fails on
//!   the base ([`compare::known_red`]) [ORB-15375]: the candidate introduced none of
//!   them, so it is not held, and the step records the known-red tests and
//!   proceeds. Review settlement applies the same rule to a reviewer's
//!   red-base claim [ORB-15546];
//! - unmatched diagnostics, candidate-specific identities and timeouts cannot
//!   establish reproduction: both logs remain evidence for candidate repair;
//! - a comparable passing base allows one bounded candidate replay of only
//!   the failed tests ([`super::flaky`]); tests passing that isolated replay
//!   are recorded as flaky, and failures that remain are rejected as before.
//!
//! A base run that cannot be set up, or whose own result is a missing tool or
//! a network failure, is inconclusive and also leaves the failure the
//! candidate's. A base stopped by the output capture limit or by a signal is
//! never cached as a conclusive result and reports an infrastructure failure with the validation
//! environment marker, rather than attributing a verdict to either revision.
//! Owner claim settlement retains its inconclusive attempted runs separately,
//! so retries converge without restarting a deadline-cut build. These records
//! never establish known red and ordinary base comparisons ignore them.
//!
//! A command that selects what to test from the candidate's diff
//! (`make ci-test-affected`) selects nothing on the base itself, where that
//! diff is empty [ORB-15131]. When the candidate run reported its selection
//! (see [`super::command`]), the base run is handed that selection,
//! which also enters the cache key. A base result that ran another selection,
//! reported none, or passed without executing a counted test is *not
//! comparable* ([`compare::not_comparable`]): it neither makes the failure
//! `baseline_red` nor refutes a reviewer's claim, and never lifts a hold that
//! recorded the selection.
//!
//! A reviewer's red-base claim is checked through the same machinery in
//! [`claim`], which may hand a base run only the candidate's
//! failing tests ([`selection::FAILING_TESTS_KEY`]) [ORB-15328].

mod cache;
mod claim;
mod compare;
mod hold;
mod selection;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::executor::automation::vcs) use cache::recorded_base_runs;
pub use claim::{
    BaseFailureCheck, BaseFailureVerdict, BaseReplay, ClaimedKnownRed, KnownRedUnconfirmed,
    ReplayBudget, verify_base_failure, verify_claimed_known_red, verify_claimed_known_red_base,
};
pub(super) use compare::{
    BaselineCheck, baseline_red_failure, candidate_failure, compare_candidate_with_base,
};
pub use hold::{BaselineHoldStatus, baseline_hold_status, recorded_baseline_hold_status};
pub(super) use selection::failing_tests_selection;

#[cfg(test)]
mod tests;

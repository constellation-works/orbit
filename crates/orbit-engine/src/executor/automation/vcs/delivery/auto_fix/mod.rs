//! `orbit run auto --auto-fix`: the completion watcher's repair hand-off.
//!
//! `--auto-fix` authorizes repair, never merging. Completion keeps watching
//! the pull request it already watches and reads its merge state the same
//! way; only a `BLOCKED` state is read more finely here:
//!
//! - a required review, an unavailable review decision or an unreadable
//!   check rollup is an administrative blocker: the watcher stops and no
//!   agent runs;
//! - a conclusive required check still running waits, within the ordinary
//!   wait budget;
//! - failed checks are filtered to the ones branch
//!   protection requires on that head (an optional failure alone leaves the
//!   state `UNSTABLE`, which is mergeable, and beside a `BLOCKED` state it is
//!   not the blocker); none required, or an unreadable answer, stops. The
//!   required failures' jobs and logs are read on the exact head the rollup
//!   reports ([`head_check_evidence`]); a check no job answers, or an
//!   unreadable job or log, stops without an agent. A runner or network
//!   failure holds without an agent. A required check whose unsuccessful
//!   jobs only concluded `cancelled` or `timed_out` is rerun once before
//!   any repair, even when that log cannot be read. A failure job whose
//!   log is only a `ci-await` of those conclusions, or only a `ci-await`
//!   timeout, is in that same one-rerun set. An exhausted rerun names
//!   those jobs and admits no agent. A
//!   failed job's log read the provider throttled (an authenticated rate
//!   limit) instead waits, read-only and recorded, for the provider's reset
//!   or a bounded backoff, never past the completion deadline
//!   ([`defer_throttled_read`]) [ORB-20178]. A
//!   required check run outside a workflow (a provider app's aggregate) is
//!   repaired only from its authenticated source failure annotations, which
//!   are retained with the task before the repair is admitted [ORB-16185].
//!   Before repair admission, current-base push jobs decide whether to refresh
//!   a stale PR without an agent attempt or hold a matching known-red failure.
//!   The latest push run of each workflow on that exact tip supplies the jobs;
//!   historical fork-point logs are unnecessary for a green-tip refresh.
//!   A base commit whose CI skipped the job, or lists no such job, says
//!   nothing about it, so that read moves back along the base branch's
//!   first-parent history to the newest commit whose same job ran to success
//!   or failure. The inherited-base hold also waits while the moved tip
//!   cannot prove the failure fixed (its same job pending, skipped, missing
//!   or unreadable), and a head an earlier poll recorded as inherited keeps
//!   that hold through a read it cannot repeat. Other failures retain the
//!   ordinary repair path. Once the current base proves the held checks
//!   green, a guarded base merge refreshes the PR; a conflict takes the
//!   ordinary conflict repair path. Repeated holds are recorded per base head.
//!   A recorded hold keeps the failures it was recorded for, so it stands
//!   until the base passes them, even when a later read of the same red tip
//!   would not match them again [ORB-45275].
//!   A failure that cites no file the candidate changed can be the same one
//!   other pull requests have: while another pull request's admitted repair
//!   was handed the same diagnostic on the same base, this head records a
//!   typed hold and waits for it without spending an attempt. The head is
//!   refreshed onto the base once that repair landed; when it ended without
//!   landing, one waiting pull request repairs the failure [ORB-45275].
//!
//! An optional-only failure first passes the narrowly evidenced prerequisite
//! recovery in `infrastructure`: one durable rerun, no crew or source repair.
//!
//! A `DIRTY` pull request takes the existing conflict path (pinned rebase,
//! `pr_conflict_recovery`, lease-checked push, or a re-review round for a
//! reviewed head). Without `--complete`, the conflict attempt this run
//! recorded on that head ([`admitted_conflict_repair`]) is what lets the
//! recovery leaf resolve the rebase.
//!
//! Every repair is admitted by the host first ([`admit`]): the run's crew is
//! drawn once from `workflow.purpose_crews.auto_fix` (the low complexity
//! pool while that purpose is unset) and the pull request's
//! durable ledger dedupes the head and blocker and bounds the attempts. A
//! check repair is then handed to the step's repair activity as a failure
//! led by [`orbit_types::workflow::PR_AUTO_FIX_CHECK_REPAIR_MARKER`]; the executor routes it to the
//! job's `step_failure_recovery`, commits the repair and reruns completion.
//! That rerun finds the repair on the branch ([`publish_local_repair`]),
//! runs the workspace's required validation on it, and publishes it on the
//! pull request (or, for a reviewed head, hands it to the re-review round)
//! before it watches the new head. An admitted check repair also records the
//! failed workflow checks it was handed, with their normalized signatures, as
//! a `pr_auto_fix_head_failure` entry on every watched task: a repair that
//! does not fix the head holds the run, and only this record tells admission
//! which failure the task, still in `review`, waits on. The published head is recorded in the
//! ledger, so a later round or a resume pins the head this run published.
//! A repair that makes no edit and writes no scope record judged the
//! failure not caused by the candidate: nothing is committed, the no-edit
//! outcome is recorded against its already-spent attempt, and the watcher
//! reruns the failed required checks once on the unchanged head through
//! the shared CI rerun budget. Only a rerun that fails again stops, unless
//! the failure is base-inherited: red at the head's fork point, passing on a
//! newer base commit, and citing no file the candidate changed. Then the
//! completion reserves the pull request's one base update and refreshes the
//! head to the base tip through the host's refresh operation, once and only
//! conflict-free ([`refresh_inherited_failure`], [ORB-26860]); a conflict or
//! any other refusal holds with its reason.
//!
//! [`head_check_evidence`]: super::super::checks::head_check_evidence

mod admission;
mod checks;
mod inherited_refresh;
mod ledger;
mod publication;
mod published_head;
mod read_deferral;
mod red_base;
mod verdict;

pub(super) use admission::{AutoFix, admit};
pub(super) use checks::{
    AutoFixPull, CheckRepair, CiRerunRecovery, failed_no_edit_rerun, recover_ci_rerun,
    repair_failed_checks, resolve_base,
};
pub(super) use inherited_refresh::{InheritedRefresh, refresh_inherited_failure};
pub(super) use ledger::{
    attach_evidence, record_base_path, record_base_red, record_landed_repair,
    record_published_repair, reserve_base_refresh,
};
pub(super) use publication::{LocalRepair, publish_local_repair};
pub(super) use published_head::adopt_published_repairs;
pub(crate) use published_head::{
    AUTHENTICATED_PUBLISHED_HEAD_SHA, admitted_conflict_repair, apply_authenticated_published_head,
    provider_authenticated_published_head, recovery_published_head,
};
pub(super) use read_deferral::{defer_throttled_read, owed_read_wait};
pub(super) use red_base::{RedBaseWaitError, RequiredCheckGap, base_tip_checks, red_base_wait};
pub(super) use verdict::{
    BlockedStopReason, BlockedVerdict, blocked_verdict, check_repair_handoff, hold_auto_fix_stop,
    stopped, stopped_by,
};

#[cfg(test)]
mod tests;

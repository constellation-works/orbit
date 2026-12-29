//! Completion-authorized PR delivery [ORB-11187].
//!
//! `pr_promote` ends a PR-mode run at `review`. When the operator granted this
//! invocation completion authority (`--complete`), this step carries the same
//! PR the rest of the pipeline opened the rest of the way: it drives the merge
//! through GitHub's own gates, verifies the merge actually happened, and only
//! then runs the guarded `review -> done` transition.
//!
//! The invariant this module exists to hold is that *merged* is established by
//! reading GitHub's merged state back, never inferred from having asked. In
//! particular, enabling auto-merge is not terminal success: the poll continues
//! until the PR reports `MERGED`, or the wait budget expires and completion
//! returns the typed `CompletionBudgetExpired` hold. That hold reports only the
//! last PR state the wait observed, which was not merged, and the task stays in
//! `review`. The PR may have merged since, through auto-merge (which the hold
//! does not cancel) or another actor. A provider read or subprocess timeout
//! remains a failure.
//!
//! Branch protection is respected by construction. The merge request is an
//! ordinary synchronous provider merge (never deferred `--auto`); no
//! administrative bypass is reachable. A `BLOCKED` PR with checks still running
//! and no outstanding review is polled within the wait budget; failed checks,
//! required reviews, and unreadable check results refuse completion.
//!
//! A `DIRTY` PR is narrower than those policy refusals. With the pipeline's
//! retained `completion: done`, published-head, branch, and base checkpoints,
//! completion reuses the ordinary pinned `git_rebase` and lease-checked push
//! boundaries. Only a rebase that proves unmerged index entries can reach the
//! existing bounded conflict-recovery leaf. A review-only `--auto-fix` run
//! (`auto_fix: true` without `completion: done`) takes the same path; the
//! leaf then admits only the conflict repair the watcher recorded in the
//! auto-fix ledger for this run and head, and the run still only watches
//! [ORB-35410]. The retry after that recovery
//! re-pins to the base it fetches; when the base advanced past the certified
//! recovery meanwhile, `git_rebase` chases it within a bound instead of
//! refusing the recovered head [ORB-14393].
//!
//! [ORB-11982] tightens what "merged" is allowed to mean. The same checkpoints
//! also pin *which* pull request this run may deliver. A repointed PR, an
//! unauthorized head or a reported merge without a merge commit all refuse
//! completion. An Orbit-audited refresh can advance the pin when the exact
//! first-parent history proves the published head gained only clean base
//! merges. See [`super::delivery`].
//!
//! [ORB-13890] A `DIRTY` PR whose head a before-PR review certified cannot be
//! merged as rebased, unreviewed content. With `re_review_on_conflict` and the
//! same checkpoints, completion rebases the branch locally through the same
//! pinned `git_rebase` (a real conflict still reaches conflict recovery),
//! publishes nothing, and returns `re_review_required` with the rebase
//! checkpoint; the pipeline then reviews, republishes and completes the new
//! head. Without the flag it stays `review_gate_stale`; the pipeline sets it
//! on every completion round but its last, so a base that keeps moving under
//! re-review ends in review rather than in an unbounded loop [ORB-14332].
//!
//! [ORB-14849] A before-landing review settles the published PR head
//! instead, after `pr_open`. Its `landing_reviewed_head_sha` then decides:
//! completion merges only that head, and when the reviewer's fix moved the
//! PR there, that head is the published one and the head it replaced the
//! previous one. The DIRTY rule above applies to it unchanged.
//!
//! [ORB-13444] Ungated completion is held to that same candidate. The
//! published head is checked before any merge request, and that SHA is what
//! the synchronous provider mutation requires. Pending work always waits for
//! the synchronous guarded merge instead of enabling auto-merge, which cannot
//! keep the head condition, consult REST classic branch protection, or confirm
//! the merge base [ORB-39484].
//!
//! [ORB-14205] GitHub refuses that synchronous mutation with "Base branch was
//! modified" (HTTP 405) when another merge lands on the base between its
//! mergeability check and the request. That refusal alone is retried: after
//! the ordinary poll wait, completion re-reads the PR, re-applies every pin
//! and gate above, re-resolves the merge policy, and asks again with the same
//! SHA. At most `BASE_MODIFIED_MERGE_ATTEMPTS` requests are made, within the
//! unchanged wait budget. The pre-merge base confirmation handles the earlier
//! form of that race the same way: when only the base tip advances (same base
//! branch name and same required-check policy), completion sends no merge,
//! waits one poll and re-reads the verdict against the new tip, making at most
//! `BASE_TIP_ADVANCE_REREAD_ATTEMPTS` (three) pre-merge base confirmations
//! (two rereads) within the completion deadline before holding as
//! `delivery_evidence_stale`. A retargeted base, a changed policy, an
//! unreported tip or a failed reread still refuses at once.
//!
//! The exact "Merge already in progress" HTTP 405 instead permits at most
//! three read-only observations, with ordinary poll waits and the original
//! deadline. It never resends the merge or enters repair; only the same strict
//! merged evidence as server-error reconciliation below completes delivery.
//! Its observation counter is independent of base-modification retries.
//!
//! A completed synchronous HTTP 500/502/503/504 server error with an exact
//! provider diagnostic, or a response that ends before it decodes (`unexpected
//! end of JSON input` [F2026-11-509]), may instead be an uncertain landing.
//! Completion makes one read-only status observation within the original
//! deadline, accepting only explicit MERGED evidence for the same pinned head,
//! branch, base, PR number and repository URL. Missing, contradictory or
//! unreadable evidence retains the original failure and durable mutation
//! intent. This path never retries a merge, runs repair, or attributes the
//! landing to the failed request.
//!
//! `auto_fix: true` (`orbit run auto --auto-fix`) authorizes repair of failed
//! required checks and merge conflicts on this pull request (see
//! [`super::auto_fix`]). Without `completion: done` beside it the step only
//! watches: it never requests a merge or completes a task, and ends once the
//! pull request is mergeable, leaving the task in review.

mod absent_check_runs;
mod audited_refresh;
mod base_advance_note;
mod base_refresh;
mod ci_rerun_hold;
mod conflict;
mod drive;
mod inherited_refresh;
mod merge_evidence;
mod merge_quota;
mod mutation;
mod observation;
mod poll;
mod reviewed;
mod run;

pub(crate) use mutation::{
    adapt_forge_observation_hold_for_source_repair, forge_observation_hold_message,
    source_repair_forge_observation_hold_message,
};
pub(in crate::executor::automation) use run::pr_complete;

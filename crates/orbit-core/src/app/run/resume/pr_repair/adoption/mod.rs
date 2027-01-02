//! Out-of-run auto-fix: an `--auto-fix` owner drain repairs an Orbit pull
//! request that no run is watching.
//!
//! A delivery leaf's completion step repairs a failed required check or a
//! merge conflict only while it runs. Once the leaf ends without completing
//! (a forge timeout, a final-recovery escalation or requeue, a dead worker),
//! its pull request can turn red or conflict with its base while nothing
//! watches it. Each pass of a drain started with `--auto-fix` therefore projects
//! task bindings from stopped delivery history without an age window, reads
//! only those tasks' current metadata, and checks each task's newest own leaf.
//! When that pull request is blocked, the pass hands the task back to the
//! leaf's completion step: a
//! checkpoint resume rewound to `pr_complete` (`plan_completion_repair_resume`)
//! with `auto_fix` granted. The watcher there admits the repair against the
//! pull request's attempt ledger, dispatches the `workflow.purpose_crews.auto_fix`
//! crew, which first takes the task's footprint locks, pushes to the same
//! branch and completes the existing pull request. The resume keeps the leaf's
//! own `completion` grant, so the repair itself never merges, and a leaf
//! that never held `--complete` still leaves the task in review.
//!
//! A task's pull request is repaired only when all of these hold:
//!
//! - its newest `task_pr_pipeline` run carries only that task, ended
//!   `failed`, `timeout` or `interrupted` (a dead worker), and is not a
//!   claimed execution. A leaf that succeeded without `--complete`, and so
//!   left its pull request in review with nothing to repair it [ORB-23003],
//!   qualifies too; a drain pass adopts it only while the pull request still
//!   carries the head the leaf published (or an Orbit-audited clean refresh
//!   of it), and otherwise reports `publication_identity_changed`. A leaf
//!   that merged or was cancelled is not resumed;
//! - the task is in `review`, or in `blocked` or `backlog` because that run's
//!   lineage blocked or requeued it (a delivery failure handoff, an
//!   interruption or a final-recovery escalation or requeue). An operator's
//!   block or move, and a `no-auto-approve` tag, are never overridden;
//! - nothing of the task is live: no run, and no unsettled claim;
//! - the drain holds the `--complete` grant the run was started with;
//! - the run's `pr_open` opened the pull request the task records, on an
//!   `orbit/<task>-` branch, and the forge reports it open on that branch,
//!   naming the task and authored by a delivery identity;
//! - it conflicts with its base or a required check failed on its head, and
//!   the pull request's attempt ledger would admit a repair of that head and
//!   blocker (three attempts per pull request). An attempt that published no
//!   new head, or whose head still fails, leaves that head repairable: the
//!   next run's watcher admits another attempt while the budget lasts;
//! - no earlier out-of-run auto-fix resumed delivery for that head and
//!   blocker without admitting an attempt, and fewer than the ledger's budget
//!   did for the pull request, so a resume that dies before it repairs cannot
//!   loop;
//! - checkpoint resume accepts the rewound run.
//!
//! A pass starts at most as many repairs as the drain has free slots after
//! adoption. A pull request found unblocked is not read again for
//! [`pass_types::CLEAN_RECHECK`]. A forge read failure defers the pass's remaining reads;
//! GitHub's `UNKNOWN` mergeability answer skips only that pull request.
//! Nothing here ends the drain: each refusal is reported in the step output,
//! with the repair attempts the pull request has spent and has left (or why
//! ledger evidence is unavailable when the task ledger cannot be read), and a
//! later pass reconsiders it.
//!
//! A leaf that ended `held` on a delivery refusal a fresh forge read can
//! clear (`delivery_check_evidence_inconclusive`,
//! `delivery_runner_or_network`,
//! `delivery_completion_budget_expired`, `delivery_evidence_stale`,
//! `delivery_requirements_unsatisfied`, `delivery_base_checks_pending`,
//! `delivery_forge_observation_unavailable`) is handed back too [ORB-23809],
//! under every other rule above except the blocker: completion reads the
//! forge again, and repairs only what its own watcher then finds.
//! `delivery_check_runs_absent` is handed back the same way once the published
//! head, or a head produced by an Orbit-audited clean base refresh of it,
//! has no blocker and either reports a pending or passed required check or
//! the forge positively confirms that no checks are required [ORB-24457].
//! Otherwise the pass lists the hold under its code and spends no hand-back
//! unless it admits a blocker repair. A held
//! leaf whose task a `completion.hold` rule keeps in review is not handed
//! back. Its pull request is repaired through the ledger when the forge
//! reports a blocker; otherwise the hand-back spends none of the ledger and
//! is bounded per held lineage by a backoff and a ceiling (`held`), after
//! which the pass reports the task under its hold code. An `auto_fix_stopped`
//! hold is handed back without backoff only when the published head matches
//! and has positive, complete green required-check evidence; the ceiling
//! still applies and completion performs the normal landing checks. A leaf
//! held on a stale required-checks answer (`delivery_check_evidence_inconclusive`
//! with the `auto_fix_stopped:` diagnostic) keeps that hand-back but only on
//! its published head or an Orbit-audited clean base refresh of it; any other
//! head is reported as `publication_identity_changed` without spending the
//! ledger [ORB-28519]. A leaf
//! held as `delivery_repair_dispatched` with `pr_auto_fix_check_repair:` when
//! `step_failure_recovery` ran without repairing or publishing is handed back
//! through the ledger while a blocker and budget remain (without held-leaf
//! backoff), or without backoff once the published head reports complete green
//! checks. Other holds keep their own documented next step.
//!
//! A head whose failed checks the task's history records as inherited from
//! a red base (`pr_auto_fix_base_red`, `ci_base_suspect`) takes the
//! [`inherited`] route [ORB-36562]: it waits (`base_red`) while the base is
//! red, spending no repair; once the base is green, a clean pull request is
//! refreshed onto the base tip through the audited delivery refresh, once
//! per head and base tip, and a conflicting one is repaired through the
//! ledger. An `in-progress` task whose newest delivery held before it
//! published is a candidate only on that route: the newest delivery that
//! opened the pull request stands in for the held successor
//! ([`scan::repair_leaf`]), and any other blocker is skipped as
//! `held_successor`. Resume never takes over the held successor's claim,
//! so a conflict it holds is skipped as `successor_bound`.
//!
//! A head held for another pull request's repair of the same failure
//! (`pr_auto_fix_shared_repair`) waits (`shared_repair`) while that repair's
//! run is live and spends nothing. Once it landed or ended the head is handed
//! back like any other: completion refreshes it onto the base that now holds
//! the repair, or repairs it.
//!
//! The dashboard's Fix PR action starts the same repair for one task through
//! [`crate::app::run::start_task_pr_auto_fix`] (`task_auto_fix`): the same
//! verdict, plan, start and history record, with no drain behind it.

mod base_wait;
mod inherited;
mod pass_types;
mod quota;
mod scan;
mod start;
mod verdict;

pub(super) use inherited::start_inherited_refresh;
pub(super) use pass_types::{PassReads, RepairAuthority, RepairObservation, Verdict};
pub(crate) use quota::recover_merge_quota_holds;
pub use scan::LiveOutOfRunAutoFix;
pub(super) use scan::{RepairLeaf, repair_leaf};
pub(crate) use scan::{live_out_of_run_auto_fixes, repair_out_of_run_pull_requests};
pub(super) use start::{plan_repair, start_repair};
pub(super) use verdict::{repair_verdict, skip_detail_with_budget};

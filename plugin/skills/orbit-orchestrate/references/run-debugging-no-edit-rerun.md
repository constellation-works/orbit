# Inspect recovery after a failed no-edit rerun

## Contents

- [A failed no-edit rerun: refresh before hold](#a-failed-no-edit-rerun-refresh-before-hold)

## A failed no-edit rerun: refresh before hold

An auto-fix check repair that made no edit gets one rerun of its failed checks
on the unchanged head. If that rerun fails again, completion decides once
whether the failure is inherited from the base.

**Refresh.** It applies only when all hold:

- Base-tip and fork-point lookups choose the newest success or failure for the same job
  along first-parent history.
- Each lookup reads at most eight commits where the job is not running, including its
  starting commit and a decisive result. At most seven silent commits can precede a
  decisive result; after eight silent commits, the search stops before another commit.
  Each lookup reads at most 20 commits total.
- A missing job or one ended cancelled, skipped or neutral is silent. A running job is
  passed without counting toward eight. A duplicate listing, a completed job without a
  verdict, unreadable history or listings, or exhausted bounds yields no result.
- Every failed required check has a decisive fork-point failure (not behind a newer
  running job). A fork-point result behind a newer running job is rejected. A fork-point
  success makes the check candidate-owned and skips refresh. An unavailable, undecided,
  ambiguous or unreadable fork-point result does not establish candidate ownership, and it
  does not satisfy the no-edit refresh requirement either: the run holds without
  refreshing or reserving a base update.
- A passing base result at the tip counts directly. An older passing result counts only
  when its commit contains every red commit recorded for this head.
- A passing result behind a still-running base job counts only as proof the base was
  repaired: its commit must contain every recorded red commit and the fork point's red
  commit when known, at least one of those red commits must be known, and the head must
  not already contain the green commit.
- A red result behind a still-running job is no evidence. A red base is inherited only
  when its diagnostic matches the failed PR check.
- No failed required check also fails the same way on the base.
- No failed required job's log cites a file the candidate changed.
- The base tip is not already in the head.

The run then reserves admission for the PR's base update in task history and
asks the host to merge the base tip into the head as one conflict-free merge
commit, never rebasing or force-pushing. Completion adopts the refreshed head
only after checking it carries base commits alone, and the forge reruns the
required checks on it. At most one refresh per head: a refreshed head that
fails again takes the ordinary check path and is never refreshed again.

**Evidence.** Inspect:

- `pr_base_update_reserved` in task history with
  `evidence.cause: "base_inherited_refresh"`, `trigger: "no_edit_rerun_failed"`,
  the `rerun_failure`, `fork_point`, `landed_base` and per-check `checks`.
  Written before the host call, it consumes the PR's one refresh admission.

  - A reservation whose head did not move does not prove a forge write was
    sent: the host can refuse before calling the forge writer (e.g. a closed
    PR), leaving no outgoing write and no `pr_refresh` row. The admission is
    still spent; do not resend the refresh for that head.
- `pr_refresh` audit rows: `requested`, then `updated`, `already_up_to_date`,
  `refused` or `failed`, naming the run as actor. An early host refusal can
  precede the `requested` row; its absence does not prove the reservation or
  admission unused.

**Pending automatic recovery: do not republish.** No operator action is needed
when either holds:

- The refresh row is `updated` and the run is still `running`: completion waits
  for required checks on the refreshed head within its normal completion budget.
- A throttled failed-job log read was recorded as `pr_auto_fix_read_deferred`:
  completion repolls after the forge's reset.

If the refreshed checks fail again, the ordinary check path takes over; if they
do not settle within the completion budget, the run holds as
`delivery_completion_budget_expired`.

**Confirmed hold: needs intervention.** The run is `held` with
`delivery_repair_dispatched`. Every refresh hold's reason contains
`the head is not refreshed to its base tip:` followed by the cause, so search
for that text; only the spent rerun holds before any refresh. By reason:

- *The rerun was already spent in CI history.* The refresh was never reached.
  Repair and publish a new head, then start a new delivery attempt.
- *Not base-inherited, or the base tip is already in the head.* The base does
  not fix this failure for this head. Repair the candidate, publish a new head,
  then start a new delivery attempt.
- *Conflicts with the base.* The reason names the conflicting paths; the head is
  unchanged. Inspect with read-only `git merge-tree`, resolve on the branch,
  revalidate, publish a new head, then start a new delivery attempt.
- *The host or forge refused the refresh.* A host-side refusal can precede the
  forge writer call, e.g. for a closed PR; then there may be no `requested`
  `pr_refresh` row and no outgoing write, though the reservation spent the
  admission.

  Inspect the live PR head SHA and the available task-history and `pr_refresh`
  evidence, fix what the refusal names, then decide whether a new head needs
  publishing before starting a new delivery attempt.
- *The refreshed head failed base-only verification.* The forge may already have
  moved the PR head, including when fetching or checking the new SHA failed; the
  engine does not roll back that update. Inspect the live PR head SHA and the
  available task-history and `pr_refresh` evidence before deciding what to
  publish, then start a new delivery attempt with the appropriate head.
- *A refresh was already reserved for this head, or the PR's base update is
  spent.* It is not sent again. Check the PR head and its `pr_refresh` rows, then
  publish a new head and start a new delivery attempt. The base-update budget is
  shared, so a later head may also get no refresh.
- *Missing pull-request fields, an unnamed origin, an unresolved base, or
  unreadable check evidence.* Fix the input the reason names, then start a new
  delivery attempt. Do not resume the held run.

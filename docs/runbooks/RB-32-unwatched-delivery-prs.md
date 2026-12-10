---
id: RB-32-unwatched-delivery-prs
type: runbook
summary: Adopt a delivery leaf that died after opening its pull request and repair a conflicting or red pull request no live run is watching.
reader: "an operator with an open delivery pull request whose run died, went red, or conflicted"
question: "how do I adopt a dead delivery leaf or repair an unwatched conflicting or red pull request?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: []
last_validated: 2026-12-09
---

# Recover an unwatched, conflicting, or red delivery pull request

Use this runbook when an owner-local delivery leaf died after opening its pull request, or when a pull request went red or conflicted after its run stopped. Start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run).

## A delivery leaf that died after opening its pull request

An owner-local delivery leaf (`task_pr_pipeline`) watches the pull request it
opened: `--complete` merges it, and `--auto-fix` repairs its failed required checks
and conflicts. If the leaf's worker dies after `pr_open` and the task already moved
to `review`, orphan reconciliation finalizes the run `interrupted`, or `held`
with `operator_stopped` when the host manager sent the terminating signal, and
the task waits in `review`. Nothing is watching the pull request at that point. A leaf that died
before promoting its task leaves the task `blocked` with a `workflow_run_interrupted`
history entry; the blocked-task recovery backstop ([final recovery pool](../config/07-crew-recovery.md#final-recovery-pool)) decides that one,
not the drain.

Each pass of a running owner drain (`orbit run auto`) adopts such a leaf before it
admits new work, including one held because the host manager stopped its worker.
It resumes that run from its checkpoints, as
`orbit job resume` would, so the resumed run continues landing review, completion
and auto-fix on the same pull request and head. The retry lineage carries the
run's repair ledger and authority. Completion still refuses a head the run did not
publish. A leaf is adopted only when all of these hold:

- its run ended within the last 24 hours. For an interrupted run, its last
  recorded activity also bounds this window when available, so a late orphan
  detection does not extend it. It did not stop at an upgrade boundary (the
  clock resumes those), and it is not a claimed execution;
- its worker is dead and no retry has resumed it yet;
- it is an original attempt, not itself a resume: a leaf that dies again after a
  drain or an operator resumed it is left for you to resume. The test reads the run
  records, so it holds even if the adoption's audit row was lost;
- its `pr_open` succeeded and that pull request is still open on the same branch;
- every task it carries is still in `review`, checked again just before the resume
  is submitted;
- the drain holds the `--complete` and `--auto-fix` grants the leaf was started
  with;
- checkpoint resume accepts it.

Adopted leaves take free drain slots. A stopped drain, or a pass held by host
resource pressure, adopts nothing. Each adoption, and each final refusal, is decided
once and recorded in the audit log as `pipeline.run.orphan_adoption`. The final
refusals are:

- `pull_request_not_open`
- `task_moved` (the task left `review` or no longer exists)
- `no_pull_request`
- `no_task`
- `claimed_execution`
- `resumed_attempt`
- `not_resumable` (checkpoint resume refused it)

To see why a leaf was left alone, read the drain's latest `adopt_orphans` step output
with `orbit run show <drain-run> --step adopt_orphans --json` (the `step_output`
field). Each completed pass replaces this checkpoint immediately, including
while the enclosing drain loop is still running. The following are not decisions; a later
pass considers the leaf again:

- `authority`: a missing grant;
- `store_unreadable`: an unreadable store;
- `forge_unreadable`: an unreadable forge. After the first failed read, a pass
  defers its remaining leaves without asking the forge again, so an unreachable
  GitHub delays admission by at most one read. In the separate out-of-run
  auto-fix scan, GitHub's `UNKNOWN` mergeability answer is a per-pull-request
  `mergeability_unknown` skip, so other repair candidates are still checked;
- `resume_unplannable`: a resume that could not be planned for a reason other than
  validation, including an activity catalog that does not load (a file caught
  mid-edit);
- `resume_failed`: a failed submission.

The step never ends the drain. When it cannot read its candidates or the drain's
slots, its output carries a `pass_error` and the pass goes on to admission.

When a leaf is not adopted, resume it yourself with `orbit job resume <leaf-run>`,
or requeue the task. When an operator moves the task back to `backlog`, any of its
pull requests that no live run is delivering are closed
([`[pr]` rules](../config/12-delivery.md#pr--pull-requests)). A claimed leaf on a follower is
never adopted this way: its claim's release keeps the candidate and pull request,
and the task's next claim continues them ([distributed drain](RB-38-claim-recovery.md#dead-leaves-and-their-pull-requests)).

## A conflicting or red pull request no run is watching

A delivery leaf's completion step repairs its pull request only while it runs.
When the leaf ends without completing (its completion deadline ran out, final
recovery escalated or requeued the task, its worker died after a resume), the
pull request can go red or conflict with its base while nothing watches it.

A drain started with `orbit run auto --auto-fix` repairs it. After adoption, each
pass takes every task in `review`, `blocked` or `backlog` that records a GitHub
pull request, however long ago its run ended and however many deliveries ran
since, looks at that task's newest `task_pr_pipeline` run and hands the task back
to that run's completion step when all of these hold. No window of recent runs
bounds the pass; a task whose newest run finished is left alone:

- the run carries only that task, ended `failed`, `timeout` or `interrupted`,
  and is not a claimed execution. A leaf that finished (a review-only handoff)
  or was cancelled is not resumed;
- the task is in `review`, or in `blocked` or `backlog` because that run's
  lineage put it there (a delivery failure handoff, an interruption, or a final
  recovery escalation or requeue);
- no run of the task is live and no claim of it is unsettled;
- the drain holds `--complete` when the run was started with it;
- the run opened the pull request the task records, on the task's `orbit/<task>-`
  branch, and the forge reports it open on that branch, naming the task and
  authored by a delivery identity (`pr.delivery_authors`, else the authenticated
  `gh` login);
- it conflicts with its base or a required check failed on its current head;
- the pull request's auto-fix ledger would admit a repair of that head and
  blocker, and no earlier hand-back covered them.

The hand-back is a checkpoint resume of the run, rewound to the first
`pr_complete` round after the last publication (`git_push`) the run checkpointed, with `auto_fix` and deferred footprint locks
granted and the repair recorded under `out_of_run_auto_fix` in its input. When a
reviewed head conflicted and a re-review republished it (`re_push`, `re_push_2`),
the rerun round is the one that completes that publication, so it pins the head
the pull request carries. The last round (`complete_reviewed_pr_2`) has no
re-review left, so a reviewed head that conflicts there ends `review_gate_stale`,
and a red one ends `auto_fix_stopped`; resume it as the operator, below. The
task returns to `review`. The watcher
admits the repair against the pull request's attempt ledger, and the
`workflow.purpose_crews.auto_fix` crew takes the task's footprint locks before it
edits, then pushes to the same branch. Completion then merges only when the run
holds `--complete`; a review-only run leaves the repaired pull request in
`review`. Each hand-back is recorded in task history as `pr_auto_fix_out_of_run`.
The per-head/blocker limit prevents concurrent repairs: while an attempt is
live, or its run's end cannot be confirmed, another run cannot repair that same
head and blocker. Once the run is confirmed ended without publishing a new
head, its admitted attempt still counts toward the PR's three-attempt budget,
but a later run may try the same head and blocker while budget remains.

**A held `auto_fix_stopped` task.** The stopped leaf is `held`, not failed, so
`orbit task update <id> --status backlog` refuses it (`is held, not a conclusively
stopped failed delivery`), and `orbit task requeue` without `--discard-candidate`
takes only a blocked task. When every delivery run of the task is held, that
refusal names the keeping route on the newest held run (a completion retry
before the run it retried): the `resume_delivery` command below.
`orbit run cancel` does not stop a held run: it emits both
`pipeline.run.cancel.requested` and `pipeline.run.cancel.completed` audit
records with the same `request_id`. The completion record reports
`outcome: already_terminal` and `observed_state: held`. The command returns
the successful `already_terminal` result and exits 0; the run remains held. It
cancels pending, running and retrying runs. As the operator,
resume it without a resident cycle:

```
orbit tool run orbit.task.recover --input \
  '{"action":"resume_delivery","id":"<task>","run_id":"<held run>","diagnosis":"<cause and remaining work>"}'
```

This starts a repair leaf on the kept candidate for a task in `review` or
`blocked`, and records you and your diagnosis in the repair reservation. It
counts against the pull request's three-attempt repair budget and, like any
source repair, needs the run to be conclusively stopped. A caller without the
operator override is refused with this command in the reason.

An out-of-run hand-back reserves its head and blocker until the resumed run
admits an attempt. If that run ends without admitting one, the same head and
blocker are not handed back again. This prevents a hand-back that never reaches
repair admission from looping; blocker hand-backs are also capped at three per
PR.

Repairs take free drain slots after adoption. A pass held by host resource
pressure starts none, and a pull request found unblocked is not read again for
five minutes. `orbit run readiness` lists live repairs and the latest pass's
skipped candidates under `out_of_run_auto_fix`. Skipped entries have
`state: "skipped"`, `reason`, `detail`, `pr_number`, `task_ids`, `source_run_id`,
`drain_run_id`, `drain_live` and `observed_at`. A `blocker` is present when the
pass verified a conflict or failed required checks; it is null for a refusal
before the forge read, such as an operator hold or no capacity. These entries
are a snapshot of the latest pass, not a fresh forge query. When no drain is live, readiness labels the most recent drain's snapshot
as ended. `orbit run show <run>` shows a live repair in the resumed run's input.

For the full persisted pass, including every skip and any `pass_error`, run
`orbit run show <drain-run> --step adopt_orphans --json` and read
`step_output.auto_fix.skipped`. Each entry names `task_id`, `pr_number`,
`source_run_id`, `blocker`, `reason` and `detail`. The reasons are:

- `no_capacity`: no free leaf slot remains after adoption and earlier repairs;
- `resource_throttled`: host resource pressure holds this pass;
- `operator_hold`: an operator blocked or requeued the task. Release it first;
- `opted_out`: the task is tagged `no-auto-approve`;
- `authority`: the run was started with `--complete` and the drain was not;
- `not_orbit_pull_request`: a branch, body or author that is not Orbit's;
- `pull_request_not_recorded`, `pull_request_not_open` or `no_pull_request`;
- `failure_handoff`: the run published its pull request through its failure
  handoff instead of `pr_open`, so the drain cannot resume it. When the
  published candidate is sound, run
  `orbit task requeue <task-id> --reason '<why this candidate can continue>'`;
- `no_blocker` and `checked_recently`: nothing to repair;
- `mergeability_unknown`: GitHub is still calculating this pull request's
  mergeability; other candidates in the pass are still checked;
- `already_repaired`, `already_started` or `budget_exhausted`: the ledger refused.
  Every refusal of a pull request that may need a repair ends with its repair
  attempts spent and remaining, says the budget is spent, or states that
  repair attempts are unavailable when the task ledger cannot be read. A repair
  that published no new head leaves its head repairable while attempts remain;
- `live_run` or `claimed_execution`: another run or machine owns the delivery;
- `not_resumable`: checkpoint resume refused the run, for example one that
  stopped before its completion step;
- `store_unreadable`, `forge_unreadable`, `resume_unplannable`, `resume_failed`
  and `task_moved`: a later pass tries again.
- `publication_identity_changed`: the pull request no longer matches the head
  the held run published in its newest completion round, including a re-review
  republication, or an Orbit-audited refresh of that head. Other replacement
  heads stay outside the held run's repair authority;
- `completion_held`: a `completion.hold` rule keeps the held task in review
  for a person;
- a delivery hold code, such as `delivery_check_evidence_inconclusive`: a held
  leaf is waiting out its backoff, or has been handed back 3 times on this head
  for this hold (the detail says which). The same code is also the reason while
  a `delivery_check_runs_absent` head still reports no required check run and
  the forge has not positively confirmed zero required checks on the base branch
  (including when policy requires checks or is missing or unreadable); that
  detail says the hand-back ceiling is not spent. Once spent, resolve it as the
  run-debugging delivery-refusal table describes.

**Held leaves.** A held leaf with typed code `delivery_head_changed` or
`delivery_repair_dispatched` and an `auto_fix_stopped:` diagnostic in its
message is handed back once the published or Orbit-refreshed head has no conflict, no pending,
unreported or failed required checks, readable classic and ruleset policy, and
every configured check reported on that head. It must have either at least one
passed required check or a
forge-confirmed zero-required-check base branch (neither classic branch
protection nor rulesets require status checks; missing or unreadable policy
stays skipped under `auto_fix_stopped`). Readiness
reports `checks_green_after_hold`.
Completion checks the current review, required checks and branch protection.
It accepts a refreshed head only when its exact first-parent history from
the publication matches Orbit's successful refresh audits and consists of
clean base merges. The green-check hand-back skips the held-leaf backoff and
still counts toward the hand-back ceiling.

A held leaf with typed code `delivery_repair_dispatched` whose `step_failure_recovery`
failed or admitted no retry before publishing (carrying `pr_auto_fix_check_repair:`
without `auto_fix_stopped:` or a post-recovery `pr_complete` wrapper) is likewise
observed by an `--auto-fix` drain pass (and **Fix PR**) without waiting for the
held-leaf backoff: while a blocker remains it retries through the per-PR ledger
for its remaining attempts (or skips under `budget_exhausted`, `operator_hold`,
`opted_out`, or `completion_held` with its spent/remaining attempt count in
readiness), and once every required check the base branch configures reports
green on the published or Orbit-refreshed head with readable classic and ruleset policy (an
unreadable policy or a required check still unreported keeps it waiting), it
hands back to completion as `checks_green_after_hold`.

A task in `review` whose newest leaf ended `held` with its pull
request open is handed back the same way when the hold is one a fresh forge
read can clear: `delivery_check_evidence_inconclusive`,
`delivery_completion_budget_expired`, `delivery_evidence_stale`,
`delivery_requirements_unsatisfied`, `delivery_base_checks_pending`,
`delivery_forge_observation_unavailable`, or `delivery_check_runs_absent`
once the published or Orbit-refreshed head reports a pending or passed required check or the forge
positively confirms the base branch configures no required status checks. Until
that check exists or zero required checks are confirmed — missing or unreadable
policy is never treated as zero required checks — the pass lists
`delivery_check_runs_absent` under that code and spends no hand-back. Completion
reruns with a fresh budget
and repairs only what its own watcher then finds. A conflict or failed
required check on the pull request goes through the ledger above; otherwise
the hand-back spends no repair budget, and the record, started entry and
resumed run's `out_of_run_auto_fix` input carry `hold_code` with a null
`blocker`. A drain pass hands a held leaf back no earlier than 5 minutes after
it held, doubled for each earlier hand-back of that pull request for that code,
and at most 3 times per pull request, head and code. Other holds, such as
`delivery_head_changed` or `delivery_repair_dispatched` without an
`auto_fix_stopped:` or unrepaired `pr_auto_fix_check_repair:` diagnostic, `delivery_pr_draft`,
`delivery_landing_repair_requeue` or `base_chase_exhausted`, keep their own next
step; the pass does not list them.

A task in `review` whose newest leaf succeeded without `--complete` is handed
back the same way, so a pull request that goes red or conflicting after its
run ended is repaired without an operator. The drain adopts it only while the
pull request still carries the head that leaf published (or an Orbit-audited
clean refresh of it); a head that moved on is listed as
`publication_identity_changed` and left alone.

A write-free pass reports `hold_reason: "write_free"` and does not scan or
persist candidates. A stopped drain or a host shutdown hold also starts no
scan. A drain without `--auto-fix` never repairs out of run and reports
`hold_reason: "auto_fix_not_granted"` under `auto_fix`. To repair one
task's pull request without starting a drain, use **Fix PR** in the dashboard
(below). Otherwise repair the pull request yourself, or requeue the task.

### Fix PR from the dashboard

The task details panel shows **Fix PR** beside approve, reject and archive on a
`review` task that records a pull request. It starts the hand-back described
above for that one task, through the same checks, ledger, budget, footprint
locks and `pr_auto_fix_out_of_run` record, with no drain. The record and the
resumed run's `out_of_run_auto_fix` input name no `drain_run_id`. When the panel
opens, it reads the pull request's state from GitHub
(`GET /api/tasks/<task>/auto-fix`), skipping the drain's five-minute recheck.
That reading is cached for 60 seconds; a dashboard refresh after the cache
interval reads it again, so a pull request whose checks or mergeability
changed is re-evaluated without reopening the task.
The button is enabled only when the pull request conflicts with its base or a
required check failed on its head, or when the task's newest leaf is held on a
hold the drain would hand back (Fix PR skips the drain's backoff but not its
ceiling). Otherwise it is disabled, and its title names
the reason: no blocker, mergeability still being calculated, budget spent, a
repair already running, and so on.

The action needs an operator session, governed as `auto_drain.auto_fix`. It
grants repair only. The resumed leaf keeps its own `completion`, so a pull
request whose leaf lacked `--complete` stays in `review` after the repair. A
leaf started with `--complete` is resumed only when the session also holds
`auto_drain.complete`; without it the reason is `authority`.

A refused start (`POST /api/tasks/<task>/auto-fix`) answers `409` with
`code: "task_auto_fix_<reason>"`, `reason` and `error`, and starts nothing. The
reasons are those listed above, except `no_capacity` and `checked_recently`,
which a single-task start never reports. These are added:

- `no_delivery_leaf`: the task has no `task_pr_pipeline` run of its own;
- `leaf_not_stopped`: the newest delivery merged (it was started with
  `--complete`) or was cancelled. Unlike a drain pass, Fix PR also hands back
  a delivery that succeeded without `--complete` and so left its pull request
  in review (a dashboard ship or `orbit run ship`): it resumes at the
  completion step under the delivery's own `completion`;
- `live_run`: also when the newest delivery, or an earlier repair, is still
  running;
- `task_status` or `no_pull_request`: the task is not delivered, or records no
  pull request;
- `write_free`: the dashboard is read-only;
- `replica_checkout`: this checkout is a replica, so repair on its owner;
- `claimed_execution`: also when the task is bound to another machine's run (a
  follower);
- `resource_throttled`: host resource pressure holds new runs.

A session without the operator capability gets `403` `authorization_denied`
naming `auto_drain.auto_fix`. An unknown task gets `404`.

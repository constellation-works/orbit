# Reconcile a stalled pull request

## Contents

- [Reconcile stalled pull requests](#reconcile-stalled-pull-requests)
- [Green checks held by a completion hold](#green-checks-held-by-a-completion-hold)
- [Refresh a held or review pull request](#refresh-a-held-or-review-pull-request)

## Reconcile stalled pull requests

A drain can adopt eligible orphaned delivery leaves and, with auto-fix authority,
hand back eligible earlier Orbit PRs to their owner leaves. Published-head or
audited-refresh identity, opt-outs, capacity, repair budgets and completion
authority still apply; see [auto-fix](orchestration-auto-fix.md). Reconcile each
open head from durable evidence: the forge decides open versus merged, and the
task and run stores record ownership and holds.

1. List open heads on the owning repository:

   ```bash
   gh pr list --state open --repo <owner/repo> --json number,title,headRefOid,headRefName,baseRefName,updatedAt
   ```

2. Bind each head to its task. Delivery branches read `orbit/<task>-…` and the
   PR body carries the task; confirm on the task, not the branch name:

   ```bash
   gh pr view <pr-number> --repo <owner/repo> --json number,title,headRefName,headRefOid,baseRefName,body
   orbit tool run orbit.task.show --input '{"id":"<task-id>","fields":["status","job_run_id","external_refs","pr_status","open_decisions","completion_hold","final_recovery","history","comments"]}'
   ```

   `external_refs`, delivery evidence, and history bind PR to task. A head,
   branch, or specification changed since publication voids the attempt's
   evidence for the head.

3. Read the last completion attempt and whether it stopped:

   ```bash
   orbit run history --task <task-id> --json
   orbit run show <run-id> --json
   ```

   `run.state` with `error_code` names the outcome; task history carries the
   landing and watch entries (`landing_checks_observed`,
   `landing_waiting_for_base`, `landing_stopped`). Stopped means a terminal
   state with no live run or claim of its own; a timed-out observation does not
   stop a live process. Never restart, requeue, or bypass an attempt whose run
   is live.

4. Read checks on the pinned head, independently of the run record:

   ```bash
   gh pr view <pr-number> --repo <owner/repo> --json number,url,state,headRefOid,baseRefName,mergeStateStatus,statusCheckRollup
   gh pr checks <pr-number> --repo <owner/repo> --required
   ```

   Classify a red head — inherited, transient, base-suspect, candidate,
   unknown, or inconclusive — per
   [hosted-check diagnosis](run-debugging-hosted-checks.md#hosted-check-failures-and-inherited-red-bases),
   not by rollup color. Red grants no retry or merge authority; owner landing
   may already be waiting on base recovery with a recorded wait and deadline.

5. Read the review or decision hold on the same head:

   ```bash
   orbit decision list --task <task-id> --all
   orbit decision show <request-id>
   ```

   `open_decisions` and `completion_hold` are distinct holds; read each. A green
   head held for review or by a `completion.hold` rule is not a passing
   delivery; the gate's owner acts next.

Once the attempt has stopped, the next action belongs to:

| Head state | Owner of the next action |
|---|---|
| Red required checks, classified candidate-owned | Orchestrator routes a repair through [recovery-ci-findings.md](recovery-ci-findings.md); the next run repairs the kept candidate, not re-implements. |
| Red required checks, classified inherited, transient, or base-suspect | Owner landing or the base owns the wait or bounded rerun per the diagnosis; no candidate recovery first. |
| Green checks held by an open decision request | The gate's human or operator owner; report the request's ID, gate, and allowed answers, never answer it. Report a current completion hold separately. |
| Green checks held by a current `completion.hold` rule | The review's human or operator owner; report the hold's details. Agents neither merge, approve nor recover a claim. See [the completion-hold steps](#green-checks-held-by-a-completion-hold). |
| Held on a delivery-refusal code (draft, closed, moved head, stale pins, conflict) | Whoever the code names in [delivery-refusal holds](run-debugging-delivery-holds.md#delivery-refusal-holds); start the named new attempt, never resume the held run. |
| Failure-handoff or preserved candidate with work remaining | [Salvage](recovery-salvage-candidate.md#salvage-an-incomplete-candidate): resume or requeue the kept candidate; discard it only deliberately. |
| Merged delivery | Settle via `orbit task settle-merged <task-id>` or the drain's pass, per [recovery-settle-rescued-task.md](recovery-settle-rescued-task.md#close-a-rescued-blocked-task). |

A policy answer arrives as a delivered human decision, never a notice. Fleet
notices (`orbit notice list`, `orbit notice show`) grant no authority and no
gate reads them; see
[fleet notices](../../orbit/references/tool-surface-notices.md#fleet-notices).

Verify a claimed decision by its exact request id
([decision requests](run-debugging-decisions.md#decision-requests-on-held-work)):
`orbit decision show <request-id>` reads `answered` with its resolution (answer,
human, note, time), the request leaves the open list, task history holds
`decision_answered`, and task state shows the requested outcome. Still `open`
means not applied.

Distinguish pending action from verified recovery. Pending: an open PR, a red or pending check, an open decision, or a task in
`review` or `blocked`. Verified: that decision read plus the task state it
moved, or a forge-observed merge with the task settled to `done` and its landing
note recorded. A preserved failure-handoff PR proves neither safe-to-merge nor
done.

A stopped landing that can go again keeps its guards: same-handoff retry is
operator-only via `orbit task retry-handoff`
([retry a stopped owner landing](orchestration-retry-landing.md#retry-a-stopped-owner-landing));
reworking a published candidate takes
[explicit source repair](recovery-source-repair.md#explicit-source-repair-of-stopped-owner-publications).

### Green checks held by a completion hold

Report the PR number, URL and head, the task's `completion_hold` rule, the matched field, the configured pattern, the matched value and the run. The operator then takes the path that fits:

- **Default:** for a single-task pull request published by the owner with completion authority, choose **Approve and merge** in **Delivery** or **For you**; Orbit merges it once the required checks pass. Otherwise, merge the open PR or land the local candidate, then run `orbit task update <task-id> --approve`.
- **Held claimed leaf** (an owner landing under `workflow.distributed_completion = "done"`, run `held` with `delivery_completion_held`): `--approve` is refused while its `handed_off` claim is open. For a follower’s held pull request, choose **Approve and merge** in **Delivery** or **For you**; Orbit merges it once the required checks pass.
- **After a merge by hand:** run `orbit task settle-merged <task-id>` on the owner. For a local candidate, or if that refuses, run `orbit task recover-claim <claim-id> --phase handed_off --status done --reason <reason> --request <key>`; the claim ID is in the task's `pulled_by` history entry.

Retrying a `--complete` run re-evaluates `completion.hold` without consuming a dashboard hold approval, so it holds again until the candidate or rules change. Only a claimed-leaf owner landing retry consumes a handoff hold approval, and only the owner sweep consumes an owner-delivery hold approval.

Approval and recovery to `done` are refused until something landed, so merge or land first. Once the merge is verified, a recorded completion hold or matching rule does not refuse `settle-merged`: it is recorded as `merged_past_hold`, with no such record when the handoff is operator-approved. An open operator decision does refuse it, even when the report owes nothing and even when the handoff is operator-approved, until the decision is answered. Agents neither merge, approve nor recover a claim.

## Refresh a held or review pull request

For a `blocked` or `review` task whose open delivery PR is red on a failure
inherited from its base and since fixed there, with the head behind the base tip. Classify first with
[hosted-check diagnosis](run-debugging-hosted-checks.md#hosted-check-failures-and-inherited-red-bases);
a candidate-owned failure stays red after a refresh.

A refresh merges the base tip into the head as one conflict-free merge commit
and starts required checks on the new head. It never rebases or force-pushes,
edits no code, and lands nothing. Call MCP `orbit.workflow` action `refresh`
with the task ID, or:

```bash
orbit tool run orbit.workflow --input '{"action":"refresh","task_id":"<task-id>"}'
```

Add global `--workspace <selector>` for a task outside the active workspace.
`orbit run` has no `refresh` subcommand; the tool call is the only CLI route. It
needs operator capability (interactive terminal or `ORBIT_OPERATOR=1`) or a
resident cycle holding the `refresh` right
([the resident cycle](../../orbit/references/resident-cycle-act.md#3-act-within-authority)).

The response names `outcome`, `previous_head`, `head_sha` and `checks_started`:

- `updated`: base tip merged, `checks_started` `true`. Verify the new head and
  checks first.
- `already_up_to_date`: nothing moves, `checks_started` is `false`, existing
  checks stand and a refresh cannot change them; diagnose the failure on that
  head. If candidate-owned, repair, publish a new head and start a new delivery
  attempt.
- `task_refresh_refused`: the error reads `task_refresh_refused: task '<id>'
  did not refresh: <reason>`; the head is unchanged. By reason:
  - The task is not `blocked` or `review`.
  - A live run owns the PR, or a live `run auto` leaf carries the task; let it
    finish, or stop it, first.
  - No open Orbit delivery PR, several, or the PR is not open or its base
    differs from Orbit's record.
  - The base conflicts with the head: the reason names the paths and nothing
    merged. Resolve on the branch, revalidate, publish a new head and start a
    new delivery attempt; see
    [a failed no-edit rerun](run-debugging-no-edit-rerun.md#a-failed-no-edit-rerun-refresh-before-hold).
  - The forge refused; the reason carries its message.

Verify before landing:

1. `headRefOid` equals the response's `head_sha`, with required checks running
   or complete on it:

   ```bash
   gh pr view <pr-number> --repo <owner/repo> --json headRefOid,baseRefName,mergeStateStatus
   gh pr checks <pr-number> --repo <owner/repo> --required
   ```

2. Read the task's `pr_refresh` audit rows. `orbit audit list` has no command or
   task filter: list pull-request events and keep rows with `command`
   `pr_refresh` and the task's `task_id`. Read `subcommand` (`requested`, then
   `updated`, `already_up_to_date`, `refused` or `failed`) and `arguments_json`
   (`new_head_sha` on a move; `reason` and `conflicting_paths` on a refusal):

   ```bash
   orbit audit list --kind pull_request --since 1d --limit 500 --json
   ```

   A refusal before the forge write (wrong status, live run, no open PR) writes
   no `pr_refresh` row; the error message is its only record. For the pipeline's
   own base refresh, see
   [a failed no-edit rerun](run-debugging-no-edit-rerun.md#a-failed-no-edit-rerun-refresh-before-hold).

`land` is separate and refuses while any required check on the new head is
failed or pending; wait for green. For the resident right and the review rule on
a refreshed head, see
[the resident cycle](../../orbit/references/resident-cycle-act.md#3-act-within-authority).

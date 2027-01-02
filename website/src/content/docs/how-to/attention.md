---
title: Find what needs attention
description: "List what is waiting on an operator across workspaces and hosts, filter it, and follow changes with a cursor."
reader: "an operator checking what work is waiting across workspaces and hosts"
question: "how do I list what needs attention, filter it, and follow changes?"
---

`orbit attention` lists what is waiting on an operator, with the reason and a
suggested next command for each item. It is read-only: it runs none of the
commands it suggests, no session hooks and no background work.

```bash
orbit attention                # the current workspace
orbit attention --all --json   # every workspace and host, as JSON
```

Each row shows severity, kind, workspace, reference, age, reason and the
suggested command. Federated results also show the host. To act on an item,
run the command or open the workspace in the [dashboard](/how-to/dashboard/).

## What kinds it reports

An open decision may be folded into its hold, block or review. An open act request is never folded: it is always its own `act_open` item.

| Kind | When it appears |
| --- | --- |
| `pilot_warning` | A task-pilot assessment raised a warning that needs review. |
| `pilot_hold` | Task-pilot admission is holding a task. |
| `blocked` | An untriaged automation block waiting on operator triage; excludes human-set or already-triaged blocks. |
| `decision_open` | A decision request is waiting on a human answer. An act request is reported as `act_open`, never here. |
| `act_open` | An act request is waiting on operator approval. |
| `act_failed` | A command line pre-approved by a [standing act](/reference/cli/#standing-acts) settled with no approval, and its run failed or ended with no outcome. |
| `review_waiting` | A `review` task waiting on an operator: human approval of a settled review, an exhausted review budget, a delivery/completion hold, or an unmet-criteria hold. |
| `review_delivery_stalled` | A review task's PR stopped landing, its current head conflicts or fails a required check for 30 minutes, or its newest delivery run was cancelled or interrupted before review finished (30 minutes after it ended, excluding drafts, holds, active review/repair runs, and reviewed heads). |
| `merge_settlement_refused` | A review task whose delivery PR has merged, but the external-merge sweep refused to settle the task. Unlike `review_delivery_stalled`, the PR is no longer open. Clears when the task leaves `review`. |
| `run_failed` | A recent job run failed. |
| `run_stuck` | A job run has stalled without progress. |
| `claim_stale` | A distributed execution claim has gone stale. |
| `delivery_stale_base` | Deliveries are held because the local base is stale or diverged. |
| `ci_red` | A CI workflow on the workspace's base branch failed or timed out. |
| `friction_untriaged` | A friction record is still open and untriaged. |
| `notice_open` | An active fleet notice is open. |
| `resident_stalled` | A resident mandate missed its checkpoint window or stalled. |
| `routine_tripped` | A routine whose circuit breaker is open after repeated failures. |
| `host_unhealthy` | A host health check reported a warning or error. |
| `drain_paused` | With the [standing-drain keeper](/reference/config/#settable-keys) enabled, the workspace's drain intent has been paused for over 12 hours while work waits. |
| `drain_breaker_open` | With the keeper enabled, its crash breaker is open, so it submits no drain until a person starts one. |
| `held_ready` | A backlog task kept out of every drain for two hours only by its `no-drain` tag. Low when the hold states a reason; medium and rising with age when it does not. |
| `provider_limit_wait` | A backlog task ready for at least an hour where current provider limits block every eligible executor and the earliest usable reset is over an hour away. |
| `parked_lock` | A task parked in review, or in progress under `no-drain`, for two hours whose footprint locks keep an eligible backlog task out of every drain. Names the holder and blocked tasks. |
| `final_recovery_wait` | A backlog task held after final recovery while waiting for a dependency, required base checks, a provider hold or a live gating usage limit to clear. Its detail shows condition, reason and expiry. |

For `final_recovery_wait`, a provider hold lifts when the outage ends, whereas a live
gating usage limit clears on reset or a below-limit reading. The `review_delivery_stalled`
warning also appears on the task board row and in the detail view.

For a `review_waiting` item with a completion hold on a pull request, review
it. For a follower’s held pull request or a single-task pull request published
by the owner with completion authority, **Approve and merge** in For you
approves the displayed hold, and Orbit merges it once the required checks pass.
Otherwise, merge it on GitHub. For you also lets you send the task back.

`merge_settlement_refused` reads the refusal that the external-merge sweep recorded in
the task's history. `detail.code` says why the merged PR did not settle the task:

- `not_approved`: a session link recorded after the PR merged does not approve the merged
  head. Read the merged PR head, then approve that head by linking it with
  `orbit task update <id> --delivery-pr <number> --delivery-head <head>`. Only the
  operator's own link approves the head that merged.
- `approval_insufficient`: a session link stands where higher approval is required. The
  recorded refusal reason selects the remedy:
  - a recorded completion hold (when active and named in the refusal reason): answer it by
    approving the task with `orbit task update <task-id> --approve`. Once the hold is no
    longer active, retry with `orbit task settle-merged <task-id>`.
  - an open operator decision (when named in the refusal reason): inspect and answer it
    using the decision request ID with `orbit decision show <request-id>` and
    `orbit decision answer <request-id> '<option>'`, then settle the task with
    `orbit task settle-merged <task-id>` once the decision is answered.
  - a matched `completion.hold` rule (when the refusal reason reports `held for review:`
    and does not name an active recorded hold or open operator decision): for a manual
    or session-linked delivery, read the merged PR head, then approve that head by linking
    it with `orbit task update <task-id> --delivery-pr <number> --delivery-head <head>`.
    When Orbit already recorded a managed delivery (where `--delivery-pr` is refused),
    approve the task with `orbit task update <task-id> --approve` in `review` (or recover
    an open `handed_off` claim with
    `orbit task recover-claim <claim-id> --phase handed_off --status done --reason '<reason>' --request '<key>'`, or inspect
    with `orbit task show <task-id>` outside `review`).
  - a missing review certificate (when named in the refusal reason): inspect the merged PR
    with `gh pr view <number> --json url,state,headRefOid,mergeStateStatus,statusCheckRollup`.
    Linking again does not clear it. Approve the task directly with
    `orbit task update <task-id> --approve` (this certifies no head), or settle with
    `orbit task settle-merged <task-id>` once Orbit's review certificate covers the head.
  - any other `approval_insufficient` refusal: inspect the task and the merged PR refusal
    with `orbit task show <task-id>`, then settle with `orbit task settle-merged <task-id>`
    once the refusal clears.
- `unmet_criteria_held`: for an eligible review task, approval or acceptance of an eligible
  partial shortfall completes the task. If the unmet-criteria report is unreadable, inspect
  it before approving or returning the task to work. If a protected handed-off claim holds
  the task, inspect the claim and recover it with `orbit task recover-claim`. Retry settlement
  only after the hold clears and while the task remains eligible (`blocked`, `in-progress`,
  `review` or `backlog`).
- `unverified_merged_head`: the merged PR head could not be verified against the
  published head, a clean base refresh or an authenticated replacement (a successor the
  delivery run's publication chain reaches, or an accepted complete review of its final
  candidate). A replacement also needs passing required checks on that exact head.
  For a protected stopped follower handoff, run `orbit task reconcile-review inspect <id>`
  on the owner, then submit the reconciliation with
  `orbit task reconcile-review submit <id> --request <key>` and check it with
  `orbit task reconcile-review status <id>`. For an unclaimed task, review the merged PR
  with `gh pr view <number> --json url,state,headRefOid`, compare its merged head with the run's publication and review
  records, and confirm the exact head's required checks pass. Once that proof exists,
  retry `orbit task settle-merged <id>`. If the identity or the checks cannot be
  established, keep the task open for operator review.
- `settlement_refused`: another refusal. What clears it depends on what stands against it:
  - required or hosted checks lack passing proof: inspect the merged PR checks with
    `gh pr view <number> --json url,state,headRefOid,mergeStateStatus,statusCheckRollup`
    before approving or retrying settlement. Approve the task after verifying the checks
    with `orbit task update <id> --approve`, or retry `orbit task settle-merged <id>` once
    verified check evidence is available.
  - a recorded completion hold, an open operator decision, or a missing review
    certificate (when named in the refusal reason): use the same remedies as
    `approval_insufficient` above (for a recorded completion hold, approve with
    `orbit task update <task-id> --approve`, or recover an open `handed_off` claim with
    `orbit task recover-claim <claim-id> --phase handed_off --status done --reason '<reason>' --request '<key>'`;
    inspect and answer the decision using its request ID with
    `orbit decision show <request-id>` and `orbit decision answer <request-id> '<option>'`,
    then settle with `orbit task settle-merged <task-id>`; inspect the merged PR with
    `gh pr view` and approve directly).
  - a `recover-claim` refusal on an open `handed_off` claim (for example, a matching
    `completion.hold` rule on a stopped or revoked handoff with no recorded hold): awaits
    `operator` (`detail.operator_act` `recover_claim`); recover the claim with
    `orbit task recover-claim <claim-id> --phase handed_off --status done --reason '<reason>' --request '<key>'`,
    with `orbit task show <id>` in `also`.
  - any other refusal: inspect the task with `orbit task show <id>`, resolve the refusal,
    then retry with `orbit task settle-merged <id>` only while the task remains eligible
    for settlement.

Use `review_delivery_stalled` for a PR that is still open and not landing. This kind
means the PR has already merged.

:::caution
An empty list does not prove that nothing waits. Check `degraded` in the JSON
output, or the messages below the table: a source or host may have been
unreadable.

The `run_failed`, `run_stuck`, `claim_stale`, `delivery_stale_base` and
`host_unhealthy` kinds need Operator capability; a session without it reports
those sources as degraded. A live resident cycle reads them, read-only, for the
workspaces its mandate covers.

On a replica, a `run_failed` item that names a task is also degraded: the
owner's task status is not readable there, so the item does not by itself mean
the task is still open. In JSON, `detail.held_claim` is true only while that
run's claim is still live; `detail.claimed_leaf` records that the run was a
claimed leaf, including after the claim settled.
:::

## Choose scope and filter

`--all` reads every active workspace on this host and every registered host.
To pick workspaces instead, repeat `--workspace` with registered names or IDs;
it conflicts with `--all`. Repeat `--host` to narrow the hosts by name or
machine ID.

| Option | Effect |
| --- | --- |
| `--kind`, `--exclude-kind` | Include or exclude kinds. Repeatable. |
| `--awaits` | Who the item waits for: `operator` (an act only an operator or a person can do), `agent` (an agent or Orbit settles it) or `held` (held on purpose). Repeatable. |
| `--severity` | Minimum severity: `low`, `medium`, `high` or `critical`. |
| `--status`, `--tag`, `--task` | Filter by task lifecycle state, tag or ID. Repeatable. |
| `--crew`, `--orchestrator` | Filter by assigned crew or attributed orchestrator. Repeatable. |
| `--older-than` | Minimum age, for example `90m`, `36h` or `3d`. |
| `--limit` | Maximum items, 1–500. The default is 100. |
| `--since` | The cursor from a previous response. |

Different options combine with AND; repeated values of one option combine with
OR. In JSON output, each item carries an `awaits` field with one of `operator`,
`agent` or `held`. A host that predates the field omits `awaits`; on a
fanned-out federated read (such as `orbit attention --all --json`), Orbit
counts those items as `operator` and emits `"awaits": "operator"` in the merged
JSON output. A direct or single-host pass-through read of an older host omits
`awaits`, which readers treat as `operator`.

```bash
orbit attention --all --severity high --kind run_failed --kind run_stuck
```

## Follow changes

To poll, use `--json`, save the response's `cursor.next`, and pass it back
with `--since`. The next response returns only new or changed items.

- When `--limit` truncates the result, the response says so. Continue with the
  new `cursor.next`.
- An expired or invalid cursor restarts the full list.
- Check `degraded` on every read.

To block instead of polling, use `orbit attention wait` with the same item
filters and `--since`. Wait reads only the workspace or workspaces covered by
its grant; use `--workspace` to select among them. Unlike an ordinary attention
query, wait does not accept `--all` or `--host`. To get a grant, call `orbit_attention` with `wait_grant: true` over MCP from a
session bound to the intended host's workspace (for example, that host's own
`orbit mcp serve --role agent` session, or a federated session bound to that
host-qualified workspace with no `all`, `host` or `workspace` argument and
while that host is not marked offline), and export the returned token as
`ORBIT_ATTENTION_WAIT_TOKEN`. A federated fan-out read (an unbound session, or
any call passing `all`, `host` or `workspace`) refuses `wait_grant` and mints
no grant. `--timeout` defaults to 30 minutes, at most
24 hours, and `--interval` sets the gap between polls.

Exit code 0 means the wait returned a nonempty attention delta. It can include
new items or changes to existing items, so it does not imply a new subject.
Code 3 means a timeout with no change, 4 means the `degraded` set changed, and
5 means the final read failed.

## From an MCP client

The same read is the `orbit_attention` tool (canonical id `orbit.attention`) in
the [`tasks-read` toolset](/how-to/mcp-integration/#toolsets). A session bound to
one workspace cannot use `all`, `host` or another workspace to widen its
scope.

# Dispatch tasks and start a drain

## Contents

- [Dispatch authority](#dispatch-authority)
- [Entry points](#entry-points)
  - [Drain admission and capacity](#drain-admission-and-capacity)

## Dispatch authority

Dispatch and supervise authorized tasks. Use [workflows-run-jobs.md](workflows-run-jobs.md)
only to explain job/activity internals or a run command.

## Entry points

On an authoritative MCP connection, use `orbit_workflow` action `ship` with
explicit `task_ids`, `workspace` and attribution. Observe with
`orbit_run action show/list`; resume eligible terminal work with `orbit_run`
action `resume` (returns a new linked run). These need operator authority;
managed leaf runs cannot dispatch follow-up runs. See
[tool-surface-routing.md](../../orbit/references/tool-surface-routing.md).

The CLI's extra discovery modes below need user and workspace dispatch policy
to permit auto-discovery; creating tasks or enabling a filing routine does not
authorize execution.

```bash
orbit run ship                      # ship ready backlog tasks through the gated pipeline
orbit run ship <task-id> ...        # ship exactly these
orbit run ship <task-id> --allow-crew sol # ship exactly these, only on Sol
orbit run ship --mode local         # implement in a worktree, merge to the base; no PR
orbit run auto --for 2h             # drain the backlog for a window
orbit run auto --for 2h --concurrency 8   # ... with 8 tasks in flight at a time
orbit run auto --for 2h --allow-crew opus,sonnet  # ... using only these crews
orbit run auto --host <owner-name> --pull <workspace-name-or-ws_id> --for 2h # on a replica
orbit run auto --stop                      # stop new admissions; children keep running; records a pause
orbit run concurrency <run-id> --set 7     # retune a live drain, without replacing it
orbit run extend <run-id> --for 4h         # lengthen a live drain's window in place
orbit run readiness                        # explain current auto-drain eligibility, read-only
orbit run readiness <task-id> --json        # explain selected task IDs as JSON
orbit run ship <task-id> --complete  # ... and also carry it through to `done`
orbit run ship <task-id> --review before-landing # ... and review the PR before it lands
```

`ship` with no IDs discovers ready backlog work. `--mode` defaults to the
workspace's registered ship mode (`pr` unless set), `--base` to the registered
workspace base branch, else `workflow.base_branch`.

An explicit task ID must be `backlog` or `in-progress`; a `blocked`,
`proposed`, `review` or `done` task is refused at submission, naming its
status. Return a blocked task with `orbit task update <id> --status backlog`
before reshipping.

`orbit run ship --json` returns `workflow`, `job_id`, `run_id`, `state`,
`submitted_at` and the captured `review` layer (`{timing, source}`, or null),
like MCP ship and HTTP `POST /workflows/ship`, plus the CLI's one-shot fields
`wait_timeout: false`, `attempt: 1`, `error_code: null` and
`error_message: null`. Notices are `warning` and `note` strings (one per line);
a validation-environment warning also appears as `validation_env_warning`.

Absent notices omit their keys. Text output prints workflow/job/run/state and
inspect lines, then warnings and notes. Shipment is asynchronous: it prints the
run ID and returns before the work completes; follow it with
`orbit run show <RUN_ID>`.

Readiness gates and lock waits are drain policy. An operator's explicit ship
of named tasks (`orbit run ship <id>` or the dashboard's Ship) overrides them:
a pending `not_before`, unassessed complexity, no `context_files`, and context
locks held by another in-flight task or reservation (its gate takes a
reservation holding no files and edits beside them). Once `in-progress`, the
task's own locks hold against the drain as usual.

Its history records a `readiness_overridden` event naming the overridden gates
and lock holders. It still refuses a task this host cannot run (host OS,
`requires_labels`, a `ui` task without a verified browser kit), a human-crew
task, one held by a live run, execution claim or task-pilot preparation, an
inherited-only epic root, a task-pilot finding, and an overlap with a pull
follower's live execution claim. `orbit.workflow` action `ship` does not
override readiness.

### Drain admission and capacity

`run auto` drains backlog leaf tasks for a window of at most 24 hours. The
window bounds only the *start* of new work; a task shipping at expiry finishes.

Each pass re-lists the whole backlog, so a slot refills as soon as its task
finishes and a mid-window task starts without waiting for a batch. For
owner/local drains, `--concurrency` (5 by default) is workspace-wide: workers
of stopped coordinators, explicit `run ship` deliveries and unsettled pull
admissions all take slots. A wrapper and its delivery share one slot; delivery
jobs have no active-run limit of their own.

A replica's pull drain treats `--concurrency` as an admission ceiling with
capped before-landing review credit, counting `occupied - min(reviewing, N)`
against N before each claim. A leaf is reviewing once the owner's persisted
before-landing admission has `applies=true`; validation and publishing before
then count as implementing, later review revalidation and handoff as
reviewing. Credit caps at N, but reviewing leaves can exceed N as replacements
reach review.

With N unchanged and no prior excess, occupied leaves stay at most 2N and
implementing leaves at most N. Lowering N keeps running leaves, so excess can
linger. `orbit run show` reports leaf stages. Review rebuilds still compete for
repository build-budget slots, so N is no hard total-live cap for pull drains.

Resource forecasting is an extra admission check on top of the worker ceiling.
Global `machine.auto_concurrency.mode` defaults to `off`; `shadow` records what
forecast fit would do while admitting as `off`; `enforce` applies forecast
CPU/memory fit within the slots the ceiling and resource throttle leave.

Inspect read-only `orbit run profiles` (delivery profiles, sparse fallback),
`orbit run profiles --accuracy` (forecast error, shadow decisions) and
`orbit run show <drain-run-id> --json` (the recorded pass). For one local drain,
`orbit run auto --auto-concurrency <MODE>` picks `off`, `shadow` or `enforce`;
without it each pass follows `machine.auto_concurrency.mode`.

MCP `orbit_workflow` action `auto` `mode: "start"` accepts the same
`auto_concurrency` values. Overrides and inheritance source (`explicit` or
`configured`) survive restart/resume without writing configuration. Host
thresholds and provider-limit policy refresh next pass; unchanged config is
cached by mtime; invalid config warns and keeps the previous policies. Run show
and readiness expose `mode`, `source` and the current `configured_mode`.

Pull drains refuse this override; set the executor host's mode. No profiles
means no forecast restriction. When explaining waits, preserve operator policy:
this per-drain choice authorizes neither starting work nor changing machine
settings, host thresholds or the worker ceiling. Settings and limits:
[configuration-settings-workflow.md](../../orbit-setup/references/configuration-settings-workflow.md#common-settings).

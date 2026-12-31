---
title: Scheduled Tasks — Design
owner: claude
created_date: 2026-10-27
updated_date: 2026-12-06
last_validated: 2026-11-29
status: Draft
feature: scheduled-tasks
doc_role: design
type: design
summary: "Design: let a task wait for a date — an optional not_before instant enforced by automatic admission and tool ship, with an explicit operator CLI or dashboard ship override; readable by date range"
tags: [tasks, admission, scheduling, calendar, distributed-drain]
---

# Scheduled Tasks — Design

This doc holds the mechanisms behind [1_overview.md](./1_overview.md), which states the problem and the goal.

## Shape

### The field

`not_before`: an optional RFC 3339 instant on the task, stored in UTC.

- **Absent** means today's behaviour. The field is additive and serialised
  only when set, so existing records and readers are unchanged.
- **Set** through `orbit.task.add`, `orbit.task.update`,
  `orbit task add|update --not-before <time>`, `POST /api/tasks`, and the
  dashboard Scheduled editor (`PATCH /api/tasks/:id`).
  On the tool, an empty string clears it; on the CLI, `--clear-not-before`
  does. An explicit `null` leaves it unchanged: the operation wire reads
  `null` as an omitted field for every parameter, and MCP clients send
  `null` for fields they leave unset, so `null` clearing would silently drop
  a schedule.
- **Input:** an RFC 3339 instant with an offset. The CLI also accepts a local
  `YYYY-MM-DDTHH:MM` and interprets it in the host's zone. Human confirmation
  uses a short UTC stamp: `HH:MM` for the current UTC date, `MM-DD HH:MM` for
  another date in the current UTC year, and `YYYY-MM-DD HH:MM` for a date in
  another UTC year. Structured task output retains the RFC 3339 UTC value.
- **Lifecycle:** status transitions never change it. A task can be scheduled
  in any status. The hold only matters in `backlog`.

### The hold

A new admission exclusion, `Scheduled`, beside `ProviderBackoff`:

- A `backlog` task whose `not_before` is later than now is excluded, and
  `detail` names the time. The schedule exclusion lifts on the first
  admission pass after the time. No clock, routine or timer is involved;
  whichever dispatcher looks next sees that the time has passed. Other
  admission exclusions still apply.
- **Automatic admission and tool ship honour the hold:**
  - the workspace auto drain's backlog listing;
  - the owner's pull-drain claim admission, so followers inherit it;
  - the explicit `orbit.workflow` action `ship` ([ORB-23280]). Explicit ids
    skip the backlog listing, so this path checks the hold directly
    ([ORB-19214]). A scheduled id is refused with a typed `task_scheduled`
    error naming the time. The tool surface has no override.
- **An operator can override it with an explicit ship.** The CLI
  (`orbit run ship <ids>`) and the dashboard's Ship can submit the task
  ahead of `not_before` ([ORB-25082]). A named ship applies two kinds of
  check, and only the first kind refuses the whole request:
  - **Request-wide checks** run on every named task before anything is
    recorded. One failure refuses the request and writes no override: the
    task's status and task-pilot admission holds, host OS,
    `requires_labels`, the browser kit for a `ui` task, the crew allowlist
    and the delivery route. The request is also refused when the named
    preview leaves no dispatchable task.
  - **Per-task dispatch holds** are the exclusions the named preview applies
    one task at a time, such as an active task-pilot preparation. The other
    named tasks still dispatch. The submitter does not consult these
    exclusions before it records overrides.

  The override is recorded once those checks pass, for each named task that
  its `not_before` still holds, before the run is submitted; the worker then
  starts at once. A mixed request can therefore record an override for a
  held task that the run skips because another named task is dispatchable.
  The `schedule_overridden` history event names the operator and scheduled
  time. New events store the exact UTC instant in the `schedule_override`
  decision's `not_before` field. Only events without a decision use the
  legacy note prefix. Every admission route reads that event, so the override holds for
  that `not_before` value, including if submission then fails. A future
  `not_before` is held when its instant has no matching recorded override.
  Changing `not_before` to a new instant reinstates the hold. Restoring an
  instant that already has an override keeps it overridden without a second
  ship, because task updates leave the earlier event in history.
- **Precision is "at or after", not "at".** The schedule hold lifts on the
  next admission pass after `not_before`.
  Other admission exclusions still apply, and dispatch requires the remaining
  admission and readiness conditions to pass. If a host is offline when
  `not_before` passes, its first admission pass after returning observes the
  elapsed schedule and lifts the hold; dispatch can start the task only once
  those other conditions pass. The actual start may therefore be later; it
  depends on the drain or dispatcher cadence. That cadence belongs to the
  consumer (orbit-office's dispatch pass, in another repository) and is not
  stated here. Surfaces must show the actual start as well as the scheduled
  time, never imply the two are the same.
- **Not work in hand:** scheduled tasks are reported as waiting
  (`orbit run readiness`, `run show`), not runnable: readiness gives
  `reason: "scheduled"`, the `detail` and `not_before`; a pull drain records
  the owner's hold under the same `scheduled` code. They don't keep a drain
  alive. A drain that has nothing else to do ends as it does today.
- **Forecast:** the [backlog forecast](../backlog-forecast/1_overview.md) places
  a scheduled task no earlier than its `not_before`.

### Reading by date

- `orbit.task.list` takes `not_before_from` and `not_before_until` (RFC 3339,
  either or both). It returns tasks whose `not_before` falls in the range,
  with both boundary instants included. Unscheduled tasks do not match a
  bounded range. Every default list row carries `not_before` (null when
  unset); an explicit `fields` projection selects only its requested keys.
  Malformed bounds are refused naming the input. That is what a calendar
  needs for a week view.
- `orbit task list --scheduled` lists tasks with a future `not_before`,
  soonest first, including `proposed` tasks labelled by status. Other filters
  still apply, and limiting happens after schedule ordering.
- `orbit.task.show` and the dashboard task detail show the time, and once
  the task has started, `started_at`: its first recorded entry into
  `in-progress`, rather than the requested time. The dashboard Scheduled
  editor accepts RFC 3339 with an offset; save an empty value to clear it.
  A backlog card carries a Scheduled chip only while its hold applies,
  respecting an operator override.

### What stays the same

- No new scheduler. Recurring work stays with routines and auto-tasks.
- No new statuses. Holds are admission reasons, not lifecycle states.
- Nothing in the core knows about calendars, meetings or orbit-office.
  Consumers read the field and the list filter.

## Concerns and honest limitations

- **The explicit-ship path has to be found everywhere.** Ship by id
  bypasses the backlog-exclusion listing, so the hold lives in the shared
  workflow-entry check as well. The direct admission routes, as built:
  - **Honour the hold.** The auto drain's backlog snapshot and the
    explicit-ids listing
    (`unit/admission/backlog_exclusion/snapshot.rs`, `listing.rs`,
    `scheduled_exclusion` in `exclusions.rs`). The owner's pull admission,
    before and inside the claim section
    (`unit/distributed/serve/admission.rs`, `admit_pull_request`). And the
    workflow-entry check
    `ensure_task_can_enter_workflow_honouring_schedule`
    (`app/task/transition/`), which is shared by explicit ship
    (`app/run/pipeline/submit/ship.rs`), the gate's dispatch re-check
    (`app/run/pipeline/pipeline_action/gate/admission.rs`) and worktree
    admission (`admit_task_for_workflow_as_system`, reached from
    `adapter/engine_host/runtime_host/claims.rs`). Tool ship enforces the
    hold; an operator's CLI or dashboard ship may override it once the
    request-wide checks pass, under the rules in [The hold](#the-hold). A
    resumed or replayed gate re-checks the hold.
    Source repair checks the hold before reserving or readmitting a backlog
    task; a linked replay reconciles its existing run first. An unlinked
    reservation waits until the hold lifts.
  - **Recovery does not provide a general schedule override.** Job resume
    (`reclaim_task_for_resumed_run` in `app/run/resume/plan/ownership.rs`)
    readmits a `backlog` task only for a completion repair of a requeue made
    by its own lineage's final recovery, that is, a task that had already
    started. Source repair can also readmit `review`, `in-progress`, `blocked`,
    or `backlog` tasks. A reserved admission's `in-progress` stage, failed
    published sources with final-recovery evidence (`blocked` or `backlog`),
    and acknowledged superseded sources (`in-progress`, `blocked`, or
    `backlog`) can be eligible outside review. The `not_before` hold
    applies to backlog, not blocked tasks. Claim recovery
    (`recover_claim_as_operator` in `app/review/handoff/console.rs`) moves a
    task only to a status the lifecycle allows from its current status,
    drawn from `CLAIM_RECOVERY_STATUSES` in `app/task/transition/lifecycle.rs`:
    `blocked`, `backlog`, `review`, `done`, `archived`, `rejected` and
    `someday`. It never leaves the task `in-progress` or returns it to
    `proposed`. A running claim's task (`in-progress`) reaches `blocked`,
    `backlog`, `review`, `archived`, `rejected` or `someday`. A handed-off
    claim's task (`review`) reaches `blocked`, `backlog`, `review`,
    `archived` and `rejected`, and `done` once the ordinary completion gates
    pass: completion evidence, owed post-deploy criteria, a stopped run and
    applied mutation proposals. Requeue (`app/task/requeue/`) moves a
    task to `backlog` only.
  - **Outside admission.** A human `orbit task update --status in-progress`
    is a manual transition, not a dispatch, and stays available.
- **Version skew.** The task envelope refuses unknown fields, so a host
  running an older binary refuses a bundle that carries `not_before` rather
  than ignoring it. Records without the field are byte-identical. Pull
  followers are safe because the owner decides admission. Deploys stay in
  lockstep (RB-15), and the field must not ship to a subset of owners.
- **Clock trust.** The hold compares against the owner's clock. A badly
  skewed owner clock starts tasks early or late, as it already does for
  routines.
- **Calendar honesty.** A consumer that shows only the scheduled time will
  mislead. The started-at time must be shown beside it once known.
- **A mixed named ship can leave an override the run skipped.** Overrides
  follow the request-wide checks, not the named preview's per-task holds. A
  request naming a ready task and a scheduled task under an active
  task-pilot preparation dispatches only the ready task, yet the held task
  keeps its `schedule_overridden` event. Once the pilot hold clears,
  automatic admission honours that event and can start the held task,
  although the operator's ship never ran it. The race test
  (`crates/orbit-core/tests/runtime/task_pilot/races.rs`) covers the
  single-task refusal, not a mixed request's override. Until the submitter
  records overrides only for tasks the preview dispatches, read
  `schedule_overridden` as "the operator named this task at that time", not
  as "the run dispatched it".

## Phasing

1. **Core:** the field, the `Scheduled` exclusion, the ship-by-id refusal
   with the operator override, and readiness and run-show reporting.
   (done, [ORB-19214])
2. **Surfaces:** the `orbit.task.list` range filter and `--scheduled`,
   the dashboard detail and an editable field, and
   the forecast placement. (done, [ORB-19215])
3. **Consumers:** orbit-office's To-dos "Schedule…" picker and calendar
   blocks (in that repository's own docs; pending in orbit-office).

## Open questions

- Should `orbit task list --scheduled` include `proposed` tasks with a
  future `not_before`? Decided and built: yes. The calendar shows planned work
  before it is approved, labelled as not approved.
- Should the override be recorded as a forced transition or as its own
  history event? Decided and built: its own event, `schedule_overridden`,
  naming the operator and the scheduled time.

## Task References

- [ORB-19214] — built the field, the `Scheduled` hold and the ship refusal.
- [ORB-19215] — built the list filter, `--scheduled`, the dashboard field and the forecast placement.
- [ORB-23280] — renamed the explicit-ship tool to `orbit.workflow` action `ship`.
- [ORB-25082] — an operator's explicit ship (CLI or dashboard) overrides the hold, the other drain readiness gates and context-lock waits.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

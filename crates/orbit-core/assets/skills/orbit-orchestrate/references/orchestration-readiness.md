# Inspect a drain readiness snapshot

## Contents

- [Readiness snapshots](#readiness-snapshots)

## Readiness snapshots

`orbit run readiness`, auto-drain's diagnostic counterpart, reads a bounded
snapshot of the explicit workspace and reports each selected backlog task as
ready or waiting: unmet dependency IDs/statuses, context-lock holders, live
child-run claims, capacity saturation, and, with `--allow-crew`, crew exclusion.
It never creates a run, reconciles stale runs, reserves files, or mutates a task.

Explicit task IDs are a set: a repeated valid ID appears and counts once against
`--limit`. Blank IDs are invalid; unknown IDs are refused.

Without `--concurrency`, the ceiling is the live local drain's, including an
`orbit run concurrency` retune (`capacity.limit_source` `run_control`, or
`run_input` while the drain keeps its submitted value). With no live local
drain, a live pull drain supplies it likewise (`pull_run_control` or
`pull_run_input`) and text adds a `Leaf ceiling:` line naming the pull run.

Otherwise it is 5 (`default`). An explicit `--concurrency` is `requested` and
wins over both. `capacity.max_active_leaf_runs` and `capacity.free_slots` use
that ceiling, so a follower pull drain submitted at 3 is not measured against 5.

`eligible` means "would be admitted by this snapshot", never a guarantee work
will start; the answer can change at once.

`--allow-crew` previews `orbit run auto --allow-crew`: excluded tasks report
`crew_not_allowed` with the crew they would run as; permitted tasks keep filling
free slots. Without it the live drain's restriction applies
(`capacity.allowed_crews` in JSON); with none, all configured crews are allowed.

A drain started while others are live is listed as `Queued drain:` with its
completion, ceiling, crews and window. It waits only when the drain job's
`max_active_runs` is already filled by earlier pending or running drains; with a
free slot its launcher starts it (`slot_free`).

A reported `blocking_run_id` is an earlier drain the scheduler holds it behind:
`live_predecessor` when that drain's owner is alive, else `unknown_liveness`
with the ID still named. `stalled_launcher` means its own launcher stopped;
`unknown_liveness` with no ID means the launcher is unclaimed or the ceiling
could not be read.

`Unset env:` names the `execution.env.pass` variables its start lacked, and any
Claude crew in its window without a worker credential is named. JSON:
`capacity.queued_drains`.

A scheduled host shutdown or reboot is named with its mode. Within the fixed
180-minute hold, tasks report `host_shutdown_scheduled` and new unattended
admissions hold; running workers are untouched. A later schedule is reported
while admissions continue. Pull drains show the hold as `Pull drain requests
held:`.

Report the time and configured window, then wait or follow an explicit operator
instruction; never cancel the schedule or override the hold automatically. See
[authorization.md](authorization.md#keep-authorized-work-moving).

Under sustained host resource pressure (`[workflow.resource_throttle]`), held
tasks report `resource_throttled` with the resource, value, threshold and
since-when. Unknown readings never throttle; JSON lists them in
`capacity.resource_telemetry_unknown`. A replica's throttle is its own and holds
its pull drain; the owner's throttle never holds a pull claim.

When the pull drain's last pass requested no claim for another reason,
`Pull drain requests held:` names it (`capacity.pull_drain_refusal`), e.g.
`circuit_open` after three consecutive claims settled as failures, until the
breaker half-opens to admit one probe claim.

With CPU the only held resource, `no-diff-expected` auto-tasks (marked
`cpu-light`) still start in two reserved slots, then report
`cpu_light_budget_full`; memory, disk or I/O pressure holds them too. On Linux,
sustained disk I/O stall (`io full`, from `/proc/pressure/io`) is a held
resource; hosts without it are not gated.

A `Provider limits:` line names each currently gated provider usage window, its
gate deadline (`until`), and the crews admission skips until that deadline.

For an exhausted reading, `until` is the provider reset (or backoff/window
lifetime without one), unless a newer gating reading of the same account below
100% covering its model removes an older `error` row sooner. For a stored
non-exhausted reading, the gate deadline—and its effect on weekly usage
pressure—is the earlier of that lifetime and six hours after `observed_at`.

The sweep clock reads Antigravity (`agy usage --json`) and Grok (its billing API)
directly at most once every five minutes while the host has an enabled crew on
them; Claude, Codex and Muse refresh after runs.

A ledger budget reading is recomputed on each read and gates until its
calculated spend expiry, even when non-exhausted; the six-hour cap does not
apply. A task with every crew skipped reports `provider_limit` with that gate
deadline in `detail`.

JSON keeps every live reading in `provider_limits` until its reset or window
lifetime (`provider`, `account`, `scope`, `window`, `used_percent`, `exhausted`,
`resets_at`, `source`, `observed_at`, `age_seconds`, `stale`, `gating`,
`partial`, `threshold`, `gated`, `until` and `crews`):
- once the six-hour gate deadline passes on a stored non-exhausted reading,
  `gated` becomes `false`, `until` reverts to the reading's reset/lifetime while
  it remains visible, and a stale weekly reading with no other qualifying window
  leaves pressure neutral (`1`).

A task whose frozen delivery batch is within two hours of its deadline sorts
ahead of same-priority backlog and names the deadline.

Answers that separate contention from capacity:

- `conflict_deferred`: a slot was free but the task's files overlap something
  spoken for. `blocking_task_ids` and `conflicts` name tasks and selectors;
  `provenance` says the blocker holds the lock (`held_lock`), is carried by a
  live child (`live_claim`), or was picked earlier in the wave (`same_wave`).

  - A blocker held by a follower's live execution claim: `blocking_claims`
    names claim, machine and run; text prints `claimed-on=<task>@<machine>`; the
    wait clears when the claim settles. The drain's hold reason names it alike,
    and a candidate overlapping a claim defers with `execution_claim`
    provenance. `capacity_saturated` instead means no free slot.
- `surface_reserved`: a higher-ranked critical or high-priority task waits only
  on context locks and this task overlaps its surface, so it is withheld rather
  than take each lock as it frees. It admits once the reserving task
  (`blocking_task_ids`) is admitted or leaves backlog; that task reports
  `context_lock_conflict` with a `detail` saying it reserves. At most two tasks
  reserve per pass; non-overlapping work admits normally.
- A `ci-failure-sweep` repair whose `context_lock_conflict` carries a
  `shared_base_repair` object (`detail` starting `shared base failure:`) waits
  on a `review` task that waits on it: the holder holds a selector its own
  recovery added, and its head fails with the repair's exact failure signature,
  either the failure handed to its admitted auto-fix check repair
  (`pr_auto_fix_head_failure`) or a `known_red_base` hold. The repair owns the
  fix.

  - Admission still grants no overlapping write. Per holder, head, failure and
    selector, the owner's admission pass files one human-crew task tagged
    `shared-base-repair-decision` with one `agent_request` decision asking who
    owns the repair: free the holder's lock keeping its candidate and PR, let
    the holder's PR carry the repair, or keep waiting. The `detail` names task
    and request.

  - Answering records the choice and completes the task; Orbit applies nothing
    to either task. With no human crew configured nothing is filed, and the
    `detail` says so.
- `published_delivery` (text: `resuming published delivery (PR #N)`): a backlog
  task whose final-recovery requeue kept its PR. Its next run adopts that branch
  and PR before editing, so it is admitted past other tasks' context locks
  instead of waiting on `context_lock_conflict`. Before any agent that may
  edit, the run takes the task's own footprint locks, waiting while another
  task holds them, so two writers never share a file.

  - Exception: an operator's explicit ship (`orbit run ship`) un-defers those
    locks and records a `readiness_overridden` event naming the holders; the run
    edits beside them without waiting.
- `dependency_not_delivered`: a dependency is `done` but its commits are only
  on refs other than the delivery's base, typically an unmerged PR. The task
  waits in `backlog` until those commits reach the base; `detail` names the
  dependency and commits. Land the dependency's PR, or ship with
  `--ignore-dependency-delivery` if its work reached the base under another
  commit message.
- `awaiting_footprint` and `awaiting_exclusive_slot`: the task declares no
  `context_files` and has neither `no-diff-expected` nor an operator
  `readiness-waived` tag, in a run with more than one slot while at least one
  preparation routine is enabled. Holding no file lock, it waits for the task
  pilot, then for a slot with nothing else in flight; `detail` names the
  deadline and the fix.
  - The footprint rule is waived only when the pilot is off — clean absence or
    explicit disablement (every routine definition read and parsed, and none an
    enabled preparation routine) — and then the task runs beside other editing
    work.
  - A catalog that cannot be read, listed or parsed is not the pilot off:
    both guards stay, a multi-slot drain still runs the task only alone, and
    the drain reports the configuration problem on its task-pilot warning
    instead of reporting the pilot as off.

  - A `conflict_deferred` with `provenance` `unknown_footprint` is blocked by a
    running task with no footprint; `exclusive_reservation`, by such a task
    waiting to go alone. See
    [Prepare selectors](orchestration-pilot-admission.md#prepare-selectors-before-dispatching-under-traffic).
- `capacity.occupancy` splits occupied slots by activity — `lock_waiting`,
  `implementing`, `post_implementation`, or `unknown` — with the wrapper, task
  and descendant run IDs behind each. All slots `lock_waiting` means the drain
  is queued on itself, which the total cannot show. Phase comes only from
  durable run state; lacking it, phase is `unknown` with the reason.

```bash
orbit run history -j task_auto_pipeline
orbit run show <run_id>
```

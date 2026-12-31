# Operator attention: host, fleet and provider kinds

The attention kinds for hosts, fleet notices, residents, routines, the standing-drain keeper and provider limits, and runs stalled on memory. Review waits are in [attention-kinds-review.md](attention-kinds-review.md); friction and runtime kinds are in [attention-kinds.md](attention-kinds.md); red CI is in [attention-kinds-ci.md](attention-kinds-ci.md).

Contents:

- [Host health](#host-health)
- [Fleet notices](#fleet-notices)
- [Stalled residents](#stalled-residents)
- [Tripped routines](#tripped-routines)
- [Standing-drain keeper](#standing-drain-keeper)
- [Held ready tasks](#held-ready-tasks)
- [Parked locks](#parked-locks)
- [Provider-limit waits](#provider-limit-waits)
- [Stale owner base](#stale-owner-base)
- [Memory stalls](#memory-stalls)

## Host health

Local `host_unhealthy` reports failing or warning default `orbit doctor` workspace checks except those marked slow, which the `orbit attention` doctor read omits. This includes a follower's pull drain ending on protocol skew. Its severity is `critical` on the owner host only when a check errors; a result with warnings alone is `high`. On a federated read it also reports a registered host whose binary version or pull-protocol fingerprint differs from this one.

## Fleet notices

`notice_open` reports one item per effective-open fleet notice in the read workspace; closed and expired notices never appear, and each item's `since` is the notice's opening time. It is default-selected with the task-level kinds and `host_unhealthy`, and it is derived only on the workspace owner: a replica reports a `degraded` entry with code `source_unavailable` instead of notice items.

A resident's status line is never an item. Severity starts from the notice kind (`warn` and `incident` high, `maintenance` medium, `info` low) and steps up one level when the notice expires within two hours or its linked task sits terminal-but-unfinished (`rejected`, `archived`). `detail` carries `notice_kind`, the notice's own `scope` (`workspace` or `global`) and `expires_at`, and `reason` quotes the notice title.

`next` suggests `orbit.notice.show`, with `orbit.notice.close` (needing `reason`) as the follow-up. A notice with a linked task attaches its `task_id` ref and `task` metadata; a taskless notice carries only its `notice_id` ref and no `task` object, so the task filters (`status`, `tag`, `task`, `crew`, `orchestrator`) exclude it.

## Stalled residents

`resident_stalled` reports an active resident mandate (not paused, taken over, handed off or ended) with no checkpoint for twice its heartbeat, whose last three checkpoints are all `incomplete`, or whose workspace's cycle routine is disabled — no cycle can fire at all then, however recently it checkpointed. It is default-selected and derived only on the workspace owner.

Severity starts at medium and follows the age-bump ladder; `detail` carries `stall` and `last_checkpoint_at`, and `since` is the last checkpoint (or the first of the three incomplete ones). `next` suggests `orbit.resident.control` `wake` with `status_request` (needs `reason`), with `orbit.resident.show` as the follow-up.

When the workspace's resident cycle routine is disabled, the stall reason names that routine as the cause, `detail` carries `cycle_routine_disabled` and `cycle_routine_name`, and `next` instead suggests `orbit.routine.control` toggling that routine to enabled (no `reason` needed), since a `wake` cannot fire a cycle while the routine is off.

`resident_stalled` also covers a configured standing seat that the shift keeper could not fill (`detail.kind: "seat_unfilled"`, `refs.seat`, `detail.stall`, `detail.crew`, `detail.last_attempt_at`), suggesting `orbit.resident.show` on the seat and `orbit.resident.control` `pause` as the follow-up.

## Tripped routines

`routine_tripped` reports a routine whose circuit breaker is open on this host: its last three fires failed with the same error class, so the sweep stopped firing it. It is default-selected, high severity, and each checkout reports the routines its workspace defines. `detail` carries `error_class`, `last_run_id`, `trips` and `next_trial_at`; `since` is the trip time.

`next_trial_at` is the stored backoff expiry: it is not rewritten when a trial is admitted or a bypass is
requested, so it still shows the last backoff expiry while a trial runs or a bypass is pending. For the
trial phase and expected fire time, run `orbit routine show <name> --json` and read `breaker.trial_phase` and `breaker.trial_expected_at`; the plain and table output print neither. `trial_expected_at` is `null` when `trial_phase` is not `armed` or the routine waits for an event.

The sweep lets one trial fire through after a backoff (15 minutes, doubling per failed trial up to 4 hours) and on the first sweep after the host's Orbit build changes; a successful trial closes the breaker. `next` suggests `orbit routine breaker reset <name>` once the cause is fixed, with `orbit routine show <name>` and `orbit routine breaker bypass <name>` (one fire on the next sweep) as follow-ups.

## Standing-drain keeper

`drain_paused` and `drain_breaker_open` report the standing-drain keeper and exist only while `workflow.standing_drain.enabled` is set on the workspace owner; with the keeper off (the default) neither is ever raised. `drain_paused` (medium) reports a drain intent paused by hand for over 12 hours while `backlog` or `proposed` work waits; `detail` names `paused_by`, `source` and `reason`, and `since` is the pause.

`drain_breaker_open` (high) reports that the keeper stopped submitting because `max_failed_resubmits` of its drains ended failed or interrupted within an hour, and stays open until a hand start however much time passes; `detail` carries `failed_in_last_hour` (the failures inside the hour that tripped it) and `threshold`, and `since` is the newest failure.

Both are default-selected; `next` suggests starting a drain by hand (`orbit run auto --for 24h`), which lifts the pause or closes the breaker, with `orbit run readiness` as the follow-up. Reading them starts nothing.

## Held ready tasks

`held_ready` lists a `backlog` task that carries `no-drain` and would otherwise be ready: every dependency is `done`, it is not on a human crew and its `not_before` has passed. It appears once all of that has held for two hours, and only on the workspace owner. A `proposed` task is never listed. Only the tag is judged, so releasing the hold does not promise a drain starts the task: a footprint conflict, a busy crew or host routing can still make it wait.

With a hold recorded the item is low and stays low however old it is; `reason` is the hold's reason and release condition. With the tag alone it is medium, high after 24 hours, and `reason` is `tagged no-drain with no hold recorded`. `detail` carries `task_hold` (the record, or `null`) and `ready_since`, the latest of the move to `backlog`, the last dependency finishing, `not_before` and the hold's `set_at`.

`next` is `orbit.task.update` with `hold: {}`, which releases the hold and removes the tag. `also` offers `orbit run ship <id>` (runs the task once and keeps the hold) and `orbit.task.show`; with no hold recorded it also offers `orbit.task.update` with a `hold`, whose `needs` are `hold.reason` and `hold.until` (fields of the `hold` object).

Reading the card only derives the suggested action; it does not write either value. If the operator confirms the record-hold action, Attention requires both operator-provided values, adds them to the nested `hold` input and invokes `orbit.task.update` to record the hold. To see only unexplained holds, read `--kind held_ready --severity medium`. A replica degrades it like the other task-level kinds.

## Parked locks

`parked_lock` names a task that holds footprint locks while nobody moves it and keeps an otherwise
eligible task out of every drain. The holder is in `review`, or `in-progress` and tagged `no-drain`
(which no drain admits or supervises), and has been in that state for two hours.

A blocked task is a
`backlog` task whose dependencies are `done`, that is not tagged `no-drain` or on a human crew,
whose `not_before` has passed, and whose footprint overlaps the holder's at a point
`workflow.lock_modes` does not share: the overlap admission defers as `conflict_deferred`. It is
derived only on the workspace owner.

One item per holder: `task` is the holder, `since` is when it entered its state, and `reason` names
the state and the blocked tasks. `detail` carries `parked_as` (`review`, `review, no-drain` or
`in-progress, no-drain`), `parked_since`, `blocked` (up to 20 task ids) and `blocked_count`. It is
medium and rises with age. It clears when the holder leaves the state, releases its lock or no task
it blocks remains eligible.

`next` is `orbit.task.show` on the holder, with `orbit run readiness` as the follow-up. Attention
never moves the holder: finishing its review or returning it to `backlog` is the owner's call. A
replica degrades it like the other task-level kinds.

## Provider-limit waits

`provider_limit_wait` lists a `backlog` task that no live executor takes because
the crew it would run as is over a provider usage limit. It is the wait owner
readiness reports as `provider_limit`: an executor holding the crew back for a
live limit, where none of the live executors could run the crew, or another
member of its pool when the crew was drawn from one.

A follower executor is live when it declared what it can run in the last ten
minutes; the owner's declaration is live only while it is that fresh and its
declaring drain run is still running, so a fresh declaration from a stopped
owner drain does not count. With no live census row of its own, the owner's
current readings count as one more executor.

Only the workspace owner reports it; a replica degrades it like the other
task-level kinds.

It appears only once the task has waited at least an hour since it became ready and the limit resets more than an hour later. `ready` means it moved to `backlog`, its last dependency finished or its `not_before` passed. A shorter wait, or one whose reset is within the hour, raises nothing. A task tagged `no-drain`, scheduled ahead or with unfinished dependencies is not listed.

The item is low, medium after the first age threshold, then high. `reason` names the crew, the provider, the reset time and the host whose reading holds it. `detail` carries `crew`, `provider`, `reading` (the reading against the limit, as that host words it), `resets_at`, `host`, `pool_drawn` and `waiting_since`.

For a pool-drawn crew, `next` is `orbit.task.update` with `crew: ""`, which draws again from the task's pool; `also` offers setting another crew and `orbit.task.show`. For an explicit crew, `next` is `orbit.task.update` with `needs: ["crew"]` to set another crew. Waiting for the reset is always an option: the item clears by itself once the task can run. Reading attention changes nothing.

## Stale owner base

`delivery_stale_base` reports held deliveries when the owner base diverges from origin or a behind checkout has tracked changes. Inspect the owner-only commits and preserve them and any tracked work before reconciling the base and retrying. The item uses local remote-tracking refs and clears when the observed base is admissible or a later delivery on the same host and base succeeds.

A later delivery that is still running, or that fails or is held after its setup, does not clear it, because only a successful delivery records the admitted setup.

## Memory stalls

`run_stuck` also reports a run stalled on its own memory limit, however young, with `detail.cause` `memory_pressure` (the others are `dead_owner`, which wins over it, and `wall_clock_bound`). The kernel throttles a worker scope above its `MemoryHigh` instead of killing it, so the run is alive but does almost nothing except wait for memory. The reason names the run, the host and the minutes; `since` is when the stall began.

- It is raised after 10 minutes with every reading of the scope's `memory.pressure` `full avg300` at 80 or more, and clears below 50, when the run finishes, or when no reading confirms it for 15 minutes. High memory use without that pressure, or a short spike, raises nothing. A host without the reading (macOS, a worker with no scope, a kernel without pressure stall information) reports nothing.
- It appears on the workspace owner for a claimed run on another host too: that host's clock sweep reports the run to the owner about every 5 minutes, so a host with no enabled sweep clock, or an older Orbit on either side, reports nothing there. `host` is the machine running it, `detail.reported_at` the time of the last report, and `next` inspects it there. Severity is high, as for any held claim.
- Attention only reports it. Inspect the run, then decide: cancel it, or raise [`machine.worker_memory_high`](../../orbit-setup/references/operational-logs-containment.md#worker-resource-containment) for later runs.

The same reports keep a live run's claim from being recovered by mistake: an expired reservation does not mean the run is dead. `claim_stale` sets `detail.run_alive` when the bound run is known to be alive (probed on this host, or reported by its own host within 15 minutes), and then `next` inspects the run instead of recovering the claim.

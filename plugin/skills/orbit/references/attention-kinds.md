# Operator attention: item kinds

Contents:

- [Review waits](#review-waits)
- [Red CI](#red-ci)
- [Untriaged friction](#untriaged-friction)
- [Runtime kinds](#runtime-kinds)
- [Host health](#host-health)
- [Fleet notices](#fleet-notices)
- [Stalled residents](#stalled-residents)
- [Tripped routines](#tripped-routines)
- [Standing-drain keeper](#standing-drain-keeper)
- [Held ready tasks](#held-ready-tasks)
- [Provider-limit waits](#provider-limit-waits)
- [Stale owner base](#stale-owner-base)

## Review waits

`review_waiting` also lists a task still in `review` whose newest delivery run ended `held` on a `delivery_*` refusal, or whose completion is held by a current `completion.hold` rule. A live delivery run (`pending`, `running` or `retrying`) produces neither of these, and a review task with no such hold and no settled review certificate still produces no `review_waiting` item.

`detail.waiting_on` is `delivery_hold` or `completion_hold`.

A delivery hold names the refusal code (`detail.code`), the pull request (`detail.pr_number` and `refs.pr_number`) and the run (`detail.run_id` and `refs.run_id`); for `delivery_forge_observation_unavailable` its `next` is `orbit.run` action `resume` with command `orbit --workspace '<ws>' job resume <run>`, and for any other `delivery_*` code it is `orbit.run` action `show` with command `orbit --workspace '<ws>' run show <run>`, each carrying `input` `{id: <run>, workspace: <ws>}`.

A completion hold names the rule (`detail.rule`), the field, the configured value and what matched (`detail.field`, `detail.pattern`, `detail.matched`); `next` is to merge the pull request and approve the task. A delivery hold is reported ahead of a completion hold on the same task.

A completion hold is low severity; a delivery hold is medium. Reading attention does not resume a run, merge a pull request or approve a task. The settled-certificate cases are unchanged: `waiting_on` `approval` (approve the review) or `review_budget` (reset the budget).

`review_delivery_stalled` lists a task in `review` with an open delivery PR
and no active delivery or repair. An owner landing stop or a recorded
base-suspect or base-red hold can appear immediately. A conflicting PR or a
failed required check qualifies after 30 minutes, measured from the later of
the head ref update and the last completed check on that head. Severity
starts at medium and rises through the regular age thresholds. The item
names the PR, head and blocker. Check the suggested action to re-dispatch
stopped landing when the base is green or repair the PR otherwise. The
same state supplies the task board pill and detail banner. It clears
when repair starts, the PR closes or merges, or the task leaves review.

## Red CI

`ci_red` reads the provider behind `github.run.list` for the workspace base branch, cached per workspace for 60 seconds and bounded by a 10-second source timeout. The current base-branch head is the fetched remote-tracking branch (`origin/<base>`), not the local branch, which can lag behind it; advancing that head invalidates the cache. When no fetched head is available the source degrades as `source_unavailable` instead of treating any reported head as current.

Workflows are told apart by the provider's workflow id, so two workflow files that share a display name are decided separately (run numbers count per workflow); `detail.workflow` keeps the display name, and a provider that supplies no id falls back to the name. A workflow with a completed run on the current base-branch head is decided by its newest such run.

A workflow whose runs on the current head are all still pending is decided by its newest completed run on the base branch visible in the 100-run branch listing, whatever head it ran on, so a base that keeps landing while red stays red behind its pending newest head, and a newer green completion clears it; `detail.reported_head_sha` names the run's head and `detail.base_head_sha` the current head.

When the 100-run branch listing is full and a workflow pending on the current head has no completed result in that listing, Orbit issues one filtered follow-up per such workflow — its newest completed runs on the base branch by numeric workflow id — within the same 10-second source deadline, then re-decides candidates over the combined runs. A usable recovered completion clears the degradation: a newer green completion clears the item and a `failure`/`timed_out` reports the recovered run. Recovered runs join the cached 60-second listing, so a cached read reuses them without a provider call.

If no usable completion is recovered, the workflow gets a workflow-specific degraded entry with code `source_unavailable`. Its `subject` uses the same key as workflow grouping: `id:<workflow_id>` for any supplied workflow ID, numeric or nonnumeric; `name:<workflow>` when the ID is absent but the workflow name is present; or `run:<run_id>` when neither is present. A filtered lookup is attempted only when the workflow ID is numeric. The degraded entry remains when no numeric ID is available, the deadline expires first, or the filtered read fails or returns no qualifying completed run (matching ID and branch, with conclusion, run ID and timestamp).

A workflow with no run on the current head is not decided: an older head's result alone is not current, and pending or unknown observations are never green. The deciding run of a workflow that failed or timed out is high severity and critical after both age thresholds. Its `since` is that run's `updated_at`, or its `created_at` when the provider supplies no usable update time. `detail.since_source` names the field used (`updated_at` or `created_at`), and `detail.since_is_proxy: true` labels it an onset-time proxy, not an exact completion timestamp.

When a CI-sweep repair task already exists for the failing run, `refs.task_id` names it and `next` shows that task; otherwise `next` is `github.run.view`. While a task commit is pending, the repair-task lookup is skipped rather than settling the pending commit: the red item still reports the failing run with `github.run.view`, and a `source_unavailable` degraded entry for `ci_red` names the pending commit as the reason the association is unavailable.

Missing provider authentication or a timeout yields `degraded` code `source_unavailable` without failing the call; on the workspace owner, a workspace with no recognisable remote contributes nothing and no degradation; a direct read on a replica checkout degrades with `source_unavailable` before the remote is checked, whether or not it has one; a candidate read (Orbit's own fan-out) on a replica contributes nothing and no degradation. `--exclude-kind ci_red` makes no provider call.

## Untriaged friction

`friction_untriaged` lists friction records still `open`, with `since` at `created_at`, low severity (medium after the first age threshold), and `next` as `orbit.friction` action `update` with `status: triaged`. Triaged and resolved records are not listed.

## Runtime kinds

Runtime kinds read stored runs without reconciliation. `run_failed` reports recent failed,
timed-out or interrupted runs, suppressing older attempts superseded by a newer submission
of the same job/task and runs already named by a blocked item. On the workspace owner a run
whose task is terminal is omitted.

A replica cannot read the owner's task status, so a failed
run that names a task is still listed and `run_failed` is `degraded` with code
`source_unavailable` (task records on a replica are not authoritative; read the workspace
owner). A failed run that names no task is not degraded for that reason.

A failed PR watcher is marked `detail.superseded` and directs the reader to the current task when the owner task points to a newer verified delivery for that task. The current attempt and unverified run IDs retain ordinary advice.
`detail.held_claim`
is true only while a claim for the run is still live. `detail.claimed_leaf` is true when the
run was a claimed leaf, including after the claim settled as `failed`, `landed` or `revoked`.
A settled claim does not present as held. Severity is high when `held_claim` is true.

`run_stuck` detects a gone
owner before reconciliation or a run beyond its bound:

- a run that declares a deadline (a
  drain's stamped or extended window, or an explicit deadline/timeout in its input) is stuck
  only past that deadline plus 120 minutes, or when its pipeline `updated_at` or step activity
  has stalled for 120 minutes — a drain inside its window whose pipeline is still advancing is
  not stuck, and its item names `declared_deadline` and `last_progress_at`;
- a run that declares
  no bound is stuck beyond 120 minutes.

Each item carries `detail.owner_liveness`: `alive`, `stopped`, or `unknown`.
`unknown` means the owner cannot be judged here, including a foreign PID
namespace or an unavailable platform probe; it is not evidence of either life
or death. The cause and recovery advice remain unchanged.

`detail.current_step_id` and `detail.current_step_status` name the latest
recorded step and its state. `current_step_source` is `step_row` for a persisted
step row, `audit` when no step row exists but the run's step-lifecycle audit
trail records a step (with null status while still in flight), or `none` when no
step is recorded (both fields null). No step is inferred, and no step output or
log text is included.

Linux uses
`/proc` start identity with PID-namespace fencing; macOS uses libproc with a bounded `ps`
fallback. Unavailable identity is not proof of death; the age bound still applies. Active
runs remain visible beyond the 48-hour failure window.

`claim_stale` uses owner-side claim inspection and says “possibly stale”: reservation expiry,
a missing/terminal local bound run, unresolved merge intent or invalidated landing are
diagnostics. A remote run missing locally proves nothing.

Its recovery advice uses
`orbit.task.recover` action `recover_claim`, with `claim_id` and `workspace` known; `needs` declares `reason`,
`request_key`, `expected_phase` and `status` (a status the task lifecycle allows, such as blocked or backlog). Read `detail.phase` and inspect
the claim before supplying operator inputs. The advice's summary says who may call it: an
operator, or a resident cycle holding `recover` once the reservation has expired and the
claiming host reports no live run. Attention never executes recovery, resume or
cancellation. Generic resume advice preserves the action's ordinary admission guards.

## Host health

Local `host_unhealthy` reports failing or warning default `orbit doctor` workspace checks, which include a follower's pull drain ending on protocol skew. Its severity is `critical` on the owner host only when a check errors; a result with warnings alone is `high`. On a federated read it also reports a registered host whose binary version or pull-protocol fingerprint differs from this one.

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

The sweep lets one trial fire through after a backoff (15 minutes, doubling per failed trial up to 4 hours) and on the first sweep after the host's Orbit build changes; a successful trial closes the breaker. `next` suggests `orbit routine breaker reset <name>` once the cause is fixed, with `orbit routine show <name>` and `orbit routine breaker bypass <name>` (one fire on the next sweep) as follow-ups.

## Standing-drain keeper

`drain_paused` and `drain_breaker_open` report the standing-drain keeper and exist only while `workflow.standing_drain.enabled` is set on the workspace owner; with the keeper off (the default) neither is ever raised. `drain_paused` (medium) reports a drain intent paused by hand for over 12 hours while `backlog` or `proposed` work waits; `detail` names `paused_by`, `source` and `reason`, and `since` is the pause.

`drain_breaker_open` (high) reports that the keeper stopped submitting because `max_failed_resubmits` of its drains ended failed or interrupted within an hour, and stays open until a hand start however much time passes; `detail` carries `failed_in_last_hour` (the failures inside the hour that tripped it) and `threshold`, and `since` is the newest failure.

Both are default-selected; `next` suggests starting a drain by hand (`orbit run auto --for 24h`), which lifts the pause or closes the breaker, with `orbit run readiness` as the follow-up. Reading them starts nothing.

## Held ready tasks

`held_ready` lists a `backlog` task that carries `no-drain` and would otherwise be ready: every dependency is `done`, it is not on a human crew and its `not_before` has passed. It appears once all of that has held for two hours, and only on the workspace owner. A `proposed` task is never listed. Only the tag is judged, so releasing the hold does not promise a drain starts the task: a footprint conflict, a busy crew or host routing can still make it wait.

With a hold recorded the item is low and stays low however old it is; `reason` is the hold's reason and release condition. With the tag alone it is medium, high after 24 hours, and `reason` is `tagged no-drain with no hold recorded`. `detail` carries `task_hold` (the record, or `null`) and `ready_since`, the latest of the move to `backlog`, the last dependency finishing, `not_before` and the hold's `set_at`.

`next` is `orbit.task.update` with `hold: {}`, which releases the hold and removes the tag. `also` offers `orbit run ship <id>` (runs the task once and keeps the hold) and `orbit.task.show`; with no hold recorded it also offers `orbit.task.update` with a `hold`, whose `needs` are `reason` and `until`. Attention never writes either text. To see only unexplained holds, read `--kind held_ready --severity medium`. A replica degrades it like the other task-level kinds.

## Provider-limit waits

`provider_limit_wait` lists a `backlog` task that no live executor takes because the crew it would run as is over a provider usage limit. It is the wait owner readiness reports as `provider_limit`: an executor holding the crew back for a live limit, where none of the live executors could run the crew, or another member of its pool when the crew was drawn from one. A follower executor is live when it declared what it can run in the last ten minutes; the owner's declaration is live only while it is that fresh and its declaring drain run is still running, so a fresh declaration from a stopped owner drain does not count. With no live census row of its own, the owner's current readings count as one more executor. Only the workspace owner reports it; a replica degrades it like the other task-level kinds.

It appears only once the task has waited at least an hour since it became ready and the limit resets more than an hour later. `ready` means it moved to `backlog`, its last dependency finished or its `not_before` passed. A shorter wait, or one whose reset is within the hour, raises nothing. A task tagged `no-drain`, scheduled ahead or with unfinished dependencies is not listed.

The item is low, medium after the first age threshold, then high. `reason` names the crew, the provider, the reset time and the host whose reading holds it. `detail` carries `crew`, `provider`, `reading` (the reading against the limit, as that host words it), `resets_at`, `host`, `pool_drawn` and `waiting_since`.

For a pool-drawn crew, `next` is `orbit.task.update` with `crew: ""`, which draws again from the task's pool; `also` offers setting another crew and `orbit.task.show`. For an explicit crew, `next` is `orbit.task.update` with `needs: ["crew"]` to set another crew. Waiting for the reset is always an option: the item clears by itself once the task can run. Reading attention changes nothing.

## Stale owner base

`delivery_stale_base` reports held deliveries when the owner base diverges from origin or a behind checkout has tracked changes. Inspect the owner-only commits and preserve them and any tracked work before reconciling the base and retrying. The item uses local remote-tracking refs and clears when setup admits again.

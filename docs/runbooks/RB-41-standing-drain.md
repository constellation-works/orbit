---
id: RB-41-standing-drain
type: runbook
summary: Read the recorded drain intent and keep a drain going with the opt-in standing drain keeper, its breaker and its audit events.
reader: "an operator who wants a workspace to keep draining without being restarted by hand"
question: "what drain intent is recorded, and how does the standing drain keeper resubmit drains?"
tags: [operations, distributed-drain, standing-drain]
paths: ["crates/orbit-core/src/app/run/standing_drain_keeper.rs", "crates/orbit-core/src/app/doctor/standing_drain.rs", "crates/orbit-store/src/repository/drain_intent.rs"]
related_features: [standing-drain]
related_artifacts: []
last_validated: 2026-11-29
---

# Keep a Drain Going with the Standing Drain Keeper

Use this runbook to read a workspace's drain intent and to keep a drain going with the standing drain keeper. Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) first.

## Drain intent (standing drain phase 1)

Each workspace records one drain intent in its store, beside its drain runs
([design](../design/standing-drain/2_design.md)):

- `off`: the default. No drain has been started or stopped by hand since the
  intent existed.
- `paused`: the last hand action was a stop. `orbit run auto --stop`, the
  dashboard's Stop, the desktop control's Stop and the `orbit.workflow` auto
  stop record it, with who stopped it (the acting identity), from which surface,
  the reason if one was given, and when. A stop records the pause even when no
  drain was live. Only the `orbit.workflow` auto stop (and the desktop control,
  which uses the same handler) accepts `force`, which also cancels live drains
  in flight; the force setting does not change whether the pause is recorded.
  `orbit run auto` has no `--force` flag, the dashboard's Stop takes none, and
  `orbit run cancel --force` does not record a pause.
- `on`: the last hand action was a start. `orbit run auto` from the CLI, the
  dashboard or MCP records it, and so does `orbit run auto --pull` on a replica.
  A routine-submitted run records nothing.

Recording the intent changes no drain behaviour. Only the opt-in keeper
([phase 2](#standing-drain-keeper-phase-2)) reads it, and only while
`workflow.standing_drain.enabled` is set; with the keeper off (the default) nothing
starts, extends or refuses a drain because of it, on any workspace or host, and
no attention item is raised. If the write fails, the stop or start still
succeeds and the failure is logged.

Where to read it:

- `orbit run readiness --json` has a `drain_intent` object: `intent` (`off`,
  `on` or `paused`), and, once recorded, `by`, `source`, `at` and `reason`. An
  unreadable row reports `intent: "unknown"` with `error`. The human output
  prints a `Drain intent:` line.
- The dashboard's Auto-drain card shows a pause, with who and when, in every
  phase. While no drain is live it also shows `Intent on` or `Intent off`.
- `orbit doctor` on the owner host has a `standing-drain` row (`skipped` on a
  replica). It names the intent and reports the time over the last 7 UTC days,
  today included, when `backlog` or `proposed` work existed but no auto drain
  held an admission window. It also gives the same time summed per waiting
  task (task-hours), the hours drains admitted, and one figure per UTC day. This
  daily series is the idle-with-work figure a perf review can read
  (`orbit doctor --json`, row `standing-drain`).

The idle figure is rebuilt on each read from task status histories and drain
runs. A drain's admission window runs from its start until its deadline, an
admissions stop, a cancel or its end, whichever comes first. The figure counts
every `backlog` and `proposed` task as waiting, including those held by unmet
dependencies or pilot refusals, so it is a ceiling on idle time with admissible
work.

## Standing drain keeper (phase 2)

The keeper is off by default on every workspace and host. Turning it on
(`workflow.standing_drain.enabled = true`) and choosing its flags, including
`approve_proposed`, is the operator's (Daniel's) decision. No agent session sets
it on a live host, for a test or otherwise; QA uses a disposable home. Keys and
defaults: [configuration reference](../config/03-workflow.md#workflowstanding_drain--the-opt-in-drain-keeper).

While it is enabled, each clock tick on the workspace's owner host checks, after
the clock's upgrade resume, whether to submit one drain. It submits only when all
of these hold:

- the drain intent is `on` (a hand start set it), never `paused` or `off`;
- this checkout is the owner (a replica never submits);
- no `workspace_auto_pipeline` run is pending or running, and the newest one is not `held`;
- a `backlog` or `proposed` task is waiting;
- `min_resubmit_interval` (default 10 min) has passed since the newest drain ended;
- the crash breaker is closed: no `max_failed_resubmits` (default 3) keeper drains
  ended `failed` or `interrupted` within one hour of each other since the last hand
  start. The breaker latches: once tripped it stays open however much time passes,
  until a hand start. Upgrade interruptions do not count.

The drain goes through `orbit run auto`'s own submission path and admission
ladder. Its window, concurrency, `complete`, `approve_proposed` and `auto_fix`
come from config, never from the previous run. Its trigger names the routine
`standing-drain-keeper`, so `orbit run history` shows that name, and a keeper
submission leaves the drain intent unchanged. A window end or a crash does not
pause, so the keeper resubmits after the interval. A pending host shutdown holds
it like every other clock submission.

Audit events (`orbit audit` tool names):

- `drain.keeper.submit`: `run_id`, `window_seconds`, `concurrency` (`null` uses the
  job default), `complete`, `approve_proposed`, `auto_fix`.
- `drain.keeper.skip`: the same flags plus `reason`, one of `intent_off`,
  `intent_paused`, `drain_live`, `drain_held`, `min_resubmit_interval`, `no_work`,
  `breaker_open`, or `submit_refused` (a refused submission, recorded as a failure
  with the error). A skip is recorded when its reason differs from the keeper's
  previous decision, not on every tick.

Where to read it while it is enabled:

- `orbit run readiness --json` → `drain_keeper`: `enabled`, `flags`,
  `min_resubmit_interval_seconds`, `breaker` (`open`, `failed_in_last_hour` (the failures
  inside the hour that tripped it, once open), `threshold`) and `last_decision`. The human output adds a
  `Standing-drain keeper:` line. With the keeper off, `drain_keeper` is
  `{"enabled": false}` and no line is printed.
- The owner's `orbit doctor` `standing-drain` row adds the effective flags, the
  breaker and the last decision.
- Attention: `drain_paused` (medium) when the intent has been `paused` for over
  12 hours while work waits, and `drain_breaker_open` (high) while the breaker is
  open. Neither kind is ever raised while the keeper is off.

To pause the keeper, stop the drain (`orbit run auto --stop`); it stays paused
until someone starts a drain by hand. To close an open breaker, find why the
keeper's drains failed (`orbit run history`), then start a drain by hand. To turn
the keeper off, set `workflow.standing_drain.enabled = false`; the next tick stops
submitting. A live keeper drain keeps running until its window ends or it is stopped.

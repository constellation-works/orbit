---
id: RB-41-standing-drain
type: runbook
summary: Read the recorded drain intent and keep a drain going with the opt-in standing drain keeper, its breaker and its audit events.
reader: "an operator who wants a workspace to keep draining without being restarted by hand"
question: "what drain intent is recorded, and how does the standing drain keeper resubmit drains?"
tags: [operations, distributed-drain, standing-drain]
paths: ["crates/orbit-core/src/app/run/submit/standing_drain_keeper.rs", "crates/orbit-core/src/app/doctor/standing_drain.rs", "crates/orbit-store/src/repository/drain_intent.rs"]
related_features: [standing-drain]
related_artifacts: []
last_validated: 2026-11-29
created_date: 2026-12-10
---

# Keep a Drain Going with the Standing Drain Keeper

Inspect the workspace's recorded drain intent and how the opt-in standing drain keeper uses it to resubmit drains. Use this when a drain ended and nothing restarted it, or before letting a workspace keep draining on its own.

```sh
orbit run readiness --json
```

The output has a `drain_intent` object and a `drain_keeper` object. A drain is one `orbit run auto` run that admits waiting tasks. Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) first.

**On this page**

- [Read the recorded drain intent](#read-the-recorded-drain-intent)
- [Understand the standing drain keeper](#understand-the-standing-drain-keeper)
- [Pause the keeper, close the breaker or turn it off](#pause-the-keeper-close-the-breaker-or-turn-it-off)

<a id="drain-intent-standing-drain-phase-1"></a>

## Read the recorded drain intent

Each workspace records one drain intent in its store, beside its drain runs ([design](../design/standing-drain/2_design.md)). Recording it changes no drain behaviour.

### Where to read it

- `orbit run readiness --json` has a `drain_intent` object. Its `intent` is `off`, `on` or `paused`.
- Once an intent is recorded, the object also has `by`, `source`, `at` and `reason`.
- An unreadable row reports `intent: "unknown"` with `error`.
- The human output prints a `Drain intent:` line.
- The dashboard's Auto-drain card shows a pause, with who and when, in every phase. While no drain is live it also shows `Intent on` or `Intent off`.
- `orbit doctor --check standing-drain` on the owner host reports its row. It is `skipped` on a replica.

The doctor row names the intent. It also reports the time over the last 7 UTC days, today included, when `backlog` or `proposed` work existed but no auto drain held an admission window.

The row gives that time summed per waiting task (task-hours), the hours drains admitted, and one figure per UTC day. This daily series is the idle-with-work figure a perf review can read with `orbit doctor --check standing-drain --json`.

### What each intent means

| Intent | Set by | What it records |
|---|---|---|
| `off` | The default. | No drain has been started or stopped by hand since the intent existed. |
| `paused` | A hand stop: `orbit run auto --stop`, the dashboard's Stop, the desktop control's Stop, or the `orbit.workflow` auto stop. | Who stopped it (the acting identity), from which surface, the reason if one was given, and when. It is recorded even when no drain was live. |
| `on` | A hand start: `orbit run auto` from the CLI, the dashboard or MCP, or `orbit run auto --pull` on a replica. | The last hand action was a start. A routine-submitted run records nothing. |

### What recording the intent does

Only the opt-in keeper ([below](#standing-drain-keeper-phase-2)) reads the intent, and only while `workflow.standing_drain.enabled` is set.

- With the keeper off (the default), nothing starts, extends or refuses a drain because of the intent. This holds on any workspace or host.
- No attention item is raised while the keeper is off.
- If the write fails, the stop or start still succeeds and the failure is logged.

### How a stop relates to force

- Only the `orbit.workflow` auto stop accepts `force`, and so does the desktop control, which uses the same handler. `force` also cancels live drains in flight.
- The `force` setting does not change whether the pause is recorded.
- `orbit run auto` has no `--force` flag, and the dashboard's Stop takes none.
- `orbit run cancel --force` does not record a pause.

### How the idle figure is counted

The idle figure is rebuilt on each read from task status histories and drain runs.

A drain's admission window runs from its start until the first of its deadline, an admissions stop, a cancel or its end.

The figure counts every `backlog` and `proposed` task as waiting, including those held by unmet dependencies or pilot refusals. It is therefore a ceiling on idle time with admissible work.

<a id="standing-drain-keeper-phase-2"></a>

## Understand the standing drain keeper

The keeper is off by default on every workspace and host. Keys and defaults are in the [configuration reference](../config/22-workflow-concurrency.md#let-the-clock-start-drains).

### Who may turn it on

Turning it on (`workflow.standing_drain.enabled = true`) and choosing its flags, including `approve_proposed`, is the operator's (the owner's) decision.

No agent session sets it on a live host, for a test or otherwise. QA uses a disposable home.

### When it submits a drain

While it is enabled, each clock tick on the workspace's owner host checks, after the clock's upgrade resume, whether to submit one drain. It submits only when all of these hold:

- the drain intent is `on` (a hand start set it), never `paused` or `off`;
- this checkout is the owner (a replica never submits);
- no `workspace_auto_pipeline` run is pending or running, and the newest one is not `held`;
- a `backlog` or `proposed` task is waiting;
- `min_resubmit_interval` (default 10 min) has passed since the newest drain ended;
- the crash breaker is closed.

### How the crash breaker works

The breaker is open when `max_failed_resubmits` (default 3) keeper drains ended `failed` or `interrupted` within one hour of each other since the last hand start.

The breaker latches. Once tripped it stays open however much time passes, until a hand start. Upgrade interruptions do not count.

### What a keeper drain is

The drain goes through `orbit run auto`'s own submission path and admission ladder.

- Its window, concurrency, `complete`, `approve_proposed` and `auto_fix` come from config, never from the previous run.
- Its trigger names the routine `standing-drain-keeper`, so `orbit run history` shows that name.
- A keeper submission leaves the drain intent unchanged.
- A window end or a crash does not pause, so the keeper resubmits after the interval.
- A pending host shutdown holds it like every other clock submission.

### Audit events

These are the `orbit audit` tool names:

- `drain.keeper.submit`: `run_id`, `window_seconds`, `concurrency` (`null` uses the job default), `complete`, `approve_proposed`, `auto_fix`.
- `drain.keeper.skip`: the same flags plus `reason`. A skip is recorded when its reason differs from the keeper's previous decision, not on every tick.

The `reason` is one of these:

| Reason | Meaning |
|---|---|
| `intent_off` | No intent is recorded. |
| `intent_paused` | The last hand action was a stop. |
| `drain_live` | A drain is pending or running. |
| `drain_held` | The newest drain is `held`. |
| `min_resubmit_interval` | The interval since the newest drain ended has not passed. |
| `no_work` | No `backlog` or `proposed` task is waiting. |
| `breaker_open` | The crash breaker is open. |
| `submit_refused` | The submission was refused. It is recorded as a failure with the error. |

### Where to read its state

These show the keeper's state while it is enabled:

- `orbit run readiness --json` has `drain_keeper`, with `enabled`, `flags`, `min_resubmit_interval_seconds`, `breaker` and `last_decision`.
- `breaker` holds `open`, `threshold` and `failed_in_last_hour`. Once the breaker is open, `failed_in_last_hour` is the failures inside the hour that tripped it.
- The human output adds a `Standing-drain keeper:` line.
- With the keeper off, `drain_keeper` is `{"enabled": false}` and no line is printed.
- `orbit doctor --check standing-drain` on the owner adds the effective flags, the breaker and the last decision.

Two attention kinds report it. Neither is ever raised while the keeper is off.

- `drain_paused` (medium): the intent has been `paused` for over 12 hours while work waits.
- `drain_breaker_open` (high): the breaker is open while the intent is `on`.

## Pause the keeper, close the breaker or turn it off

| Goal | Do this | What follows |
|---|---|---|
| Pause the keeper | Stop the drain with `orbit run auto --stop`. | It stays paused until someone starts a drain by hand. |
| Close an open breaker | Find why the keeper's drains failed with `orbit run history`, then start a drain by hand. | The hand start closes the breaker. |
| Turn the keeper off | Set `workflow.standing_drain.enabled = false`. | The next tick stops submitting. A live keeper drain keeps running until its window ends or it is stopped. |

# Configuration: the standing-drain keeper

## Contents

- [Standing-drain keeper](#standing-drain-keeper)

## Standing-drain keeper

The standing-drain keeper is an opt-in job on the workspace's owner host.
While enabled, each clock tick can submit one bounded
`workspace_auto_pipeline` drain, through the same path and admission ladder as
`orbit run auto`. It admits no task itself; its flags come from the
`workflow.standing_drain.*` keys below, never the previous run. It is off by
default on every workspace and host; off, nothing is submitted and no keeper
attention item appears.

Turning `enabled` on, and setting `approve_proposed`, is the operator's
decision, like creating a routine: `enabled` lets the clock start drains with
nobody present, and `approve_proposed` lets those drains approve work. No
agent session sets either on a live host; exercise the keeper in a disposable
home.

Each tick submits only when all hold:

- The drain intent is `on`, recorded by a hand start (`orbit run auto` from
  the CLI, dashboard or MCP). Intent never recorded (`off`) or a last hand
  stop (`paused`) is not acted on, so enabling the keeper alone starts
  nothing.
- This checkout is the owner; a replica never submits.
- No auto drain is pending or running, and the newest is not `held`.
- A `backlog` or `proposed` task is waiting.
- `min_resubmit_interval` has passed since the newest drain ended.
- The crash breaker is closed.

The keeper never resumes a pause. A hand stop (`orbit run auto --stop`, or the
dashboard's Stop) records intent `paused`; only a hand start clears it. A
window end or crashed drain does not pause: the keeper resubmits after
`min_resubmit_interval`. The crash breaker opens once `max_failed_resubmits`
keeper drains end `failed` or `interrupted` within one hour of each other
since the last hand start; an upgrade interruption does not count.

Once open, the breaker stays open indefinitely, and the keeper submits nothing
until a person starts a drain by hand.

| Key | Default | Valid range | Effect |
|---|---|---|---|
| `workflow.standing_drain.enabled` | `false` | `true` or `false` | Lets the keeper submit drains on the owner's clock. |
| `workflow.standing_drain.window` | `"24h"` | `1m` to `24h` | Window of each keeper drain, the `run auto --for` value. Advanced. |
| `workflow.standing_drain.concurrency` | unset | `1` to `64` | Worker ceiling of each keeper drain. Unset uses the drain job's default, like `run auto` without `--concurrency`; the forecast mode stays `machine.auto_concurrency.mode`. Advanced. |
| `workflow.standing_drain.complete` | `false` | `true` or `false` | Keeper drains land shipped tasks and mark them `done`, like `run auto --complete`. Advanced. |
| `workflow.standing_drain.approve_proposed` | `false` | `true` or `false` | Keeper drains approve `proposed` tasks that pass the task pilot, like `run auto --approve-proposed`. Operator decision. Advanced. |
| `workflow.standing_drain.auto_fix` | `false` | `true` or `false` | Keeper drains repair failing checks and conflicts on their PRs, like `run auto --auto-fix`. Advanced. |
| `workflow.standing_drain.min_resubmit_interval` | `"10m"` | `1m` to `24h` | Least time from the newest drain's end to the next submission. Advanced. |
| `workflow.standing_drain.max_failed_resubmits` | `3` | `1` to `100` | Keeper drains that may end `failed` or `interrupted` within one hour before the crash breaker opens. Advanced. |

Read back effective values with `orbit config get`. Durations print in
seconds, so the defaults read `86400` (`window`) and `600`
(`min_resubmit_interval`); an unset `concurrency` prints `null`.

Enable or change values from the owner's registered checkout. `orbit config
set` writes workspace configuration by default; `--global` writes the global
file:

```bash
orbit config set workflow.standing_drain.enabled true
orbit config set workflow.standing_drain.window 12h               # optional, advanced
orbit config set workflow.standing_drain.approve_proposed true    # only if the operator decides
```

Settings are re-read each tick, so a change applies at the next tick without a
restart.

To turn the keeper off:

```bash
orbit config set workflow.standing_drain.enabled false
```

The next tick stops submitting. A running keeper drain continues until its
window ends or it is stopped. To stop it and record a pause the keeper will
not resume, run `orbit run auto --stop`; only a hand start (`orbit run auto`)
clears that pause.

Verify:

```bash
orbit config get workflow.standing_drain.enabled
orbit doctor --check standing-drain
orbit run readiness --json
```

- `orbit doctor --check standing-drain` prints the `standing-drain` row on the
  owner host (`skipped` on a replica), naming the drain intent and how long
  work waited with no drain admitting it over the last seven UTC days. While
  the keeper is enabled, it also shows the effective flags, the breaker and
  the last decision.
- `orbit run readiness --json` has a `drain_intent` object (`intent` is
  `off`, `on` or `paused`) and a `drain_keeper` field: `{"enabled": false}`
  while off; while on, `enabled`, `flags`, `min_resubmit_interval_seconds`,
  `breaker` (`open`, `failed_in_last_hour` and `threshold`) and
  `last_decision`. Human output adds a `Standing-drain keeper:` line only
  while on.

Each submission leaves a `drain.keeper.submit` audit event. A skip leaves
`drain.keeper.skip` with a `reason` (`intent_off`, `intent_paused`,
`drain_live`, `drain_held`, `min_resubmit_interval`, `no_work`,
`breaker_open` or `submit_refused`), only when the reason differs from the
previous decision, not every tick. List them with `orbit audit list --tool
drain.keeper.submit` or `--tool drain.keeper.skip`.

Two attention kinds report the keeper while enabled: `drain_paused` (medium)
when intent has been `paused` over 12 hours while work waits, and
`drain_breaker_open` (high) while the breaker is open. Neither is raised while
the keeper is off. See [Attention](../../orbit/references/attention-kinds-hosts.md#standing-drain-keeper).

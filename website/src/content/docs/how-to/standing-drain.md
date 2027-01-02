---
title: Keep a drain running
description: "Enable the standing-drain keeper so the owner host's clock starts bounded windows automatically, control drain intent, and clear an open crash breaker."
reader: "an operator who wants Orbit to keep draining a backlog automatically"
question: "how do I keep a drain running?"
---

Enable the standing-drain keeper so the owner host's
[scheduler clock](/how-to/recurring-work/) submits bounded
[delivery windows](/how-to/continuous-delivery/) automatically while work is
waiting and drain intent is `on`.

The keeper is opt-in: `workflow.standing_drain.enabled` defaults to `false`,
and enabling it is an operator decision. When enabled, the owner host's clock
may submit one bounded drain on each tick. A replica never submits keeper
drains.

## Start and pause drain intent

The keeper acts only when the workspace's drain intent is `on`:

- **Start by hand** (`orbit run auto`, **Drain → Start** in the dashboard, or
  MCP `orbit.workflow` `auto`): sets drain intent to `on`, so the keeper
  submits windows while work waits.
- **Stop by hand** (`orbit run auto --stop` or **Stop** in the dashboard): sets
  drain intent to `paused`. The keeper does not resume a pause; start a drain
  by hand to set intent back to `on`.
- **Never started**: intent is `off`, and the keeper leaves the workspace alone.

A window ending or a drain crashing leaves intent `on`.

## What the keeper submits

On each owner clock tick, the keeper submits only when it is enabled, intent is
`on`, `backlog` or `proposed` work is waiting, no drain is pending or running,
the newest drain is not held, the minimum interval has passed since that drain
ended, and the crash breaker is closed.

The drain still uses the normal admission rules. Its window and options come
from these settings, not from the last hand-started drain:

| Key | Default | Effect |
|---|---|---|
| `workflow.standing_drain.enabled` | `false` | Lets the owner's clock submit bounded drains. Enabling it is an operator decision. |
| `workflow.standing_drain.window` | `"24h"` | Length of each drain window (`1m`–`24h`). |
| `workflow.standing_drain.concurrency` | unset | Worker limit (`1`–`64`); unset uses the drain default of 5. |
| `workflow.standing_drain.complete` | `false` | Marks shipped tasks `done`, as `orbit run auto --complete` does. |
| `workflow.standing_drain.approve_proposed` | `false` | Lets the drain approve `proposed` tasks that pass the task pilot. Enabling it is an operator decision. |
| `workflow.standing_drain.auto_fix` | `false` | Lets the drain repair failed checks and conflicts on its pull requests. |
| `workflow.standing_drain.min_resubmit_interval` | `"10m"` | Minimum time after the newest drain ends before another submission (`1m`–`24h`). |
| `workflow.standing_drain.max_failed_resubmits` | `3` | Failure threshold for the crash breaker (`1`–`100`). |

## Recover an open crash breaker

The breaker opens when `max_failed_resubmits` keeper drains (default 3) fail
or are interrupted within one hour of each other. Upgrade interruptions do not
count. Once open, it stays open even after the failures are older than an hour;
a person must start a drain by hand to close it.

Check `orbit run readiness` and the owner's `standing-drain` row with
`orbit doctor --check standing-drain` for the keeper and breaker state. Resolve
the failure, then start a drain by hand.

`orbit attention` reports `drain_breaker_open` while the breaker is open, and
`drain_paused` when the keeper is enabled, work waits, and intent has been
paused for over 12 hours.

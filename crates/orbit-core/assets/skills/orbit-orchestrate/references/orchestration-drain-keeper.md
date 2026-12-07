# Operate the standing-drain keeper

## Contents

- [Standing drain intent and keeper](#standing-drain-intent-and-keeper)
  - [The keeper](#the-keeper)
  - [Attention items](#attention-items)
  - [Mixed versions](#mixed-versions)

## Standing drain intent and keeper

Each workspace records one drain intent: whether its drain was last started or
stopped by hand. Only the optional standing-drain keeper reads it; with the
keeper off (the default), the intent changes nothing.

| Intent | Recorded by | Meaning |
|---|---|---|
| `off` | nothing yet | No hand start or stop since the intent existed. |
| `paused` | `orbit run auto --stop`, the dashboard's Stop, the desktop app's Stop, the `orbit.workflow` auto stop | The last hand action was a stop. Records who stopped it, from which surface, and any reason given. |
| `on` | `orbit run auto` from the CLI, the dashboard or MCP, and `orbit run auto --pull` on a replica | The last hand action was a start. A routine-submitted drain records nothing. |

- A stop records `paused` even when no drain was live.
- Only the `orbit.workflow` auto stop (and the desktop app's Stop, which shares its handler) takes `force`, which also cancels live drains; `force` never changes whether the pause is recorded. `orbit run auto` has no `--force`, and `orbit run cancel --force` records no pause.
- If the intent write fails, the stop or start still succeeds and the failure is logged.

### The keeper

Enabling the keeper is the operator's configuration decision:
[Standing drain keeper](../../orbit-setup/references/configuration-standing-drain.md#standing-drain-keeper).
Never turn it on for the operator, or to test on a live host.

Enabled, the keeper decides on each owner-host clock tick whether to submit one
bounded drain. It submits only when all of these hold:

- the intent is `on`, never `paused` or `off`;
- this checkout is the owner (a replica never submits);
- no workspace auto-pipeline run is pending or running, and the newest is not held;
- a `backlog` or `proposed` task is waiting;
- `min_resubmit_interval` (default 10 minutes) has passed since the newest drain ended;
- the crash breaker is closed.

The drain uses `orbit run auto`'s submission path and admission ladder, with
flags from configuration, and trigger `standing-drain-keeper` (shown by
`orbit run history`). Submitting leaves the intent unchanged.

For an orchestrator:

- **A hand stop pauses the keeper until a hand start.** The keeper never
  resumes a pause: after `orbit run auto --stop`, no keeper drain starts until
  someone runs `orbit run auto` by hand.
- **A window end or a crashed drain does not pause.** The keeper resubmits
  after the interval.
- **The crash breaker latches.** When `max_failed_resubmits` (default 3) keeper
  drains end `failed` or `interrupted` within an hour of each other, counted
  since the last hand start, the keeper submits nothing however long passes.
  Upgrade interruptions do not count. Only a hand start closes it.
- A live keeper drain runs until its window ends or a hand stop.

To verify, read `orbit run readiness --json`:

- `drain_intent`: `intent` (`off`, `on` or `paused`), and once recorded `by`,
  `source`, `at` and `reason`. An unreadable row reports `intent: "unknown"`
  with `error`, never `off`. Human output prints a `Drain intent:` line.
- `drain_keeper`: `{"enabled": false}` while off. While on:
  `flags` (`window_seconds`, `concurrency`, `complete`, `approve_proposed`,
  `auto_fix`), `min_resubmit_interval_seconds`, `breaker` (`open`,
  `failed_in_last_hour`, `threshold`) and `last_decision` (`decision`,
  `detail`, `at`). Human output adds a `Standing-drain keeper:` line.

Each decision leaves an audit event: `drain.keeper.submit`, or
`drain.keeper.skip` with a `reason` of `intent_off`, `intent_paused`,
`drain_live`, `drain_held`, `min_resubmit_interval`, `no_work`,
`breaker_open` or `submit_refused`. A skip is recorded only when its reason
differs from the previous decision's.

### Attention items

Both appear only while the keeper is enabled; detail is in
[attention](../../orbit/references/attention-kinds-hosts.md#standing-drain-keeper).

- **`drain_paused`** (medium): the intent has been `paused` over 12 hours
  while `backlog` or `proposed` work waits. Read `drain_intent` (`by`,
  `source`, `reason`) first. A stop is a user intervention: if deliberate,
  report it and leave the drain paused. Start a drain by hand
  (`orbit run auto --for <window>`; the item's `next` suggests `--for 24h`)
  only when the operator has asked for work to run again.

  The start lifts the pause, and the keeper resumes on its next eligible tick.
- **`drain_breaker_open`** (high): the keeper stopped submitting because its
  recent drains kept failing, and stays open until a hand start. First find
  why: `orbit run history` shows the `standing-drain-keeper` runs,
  `orbit run show <run-id> --json` gives each one's state and error, and
  [run debugging](run-debugging-triage.md) matches them to a remedy. Start a
  drain by hand only after the cause is fixed or reported to the operator.

  - The hand start closes the breaker; a recurring failure can trip it again
    within the hour.

### Mixed versions

Drain intent needs Orbit 0.52.0 or later on the owner and every host that
starts or stops drains (`orbit --version`). Older binaries read the store but
ignore the drain-intent table: a stop from an older host records no pause, so
the owner's keeper keeps submitting, and their readiness output lacks
`drain_intent` and `drain_keeper`. Check every host's version before relying
on a pause.

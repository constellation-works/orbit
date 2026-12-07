# Automation: the scheduler

## Contents

- [The chain](#the-chain)
- [Turning the scheduler on](#turning-the-scheduler-on)
- [Recommended enablement order](#recommended-enablement-order)
- [Verify without firing](#verify-without-firing)
- [Observe and control](#observe-and-control)
- ["Why didn't it fire?"](#why-didnt-it-fire)

How scheduled work happens and what to turn on. A fresh workspace carries the
defaults its [seeding policy](configuration-layers.md#seeding-policy) selects;
scheduled work needs a host clock and enabled definitions.

## The chain

```text
OS clock unit (every minute)
  └── orbit clock tick                  stateless: what is due on this host?
        ├── routine (.orbit/routines/*.yaml) → job:<name> → normal run
        └── auto-task (.orbit/auto_tasks/*.yaml) → normal task
```

A routine fires only when all three hold:

1. This host has a clock unit installed (or something invokes `orbit clock tick`).
2. The routine's `enabled:` is true.
3. The routine is not paused on this host.

Registration is the workspace's opt-in: the tick loads definitions from every
registered, active checkout on the host; there is no config key. A **replica**
checkout fires only its host-local `worktree-gc` and `store-gc` routines, and
only on a cron trigger. Worktree GC reclaims that host's claimed-leaf worktrees
after asking the owner whether each task settled.

Store GC prunes this host's own store for that workspace (command audit and
resource history are host-wide; run audit and terminal pipeline state are this
workspace's) without calling the owner. Every other routine, and a delivery- or
state-triggered copy of either job, is listed `owner-only` with the owner
machine named and never fires there. Auto-tasks are not evaluated there; the
auto-task panel disables toggle and manual mint, naming the owner machine.

## Turning the scheduler on

**1. Install the host clock.**

```bash
orbit routine init --install-clock
```

Installs the per-user OS clock unit running `orbit clock tick` every minute
(launchd on macOS, a systemd user timer on Linux), using the machine identity
from `orbit init`; it never creates or rewrites that identity.

```bash
orbit clock status                  # cadence and native manager state
orbit clock pause|enable            # host-wide, without touching definition state
orbit clock set --cadence-seconds 300  # whole-minute cadence, reloads the unit; a paused clock stays paused
```

The clock has no login environment. Credentials its runs need (on a Mac,
`CLAUDE_CODE_OAUTH_TOKEN`) come from the owner-only `~/.orbit/clock.env` the
install creates; see [macOS](macos.md).

`clock pause` stops scheduled invocation; a manual `orbit clock tick` still
works. `orbit sweep` is a compatibility alias for the tick, with the same
output.

A tick has a five-minute cooperative deadline shared by discovery, routine
evaluation, auto-tasks and recovery. A running operation finishes before the
next boundary checks the budget; remaining workspaces are reported in
`skipped_workspaces`, `deadline_exceeded` is true, and the tick exits nonzero.
Skipped schedules keep their cursors, so the next tick retries per each
definition's missed-run policy.

Source git and GitHub commands share a 30-second pass budget including
fetch-lock waits; timeout cleanup kills their process group, fetch helpers
included.

The Linux service adds a ten-minute `TimeoutStartSec` with `KillMode=mixed` as
the hard backstop for an operation that never returns. Keep worker containment
on so pipeline runs get their own scopes; workers opting out stay in the
service cgroup and can be killed when it stops. `orbit clock status` and
`orbit doctor` flag overdue or failed ticks and unsafe recovery settings.
`orbit clock repair` updates an older service, even one already naming the
current binary. A paused clock stays paused.

**2. Enable routines, one at a time, as an operator.** Each routine is a YAML
file in this checkout's `.orbit/routines/`. Set `enabled` with the audited
verbs, not by editing the file:

```bash
orbit routine list                          # rendered names, enabled and paused state
orbit routine enable <routine-name>         # operator only: sets enabled: true
orbit routine show <routine-name>           # confirm enabled and the effective state
orbit clock tick --dry-run                  # what would fire on this host; dispatches nothing
```

`enable` and `disable` (`orbit routine disable <routine-name>`) need operator
authority; an agent session is refused. They act on `--workspace <name>` when
given (`orbit --workspace <name> routine enable <routine-name>`), else the
current checkout. A routine of another registered workspace is refused, naming
the workspace to rerun with.

The write re-checks the state it read and refuses if the routine changed; it
is audited. Copy names from `orbit routine list`: seeded names carry the
`<base>-<workspace>` suffix, which the [table below](automation-routines.md#the-seeded-routines)'s
base names omit.

`.orbit/` is gitignored per-user state, so `enabled` is a local setting, not a
commit. The host-local pause (`orbit routine pause`) and host clock
(`orbit clock`) are separate controls ([Observe and control](#observe-and-control)).
Registration already made the workspace a routine source; a `[routines]`
section in an older `<workspace>/.orbit/config.toml` is an unknown table. `orbit doctor`
lists it, and `orbit doctor --fix-retired-config-keys` removes it.

<a id="the-nine-seeded-routines"></a>
<a id="the-ten-seeded-routines"></a>
<a id="the-eleven-seeded-routines"></a>

## Recommended enablement order

A newly initialized workspace starts with steps 1 and 2 enabled. Otherwise
enable in this order, stopping where the value runs out. Each step is safe
without later ones; **the reverse is not true.**

1. **`worktree-gc` first.** Only it reclaims disk, and implementation workflow
   runs can leave worktrees behind (deterministic evidence-filing sweeps
   create none). Unattended drains without GC fill disks. Watch one cycle with
   `orbit gc worktrees --dry-run` before enabling. →
   [maintenance-worktree-gc.md](maintenance-worktree-gc.md)
2. **`task-pilot`.** Its agent inspection is read-only; its apply step writes
   validated task selectors. Populated `context_files` feed conflict detection
   and file reservation, keeping parallel runs off each other's files. It fires
   on task creation or a material edit (debounced two minutes, at most ten),
   not on a clock, so an unchanged backlog costs nothing. See
   [Tuning which tasks task-pilot prepares](automation-task-pilot.md#tuning-which-tasks-task-pilot-prepares).

No routine ships work. Dispatch with `orbit run auto` drains or
`orbit run ship` once these steps have proved themselves on real traffic. A
retired `ship-sweep` routine loads, warns and never runs; `orbit workspace
sync` retires the seeded copy.

## Verify without firing

```bash
orbit routine list                 # every routine: enabled / paused, next due
orbit routine show <name>          # definition, effective state, recent fires
orbit clock tick --dry-run         # what would fire; dispatches nothing
orbit clock tick --dry-run --verbose  # include not-due rows
orbit --workspace <name> clock tick --dry-run  # restrict to one workspace
```

A dry tick dispatches no routine and mints no auto-task but is not write-free:
it can persist registered checkouts' validation status and open or migrate the
host's scheduler store.

Global `--workspace` narrows a sweep, dry or live, to one registered
workspace; without it the pass covers every registered checkout on the host. A
replica contributes only its cron worktree-GC and store-GC routines.

## Observe and control

Fires are ordinary runs, in `orbit run history` under actor `routine/<name>`.
Three controls act at different scopes; an enabled routine can still be held
on one host:

| Control | Scope | Commands |
|---|---|---|
| Enabled (the definition) | The routine's versioned `enabled` field in this checkout | `orbit routine enable <name>`, `orbit routine disable <name>` (operator only, audited) |
| Host-local pause | This host only; unversioned; survives reboots | `orbit routine pause <name>`, `orbit routine resume <name>` |
| Host clock | Every routine and auto-task this host runs | `orbit clock pause`, `orbit clock enable` (definition state is untouched) |

```bash
orbit routine enable <routine-name>   # set enabled: true (operator only)
orbit routine disable <routine-name>  # set enabled: false (operator only)
orbit routine pause <name>            # hold it on this host only
orbit routine resume <name>           # clear the host-local pause
orbit clock status                    # clock cadence and whether it is paused
```

Verify enablement, pause and clock separately: `orbit routine list` shows
enabled and paused state and next due time; `orbit routine show <name>` shows
definition and effective state. An auto-task has its own kill-switch,
`orbit auto-task toggle <name> on|off` ([Auto-tasks](auto-tasks-authoring.md)).

## "Why didn't it fire?"

Check in this order; `orbit routine list` shows all three:

1. `enabled: false` in this checkout's definition (`orbit routine enable` sets
   it; per-user, gitignored).
2. A local pause (`orbit routine pause`: this host only, unversioned, survives
   reboots).
3. A tripped circuit breaker. After three consecutive fires fail with the same
   error class the sweep stops firing it; `orbit routine list` shows `tripped`
   and `orbit routine show <name>` names the error class, last run and next
   trial. The sweep retries once after a backoff (15 minutes, doubling to at
   most 4 hours) and after the host's Orbit build changes; a successful trial
   closes it.
   - Fix the cause, then `orbit routine breaker reset <name>`, or `orbit routine
     breaker bypass <name>` to let one fire through.

Otherwise look further out: is this checkout registered as owner
(`orbit workspace list`), is the clock unit running and unpaused
(`orbit clock status`), did the tick error
(`orbit log tail --level warn --since 1h`)? For a fire that started then
failed, the run is the evidence —
[run-debugging-triage.md](../../orbit-orchestrate/references/run-debugging-triage.md).

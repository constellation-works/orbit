# Operational logs: worker resource containment

## Contents

- [Worker Resource Containment](#worker-resource-containment)

## Worker Resource Containment

On Linux with a reachable systemd user manager, each detached pipeline worker
and everything it spawns (agent CLIs, cargo, rustc, test binaries) runs in a
transient scope, `orbit-worker-<run_id>-<nonce>.scope`, under `app.slice`. A
runaway run is throttled or OOM-killed inside it; the dashboard, sweep clock,
SSH and sibling runs keep working.

Scopes get the launcher's allow-listed child variables (including `PATH`) and
deliberate worker environment edits; `systemd-run` takes name-only
`--setenv=NAME` and copies values from that environment, keeping credentials
off the command line. Required validation runs `/bin/sh` with a cleared,
allow-listed environment.

`PATH` and allowed toolchain variables resolve by default from the owner's
interactive login shell, else a non-interactive login shell; each probe is
bounded to 10 seconds and cached two minutes. Only allow-listed variables cross;
the shell environment is not copied. Keep `rg`, `cargo` and other required tools
on that `PATH`.

Failed validation logs (nested build scripts included) show `Required validation
PATH=…`; compare it with the service's `Environment=PATH=…` when a tool is
missing. After changing the launching service's environment, restart it between
runs and confirm a new box delivery passes `candidate_validate`.

`workflow.validation_env.path` prepends explicit entries (leading `~/` expands
to the owner's home) to the resolved PATH and to agent sessions' PATH, so a
reviewer runs the `python3` validation runs. While `path` has an entry, Codex
starts with `allow_login_shell=false`, skipping the login profiles where macOS
`path_helper` would demote those entries; list every toolchain directory
agents need in `path`.

The limits live only in the global `~/.orbit/config.toml` `[machine]` table:

| Key | Default | Scope property |
| --- | --- | --- |
| `machine.worker_containment` | `warn` | On Linux, `off` launches workers in the caller's cgroup with a warning; `warn` uses a systemd user scope when its availability check succeeds and falls back to the caller's cgroup with a warning only when that check fails. If the check succeeds but the selected scoped launcher later fails, worker startup fails without an uncontained retry; `strict` refuses the worker launch instead |
| `machine.worker_memory_high` | `40%` | `MemoryHigh=`: the kernel throttles the run above it |
| `machine.worker_memory_max` | `50%` | `MemoryMax=`: OOM kills stay inside the run |
| `machine.worker_tasks_max` | `4096` | `TasksMax=`: processes plus threads before fork/clone fails |
| `machine.worker_cpu_quota` | unset (`0`) | `CPUQuota=`: percent of one core (`400` = four cores); `0` or unset sets no CPU limit |

Memory values: bytes with optional `K`/`M`/`G`/`T`, a percentage of physical
RAM (resolved by systemd, so defaults scale with the host), or `infinity`. Set
with `orbit config set --global machine.worker_memory_max 12G`. A worker uses
its launcher's loaded value, so restart a long-lived `orbit web serve` between
runs (never mid-run).

Each scope sets `OOMPolicy=continue`: the kernel kills the run's largest
process rather than systemd stopping the scope, so the worker records the
cause.

Every Linux worker, contained or not, starts with `oom_score_adj` of at least
500, inherited by its children, so a host-wide OOM kills a worker process
before the user manager (`user@.service` runs at 100), the launching drain or
the dashboard. Without it, a host can lose the user `systemd` and every worker
scope with it (2026-10-12). Scope units accept no `OOMScoreAdjust=`, so the
worker sets it on itself before `systemd-run` execs it; check with
`cat /proc/<worker_pid>/oom_score_adj`.

`machine.worker_cpu_quota` keeps a runaway loop in one leaf from starving other
leaves and the drain's admission control (2026-10-10 load average 89.7 on 32
cores).

Off by default; pick about cores ÷ drain concurrency, e.g. `orbit config set
--global machine.worker_cpu_quota 400`. systemd enforces it only where the user
manager delegates the cpu controller (check `cat
/sys/fs/cgroup/user.slice/user-$(id -u).slice/user@$(id
-u).service/cgroup.controllers`); otherwise it is accepted but not enforced. No
effect on macOS (no systemd scopes).

`orbit doctor` (row `worker-containment`) shows the configured limits.

Inspect a live run's scope:

```bash
systemctl --user list-units --type=scope 'orbit-worker-*' --no-pager
unit="$(systemctl --user list-units --type=scope --plain --no-legend 'orbit-worker-<run_id>-*' \
  | awk '{print $1}')"
systemctl --user show -p MemoryHigh -p MemoryMax -p TasksMax -p CPUQuotaPerSecUSec -p MemoryCurrent -p TasksCurrent "$unit"
cat "/proc/<worker_pid>/cgroup"   # 0::/…/app.slice/orbit-worker-….scope
scope_dir="/sys/fs/cgroup$(sed -n 's/^0:://p' "/proc/<worker_pid>/cgroup")"
cat "$scope_dir"/{memory.max,pids.max,memory.events,pids.events}
```

A run held above `MemoryHigh` is throttled, not killed: it can stay alive for a
long time while waiting for memory and doing almost no work. Its worker reads
`memory.pressure` every minute; once `full avg300` has stayed at 80 or more for
10 minutes, `orbit attention` on the workspace owner lists the run as
`run_stuck` with cause `memory_pressure`, its host and how long it has lasted,
until the reading falls below 50 or the run ends.

This only reports: the run is
never stopped for it. Memory use above `MemoryHigh` alone raises nothing.

Read it yourself with `cat "$scope_dir/memory.pressure"`. A kernel without
pressure stall information has no such file, and then nothing is reported. A
claimed run on another host reaches its owner through that host's sweep clock.
To recover, cancel the run or let it finish, and raise
`machine.worker_memory_high` (with `worker_memory_max` above it) or lower the
work's parallelism for later runs.

A run failing after its scope hit a limit shows `worker_resource_limit` in
`orbit run show`, naming `memory.max` / `pids.max` and the count of OOM kills or
refused forks. The worker records it, or its launcher if the worker died and the
launcher still watches.

If the launcher had exited, the run can end `interrupted` / `process_not_found`;
its `worker exit:` clause says no exit status was observed and what the scope
recorded at claim time still reports: unit result and counters, or that the
scope is gone plus its `journalctl --user -u <unit>` command. Correlate with
`journalctl -k --since '1 hour ago' | rg -i 'oom|orbit-worker'`.

When a drain and its leaves die together (user manager killed), no cancel is
needed: `orbit run history` or `orbit run show` on the follower marks each run
whose worker is gone `interrupted` and settles the pull claims they left with
the owner (a dead leaf's recorded failure; release of a claim admitted but never
launched).

Only claims no live drain pulls for and whose leaf is not running are settled,
so these reads contact no owner while a drain or leaf is alive. `--no-reconcile`
reads stored records without either step.

When containment is disabled, workers launch in the caller's cgroup by
configuration and Linux logs one warning per Orbit process.

With the default `warn` mode, if Linux's systemd-scope availability check cannot
reach a user manager (containers, sandboxes, no `XDG_RUNTIME_DIR`), Orbit
launches the worker in the caller's cgroup and logs one warning per Orbit
process (`orbit log tail --level warn --target orbit.core.job_run`: "pipeline
workers launch without a bounded systemd scope").

If the check succeeds but the selected scoped launcher later fails, worker
startup fails without an uncontained retry.

macOS instead uses an in-worker watchdog when containment is enabled. Every
second it checks the tracked process/session set's physical footprint and
process count against `machine.worker_memory_max` and
`machine.worker_tasks_max`; on breach it records the eight largest consumers,
SIGTERMs descendants, SIGKILLs after one second, finalizes the run as failed and
terminates the worker last.

The worker owns it, so exiting the submitting CLI does not stop it. `orbit
doctor` and submission notes label it **watchdog**, never kernel containment.
`off` disables it; macOS has no memory high-water throttling or CPU quota.
Percent limits use physical RAM; `infinity` disables only the memory ceiling.
The five-second profile sampler is unchanged.

A breach shows `worker_resource_limit` in `orbit run show` with command names,
PIDs and memory bytes of top consumers. The run keeps one bounded snapshot
record (start keys, CPU rates absent at first reading, totals, limits,
observation time) until deleted; `orbit run show --json` returns it under
`worker_resource_limit`. Arguments and environment are not collected.

Watchdog gaps, not kernel guarantees: polling can overshoot; unreadable
snapshots skip a check; after a breach, persistent identity-binding or signal
errors keep it retrying and the run active until tracked children are
verified stopped, possibly indefinitely; a process calling `setsid` after
leaving the tree, and its children, escape tracking, as can a session that
starts and loses its leader between checks; a killed worker cannot run it.

Other platforms without systemd launch uncontained silently. With
`machine.worker_containment = "strict"` or `--strict-worker-containment` on
`orbit run ship` or `orbit run auto` (inherited by the auto coordinator's
leaf workers), an unavailable scope refuses the worker before spawn, macOS
included (strict stays kernel-only); `orbit run show` reports
`worker_containment_unavailable` and the reason.

Uncontained workers share the launching service's cgroup. The rendered
`orbit-sweep.service` carries `MemoryHigh=70%` and `TasksMax=4096` as a
backstop; `orbit clock enable` rewrites an older installed unit.

`orbit-web.service` is operator-installed: bound it with a user drop-in such as
`~/.config/systemd/user/orbit-web.service.d/limits.conf` (`[Service]`
`MemoryHigh=`, `MemoryMax=`, `TasksMax=`), then `systemctl --user
daemon-reload`; apply to the running unit with `systemctl --user set-property
orbit-web.service …`, not a restart, which would interrupt in-flight uncontained
runs.

Restarts: a contained worker is outside the `orbit-web.service` and
`orbit-sweep.service` cgroups, so restarting either never signals it. An
uncontained worker has its own `setsid` session but stays in the service's
cgroup; the sweep unit's `KillMode=mixed` and `TimeoutStartSec=10min` mean a
stop or that timeout can kill it.

Stopping a worker scope (`systemctl --user stop orbit-worker-….scope`) kills
that run; use `orbit run cancel <run-id> --confirm` instead.

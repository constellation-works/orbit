# Configuration: common settings for the host and execution

## Contents

- [Common settings: host, execution and machine](#common-settings-host-execution-and-machine)
- [Operator acts and council approval](#operator-acts-and-council-approval)
- [Turn the council on and off](#turn-the-council-on-and-off)
- [Pre-approve command lines](#pre-approve-command-lines)
- [What stays on the operator floor](#what-stays-on-the-operator-floor)
- [Verify](#verify)

## Common settings: host, execution and machine

| Key | Purpose |
|---|---|
| `workflow.distributed_completion` | Owner authority for accepted distributed-drain handoffs: `review` (default; each waits for operator approval) or `done` (acceptance authorizes owner landing). Owner configuration only; landing rechecks it. See [Distributed-drain completion policy](configuration-completion.md#distributed-drain-completion-policy). |
| `execution.env.pass` | Environment variable names allow-listed into agent subprocesses. |
| `execution.env.login_auth` | Providers (`claude`, `codex`) authenticated by the CLI's own login; their unset credential names in `pass` are not reported. |
| `execution.codex.sandbox` | `read-only`, `workspace-write`, or `danger-full-access`. |
| `execution.codex.approval_policy` | `untrusted`, `on-request`, or `never`. |
| `machine.auto_concurrency.mode` | Forecast admission: `off` (default) builds no forecast, `shadow` records what forecasting would admit while keeping ordinary admission, `enforce` admits by forecast fit within the worker ceiling. |
| `workflow.resource_throttle.enabled` | **Advanced.** Default `true`; boolean. Whether host pressure holds new admissions; `false` still reports telemetry and severity. Preserve the operator's policy when diagnosing a hold. |
| `workflow.resource_throttle.cpu_source` | Default `load`; choices `load`, `utilization`. Linux load is one-minute load divided by online CPUs (includes I/O wait and can exceed 100%); utilization uses busy tick deltas excluding idle and I/O wait. macOS uses Mach utilization for either choice. Verify the source in readiness and doctor. |
| `workflow.resource_throttle.cpu_high_percent`, `workflow.resource_throttle.cpu_resume_percent` | CPU hold/resume marks; defaults `90` / `85`, integers `1..=100`, resume strictly below high. |
| `workflow.resource_throttle.memory_high_percent`, `workflow.resource_throttle.memory_resume_percent` | Non-reclaimable memory hold/resume marks; defaults `90` / `85`, integers `1..=100`, resume strictly below high. |
| `workflow.resource_throttle.disk_high_percent`, `workflow.resource_throttle.disk_resume_percent` | Space-used hold/resume marks for each watched filesystem; defaults `90` / `85`, integers `1..=100`, resume strictly below high. |
| `machine.auto_concurrency.admit_cpu_percent` | Forecast CPU limit as a percentage of host cores (default 90; 1..=100). The memory limit is fixed at 75% of non-reclaimable memory, so global `workflow.resource_throttle.memory_high_percent` must be above 75. |
| `machine.auto_concurrency.min_profile_deliveries` | Completed deliveries a profile key needs before admission uses it without fallback (default 10; at most the fixed 50-delivery profile window). |

The host's GitHub API quota reserves are fixed and have no key:

- Agents' `github.*` reads leave 20% of each resource's limit. Background reads
  (sweeps, auto-task sources, deterministic job steps) leave 10%.
- Delivery polling leaves 2% of `core` and nothing of `graphql`. Delivery
  mutations never observe a reserve.
- Orbit probes the rate-limit endpoint at most once every 60 seconds. A probe cut
  short by the caller's own timeout records nothing and does not start that
  interval.
- After GitHub's authenticated primary rate-limit answer for a resource, or a
  rate-limit read showing `0` remaining before a future reset, every host read of
  that resource waits for the reset, delivery mutations included.
- A secondary rate limit names no account and sets no host-wide hold; each caller
  follows its own policy. Landing defers its read, CI failure sweeps defer the
  sweep via `state/ci_failure_sweep/rate_limit.json`, and agent `github.*` calls
  return the error.

`orbit tool run github.auth.status` shows the record under `quota`.

Host pressure holds admission after high readings span ten seconds and
releases only below the resume mark, which must be strictly below its high
mark. Running work is never cancelled or paused. `orbit config show --all`
shows all effective marks, `orbit run readiness --json` the held resource,
reading, threshold and CPU source (`capacity.resource_cpu_source`), and
`orbit doctor --check resource-throttle` the effective source and host diagnosis.

Explain a hold from those readings and let pressure clear; do not raise marks
or disable the throttle to push waiting work through.

Some limits are fixed. A provider with no stdout/stderr and no CPU use for 30
minutes fails its step as stalled, entering normal retry/recovery. One
`proc.spawn` call inside a managed activity may run at most 45 minutes, capped
at the activity's remaining wall-clock budget (60 seconds outside an
activity).

Forecast admission keeps each profile key's last 50 completed deliveries,
forecasts at most 120 minutes ahead, protects a queue head that has failed to
fit for 30 minutes, and reports it stuck after 20 protected passes without
improvement; a stuck report does not change admission. New unattended
admissions hold when a scheduled shutdown or reboot is 180 minutes away or
sooner; later schedules are reported while admission continues.

The JSONL log rolls past 100 MiB, keeps archives 7 days and prunes the oldest
past a 500 MiB total. The keys that once set these
(`execution.agent_stall_minutes`, `execution.proc_spawn_max_timeout_minutes`,
`machine.auto_concurrency.admit_memory_percent`, `profile_window`,
`horizon_cap_minutes`, `head_max_wait_minutes` and `head_stuck_passes`,
`machine.host_shutdown_hold_minutes` and `runtime.log_*`) are ordinary
unknown settings. Delete them.

`[machine]` settings are global-only. An authorized local drain can select its
own forecast mode with `orbit run auto --auto-concurrency <MODE>` (`off`,
`shadow` or `enforce`); MCP `orbit_workflow` action `auto` `mode: "start"`
accepts the same `auto_concurrency` input. Omitted, each admission pass
follows `machine.auto_concurrency.mode`. Explicit overrides survive
restart/resume without a configuration write.

Host thresholds and effective provider-limit policy refresh next pass, caching
unchanged config by mtime; invalid config warns and keeps the previous
policies. `orbit run show <id> --json` and `orbit run readiness --json` expose
`mode`, `source` (`explicit` or `configured`) and the current
`configured_mode`. Pull drains refuse the override and use the executor host's
configured mode. `orbit config keys --json` and `orbit config show` show the
installed schema and effective policy.

Forecasting neither raises the drain's `--concurrency` worker ceiling nor
bypasses resource throttles. A per-drain mode choice does not authorize
dispatch or changes to global policy, host thresholds or shutdown holds. Use
read-only `orbit run profiles`, `orbit run profiles --accuracy` and `orbit run
readiness --json` to explain waiting work; preserve operator settings unless
an authorized change is requested.

See
[operational-logs-cost.md](operational-logs-cost.md#delivery-profiles-and-admission-diagnostics).

## Operator acts and council approval

`[decision]` and `[decision.council]` configure operator act requests
(`act_request` decisions with `orbit`, `script` or `free_form` acts). Both are
**host-global only** (`~/.orbit/config.toml`): a workspace config that sets
either is refused at load, `orbit config set` requires `--global`, and every key
is on the resident config floor (resident writes are refused).

| Key | Default | Allowed | Purpose |
|---|---|---|---|
| `decision.host_workspace` | unset | Owned name or `ws_*` | Holds raises with no task or owned workspace (unbound MCP, replica, or `host` without task/workspace). Missing/unowned refused. |
| `decision.env_pass` | `[]` | Env names (no `ORBIT_*`) | Names a `free_form` act may pass. Unlisted names refuse raise; removal seen at an operator press refuses `request_superseded` (request stays open, card marks `script_act_unavailable`), while removal seen by the worker fails the answered act row as `script_act_unavailable` (nothing runs). Values are redacted. |
| `decision.council.crews` | `[]` | Global crew names (`<crew>@<effort>`) | One read-only member per crew, and every member that sits must approve. The raiser's crew sits out across all efforts. Empty seats no council; each crew must be dispatchable (`enabled`, CLI `inspection_args`). |
| `decision.council.sandbox` | `true` | `true`, `false` | `true`: an approved `free_form` line runs in the script sandbox, with no network. `false`: bypass; runs unconfined with access to these settings, store and grants. |
| `decision.council.write_roots` | `[]` | Abs paths, no `..` | Writable dirs in sandbox. |
| `decision.council.env_pass` | `[]` | Env names (no `ORBIT_*`) | Env names allowed in sandbox; others get no council. |

- `decision.council.crews` resolves only against the host-global crew registry:
  workspace-only crews and overlays are ignored/refused. Any global
  `[crews.<name>]` agent table replaces shipped built-ins; no global
  `[crews]` table, or only non-colliding human crews, keeps them. Human
  crews and duplicate base crews across efforts fail load.
- In the sandbox, `free_form` lines run with `PATH=/usr/bin:/bin`, scratch
  `HOME`/`TMPDIR`, `LANG=C.UTF-8`, and `TZ` (host or `UTC`) plus approved
  `env_pass`. Hosts without a script sandbox give no council to `free_form`; an
  unreadable workspace registry refuses execution.
- Changing any `[decision.council]` key while a council sits voids its
  approval. Changing `host_workspace`, `env_pass` or a standing act does not.
- The older `[acts]` table is read for one release with a warning.
  `orbit doctor --fix-retired-config-keys` moves what carries over; it refuses
  while an `[[acts.allow]]` entry still settles lines, so the operator re-adds
  those with `orbit decision act add` first.

### Turn the council on and off

The `act-council-<workspace>` routine is the council's only switch. It seeds
disabled, pinned to this host ([automation-routines.md](automation-routines.md)).
The operator lists the crews, then turns it on:

```bash
orbit config set --global decision.council.crews '["crew-a","crew-b"]'
orbit decision council on       # refused while crews is empty
orbit decision council show     # settings, config.toml path, on or off and why
orbit decision council off
```

`on` and `off` are refused to an agent. Any `pass_up`, any decline, or two hours
returns the request to the operator.

### Pre-approve command lines

A standing act matches a plain `free_form` line word by word (no shell expansion
or operators) for an exact directory. The operator manages them; an agent is
refused, and no MCP tool carries the commands:

```bash
orbit decision act add 'make install' --cwd /abs/checkout --branch agent-main
orbit decision act list
orbit decision act update <id> --timeout-seconds 1800
orbit decision act off <id>     # or: on, remove
orbit decision act check 'make install' --cwd /abs/checkout
```

- Line (required): pattern, no wildcard in word 1 (`*`/`?` match
  `[A-Za-z0-9._-/]` without leading `-` or `..`; `**` matches one word).
- `--cwd` (required): absolute path, matched exactly.
- `--branch` (optional): checkout must be on it, clean (no untracked files).
- `--resident-only`: `true` (default) or `false`, any caller.
- `--require-approval`: `false` (default, answers as `act:allow`) or `true`
  (each use waits for its approval).
- `--timeout-seconds` (optional): `1`–`3600`.
- `--host <name>` changes that registered host's list instead.

They live in the host's private decision store, which agent sandboxes mask.

### What stays on the operator floor

No setting lowers these acts, even while the council is on:

- `orbit` acts granting/widening resident rights, answering
  `resident_authority`, granting a script, editing plugin apply-tool allowlists,
  registering a decision channel, enabling a dashboard plugin, or setting
  `decision.*`, `resident.*` or credential keys.
- `granted_tools` on `orbit.task.add`, `orbit.task.update`,
  `orbit.auto_task.add` and `orbit.auto_task.update` (presence-keyed: empty,
  `false` and `null` count).
- Presence-keyed `delivery_pr`/`delivery_head`/`delivery_reading` on
  `orbit.task.update` (the host setting `machine.delivery.agent_link`, default
  off, opens these alone to an identified agent session) and
  `expected_enabled` on `orbit.auto_task.add`/`orbit.auto_task.update`.
- `waive_batch` on `orbit.auto_task.update` (presence-keyed), and any
  `orbit.auto_task` `add` or `update` of a review Orbit ships other than setting
  `enabled` to `true`.
- `script` acts that would first grant the script ("Grant and run").
- `free_form` acts naming `ORBIT_*` (checked after quote/backslash removal; any
  word containing `ORBIT_` counts, including in a standing act) or with
  unreadable shell words (`$`/backtick outside single quotes — unquoted
  or inside double quotes, e.g. `"$HOME"`; unclosed quote, trailing
  backslash, control char; `'$HOME'` stays literal).
- Any act with `needs` (refused at raise).

### Verify

- `orbit decision show <id>` (`--json`): `approval` line (who may approve and
  why; an unreadable `[decision.council]` shows `operator`), sealed `act_council`
  members and ballot count while open (full ballots once closed), and the
  standing act and words of a pre-approved line.
- `orbit decision council report` (`--json`): operator-only (agents refused);
  counts the council's approvals and the operator's reversals, and compares the
  two (overall, by kind, and by shared model family).
- `orbit decision act check '<line>' --cwd <dir>` (`--json`): dry-checks the
  standing acts.

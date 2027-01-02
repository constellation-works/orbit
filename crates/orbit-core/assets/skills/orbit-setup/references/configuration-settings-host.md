# Configuration: common settings for the host and execution

## Contents

- [Common settings: host, execution and machine](#common-settings-host-execution-and-machine)
- [Operator acts and council approval](#operator-acts-and-council-approval)
- [Pre-approve command lines](#pre-approve-command-lines)
- [What stays on the operator floor](#what-stays-on-the-operator-floor)
- [Enablement order](#enablement-order)
- [Verify](#verify)

## Common settings: host, execution and machine

| Key | Purpose |
|---|---|
| `workflow.distributed_completion` | Owner authority for accepted distributed-drain handoffs: `review` (default; each waits for operator approval) or `done` (acceptance authorizes owner landing). Owner configuration only; landing rechecks it. See [Distributed-drain completion policy](configuration-completion.md#distributed-drain-completion-policy). |
| `tasks.id_start` | Floor for this machine's task-id allocator; forward-only. → [multi-host.md](multi-host.md) |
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
| `machine.github_quota.agent_reserve_percent` | Share of the host's GitHub API quota per resource that agents' `github.*` reads may not spend (default 20; 0 disables the agent reserve). On `core`, a nonzero agent reserve is raised to at least the delivery reserve below; `graphql` agent reads use their independent agent reserve. Core delivery polling reads stop at the delivery reserve below; GraphQL delivery polling has no delivery reserve. After GitHub's authenticated primary rate-limit answer for a resource, or a rate-limit read showing `0` remaining before a future reset, every host read of that resource waits for the reset. A secondary rate limit names no account and sets no host-wide shared quota hold; each caller follows its own error or deferral policy (landing defers its read and CI failure sweeps defer the sweep via `state/ci_failure_sweep/rate_limit.json`, while agent `github.*` calls return the error). `orbit tool run github.auth.status` shows the record under `quota`. |
| `machine.github_quota.background_reserve_percent` | The same for background reads: sweeps, auto-task sources, deterministic job steps (default 10; 0 disables the background reserve). On `core`, a nonzero background reserve is raised to at least the delivery reserve below; `graphql` background reads use their independent background reserve. |
| `machine.github_quota.delivery_reserve_percent` | Share of the host's GitHub API `core` quota kept for delivery mutations (merge, auto-merge and CI rerun requests, and the reads their final pass needs; default 2, 100 of 5,000 calls; 0 keeps none; delivery mutations never observe a reserve). Core delivery polling reads are refused at or below it. Agent and background Core reads leave the greater of this floor and their own reserve when their own reserve is nonzero; a zero own reserve disables that class's refusal. `graphql` has no delivery reserve, so agent and background reads follow their own per-resource reserves independently. A reserve is a caller threshold, not an exhaustion hold; a rate-limit hold still refuses all reads of the resource, including delivery mutations. |
| `machine.github_quota.refresh_interval_seconds` | Shortest interval between two host reads of the rate-limit endpoint not cut short by the caller's own timeout (default 60; 10..=3600). A cut-short read records nothing and does not start the interval. |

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

`[acts]` configures host-level operator act requests (`act_request` decisions
with `orbit`, `script` or `free_form` acts). It is **host-global only**
(`~/.orbit/config.toml`): workspace config setting `[acts]`,
`[acts.council_ceiling]` or `[[acts.allow]]` is refused at load,
`orbit config set` requires `--global`, and every key is on the resident config
floor (resident writes are refused).

| Key | Default | Allowed | Purpose |
|---|---|---|---|
| `acts.host_workspace` | unset | Owned name or `ws_*` | Holds raises with no task or owned workspace (unbound MCP, replica, or `host` without task/workspace). Missing/unowned refused. |
| `acts.env_pass` | `[]` | Env names (no `ORBIT_*`) | Names a `free_form` act may pass. Unlisted names refuse raise; removal seen at an operator press refuses `request_superseded` (request stays open, card marks `script_act_unavailable`), while removal seen by the worker fails the answered act row as `script_act_unavailable` (nothing runs). Values are redacted. |
| `acts.machine_approval` | `off` | `off`, `shadow`, `on` | `off`: operator only. `shadow`: record council ballots beside operator answer. `on`: council releases at threshold. |
| `acts.orbit` | `single` | `single`, `quorum`, `all` | Threshold for `orbit` acts that add or update an auto-task; the operator approves every other (`single`: 1 approve, 0 decline; `quorum`: majority; `all`: unanimous). |
| `acts.script` | `single` | `single`, `quorum`, `all` | Threshold for `script` acts. |
| `acts.free_form` | `all` | `single`, `quorum`, `all` | Threshold for `free_form` acts. |
| `acts.council` | `[]` | Global crew names (`<crew>@<effort>`) | One read-only member per crew; raiser's crew sits out across all efforts. Empty with `shadow`/`on` fails load; must be dispatchable (`enabled`, CLI `inspection_args`). |
| `acts.council_runs` | `sandbox` | `sandbox`, `host` | `sandbox`: runs in script sandbox at ceiling. `host`: bypass; runs unconfined with access to `[acts]`, store and grants. |
| `acts.council_ceiling.write_roots` | `[]` | Abs paths, no `..` | Writable dirs in sandbox. |
| `acts.council_ceiling.network` | `none` | `none`, `https`, `any` | Network access in sandbox. |
| `acts.council_ceiling.env_pass` | `[]` | Env names (no `ORBIT_*`) | Env names allowed in sandbox; others get no council. |
| `acts.allow` | `[]` | `[[acts.allow]]` tables | Pre-approved plain `free_form` lines for an exact `cwd`. |

- `acts.council` resolves only against the host-global crew registry:
  workspace-only crews and overlays are ignored/refused. Any global
  `[crews.<name>]` agent table replaces shipped built-ins; no global
  `[crews]` table, or only non-colliding human crews, keeps them. Human
  crews and duplicate base crews across efforts fail load.
- Under `sandbox`, `free_form` lines run with `PATH=/usr/bin:/bin`, scratch
  `HOME`/`TMPDIR`, `LANG=C.UTF-8`, and `TZ` (host or `UTC`) plus approved
  `env_pass`. Hosts without a script sandbox give no council to `free_form`; an
  unreadable workspace registry refuses execution.
- Changing a council-read `[acts]` key while a council sits voids its
  approval: `machine_approval`, `orbit`, `script`, `free_form`, `council`,
  `council_runs`, `council_ceiling.*`. Changing `host_workspace`,
  `env_pass` or `allow` does not.

### Pre-approve command lines

Each `[[acts.allow]]` entry matches a plain `free_form` line word by word (no
shell expansion or operators) for an exact `cwd`:

- `line` (required): pattern, no wildcard in word 1 (`*`/`?` match
  `[A-Za-z0-9._-/]` without leading `-` or `..`; `**` matches one word).
- `cwd` (required): absolute path without `.` or `..`, matched exactly.
- `branch` (optional): checkout must be on it, clean (no untracked files).
- `by`: `resident` (default) or `any`.
- `approval`: `none` (default, answers as `act:allow`), or
  `single`/`quorum`/`all` (waits for operator press; no council yet).
- `timeout_seconds` (optional): `1`–`3600`.

### What stays on the operator floor

No `[acts]` setting lowers these acts, even with `acts.machine_approval = "on"`:

- `orbit` acts granting/widening resident rights, answering
  `resident_authority`, granting a script, editing plugin apply-tool allowlists,
  registering a decision channel, enabling a dashboard plugin, or setting
  `acts.*`, `resident.*` or credential keys.
- `granted_tools` on `orbit.task.add`, `orbit.task.update`,
  `orbit.auto_task.add` and `orbit.auto_task.update` (presence-keyed: empty,
  `false` and `null` count). Review existing grants if `machine_approval` was
  already `on` before upgrading to this rule.
- Presence-keyed `delivery_pr`/`delivery_head`/`delivery_reading` on
  `orbit.task.update` (the host setting `machine.delivery.agent_link`, default
  off, opens these alone to an identified agent session) and
  `expected_enabled` on `orbit.auto_task.add`/`orbit.auto_task.update`.
- `waive_batch` on `orbit.auto_task.update` (presence-keyed), and any
  `orbit.auto_task` `add` or `update` of a review Orbit ships other than setting
  `enabled` to `true`.
- `script` acts that would first grant the script ("Grant and run").
- `free_form` acts naming `ORBIT_*` (checked after quote/backslash removal; any
  word containing `ORBIT_` counts, including `[[acts.allow]]`) or with
  unreadable shell words (`$`/backtick outside single quotes — unquoted
  or inside double quotes, e.g. `"$HOME"`; unclosed quote, trailing
  backslash, control char; `'$HOME'` stays literal).
- Any act with `needs` (refused at raise).

### Enablement order

`act-council-<workspace>` seeds disabled, pinned to this host
([automation-routines.md](automation-routines.md)); `orbit routine list`
shows the exact name. Enable in order:

```bash
orbit config set --global acts.council '["crew-a","crew-b","crew-c"]'
orbit config set --global acts.machine_approval shadow
orbit routine enable act-council-<workspace>
```

Any `pass_up`, decline under `all`/`single`, unrecoverable split, or two hours
returns the request to the operator. Review `shadow` before setting `on`.

### Verify

- `orbit decision show <id>` (`--json`): `approval` line (who may approve and
  why; unreadable `[acts]` shows `operator`), sealed `act_council` members and
  ballot count while open (full ballots once closed), and `[[acts.allow]]`
  entry/words.
- `orbit decision council-report` (`--json`): operator-only (agents refused);
  compares council vs. operator answers (overall, `shadow`, by kind, and by
  shared model family).
- `orbit act check '<line>' --cwd <dir>` (`--json`): dry-checks `[[acts.allow]]`.

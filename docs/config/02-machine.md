---
type: context
summary: "Settings for this machine: its identity, dashboard access, MCP roles, capability labels, worker containment, forecast admission, GitHub API quota and the registry of remote hosts."
created_date: 2026-11-27
reader: "someone setting up or changing Orbit's machine-wide settings on one host"
question: "what machine settings can I set on this host, and what does each key do?"
---

# Machine configuration

This page lists the global-only `[machine]` settings for one Orbit host, for someone setting up its identity, dashboard access, MCP roles, capability labels, worker containment, script ceilings, forecast admission, GitHub API quota or delivery links. Every key here lives in `~/.orbit/config.toml` and is edited with `orbit config set --global`.

**On this page**

- [Set this machine's identity](#set-this-machines-identity)
- [Expose the dashboard over Tailscale Serve](#expose-the-dashboard-over-tailscale-serve)
- [Choose MCP roles and toolsets](#choose-mcp-roles-and-toolsets)
- [Let agent sessions link pull requests](#let-agent-sessions-link-pull-requests)
- [Declare capability labels for this machine](#declare-capability-labels-for-this-machine)
- [Bound detached workers with worker containment](#bound-detached-workers-with-worker-containment)
- [Cap sandboxed scripts](#cap-sandboxed-scripts)
- [Admit work by host load forecast](#admit-work-by-host-load-forecast)
- [Configure a GitHub App](#configure-a-github-app)
- [Reserve host GitHub API quota](#reserve-host-github-api-quota)
- [Host registry](#host-registry)

<a id="machine--who-this-machine-is"></a>

## Set this machine's identity

`orbit init` writes three identity keys once under `[machine]`. A *workspace* is a repository registered with Orbit, and this identity tags every task, run and workspace this host owns.

```toml
[machine]
id          = "hm_0123456789abcdef"
name        = "example-host"
task_prefix = "ORB"
```

| Key | Default | Settable | What it sets |
|---|---|---|---|
| `machine.id` | Written by init | No | Opaque `hm_…` ID for run ownership, workspace ownership and federated routing |
| `machine.name` | Written by init | Yes (`--global`) | Display name in run records, pull admission and dashboard labels (tooltip shows full ID) |
| `machine.task_prefix` | Written by init | No | Two to five uppercase ASCII letters for task IDs minted here; fixed for store lifetime |

`machine.name` populates `executed_on.machine_name` on new local and claimed runs, `run_context.machine_name` in pull admission, and execution labels in the dashboard.

### Identity rules and `orbit init`

| Case | What Orbit does |
|---|---|
| `orbit config set` on `machine.id` or `machine.task_prefix` | Refuses the edit; changing either would orphan or renumber minted records |
| `orbit init` after tasks exist under another prefix | Fails before writing anything; pre-init tasks used `ORB`, so run `orbit init` first |
| `orbit workspace init` with no `[machine]` table | Registers the workspace, warns that the identity is missing and skips routine seeding |
| Adding a task (command, tool, MCP or dashboard) with no `[machine]` table | Refuses the store's first task ID and points to `orbit init`. A store that already has task IDs keeps adding under its existing prefix |
| Incomplete or conflicting `[machine]` hand edits | Fails closed; never falls back to the hostname |
| Plain `orbit init` with an existing identity | Keeps the existing identity and merges missing shipped deny rules and modify exceptions into `~/.orbit/resources/policies/default.yaml` without dropping operator-added rules, profiles, labels or annotations |
| `orbit init --force` | Resets shipped defaults atomically (`config.toml` outside `[machine]`, plus shipped files in `skills/` and `resources/`). Replaces customized shipped files; keeps added definitions, `bin/`, `tasks/`, `hosts.toml`, `workspaces.json`, `orbit.db`, plugins, and `[machine]` identity. See [Forced reset](#forced-reset). |
| `orbit init --wipe-all --confirm` | Destructively replaces the entire global Orbit root via a staged sibling swap (deletes `bin/`, `tasks/`, `hosts.toml`, `workspaces.json`, `orbit.db`, plugins, and `[machine]` identity) and creates a new ID; reads no stdin and requires `--machine-name` and `--task-prefix` |

A hand-edited `[machine]` table fails closed if an identity key is missing, if `task_prefix` contradicts the local task allocator, or if `id` contradicts a workspace record naming this machine as owner.

#### Ordinary init policy merge

`orbit init` and `orbit workspace init` merge missing shipped deny rules and modify exceptions (`!` lines) into `~/.orbit/resources/policies/default.yaml` while preserving operator-added deny rules, filesystem profiles, labels and annotations (including `orbit.stock-dotenv-sidecars: "0"`).

Deleting a shipped rule or `!` exception does not last, because a deleted line cannot be told from an older Orbit file and the merge restores it. Write an operator deny rule (for example at the end of `denyModify`) instead; the merge leaves out any shipped `!` exception that an operator deny rule covers, overlaps or may overlap (logging a warning).

Rules that conflict with an operator profile are skipped with a warning while other valid missing shipped rules are still added. YAML comments do not survive a rewrite when a merge adds rules.

#### Forced reset

`orbit init --force` resets shipped defaults (`config.toml` outside `[machine]`, the default policy, executor sandbox settings, and shipped files in `skills/`, `resources/activities/`, `resources/jobs/`, `resources/executors/` and `resources/policies/`) atomically after preflight checks. It replaces shipped files you customized and never moves files you added beside them.

Files an earlier release shipped and this one does not are removed; one you edited is set aside under `.retired-managed/` with a warning. A directory where the reset expects a file, including a retired executor path such as `resources/executors/cursor.yaml`, refuses the reset before anything changes; move it aside and rerun.

The reset also preserves `bin/`, `tasks/`, `hosts.toml`, `workspaces.json`, `orbit.db`, plugins, and the `[machine]` table in `config.toml`; a failure leaves existing state intact.

#### Wipe-all reset

Only `orbit init --wipe-all --confirm` deletes the full global root, including machine identity, `hosts.toml`, `tasks/`, and `bin/` (`orbit workspace init --force` does not). `--wipe-all` reads no stdin and always requires `--confirm`, `--machine-name`, and `--task-prefix` (optional `--human-name`, defaulting to the OS user); missing or invalid flags are rejected before anything is replaced.

`--force` and `--wipe-all` cannot be combined. Both hold the previous backup live until identity, human-crew, and routine-store initialization succeed, rolling back on any failure.

### Migrate a legacy `host.toml`

If `~/.orbit/host.toml` is the only identity source, Orbit refuses it by name. Migrate it by hand:

1. Copy `machine_id` as `machine.id`, `host_id` as `machine.name`, and `task_prefix` as `machine.task_prefix` into `~/.orbit/config.toml`.
2. Delete `~/.orbit/host.toml`.

When `[machine]` already exists in `~/.orbit/config.toml`, Orbit ignores a leftover `host.toml`.

<a id="dashboard-over-tailscale-serve"></a>

## Expose the dashboard over Tailscale Serve

The dashboard (`orbit web serve`) has no built-in login and binds loopback only. Tailscale Serve can front it on your tailnet using your tailnet identity as the login.

| Key | Default | Tier | What it sets |
|---|---|---|---|
| `machine.web.trusted_hosts` | `[]` | Advanced | Non-loopback DNS names admitted as `Host`, read at startup |
| `machine.web.trusted_logins` | `[]` | Advanced | Tailscale login names admitted through trusted hosts; required when `trusted_hosts` is set |
| `machine.web.public_url` | Unset | Standard | HTTP or HTTPS origin for dashboard links, with no path, query or fragment |

Each `machine.web.trusted_hosts` entry must be a lowercase DNS name without a scheme or port, and cannot be an IP address or `localhost`. `machine.web.trusted_logins` matches exact login names, and `orbit web serve` refuses to start if `trusted_hosts` is set without it.

Set `machine.web.public_url` to an origin reachable from the reader, such as a Tailscale Serve origin or the loopback address of a local dashboard or tunnel. The Claude Code mod reads it at session start and falls back to `http://localhost:7878` when unset. See [Set the public dashboard address](https://orbit-cli.com/how-to/dashboard/access/#set-the-public-dashboard-address).

```sh
tailscale serve --bg 7878     # https://<node>.<tailnet>.ts.net → 127.0.0.1:7878, tailnet only
orbit config set --global machine.web.trusted_hosts '["<node>.<tailnet>.ts.net"]'
orbit config set --global machine.web.trusted_logins '["you@example.com"]'
orbit config set --global machine.web.public_url 'https://<node>.<tailnet>.ts.net'
# restart orbit web serve
```

### Request checks on trusted hosts

Any request that fails these checks receives HTTP 403 with `cross-origin requests not allowed`:

- **Host and login.** A trusted `Host` (no port, or `:443`) requires exactly one `Tailscale-User-Login` header listed in `machine.web.trusted_logins`.
- **Origin.** If `Origin` is sent, or the method is `POST`, `PUT`, `PATCH` or `DELETE`, `Origin` must be exactly `https://<that host>`.
- **Fetch metadata.** On a trusted host, `Sec-Fetch-Site` other than `same-origin` or `none` is refused on API, `/healthz`, shell and embedded asset requests.
- **Loopback exemption.** Loopback enforces `Sec-Fetch-Site` only on `/api` and `/healthz`, leaving shell and asset navigation exempt.

Tailscale Serve strips client-supplied `Tailscale-User-*` headers and sets them for tailnet users. Funnel and tagged-device requests carry none and are refused.

This check holds only because the dashboard stays loopback-bound. Any local process can send the header, matching the trust loopback already grants. Loopback requests are unchanged and ignore the header. Operator capability still comes only from `orbit web serve --operator`; a trusted login gets whatever that server grants.

### Inspect remote access in the dashboard

**Observe › Fleet › Remote access** (`GET /api/remote-access`) reports the live policy, Serve status, active devices and recent refusals.

- **Policy state.** Shows the policy the server started with, the saved keys, any saved-policy error, and whether a restart is required once the saved pair is valid.
- **Invalid saved pair.** A saved host list without a login cannot start the dashboard, so `restart_required` stays `false` and `configured_policy_error` is reported. Add a login in **Settings › Machine** before restarting.
- **Tailscale Serve check.** Shows what `tailscale serve status` routes to this listener's port (and matching loopback family for `127.0.0.1` or `[::1]`). Warns if Serve sends an untrusted name here, a trusted name is not served, or Funnel is on.
- **Devices and refusals.** Lists devices seen through trusted hosts (from `X-Forwarded-For`, named by `tailscale whois`), open streams, requests in the last 15 minutes, and refusals in the last 24 hours by reason.

Requests are counted per second and refusals per minute. Each bucket stays counted until its second or minute has wholly left the window, so no event drops early or outlasts its window by more than one minute.

A device counts as active while it has a request in the 15-minute window or an open stream. Counts live in memory since server start, and loopback requests are not counted. **Settings › Machine** groups all three `machine.web.*` keys under **Remote access**.

<a id="mcp-roles-and-toolsets"></a>

## Choose MCP roles and toolsets

An MCP server (`orbit mcp serve` or `orbit mcp listen`) exposes Orbit tools to agents and editors. Every tool belongs to exactly one *toolset* (`orbit tool list` shows it), and a *role* is a named set of toolsets defined in `McpRole` in `orbit-types`.

| Key | Default | What it sets |
|---|---|---|
| `machine.mcp.role` | Unset | Role served by `orbit mcp serve` and `listen`: `operator`, `manager`, `resident`, `agent` or `reader` |
| `machine.mcp.toolsets` | `[]` | Extra toolsets advertised beside the role or default surface (`notice`, `tasks-write`, `default`, `all`, …) |

A server's `--role` replaces `machine.mcp.role`, and `--toolset` replaces `machine.mcp.toolsets`.

### How roles, toolsets and authority combine

- **Core and defaults.** `orbit mcp serve --role <role>` serves the role's toolsets plus always-on `core` (workspace discovery). Without a role or extra toolsets, the default surface advertises task and artifact operations, friction, search, attention and workspace discovery.
- **Operator profile.** `orbit mcp serve --operator` selects operator authority and the operator profile: `tasks-read`, `tasks-write`, `task-repair`, `decisions`, `runs`, `dispatch`, `routines`, `search`, `exec`, `plugins`, plus `orbit.resident.control` from `resident` (to pause, resume, stop or wake a mandate) and `orbit.notice.list`, `orbit.notice.show` and `orbit.notice.close` from `notice` (to clear an outdated notice).
- **Opt-in operator toolsets.** The rarely used `automation`, `codebase`, `pipelines`, `task-triage` and `ui` toolsets are opt-in via `--toolset` or `machine.mcp.toolsets`. An explicit `--role` can narrow the profile, and `orbit mcp init --operator` registers the matching launch.
- **Managed workers.** A detached pipeline worker uses `core` plus its activity allowlist and admitted required or granted tools, ignoring host MCP settings.
- **Visibility vs authority.** A role limits only what MCP lists and dispatches; it never grants authority. Operator-only tools still need operator capability under any role.
- **Refusals and forwarding.** Calling a tool outside the role fails with `toolset_not_enabled`, naming the toolset, the role and the roles that include it. `--mode remote` forwards `--role` to the destination; `--mode federated` applies it to every destination at the mux.

### Check MCP tool surface size and budgets

`orbit tool list --role <role>` reports a role's tool count and approximate token size. `crates/orbit-mcp/tests/boundary/mcp_role_budgets.json` holds each role's budget, and a test fails when a role exceeds it. See [federated MCP §roles](../design/federated-mcp/specs/mcp-roles.md).

The bound local `tools/list` response also has compact JSON byte budgets (including its envelope, measured on the standard workspace fixture):

| Surface | Byte budget |
|---|---|
| `agent` role | 32,000 bytes |
| `manager` role | 29,000 bytes |
| `--toolset all --operator` | 80,000 bytes |

## Let agent sessions link pull requests

| Key | Default | What it sets |
|---|---|---|
| `machine.delivery.agent_link` | `false` | Whether an identified agent session may link a pull request opened by hand to its task before the merge |

With the key off, only an operator links. With it on, an agent session that reports its agent and model may also link, on the tasks this host owns. It gains no other operator operation. A managed run, a routine and Orbit's own writers never link. Only the operator's own command changes this key: `orbit config set` from a session, a tool call, the dashboard or an agent's shell is refused, so no agent admits itself that way. An agent that can write `~/.orbit/config.toml` directly can still change it, as it can any setting. [Who may link and what the link then closes](../runbooks/RB-33-settle-merged-delivery-prs.md#a-session-the-host-lets-link) is in the settlement runbook.

```bash
orbit config set --global machine.delivery.agent_link true
```

<a id="capability-labels-machinelabels-and-requires_labels"></a>

## Declare capability labels for this machine

A machine declares its capabilities as opaque labels in `machine.labels`, and tasks name the labels they need in `requires_labels`.

```toml
# ~/.orbit/config.toml on the host with the GPU
[machine]
labels = ["gpu", "cuda-12"]
```

```sh
orbit task add --title "Train the model" --requires-labels gpu,linux ...
orbit task update <id> --requires-labels ""   # clears the requirement
```

| Key | Default | What it sets |
|---|---|---|
| `machine.labels` | `[]` | Capability labels this machine carries for tasks that require them |

A host carries its `machine.labels` plus its OS (`linux`, `macos` or `windows`) as an implicit label. `orbit doctor --check host-labels` (or `--all`) prints the effective set in its `host-labels` row. Orbit gives no other label a meaning and does not auto-detect labels.

Labels are trimmed and lowercased. They may use ASCII letters, digits, `-`, `_`, `.`, `:` and `/`, up to 64 bytes. Any blank or invalid label in config or a task field is refused.

### How required labels filter placement

*Admission* is when a drain (`orbit run auto`) or `orbit run ship` takes a task and starts a run. In a distributed drain, the *owner* holds the task store and a *follower* pulls tasks from it. A *crew* is a named provider and model; see [Crews and crew selection](06-crews.md).

| Rule | How it works |
|---|---|
| Matching | `requires_labels` (`--requires-labels`, MCP `orbit.task.add` and `orbit.task.update`) is all-of; `os:` tags stay any-of, and both apply |
| Write-time check | Add and update refuse labels no known serving host carries alongside `os:` tags, writing nothing |
| Local admission | Owner drains, `orbit run ship` discovery and readiness withhold missing-label tasks with `host_labels_missing`; explicit ship refuses |
| Pull admission | Owner checks labels in the follower's pull request; follower's idle pass records `host_labels_missing`; running tasks are not moved |
| Named waits | While no live host matches, task show (`Placement:`, `placement_wait`), task list and readiness name the wait; task stays in `backlog` |
| Crew draws | Creation-time complexity draws narrow the OS requirement to known hosts carrying the labels, avoiding unusable `host_os` crews |
| Mixed versions | The pull request's `labels` field is part of the protocol fingerprint; mismatched hosts fail with protocol skew |

For example, a task tagged `os:macos` that requires `xcode` runs only on a macOS host labelled `xcode`.

**Known serving hosts.** The write-time check names the missing labels and every known label set. Known hosts are this host plus every executor whose census row in this workspace was declared within the last seven days. A pull-drain follower becomes known only after it pulls from this workspace.

**Named wait example.** When no registered serving host carries `gpu` together with the task's `os:` tags, Orbit reports ``waits for a host labelled `gpu` (requires_labels): no registered serving host carries them``. When a registered serving host carries them but none is pulling now, it reports ``waits for a host labelled `gpu` (requires_labels): no host carrying them is pulling now (<host> last pulled 12 min ago)`` instead.

**Grants pin ownership.** Any non-empty `granted_tools` pins execution to the task's owner host, even for tools outside coordination. Pull admission withholds the task from every follower and names the granted tools.

Required labels still apply to the owner. If the owner lacks a label, admission and placement waits name both the grant and the label gap, even while a labelled follower is pulling. Labels never move ownership, override a grant or extend the closed claimed-owner tool bridge. Resolve the conflict by dropping the grant, dropping a label or moving ownership.

Upgrade owners and followers in lockstep so both share the same pull-request protocol fingerprint.

### Require labels for every task with a tag

A workspace can map tags to required capability labels in `[workflow.tag_requires_labels]`:

```toml
[workflow.tag_requires_labels]
ui = ["visual-fixture"]
```

- **Effective set.** Orbit takes the sorted, deduplicated union of the task's `requires_labels` and the labels mapped by all its tags.
- **Normalization and layering.** Tags match after trimming and lowercasing. Blank tags, duplicate normalized keys and invalid labels fail config load. A workspace `[workflow.tag_requires_labels]` table replaces the whole global table, not one tag, so restate any inherited entry it keeps. An empty array (`ui = []`) disables the inherited `ui` mapping and drops every other inherited mapping too. The default map is empty.
- **Evaluation.** Derived labels are evaluated at every admission, even for tasks filed before the mapping existed. They are never stored in `requires_labels`, so clearing the task field leaves tag requirements in force.
- **Coverage.** Local discovery, explicit ship, readiness, placement waits, creation crew draws, pull admission (including repairs) and executor-census affinity all use the effective set. The owner's mapping applies to pull requests and cannot be weakened by a follower. The built-in `ui` browser-kit requirement stays in force.

Orbit's [workspace policy example](../../config/orbit-workspace.toml) maps `ui` to `visual-fixture`. During rollout, merge that table into the owning workspace and add `visual-fixture` to `machine.labels` only on hosts where `scripts/dashboard/visual-fixture-server.sh busy-workspace` passes inside the managed worker runtime with a disposable home and workspace.

A working browser kit or a host-shell fixture run alone does not establish that capability. Hosts whose worker denies the backend must omit the label. If no registered serving host carries it, `orbit task add` refuses a UI task; if a carrier is registered but none is live, UI tasks wait; Orbit never infers a capability from the OS.

<a id="worker-containment"></a>

## Bound detached workers with worker containment

A *worker* is a detached process Orbit spawns to run a pipeline. Worker containment caps each worker's memory, processes and CPU.

| Key | Default | Tier | What it sets |
|---|---|---|---|
| `machine.worker_containment` | `warn` | Standard | Containment mode: `off`, `warn` or `strict` |
| `machine.worker_memory_high` | `40%` | Advanced | Linux `MemoryHigh=` throttle threshold |
| `machine.worker_memory_max` | `50%` | Advanced | `MemoryMax=` hard limit (Linux OOM point; macOS watchdog limit) |
| `machine.worker_tasks_max` | `4096` | Advanced | `TasksMax=` ceiling (`≥ 1`); Linux counts processes and threads, macOS processes only |
| `machine.worker_cpu_quota` | `0` (unset) | Advanced | Linux `CPUQuota=` as a percentage of one core (`400` = four cores; `0` = unlimited) |

Memory limits accept bytes with an optional `K`, `M`, `G` or `T` suffix, a percentage of physical RAM, or `infinity`. `machine.worker_cpu_quota` accepts any unsigned integer with no upper bound.

| Mode | Linux behavior | macOS behavior |
|---|---|---|
| `warn` | Uses a systemd user scope when available; falls back to caller's cgroup with a warning | Runs an in-worker polling watchdog without kernel enforcement |
| `strict` | Refuses any launch without kernel containment (`worker_containment_unavailable`) | Refuses every launch (`worker_containment_unavailable`) |
| `off` | Runs in caller's cgroup with one warning per Linux Orbit process | Disables the watchdog |

Boolean `machine.worker_containment` values (`true`/`false`) are refused on load: set `machine.worker_containment` explicitly to `"off"`, `"warn"`, or `"strict"`. Deprecated `machine.worker_containment_strict` still loads with a deprecation warning for compatibility (`true` enforces `"strict"` and `false` enforces `"warn"` when `machine.worker_containment` is unset; an explicit string mode wins; non-boolean values fail closed), and `orbit config get`/`set` refuse it. `orbit doctor --fix-retired-config-keys` still refuses blind deletion of `machine.worker_containment_strict = true` unless `machine.worker_containment = "strict"` is explicitly set in the same file.

Pass `--strict-worker-containment` on `orbit run ship` or `orbit run auto` to require strict mode for one invocation. It is refused when `machine.worker_containment = "off"`, and it cannot be combined with `--pull`. The auto coordinator forwards it to leaf workers via `ORBIT_WORKER_CONTAINMENT_STRICT`.

### Linux systemd scopes

Under `warn`, each Linux worker runs in a transient systemd user scope (`orbit-worker-<run_id>-<nonce>.scope`) when the availability check succeeds.

- **Fallback vs launcher failure.** If the availability check fails (such as inside a container with no user manager), workers run in the caller's cgroup and each Linux Orbit process logs one warning. Once the check succeeds, a later scoped launcher failure fails worker startup without an uncontained retry.
- **OOM priority.** Every Linux worker, contained or not, sets its own `oom_score_adj` to at least `500` before `systemd-run` execs it (scope units take no `OOMScoreAdjust=`). Descendants inherit it, so host-wide OOM kills a worker before the user systemd manager (`100`) or the drain. It is not configurable.
- **CPU quota.** `machine.worker_cpu_quota` adds `CPUQuota=` to each scope. `orbit doctor --check worker-containment` reports `info` while unset and `ok` once set. systemd enforces it only when the user manager delegates the `cpu` controller; otherwise it is accepted without enforcement.
- **Script steps.** A Linux script step's `orbit-script-*` scope inherits `machine.worker_*`. `orbit script grant --memory-max`, `--tasks-max` and `--cpu-quota` narrow those limits where lower than the machine value; a grant CPU quota applies even when `machine.worker_cpu_quota` is unset.

### macOS worker watchdog

Under `warn`, macOS runs a polling watchdog inside each worker, surviving the submitting CLI exiting. The five-second profile sampling cadence stays unchanged.

- **Polling and limits.** Once per second it sums `phys_footprint` across the tracked process tree and its owned sessions, and counts processes (not threads). Memory percentages resolve against physical RAM; `infinity` disables only the memory ceiling.
- **Breach handling.** Past `worker_memory_max` or `worker_tasks_max`, it saves a bounded snapshot of the eight largest consumers (command, PID/start key, memory and CPU rate), sends descendants `SIGTERM`, sends `SIGKILL` after one second, marks the run failed and ends the worker last.
- **Doctor and limits.** `orbit doctor` and submission notes always report **watchdog**, never kernel containment. It does not implement `worker_memory_high` throttling or `worker_cpu_quota`.
- **Best-effort caveats.** One-second polling reduces overshoot versus five-second telemetry but cannot stop fast spikes between checks. Daemons calling `setsid` after leaving the tracked tree, unseen short-lived sessions and escaped descendants are missed. Unreadable snapshots skip a check, and the watchdog cannot survive its own worker being killed or a host failure.

### Failure codes and resource evidence

| Outcome | What Orbit records |
|---|---|
| Strict launch refused | Error code `worker_containment_unavailable` (also in CLI JSON errors), explaining how to enable a user manager or turn strict off |
| Worker hit a limit | Error code `worker_resource_limit` in `orbit run show` |
| macOS watchdog breach | Top-consuming child commands and memory bytes in `orbit run show`, and `worker_resource_limit` in `orbit run show --json` |
| Worker vanished | Worker exit and scope evidence; see [stuck job runs › How the worker ended](../runbooks/RB-25-orphaned-and-stuck-runs.md#how-the-worker-ended) |
| Host manager stopped run | `held` with `operator_stopped` (not a failure) when a terminating signal's recorded sender is `systemd` with no limit breach |

A macOS watchdog breach stores one bounded resource-evidence record per run until that run is deleted, surviving worker termination. For inspecting Linux scopes, see [operational logs › Worker Resource Containment](../../crates/orbit-core/assets/skills/orbit-setup/references/operational-logs-containment.md#worker-resource-containment).

### How contained workers receive environment variables

Admitted variable names reach a contained Linux worker through its environment, never on the `systemd-run` command line. Orbit passes each name as `--setenv=NAME` with no value.

systemd (version 211 and later, including 259) copies each value from the wrapper process, which already holds the allow-listed environment, including pass-listed provider credentials and clock-file defaults. Toolchain `PATH` overrides, explicit removals and workspace allowlists work unchanged, and agent subprocesses still start from a cleared environment.

## Cap sandboxed scripts

These keys bound what one [script step](../design/script-steps/2_design.md) may use on this host, whatever its grant records.

| Key | Default | Tier | What it sets |
|---|---|---|---|
| `machine.script_timeout_max_seconds` | `3600` | Advanced | Longest wall-clock timeout, in seconds (`1` to `4294967295`) |
| `machine.script_scratch_max_bytes` | `1073741824` | Advanced | Largest scratch directory, in bytes (`≥ 1`; the default is 1 GiB) |

Each ceiling is applied when the script runs, so it only lowers a grant and takes effect without a re-grant. A grant above a ceiling still runs, at the ceiling: a step that outlasts it fails with `script_timeout`, and one that outgrows it fails with `script_scratch_cap_exceeded`. A grant whose timeout is longer than 3600 seconds needs `machine.script_timeout_max_seconds` raised to run that long. Both ceilings also cap a council-approved `free_form` act line that runs in the script sandbox.

<a id="machineauto_concurrency--host-forecast-admission"></a>

## Admit work by host load forecast

`[machine.auto_concurrency]` sets global-only thresholds for forecast-based delivery admission in local drains (`orbit run auto`) and pull drains (`orbit run auto --pull`).

```toml
[machine.auto_concurrency]
mode = "off"
admit_cpu_percent = 90
min_profile_deliveries = 10
```

| Key | Default | Allowed | What it sets |
|---|---|---|---|
| `machine.auto_concurrency.mode` | `off` | `off`, `shadow`, `enforce` | Forecast admission mode |
| `machine.auto_concurrency.admit_cpu_percent` | `90` | `1..=100` | Maximum forecast CPU utilization as a percentage of host cores |
| `machine.auto_concurrency.min_profile_deliveries` | `10` | `≤ 50` deliveries | Minimum samples before using a profile key instead of falling back |

| Mode | What a drain does |
|---|---|
| `off` | Leaves admission unchanged and records no forecast |
| `shadow` | Records what gap fit would admit in `drain_last_pass.admission_forecast`; admits as `off` and reserves nothing |
| `enforce` | Admits candidates fitting within `admit_cpu_percent` and the fixed 75% memory limit after ceiling, throttle and conflict checks |

While the forecast holds no running delivery or reservation, `enforce` admits the first candidate even if it does not fit, recording the miss as `idle_host`. Work larger than the thresholds therefore still runs on an idle host.

CPU utilization is bounded at 100% and is not compared with the resource throttle's CPU percentage. Both the auto-concurrency memory forecast and the resource throttle's memory percentage measure non-reclaimable memory.

### Override forecast mode for one drain

Pass `orbit run auto --auto-concurrency off|shadow|enforce` to override forecast mode for one local drain. Omitting it follows the host setting on each admission pass, including on pull drains.

- **Provenance.** Explicit overrides set `input.auto_concurrency_source = "explicit"` and survive restart and resume. Configured drains keep `"configured"` provenance and follow host edits.
- **Live config refresh.** Local and pull drains refresh `[machine.auto_concurrency]` and `workflow.provider_limit_*` at each pass start, caching by global and workspace `config.toml` mtimes. Host keys stay global-only while provider policy keeps workspace-over-global precedence.
- **Invalid edits.** A parse or validation error logs a warning and keeps both previous policies until a valid edit arrives. Running leaves continue without a drain restart.
- **Surfaces.** The dashboard's **Auto-concurrency mode** control offers **Inherit host**, **Off**, **Shadow** and **Enforce** in operator sessions. MCP `orbit.workflow` (`action: auto`, `mode: start`) and HTTP `POST /api/workflows/auto` accept `auto_concurrency`.
- **Receipts and projections.** Start receipts include `auto_concurrency` (`mode`, `source`, `configured_mode`), reading explicit overrides from durable run input. Live drain views and readiness resolve inherited mode from last-known-good host policy; CLI, MCP and HTTP historical projections keep the submitted mode under `run` in CLI and HTTP detail JSON.
- **CLI output and refusals.** CLI submissions print the captured mode on its own text line and in the `auto_concurrency` JSON field; warnings and notes keep their meanings. Unknown values, non-string modes and settings on stop or resize are refused before effects.
- **Conflicts and HTTP stops.** `--stop` and `--pull` conflict with `--auto-concurrency`; pull drains always use their executor host config. HTTP stop requests require operator authority even with malformed bodies, and authorized incompatible requests are refused without stopping admissions.

### How pull drains use forecasts

Under `enforce`, each `orbit.task.pull` request lists the kinds of work this host's load forecast has room for. The owner grants only a matching task. While nothing fits, the drain sends no pull request (`forecast_no_headroom`).

- **Idle host.** Every kind of work fits, just like a local drain.
- **Auto-task templates.** An *auto-task* is scheduled work Orbit creates from a template. A recurring `auto-task:` template with a host profile is judged by that profile. One with no profile yet is judged by its base class (`no-diff` if tagged `no-diff-expected`, else `change`) through the fallback chain its claim reserves by.
- **Shadow and cold hosts.** `shadow` records the fitting list as `pull_admission_fit` and pulls as `off`. A host with no resource profiles pulls as `off`.
- **Reservations and profiles.** Claims are reserved before forecasting the next request. `min_profile_deliveries`, the 50-delivery window and the 120-minute horizon cap also shape `orbit run profiles`.

See [auto-concurrency §6](../design/auto-concurrency/2_design.md#6-pull-drains).

### Fixed auto-concurrency limits and removed keys

These bounds are fixed:

| Limit | Fixed value | Rule |
|---|---|---|
| Forecast non-reclaimable memory | 75% of host memory | Must stay strictly below global `workflow.resource_throttle.memory_high_percent` |
| Profile window | 50 deliveries | Keeps the 50 newest completed deliveries per profile key |
| Horizon cap | 120 minutes | Maximum forecast horizon for one candidate |
| Starvation guard | 30 minutes | After the queue head fails for >30 minutes, nothing behind it admits until it fits or host is idle |
| Stuck head | 20 passes | After 20 consecutive protected passes without a better miss, `enforce` files one friction |

A miss improves when it moves to another resource, moves to a later minute, or drops by at least one percentage point.

When a head is stuck, the filed *friction* (an operational issue record) names the head, its profile source and key, the miss and the baseline. `orbit run show` and `orbit run readiness` print a `Stuck head:` line while it stays in the current live pass; retained forecasts omit that line, and admission does not change.

The former keys `admit_memory_percent`, `profile_window`, `horizon_cap_minutes`, `head_max_wait_minutes` and `head_stuck_passes` are now ordinary unknown settings. See [validation and errors](15-validation.md#validation-and-errors).

### Observe forecast admission

`orbit run show <drain>` renders an `Admission:` line from `pipeline_state.drain_last_pass.admission_forecast`. It lists skipped candidate titles, the failing resource, percentage and minute, any starvation guard, and a live `Stuck head:` line when stuck.

- Shadow decisions are labelled hypothetical and never hold admissions.
- With no forecast block (`off` mode or an older drain), no `Admission:` line appears.
- JSON preserves the full block, including profile source (`crew`, `exact`, `without_complexity`, `base_class`, `heaviest_of_class`, `heaviest_on_host` or `none`).

`orbit run readiness` shows the same snapshot, CPU and memory peaks, and headroom in percentage points below the current configured limits. Text names each task as `ORB-12 "title"` and prints memory in GiB.

- JSON adds `capacity.admission_forecast` with `task_titles`, `task_statuses` (including tasks now `done`), `headroom` (`cpu_percent`, `memory_percent`, `admit_cpu_percent`, `admit_memory_percent`), `drain_run_id` and `drain_live`.
- Unknown host capacity yields unknown headroom; negative headroom means the peak exceeds the limit.
- Each judged candidate carries `tasks[].admission_forecast` (profile source, mode, `forecast_at`, `decision` `admitted` or `skipped`, plus resource, minute, percentage and detail when skipped).
- A live open enforce skip reports `gap_fit` when no current hold takes precedence; shadow skips explain what would wait without changing eligibility. Without a recorded forecast, readiness output is unchanged.

These observations are recorded snapshots dated by `forecast_at`, not fresh fits or reservations. The next pass or a config edit can change the answer.

#### Retained forecasts and first-hour series

A pass that builds a forecast also saves it in `pipeline_state.drain_last_forecast` (and `capacity.last_admission_forecast` in readiness, with titles, current statuses and current-limit headroom). It survives idle passes and terminalization until another built forecast replaces it.

- When later passes build no forecast, both commands say so and print `Last forecast <time> (<age> ago, from drain <run id>)`, its candidates, and `Last forecast peak:`.
- A finished drain adds `which has ended`; readiness adds `no drain is live` when neither a local nor a pull drain is running. Historical decisions never change current eligibility.
- Each recorded block also carries `series`: first-hour CPU and memory as host percentages, one point per `bucket_minutes` (`5`) from `0` to `+60m`, taking each bucket's highest minute. It is absent when the host could not be measured or in older records.

#### Dashboard Drain card

The Tasks-dock Drain card shows the same snapshot as compact peak meters against the admit thresholds, with forecast time and mode. Timing, amount and headroom stay in each row's tooltip and accessible text; the first-hour sparkline stays hidden in the dock, and meters render whether or not `series` is present.

| Drain state | Card heading and content |
|---|---|
| Live built forecast | **Forecast** with present-tense decisions (`Admitted`, `Held`, `Starvation guard protects`; shadow `Would admit` / `Would hold`, hypothetical) |
| Ended drain | **Last forecast** history showing only time, mode, peaks and any window-ended note; no decisions, task statuses or shadow verbs |
| No current decisions, no history | `no forecast this pass` |
| No current decisions, history exists | Retained **Last forecast** block alone with no heading |
| Current decisions + history | Current decisions under a `no forecast this pass` heading above the retained block |

An ended drain shows as **Last forecast** even while still present in both `capacity.admission_forecast` and `capacity.last_admission_forecast`. A live or winding-down drain never shows the ended line.

For an ended drain, the window-ended note depends on `capacity.active_leaf_runs`: zero omits the note, positive prints `window ended · other work running`, and unknown prints `window ended`. Persisted `task_statuses` and `series` remain on the recorded block even though the dock summary omits them.

### Check forecast accuracy and drain limiters

`orbit run profiles --accuracy` checks the forecast against measured host minutes. Each `shadow` or `enforce` local pass that built a forecast records projections at `+5`, `+10`, `+20` and `+30` minutes, counting admitted work and decisions. `off` records nothing.

- **Error metrics.** Pairs each point with the host's measured minute and reports, per offset and for CPU and memory, mean error (forecast minus measured), under-forecast frequency and worst miss.
- **Pull forecasts.** Pull drains record each request's forecast, counting a returned claim with the same profile as its reservation.
- **Shadow comparison.** Per drain, counts tasks shadow would have held or added versus what the drain admitted.

| Column | Passes | What it counts |
|---|---|---|
| `PULL_REQUESTS` | Shadow, enforce | Recorded pull forecasts, including requests `enforce` held |
| `PULL_SENT` | Shadow, enforce | Requests sent to the owner, including idle and failed attempts |
| `PULL_WOULD_HOLD` | Shadow | Shadow requests `enforce` would hold on `forecast_no_headroom`, even without a claim |
| `ENFORCE_ADMITTED` | Enforce | Distinct tasks admitted by local enforce passes (`enforce_admitted` in JSON) |
| `GAP_HELD` | Enforce | Distinct tasks held by gap fit as `fit_skipped` (`gap_held` task IDs in JSON) |
| `PULL_HELD` | Enforce | Enforce pull requests held because no work fit (`pull_held` in JSON) |

JSON adds `enforce_admitted`, `gap_held` and `pull_held` without changing existing shadow fields.

#### Select cohorts and read unmeasured counts

`--since <RFC3339>`, `--drain <RUN>` and `--mode shadow|enforce` intersect to filter a cohort. Without filters, the report uses the newest 5,000 forecasts across all drains and modes regardless of age; `--last <N>` selects the newest `N` alone or with other filters. Both formats report the effective selection and report time; `--json` adds raw pairs.

Only fully ended target minutes with measurements form error pairs. Unmeasured points split as follows (their sum is the compatible `unmeasured` count):

| Bucket | Meaning |
|---|---|
| `pending` | Future or incomplete target minutes, even if a partial measured row exists |
| `missing` › `unsampled` | Ended minute with no live delivery run, so an idle drain had nothing to pair with |
| `missing` › `partial` | A delivery overlapped the minute but none ran all of it; start and finish minutes are not defects |
| `missing` › `gap` | A delivery ran the entire minute but wrote no host row |

A selected cohort does not attest source, build-budget or threshold settings because forecast rows do not store them. Per-task profiles remain a separate population whose sparsity and spread limit confidence. See the [forecast accuracy runbook](../runbooks/RB-09-forecast-accuracy.md) and [auto-concurrency §8.1](../design/auto-concurrency/2_design.md#81-the-accuracy-report).

`orbit gc runs --confirm` prunes records older than 30 days, keeping the newest 10,000 forecasts (with their paired host minutes) and each workspace, work class and complexity's newest 200 deliveries.

#### Drain pass counters

Each drain classifies every admission pass in `pipeline_state.drain_pass_counters` as one of `admitted`, `failed`, `held`, `throttle`, `no_candidate`, `ceiling_full`, `gap_fit_held` or `deferred`. Held passes split by reason, throttled passes by resource, and waited tasks by wait reason.

- A carried pull request or claim waiting to reacquire forecast capacity counts as `gap_fit_held`, including one whose reservation expired.
- `admissions_stopped` requires an observed operator stop or cancel during the pass.
- `orbit run show <drain>` prints an `Admission passes:` line, and `orbit run profiles --accuracy` reports per-drain limiter shares (`limiters` in `--json`). Counters survive resume.

See [auto-concurrency §7](../design/auto-concurrency/2_design.md#7-surfaces-and-configuration).

## Configure a GitHub App

The global `[machine.github.app]` table holds `client_id`, `installation_id` and `private_key`, the path to a private RSA key. Select `github.auth = "app"` separately. See [GitHub authentication](32-github.md) for the scope, delivery limitations and verification steps.

<a id="machinegithub_quota--the-hosts-github-api-quota"></a>

## Reserve host GitHub API quota

Every `gh` call Orbit makes on a host spends the same GitHub account quota: REST (`core`) and GraphQL (`graphql`), 5,000 calls per hour each for a user token, counted separately. Orbit keeps one record per host, account and resource and refuses reads locally before agent reads can stop a delivery [ORB-25868].

```toml
[machine.github_quota]
agent_reserve_percent = 20
background_reserve_percent = 10
delivery_reserve_percent = 2
refresh_interval_seconds = 60
```

| Key | Default | Allowed | Tier | What it sets |
|---|---|---|---|---|
| `machine.github_quota.agent_reserve_percent` | `20` | `0..=100` | Standard | Reserve share agent `github.*` reads may not spend (`0` disables refusal) |
| `machine.github_quota.background_reserve_percent` | `10` | `0..=100` | Standard | Reserve share background reads may not spend (`0` disables refusal) |
| `machine.github_quota.delivery_reserve_percent` | `2` | `0..=100` | Standard | Reserve share of the `core` bucket only delivery mutations may spend (`2` is 100 of 5,000 calls; `0` keeps none; an agent or background `0` bypasses it; `graphql` keeps no such reserve) |
| `machine.github_quota.refresh_interval_seconds` | `60` | `10..=3600` | Advanced | Shortest interval between unclipped host rate-limit probes (endpoint costs no quota) |

### Caller classes and local refusals

A *sweep* is a scheduled repository-wide check, such as for CI failures or security alerts.

| Class | Callers | Reserve |
|---|---|---|
| Delivery mutation | Merge and auto-merge requests, the PR view, required-checks and merge-capability reads completion makes for its final pass, the status reads that confirm a merge GitHub accepted (completion and owner landing, with or without a wait budget), and CI rerun requests with the workflow listing that selects the run to rerun | None; delivery mutations never observe a reserve |
| Delivery | Every other private VCS call for PR open, completion polling, landing and task PR forge | `delivery_reserve_percent` on `core`; none on `graphql` |
| Background | CI and security-alert sweeps, auto-task sources and deterministic job-step `github.*` calls | `background_reserve_percent` (at least `delivery_reserve_percent` on `core`; `0` disables refusal, delivery floor included) |
| Agent | Agent `github.*` tool calls and any other `github.*` call, including attention's CI read | `agent_reserve_percent` (at least `delivery_reserve_percent` on `core`; `0` disables refusal, delivery floor included) |

A read is refused locally, without calling GitHub, once the resource's remaining count is at or below its class's reserve. It stays refused until GitHub's reset. Delivery's own polling reads therefore cannot spend the `core` calls its merge needs; the delivery reserve does not apply to `graphql`, so completion's GraphQL status reads keep their prior policy. A class whose own reserve is `0` has its refusal disabled, the delivery reserve included.

- **Hold after exhaustion.** For each authenticated primary rate-limit answer, Orbit computes a candidate deadline in this order: the future reset named by the response; the current time plus its `Retry-After`; the recorded future reset; or the current time plus one refresh interval. It records the later of that candidate and any active hold already stored for the resource, so a newly observed deadline cannot shorten an active hold. A rate-limit read showing `0` remaining also records its future reset through that same retained-hold rule. Every read of the held resource on the host (delivery mutations included) is refused locally until the retained deadline; the other resource is unaffected.
- **Typed refusal.** A local refusal returns the same typed throttle as GitHub's answer, naming the resource and resume time and telling agents not to retry early. Completion and landing wait under their deferral policy, and sweeps defer as usual.
- **Log fallback refusals.** `github.run.logs` returns the refusal as an error even when refusing the job-log fallback after an empty, not-yet-ready or invalid-zip run log read (scoped or unscoped), never as empty success or a missing-selection error.
- **Unknown state.** An unreadable or unauthenticated rate-limit answer clears the numeric reading and reports `unknown`, never `0` remaining, which lifts only reserve-based refusals. An active exhaustion hold survives an unknown refresh and still refuses every caller class on that resource until its retained deadline, so status can report `unknown` together with current refusals. Failure to read or write the record never refuses a read, and a read-only process still enforces refusals.

### Clipped rate-limit reads

A rate-limit probe cut short by the caller's own timeout budget—either a zero budget or a timeout under the 15-second standard probe timeout that expires—records nothing.

The record keeps its previous reading with no refresh error, and the refresh interval is not consumed. The interval runs from the last unclipped probe, so the next caller may probe sooner. A probe that runs out the full 15-second timeout, or any other failure, records an `unknown` answer and starts the interval.

### Quota record and status report

Orbit stores one JSON record per GitHub host and credential at `<Orbit data root>/state/github-quota/<host>-<fingerprint>.json` (`$ORBIT_ROOT` if set, else `~/.orbit`). The fingerprint is a truncated SHA-256, never the token. Only the `orbit` binary guards its `gh` calls.

- **Stored fields.** Per resource: limit, remaining count, reset and observation times, any hold, each class's calls and refusals in the current window, per-consumer calls, and the latest exhausted window's spend.
- **Consumer normalization.** Each consumer is a caller class plus a normalized request shape (such as `delivery api GET repos/{owner}/{repo}/pulls/{n}` or `agent run view`). Owners, repos, numbers, SHAs, branches and paths become placeholders; a window tracks 48 distinct consumers and folds the rest into `other`.
- **Locking and timeouts.** Writes lock beside the file and update via atomic rename. A request with a finite timeout waits for the lock and probe no longer than its remaining budget, returning a timeout without calling GitHub or counting the call. Callers without a finite timeout (such as `github.auth.status`) keep the standard lock wait.

Run `orbit tool run github.auth.status` to inspect the record under `quota`.

| Field | What it reports |
|---|---|
| Limit, remaining, reset | Current resource counts (`state: unknown` if GitHub's answer could not be read) |
| Refusal flags | Whether agent (`agent_reads_refused`), background (`background_reads_refused`), delivery polling (`delivery_reads_refused`), and delivery mutation (`delivery_mutations_refused`, only under a rate-limit hold) reads are currently refused |
| Reserve shares | The configured `agent_reserve_percent`, `background_reserve_percent`, and `delivery_reserve_percent` |
| Class counters | Calls and refusals per caller class in the current window |
| `consumers` | Guarded calls per normalized consumer, highest first |
| `untracked_calls` | Calls GitHub counted in the window not made by guarded calls here (other hosts, other processes or external `gh`) |
| `last_exhausted_window` | Same counts for the latest confirmed or estimated exhausted window, kept until the next one |

In `last_exhausted_window`, `estimated: true` means local debits reached zero without GitHub confirming exhaustion; `untracked_calls` is then unknown.

## Host registry

`~/.orbit/hosts.toml` lists the remote Orbit installations this machine reaches over SSH. It is a file of its own, not part of `config.toml`, and no workspace file overrides it. It stores no SSH credentials.

Manage it with `orbit host add`, `orbit host rename` and `orbit host remove`, or the dashboard's Fleet page. `orbit host add` reads the remote's identity and writes an entry like this one:

```toml
schema_version = 1

[[hosts]]
name = "owner"
machine_id = "hm_example_owner"
ssh = "orbit-owner"
task_prefix = "BOX"
```

| Field | Rules |
|---|---|
| `schema_version` | Required integer. This build reads only `1`. |
| `hosts` | The `[[hosts]]` entries. Omitted means no remote hosts. |
| `name` | Required. Defaults to the remote's `machine.name`. At most 128 bytes, with no surrounding whitespace, control characters or path separators. |
| `machine_id` | Required. `hm_` followed by ASCII letters, digits, `_` or `-`, at most 128 bytes. |
| `ssh` | Required SSH alias or `user@host`: ASCII letters, digits and `. _ - @ : [ ]` only, never starting with `-`. |
| `task_prefix` | Required task namespace: two to five uppercase ASCII letters. |

Orbit also writes two fields itself: `host_os`, the remote's operating system read at registration, and `offline`, an operator's offline mark.

Private dashboard write forwarding uses Unix sockets under `~/.orbit/run`. If the home path makes the socket address exceed the host's Unix socket limit, the operator dashboard logs an error and continues serving reads, but cannot accept forwarded writes. A sender with the same problem refuses forwarded writes with an error. Restart the affected dashboard with `HOME` set to a shorter absolute path containing its Orbit state; ensure the state and its owner-only protections are preserved. Forwarded writes never fall back to TCP.

### What makes the file fail to load

Each entry must be unique:

- `name` is unique ignoring case, and differs from this machine's `machine.name`.
- `machine_id` is unique, and differs from this machine's ID.
- `task_prefix` is unique across the entries and this machine.

An unknown key, a malformed entry, an unsupported `schema_version`, or a duplicate name, ID or prefix fails the load. Orbit leaves the file untouched.

If a host name also matches a different host's machine ID, the file still loads. A command that accepts either key refuses a selector matching both hosts, including when one of them is this machine. Run `orbit host list --no-probe` to see the names and IDs, and use a selector unique to the intended host. To resolve a collision, rename the alias by its own unambiguous ID or update its `name` in `hosts.toml`. Change this machine's name with `orbit config set --global machine.name <value>`.

### Replace a legacy `mcp-destinations.toml`

`~/.orbit/mcp-destinations.toml` is no longer read. While it exists, every host-registry load fails with `host_file_conflict`, and `orbit doctor` reports an error.

1. Move the file aside.
2. Run `orbit host add <ssh-target>` for each of its `ssh` rows.
3. Delete the moved file.

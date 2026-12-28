---
title: CLI commands
description: "Every Orbit CLI command and common option, grouped the way orbit --help groups them."
reader: "someone who wants the Orbit CLI command for a job"
question: "which orbit command does this job, and what are its main options?"
---

Look up any Orbit CLI command and its main options, grouped the way
`orbit --help` groups them. Run `orbit <command> --help` for every argument and
option.

## Global options

| Option | Effect |
|---|---|
| `--root <ROOT>` | Use this Orbit data directory. Overrides every other source. |
| `--workspace <SELECTOR>` | Select a registered [workspace](/how-to/workspace-maintenance/) by name, `ws_*` ID, or checkout path. |
| `--format <MODE>` | Set output format: `auto` (table on a terminal, plain when piped), `table`, `plain`, `json`, or `ndjson`. |
| `--json` | Shorthand for `--format json`. |
| `--header` | Start `plain` output with a header row. |

These options work before or after a subcommand, unless that subcommand defines
the same flag.

## Shell completions

`orbit completions <bash|zsh|fish>` prints a static completion script for
Orbit's built-in commands to stdout. See the
[installation guide](/getting-started/install/#shell-completions) for
instructions to load the zsh script.

## Setup

| Command | Purpose |
|---|---|
| `orbit init` | Initialize `~/.orbit`, this machine's identity and task-ID prefix, and a [human crew](/reference/config/#human-crews). `--non-interactive` skips prompts; `--force` resets shipped defaults. |
| `orbit workspace init` | Register this repository as a workspace. Common options: `--name`, `--base-branch`, `--ship-mode pr\|local`, `--role owner\|replica` ([distributed drain](/how-to/distributed-drain/)), `--mcp`, `--preset <file>` ([presets](/reference/config/#workspace-presets)). |
| `orbit workspace list\|show` | List registered workspaces, or show the current one. |
| `orbit workspace readiness [--json]` | Check whether a [replica](/how-to/distributed-drain/#set-it-up-by-hand) can pull from its owner: registration, owner host, owner probe, forge, providers, clock, pull, and drain. Exits 1 when a row fails. |
| `orbit workspace rebind --path <dir> [--dry-run]` | [Rebind this host to a moved checkout](/how-to/workspace-maintenance/#rebind-a-moved-checkout), distinct from [source-remote rebind](/how-to/workspace-maintenance/#rebind-a-moved-source-git-remote). `--dry-run` validates without changing the binding or audit log. |
| `orbit workspace sync [--check] [--all]` | [Converge managed artifacts](/how-to/workspace-maintenance/#synchronize-shipped-defaults) on this binary's shipped defaults. `--check` writes nothing; `--all` covers every workspace on this host. |
| `orbit workspace role <workspace> <owner\|replica>` | Validate or reassert this checkout's role. |
| `orbit workspace ship-mode [pr\|local]` | Print the workspace's ship mode, or change it. |
| `orbit workspace source-remote show` \| `rebind --remote <URL>` | Show the source-repository identity, or replace the remote after a repository transfer. |
| `orbit workspace publication bind\|show\|rebind\|remove` | Manage the binding to a [task-publication repository](/how-to/task-publication/). |
| `orbit workspace remove\|teardown <workspace>` | `remove` deregisters a workspace and keeps its `.orbit`. `teardown --confirm` removes all Orbit artifacts from it. |
| `orbit workspace rename <old> <new>` | Rename a workspace while keeping its stable ID fixed and forwarding the old name permanently. |
| `orbit config show\|keys\|path` \| `get <key>` \| `set <key> <value>` | Read and write [configuration](/reference/config/). `set --global` targets `~/.orbit/config.toml`. |
| `orbit config browser-kit status\|install\|verify\|remove` | [Manage the headless browser kit](/getting-started/install/#prepare-a-browser-kit-for-ui-tasks) that workers use to check UIs. |
| `orbit host add <ssh-target>` \| `list` \| `show <host>` \| `rename <host> <new-name>` \| `remove <host>` | Register, inspect, rename, and remove [remote Orbit hosts](/how-to/multi-host/). |
| `orbit host offline --reason <REASON> [--until <TIMESTAMP>] <HOST>` \| `online <HOST>` | [Acknowledge planned downtime](/how-to/multi-host/#acknowledge-planned-downtime) while keeping a host registered, or mark it online again. |
| `orbit plugin add <source>` \| `upgrade\|enable\|disable\|remove\|show <name>` \| `list\|doctor\|sync` | [Install, grant, and manage plugins](/how-to/plugins/). |
| `orbit plugin secret set\|rm <plugin> <name>` \| `list <plugin>` | Manage a plugin's [declared secrets](/how-to/plugins/#set-secrets); values are never shown. |
| `orbit plugin validate\|test <dir>` \| `scaffold <namespace>` \| `migrate <binary>` | [Author a plugin](/reference/plugin-manifest/): check a source, run conformance cases, generate a starter, or convert v1 tool sidecars. |
| `orbit migrate` | List pending `.orbit` migrations; `--confirm` applies them. The `--backfill-*` and `--adopt-authority` options are [repairs](/how-to/workspace-maintenance/#inspect-and-apply-migrations). |
| `orbit update` | [Install the newest published release](/getting-started/install/#stay-current), or `--version <version>`. `--check` only reports what is available. |

Installed plugins add command groups under `Plugins:` in `orbit --help`.

## Work

### Tasks

A [task](/concepts/tasks/) ID's prefix names the host that holds it. These
verbs address one task by ID and route by that prefix: `show`, `update`,
`artifact get` and `put`, `review-reset`, `reconcile-review`, `repilot` and
`requeue`. Given only the ID, each runs on the holder, and `orbit tool run`
routes the same task tools by their `id` input. Two options change where a
routed verb runs: `--workspace <name or ws_*>` reads that workspace on this
host, and `--host <host>` with `--workspace` reads a workspace on another
host. Without `--workspace`, `--root` or `ORBIT_ROOT` keeps the call on this
machine. An unknown prefix fails with `unknown_task_prefix`; an unreachable
holder fails with `owner_unreachable`.

Other ID-taking verbs, such as `task archive`, `task lint` and
`task settle-merged`, do not route by prefix and take no `--host`. They act on
this machine's store, so run them on the holder over SSH, as in
`ssh <target> orbit task archive <id>`. The
[multi-host guide](/how-to/multi-host/#route-a-task-by-its-prefix) covers
routing across hosts in full.

| Command | Purpose |
|---|---|
| `orbit task add --title <title> --complexity <low\|medium\|hard\|xhard>` | Create a task. Common options: `--description`, `--acceptance-criteria`, `--context`, and `--crew` ([crews](/concepts/agents/#crews)). |
| `orbit task update <id>` | Update fields or append a `--comment`. `--approve` takes the next approval step. `--status` follows the [transition rules](/concepts/tasks/#transition-rules) (see [human-crew rules](/concepts/tasks/#human-crew-tasks)) unless you pass `--force`. Set `--hold-reason` and `--hold-until` together to hold from drains; `--release-hold` clears it. `--delivery-pr` with `--delivery-head` links a pull request you opened by hand, so its merge settles the task. |
| `orbit task repilot <id>` | Request one new [task-pilot](/how-to/continuous-delivery/#1-prepare-proposed-work) assessment. `--full` runs a full assessment instead of a re-check. |
| `orbit task archive <id> [--force]` | Archive a task in any status. A live local run requires `--force`. Restore with `orbit task update <id> --status <status> --force`. |
| `orbit task list` | List tasks, 50 by default. Filter with `--status`, `--tag`, `--type`, `--path`, `--ready`, or `--scheduled`. |
| `orbit task eligible` | List `backlog` and `proposed` tasks whose files overlap no `in-progress` or `review` task. `--explain` shows what holds the rest. |
| `orbit task show <id>` | Show one task. `--fields <a,b>` prints only those fields. |
| `orbit task artifact put <id> <source-path>` \| `get <id> <path>` | Store or read a [task artifact](/concepts/tasks/#task-artifacts). |

#### Health

| Command | Purpose |
|---|---|
| `orbit task lint [id]` | Flag context declarations that need repair and vague acceptance criteria. Without an ID it sweeps active tasks. |
| `orbit task locks list\|contention\|reserve` \| `release <reservation_id>` | Inspect, reserve, and release the file locks that gate parallel dispatch. |
| `orbit task requeue <id> --reason <text>` | Return a blocked task to the queue onto its published candidate. `--discard-candidate` reruns it from scratch. |
| `orbit task recheck-blocked` | List tasks blocked by a missing provider launcher or transient infrastructure. `--confirm` returns the cleared ones to `backlog`. |
| `orbit task settle-merged [id]` | Settle tasks to `done` whose delivery pull request merged outside Orbit, or whose hand-opened pull request an operator linked with `orbit task update --delivery-pr`. `--recovered-claim` settles a follower delivery rescued by hand. |
| `orbit task review-reset <id> --lineage <lineage> --reason <text>` | Reset one review lineage's budget. |
| `orbit task reconcile-review inspect\|status <id>` \| `submit <id> --request <key>` \| `accept-baseline <id>` | Let a `review` task complete when a recovered follower's delivery already merged. `accept-baseline` records a required command already failing at base. |
| `orbit task retry-handoff <handoff_id>` | Retry a stopped authorized handoff through normal owner landing. |
| `orbit task recover-claim <claim_id>` | Operator only, on the owner: recover a live follower claim to a lifecycle-valid status. |
| `orbit task revoke-handoff <handoff_id>` | Operator only, on the owner: revoke an accepted handoff's completion authority. |

For when to use the recovery commands, see
[Recover a failed delivery](/how-to/recover-delivery/) and
[Stop, cancel, and settle](/how-to/distributed-drain/#stop-cancel-and-settle).

#### Bundles

| Command | Purpose |
|---|---|
| `orbit task export --output <archive>` \| `import <archive>` | Export and import portable `tar.zst` [task bundles](/how-to/state-and-backup/#restore-tasks-or-move-them). |
| `orbit task publication publish\|status\|inspect\|restore` | Publish, check, read, or restore a [task snapshot](/how-to/task-publication/). |
| `orbit task reindex` | Rebuild the task index from on-disk task bundles. |

### Scheduled tasks

A [schedule](/concepts/scheduling/#scheduled-tasks) is an earliest start, not
an exact time.

| Command | Purpose |
|---|---|
| `orbit task update <id> --not-before <time>` | Set the earliest start: an RFC 3339 instant or local `YYYY-MM-DDTHH:MM`. `--clear-not-before` clears it. |
| `orbit task list --scheduled` | List future schedules, soonest first. |
| `orbit run ship <id>` | Start the named tasks now, even before their scheduled time. Records `schedule_overridden` and `readiness_overridden` history events. |

### Friction and search

| Command | Purpose |
|---|---|
| `orbit friction add --body <text> --model <model>` \| `list\|stats\|tags` \| `show\|update\|resolve <id>` \| `rehome <id> --to-workspace <workspace>` | [Report and triage friction](/how-to/friction/) records. `rehome` moves a record to the workspace that owns it. |
| `orbit search <query>` | Search tasks, frictions, and decision requests. Decisions default to answered; `--all` adds every status. `--workspaces <selector>` or `--all-workspaces` searches other workspaces. |
| `orbit search reindex` | Rebuild the task search index after an import or restore. |

## Operate

### Workflows

| Command | Purpose |
|---|---|
| `orbit run ship [task_id ...]` | [Ship](/getting-started/workflows/) the named tasks, or the ready backlog, through the gated pipeline. `--mode pr\|local` chooses a pull request or local delivery. See [Shipping named tasks](#shipping-named-tasks). |
| `orbit run auto [--for <duration>] [--concurrency <n>]` | [Drain the backlog](/how-to/continuous-delivery/) for a time window; one pass without `--for`. |
| `orbit run auto --approve-proposed` | Also [approve `proposed` tasks](/how-to/continuous-delivery/#2-authorize-the-backlog) that pass task-pilot verification. |
| `orbit run auto --auto-fix` | Also [repair failing checks and conflicts](/how-to/continuous-delivery/#repair-blocked-pull-requests) on the pull requests the drain opens. |
| `orbit run auto --pull <selector>` | On a replica, [claim work from the owner's backlog](/how-to/distributed-drain/) and hand results back as pull requests. |
| `orbit run auto --stop` | Stop admitting new work while running tasks finish. A hand stop also pauses the opt-in [standing drain](/how-to/standing-drain/); only a hand start resumes it. |
| `orbit run ship\|auto --complete` | Also [finish delivery](/getting-started/workflows/#completing-work-with---complete) and move shipped tasks to `done` instead of `review`. |
| `orbit run ship\|auto --review <layer>` | [Add `before-landing` review](/concepts/tasks/#adding-review-to-one-run) to this run when workspace policy applies none. |
| `orbit run ship\|auto --allow-crew <crew>` | Restrict the run to tasks on these crews. |
| `orbit run readiness [task_id ...]` | [Explain](/how-to/continuous-delivery/#3-check-what-will-actually-start), read-only, why backlog tasks can or cannot start. |
| `orbit run task-pilot [task_id ...]` | Preflight `proposed` and `backlog` tasks and save validated selectors. Omit IDs to discover tasks automatically. |
| `orbit run job <job_id>` | Run any job by ID or YAML path, with `--input key=value`. |

#### Shipping named tasks

Named tasks passed to `orbit run ship` start even when a drain would wait on
them. That overrides a scheduled start, unassessed complexity, missing context
files, and context locks held by another in-flight task. Their history records
the overridden gates and lock holders.

Other holds, including an active pilot, still apply. A wholly held request
reports known holds immediately. A mixed request starts eligible tasks and
records undispatched IDs and reasons in `orbit run show`. Check that run for
holds that arise after submission, and retry held tasks when ready.

### Run inspection

| Command | Purpose |
|---|---|
| `orbit run history` | Recent job runs. Filter with `-j <job_id>`, `--task`, `--state`, and `--since`; `--failures` shows one row per task and root cause. |
| `orbit run show [run_id]` | State and step summary for a run, the most recent by default. `-s <step_id>` shows one step. |
| `orbit run logs [run_id]` | Raw stdout and stderr captured for a run. `--follow` streams it. |
| `orbit run events\|trace [run_id]` | Audit events recorded for a run, as a list or a parent/child tree. |
| `orbit run profiles` | What each delivery kind costs on this host in CPU and memory, minute by minute. `--accuracy` compares admission forecasts with measured load. |
| `orbit run settlements` | On an owner, the failure and release settlements that claimed leaves on follower hosts sent it. |
| `orbit run settlements-hydrate --follower-workspace <workspace>` | Operator only, on the owner: keep each settled claim's leaf run, read from its follower, as evidence. Narrow with `--claim`, `--task`, `--machine`, and `--since`. |

### Maintenance

Each `orbit gc` command reports what it would remove; `--confirm` removes it.

| Command | Purpose |
|---|---|
| `orbit run cancel <run_id> --confirm` | Cancel a pending, running, or retrying run. A cancelled task returns to `backlog`, to `blocked` with `--block`, or to `review` if delivery landed. |
| `orbit run extend <run_id> --for <duration>` \| `concurrency <run_id> --set <n>` | Lengthen a live drain's window, or change how many tasks stay in flight, without restarting it. |
| `orbit gc worktrees` | Job-run worktrees whose task has settled. `--reclaim` removes only `worktree.reclaim` paths and keeps the checkout. |
| `orbit gc tmp` | This checkout's scratch contents (`.orbit/tmp/`), when no job runs are active. |
| `orbit gc deployments` | Deployment directories, executable backups, and store backups beyond the newest `--keep <n>` (default 2) of each. |
| `orbit gc audit` | Audit rows older than `retention.audit_days`; with `--confirm`, first deletes audit reservations whose row exists and marks unresolved those whose call's process ended. Reservations are never pruned. |
| `orbit gc runs` | Pipeline state of terminal runs older than `retention.runs_days` (run and step rows stay), plus old backlog forecasts. See [Backlog forecast retention](#backlog-forecast-retention). |
| `orbit gc journal` | Applied task commit journal rows older than 14 days, except each task's newest. |

#### Backlog forecast retention

`orbit gc runs` also prunes stored backlog forecasts older than 90 days. It
keeps each workspace's newest 60 forecasts, plus its newest 60 forecasts at
least 90 days old per model version 9 and later.

### Jobs and tools

| Command | Purpose |
|---|---|
| `orbit job list` \| `show\|run <job_id>` \| `replay\|resume <run_id>` | List and show [job definitions](/concepts/activities-jobs/), run one, replay a run from step 0, or resume an interrupted run from its checkpoints. |
| `orbit tool list` \| `show\|run <name>` \| `doctor [name]` | List, inspect, run, and health-check registered tools. `run --input '<json>'` passes the tool input. |
| `orbit tool add <path>` \| `remove\|enable\|disable <name>` | Register, remove, enable, or disable an external tool. |
| `orbit tool call-state [--key <key>]` | Inside a run, show what the host recorded for its tool calls, by the key a lost answer named. |
| `orbit script list` \| `show\|grant\|revoke\|history <name>` | Grant and inspect the [workspace scripts](/reference/job-scripts/) a job step may run. Editing a script makes its grant stale. |

### Fleet notices

| Command | Purpose |
|---|---|
| `orbit notice post --kind <warn\|incident\|maintenance\|info> --title <title>` | Post a [fleet notice](/how-to/fleet-notices/), or update the open one with the same key. |
| `orbit notice close [id] --reason <text>` | Close a notice by ID or `--dedupe-key`. |
| `orbit notice list` \| `show <id>` | List open notices, or show one. |

## Observe

| Command | Purpose |
|---|---|
| `orbit attention` | [List what waits on an operator](/how-to/attention/): pilot holds, blocked tasks, failed runs, open decisions, review waits, red CI, and more. `--all` reads every workspace and host. |
| `orbit attention wait --since <cursor>` | Block until the attention list changes, with no model turn. `--timeout` defaults to `30m`. See [Wait for attention changes](#wait-for-attention-changes). |
| `orbit audit list\|stats` \| `show <id>` \| `export --output <file>` \| `prune --older-than <duration> --confirm` | Query, export, and prune the audit event log. |
| `orbit audit resolve <execution_id> --finding <made\|not-made\|partial> --note <text>` | Operator only: settle an unresolved call, or one with an unknown step, with what you found it did. |
| `orbit log tail` | Print recent lines of the unified Orbit log feed. `-f` follows it. |
| `orbit doctor` | Check workspace health: config, database, disk, indexes, locks, and runs. `--problems` prints failures and warnings only; `--fix-*` flags run opt-in repairs. |
| `orbit doctor providers` | Show each executor's provider CLI, sandbox readiness, and usage limits. |
| `orbit doctor fs-access <profile> <path>` | Dry-run a path against a [filesystem profile's](/reference/policy-format/) read and modify rules. |
| `orbit doctor admission-receipts [--compact]` | Show owner admission receipt counts and sizes. `--compact` replaces idle and settled receipts with tombstones. |
| `orbit ps [--all] [--json]` | List live Orbit processes: role, PID, image start, and `same` or `other` executable. `--all` adds one-shot commands and clock ticks. See [Read the process list](#read-the-process-list). |

See [Investigate failures from the terminal](/how-to/diagnostics/).

### Wait for attention changes

`orbit attention wait` requires a wait grant. Call `orbit.attention` with
`wait_grant` over MCP and export the returned token as
`ORBIT_ATTENTION_WAIT_TOKEN`.

| Exit code | Meaning |
|---|---|
| `0` | Attention items changed. |
| `3` | Timed out with no change. |
| `4` | The degraded source set changed. |
| `5` | The final read failed (every read failed, or only the last after earlier reads succeeded). Prints no envelope. |

### Read the process list

`orbit ps` works outside a workspace and changes nothing. It reads
registrations from three roots: the one this invocation uses, the host-global
one, and the current directory's workspace. By default it lists `mcp serve`,
`mcp listen`, `dashboard`, and `drain`. `--all` adds one-shot commands and
clock ticks.

Before an [update](/getting-started/install/#stay-current), run
`orbit ps --all` to find registered processes. Rows marked `other` run another
image, so stop them before the update takes effect.

The list is not every process that may still run an old image:

- **Unregistered processes are omitted.** A process that cannot write under its
  authority, such as a sandboxed one, is not listed.
- **Incomplete results cannot prove absence.** An incomplete result cannot show
  that a registration is missing or gone.
- **Incomplete output explains why.** Examples include a root that cannot be
  read completely, or running inside an Orbit-managed activity where PIDs are
  not host PIDs. With `--json`, `complete` is `false` and `reasons` lists the
  causes.

## Analytics

The [dashboard](/how-to/dashboard/analytics/#agents) shows the same rankings.

| Command | Purpose |
|---|---|
| `orbit agents scorecard --role <implementers\|reviewers\|pilots>` | Score one role's rows by model and recorded effort. `--window` (default `30d`), `--until`, and `--min-support` select; `--by-type` and `--per-task` break implementers down. |
| `orbit agents show --role <role> --crew <crew>` | Show one row's terms and the tasks behind each count. |
| `orbit agents ci-failures` | List required-check failures on candidate heads by cause: `code`, `flaky`, `infrastructure`, or `unknown`. |
| `orbit codebase analytics` \| `show <path>` | Rank risky repository paths, or show one path's place in every ranking with backing tasks. `--window` (default `90d`), `--min-support`, and `--rollup file\|dir\|crate` select. |
| `orbit codebase related <path>` | List files that usually change alongside one file. |

## Scheduler

| Command | Purpose |
|---|---|
| `orbit clock tick` | Run one scheduler pass: fire due [routines](/concepts/scheduling/#routine) and mint due [auto-tasks](/concepts/scheduling/#auto-task). `--dry-run` fires nothing, but persists checkout validation and opens the scheduler store. |
| `orbit clock status\|pause\|enable\|repair` \| `set --cadence-seconds <n>` | Inspect and control the [host scheduler clock](/concepts/scheduling/#the-host-scheduler-clock). `repair` rewrites a clock unit that names a missing, moved, or stale program. |
| `orbit routine list` \| `show <name>` | List routines with their next-due time and last fire, or show one. |
| `orbit routine enable\|disable\|pause\|resume <name>` | `enable` and `disable` change the versioned definition (operator only); `pause` and `resume` act on this host only. |
| `orbit routine breaker reset\|bypass <name>` | [Reset or bypass a routine's host-local circuit breaker](/how-to/recurring-work/#recover-a-tripped-routine). |
| `orbit routine init [--install-clock]` | Read this machine's identity; `--install-clock` also installs the OS clock unit. |
| `orbit auto-task add --name <name> --title <title>` \| `list` \| `show\|update <name>` | Define and inspect auto-task templates. |
| `orbit auto-task toggle <name> <on\|off>` | Enable or disable a definition. Switching off a [review Orbit ships](/how-to/recurring-work/#change-turn-off-or-delete) is operator only. |
| `orbit auto-task mint <name>` | Mint a task from a definition now, ignoring schedule, dedupe, and `enabled`. |
| `orbit auto-task delete\|restore <name>` | Delete a definition, or reinstate a deleted shipped default. |
| `orbit auto-task recover\|reset <name>` | Preview or apply an [audited repair](/how-to/recurring-work/#repair-a-delivery-triggered-definition) of a delivery-triggered definition. |
| `orbit automation explain <definition>` | Show what a routine's or auto-task's [condition trigger](/reference/scheduling-yaml/#condition-triggers) matches over live state, writing nothing. |
| `orbit automation clear-stall <definition> --reason <text>` | Clear a stalled condition on the workspace owner. |

See [Schedule recurring work](/how-to/recurring-work/).

## Services

| Command | Purpose |
|---|---|
| `orbit mcp init\|remove` | Register or unregister an [MCP client integration](/how-to/mcp-integration/): `--client <name>`, `--all`, or `--auto`, with `--scope workspace\|home`. `init --operator` registers operator authority. |
| `orbit mcp serve` | Serve the MCP tool surface over stdio. `--mode remote <ssh-host>` or `--mode federated` relays to other servers; `--role` and `--toolset` choose the surface ([roles](/how-to/mcp-integration/#roles), [toolsets](/how-to/mcp-integration/#toolsets)). |
| `orbit mcp listen [addr]` | Serve the same surface on a TCP socket, `127.0.0.1:7879` by default. |
| `orbit web serve` | Serve the [dashboard](/how-to/dashboard/) on `127.0.0.1:7878`. `--operator` grants operator capability for governed controls. |
| `orbit web connect <ssh-host>` | Open a remote host's dashboard over an SSH tunnel. |
| `orbit web open` | [Enrol a browser](/how-to/dashboard/#enrol-a-browser) to write on this host's dashboard. `--no-open` prints the ticket URL, `--host <name>` uses a trusted host, and `--reset` revokes enrolled browsers. |

## Advanced

### Decision requests

With `decision_channel.enabled` on, work held on a human decision raises a
[decision request](/how-to/decision-channels/).

| Command | Purpose |
|---|---|
| `orbit decision list` | List open decision requests. `--all` adds closed ones; narrow with `--state`, `--gate`, `--task`, `--topic`, or `--q`. See [Filter and page decision lists](#filter-and-page-decision-lists). |
| `orbit decision show <id>` \| `answer <id> <answer>` | Show one request with its allowed answers, or answer one as the operator. |
| `orbit decision raise --task <id> --question <text> --options <json>` | [Raise a multiple-choice decision](/how-to/decision-channels/#decisions-and-acts-an-agent-raises) on a human-crew task. |
| `orbit decision council-report` | Show how often the act council agreed with the operator, by request, act kind and ballot. Operator only. |
| `orbit decision reverse <id>` | Re-open a request that a precedent, model, or peer answer settled. Operator only. |
| `orbit decision rule-auto <rule> <on\|off>` | Turn auto on or off for one corpus rule. |
| `orbit decision submit <id> <answer> --channel <channel> --token <token>` | Submit a human's answer through a registered decision channel. |
| `orbit decision digest --channel <channel>` | Raise any missing approval requests for a channel and show its decision digest. |
| `orbit decision channel register <channel> --human <human> --plugin <plugin>` \| `list` \| `revoke\|rotate-key <channel>` | Register, list, revoke, and rotate this host's decision channels. |
| `orbit decision apply-tool allow\|revoke <ns>.<verb>` \| `list` | Manage plugin tools a plugin decision answer may apply on this host. Each entry pins the plugin's manifest digest; upgrades suspend it until re-allowed. |

#### Filter and page decision lists

- `--all` adds answered, superseded, and expired requests. Any listing that
  includes a closed state sorts newest first and shows 50 requests per page by
  default.
- Narrow results with `--state` (repeatable), `--gate`, `--task`, `--topic`, or
  `--q` (every term must match).
- Pass `--projection summary` for one row per request.
- Page with `--limit` (1 to 200) and `--offset`. With `--json`, the response
  reports `total` and `truncated`.

### Pre-approved act lines

| Command | Purpose |
|---|---|
| `orbit act check '<line>' --cwd <dir>` | Print the `[[acts.allow]]` entry a command line would match in a directory and the words it would run, or why it matches none. Reads the global config and changes nothing. |

### Experiments

| Command | Purpose |
|---|---|
| `orbit experiment create <name>` \| `update <id>` \| `clone <id> --name <name>` | Define, edit, or copy a draft [experiment](/how-to/experiments/): `--arms <json>`, `--hypothesis`, `--primary-metric`, `--mode shadow\|live`, and more. |
| `orbit experiment start\|pause\|resume\|reweight\|conclude\|abandon <id>` | Move an experiment through its lifecycle (operator only). `start` needs `experiments.enabled`; `pause`, `reweight`, `conclude`, and `abandon` need `--reason <text>`; `conclude --arm <arm>` records the winner. |
| `orbit experiment assign <id> --task <task> --arm <arm>` | Force a task into an active arm of a running experiment. |
| `orbit experiment readout <id>` | Show per-arm outcomes, intervals, and the [verdict](/how-to/experiments/#read-the-readout). |
| `orbit experiment show <id>` \| `list` | Show one experiment with its arms and event log, or list the workspace's experiments. |
| `orbit experiment delete <id> --reason <text>` | Delete a finished experiment that never applied a treatment. |

### Residents

| Command | Purpose |
|---|---|
| `orbit resident show <task-or-seat>` \| `list [--all]` | Show a [mandate](/reference/resident-mandates/#inspect-a-mandate) or [standing seat](/reference/resident-mandates/#standing-seats) with its authority and state, or list mandates and the workspace's configured seat, even when empty. `--all` includes done, archived, or rejected assignments within the same workspace. |
| `orbit resident grant <task>` | [Widen](/reference/resident-authority/#widen-the-authority) (`--add`, `--add-workspace`) or [narrow](/reference/resident-authority/#narrow-the-authority) (`--remove`, `--drop-workspace`, `--deadline`) a mandate's authority. |
| `orbit resident relay <task> --quote <words> --source <json>` | [Relay a human's words](/reference/resident-authority/#relay-a-humans-words) to a resident, verbatim. It never changes authority. |
| `orbit resident control <task-or-seat> <pause\|resume\|stop\|wake\|takeover\|release> --reason <why>` | Control when a resident fires. `pause` and `resume` accept a seat name; other actions need the task ID. `stop` ends the mandate and leaves its seat empty until `resume` names the seat. |
| `orbit resident checkpoint <task> --record <json>` | Append the live cycle's checkpoint record. |
| `orbit resident metrics\|digest` | Report resident [metrics or digest](/how-to/run-a-resident/#digest-and-metrics): interventions, escalations, and reversals. |

#### Resident acts

A resident does not set a configuration key or write an auto-task definition
itself. On the live home-broker route, an explicit workspace outside the
mandate is refused as `resident_scope_refused`; a covered or omitted workspace
selector reaches the act route and is refused as `resident_act_route`. A direct
store GC invocation from a live cycle that lacks `jobs` is refused as
`capability_denied` by the pipeline capability, because dispatch does not
forward that call to the home broker. When the call is forwarded, it is
separately refused as `resident_act_route` only after the earlier live
home-broker checks pass: the `default_input: true` input floor
(`capability_denied`), and an uncovered, unknown or ambiguous `workspace` or
`workspaces` selector, refused as `resident_scope_refused`;
with `workspace` omitted, the mandate deadline also refuses it as
`resident_right_refused` before the act route.
The resident [raises the requested call as an act](/reference/resident-authority/#raise-a-config-auto-task-or-store-gc-act)
instead. The act council releases an auto-task definition
under `[acts] machine_approval = "on"`; a config change and store GC run on the
operator's approval.

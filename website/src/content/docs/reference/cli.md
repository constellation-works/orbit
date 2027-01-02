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

## Setup

| Command | Purpose |
|---|---|
| `orbit init` | Initialize `~/.orbit`, this machine's identity and task-ID prefix, and a [human crew](/reference/config/#human-crews). `--non-interactive` skips prompts; `--force` resets shipped defaults, replacing customized shipped files and keeping definitions you added. |
| `orbit update` | [Install the newest published release](/getting-started/install/#stay-current), or `--version <version>`. `--check` only reports what is available. |
| `orbit config show\|keys\|path` \| `get <key>` \| `set <key> <value>` | Read and write [configuration](/reference/config/). `set --global` targets `~/.orbit/config.toml`. |
| `orbit config browser-kit status\|install\|verify\|remove` | [Manage the headless browser kit](/getting-started/install/#prepare-a-browser-kit-for-ui-tasks) that workers use to check UIs. |
| `orbit workspace list\|show` | List registered workspaces, or show the current one. |
| `orbit workspace readiness [--json]` | Check whether a [replica](/how-to/distributed-drain/#set-it-up-by-hand) can pull from its owner: registration, owner host, owner probe, forge, providers, clock, pull, and drain. Exits 1 when a row fails. |
| `orbit workspace init` | Register this repository as a workspace. Common options: `--name`, `--base-branch`, `--ship-mode pr\|local`, `--role owner\|replica` ([distributed drain](/how-to/distributed-drain/)), `--mcp`, `--preset <file>` ([presets](/reference/config/#workspace-presets)). |
| `orbit workspace sync [--check] [--all]` | [Converge managed artifacts](/how-to/workspace-maintenance/#synchronize-shipped-defaults) on this binary's shipped defaults. `--check` writes nothing; `--all` covers every workspace on this host. |
| `orbit workspace rebind --path <dir> [--dry-run]` | [Rebind this host to a moved checkout](/how-to/workspace-maintenance/#rebind-a-moved-checkout), distinct from [source-remote rebind](/how-to/workspace-maintenance/#rebind-a-moved-source-git-remote). `--dry-run` validates without changing the binding or audit log. |
| `orbit workspace rename <old> <new>` | Rename a workspace while keeping its stable ID fixed and forwarding the old name permanently. |
| `orbit workspace source-remote show` \| `rebind --remote <URL>` | Show the source-repository identity, or replace the remote after a repository transfer. |
| `orbit workspace ship-mode [pr\|local]` | Print the workspace's ship mode, or change it. |
| `orbit workspace role <workspace> <owner\|replica>` | Validate or reassert this checkout's role. |
| `orbit workspace publication show\|bind\|rebind\|remove` | Manage the binding to a [task-publication repository](/how-to/task-publication/). |
| `orbit workspace remove\|teardown <workspace>` | `remove` deregisters a workspace and keeps its `.orbit` and task store. `teardown --confirm` removes all Orbit artifacts from it. |
| `orbit host list` \| `show <host>` \| `add <ssh-target>` \| `rename <host> <new-name>` | Register, inspect, and rename [remote Orbit hosts](/how-to/multi-host/). |
| `orbit host offline --reason <REASON> [--until <TIMESTAMP>] <HOST>` \| `online <HOST>` | [Acknowledge planned downtime](/how-to/multi-host/#acknowledge-planned-downtime) while keeping a host registered, or mark it online again. |
| `orbit host remove <host>` | Remove a [remote Orbit host](/how-to/multi-host/). |
| `orbit plugin list\|show <name>\|doctor` \| `validate <dir>` | [Inspect plugins](/how-to/plugins/) or check a plugin source without installing it. |
| `orbit plugin add <source>` \| `scaffold <namespace>` \| `migrate <binary>` | [Install a plugin](/how-to/plugins/), generate a starter, or convert v1 tool sidecars ([manifest reference](/reference/plugin-manifest/)). |
| `orbit plugin test <dir>` \| `sync` \| `upgrade <name> <source>` \| `enable\|disable <name>` | Test conformance cases, sync pinned plugins, upgrade, enable, or disable a plugin. |
| `orbit plugin secret list <plugin>` \| `set\|rm <plugin> <name>` | Manage a plugin's [declared secrets](/how-to/plugins/#set-secrets); values are never shown. |
| `orbit plugin remove <name> --confirm` | Uninstall a plugin. Requires `--confirm`. |
| `orbit migrate` | List pending `.orbit` migrations; `--confirm` applies them. The `--backfill-*` and `--adopt-authority` options are [repairs](/how-to/workspace-maintenance/#inspect-and-apply-migrations). |
| `orbit completions <bash\|zsh\|fish>` | Print a static completion script for Orbit's built-in commands to stdout. See the [installation guide](/getting-started/install/#shell-completions) to load the zsh script. |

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

#### Read

| Command | Purpose |
|---|---|
| `orbit task list` | List tasks, 50 by default. Filter with `--status`, `--tag`, `--type`, `--path`, `--ready`, or `--scheduled`. |
| `orbit task show <id>` | Show one task. `--fields <a,b>` prints only those fields. |
| `orbit task eligible` | List `backlog` and `proposed` tasks whose files overlap no `in-progress` or `review` task. `--explain` shows what holds the rest. |
| `orbit task lint [id]` | Flag context declarations that need repair and vague acceptance criteria. Without an ID it sweeps active tasks. |

#### Create

| Command | Purpose |
|---|---|
| `orbit task add --title <title> --complexity <low\|medium\|hard\|xhard>` | Create a task. Common options: `--description`, `--acceptance-criteria`, `--context`, and `--crew` ([crews](/concepts/agents/#crews)). |
| `orbit task artifact get <id> <path>` \| `put <id> <source-path>` | Read or store a [task artifact](/concepts/tasks/#task-artifacts). |
| `orbit task export --output <archive>` \| `import <archive>` | Export and import portable `tar.zst` [task bundles](/how-to/state-and-backup/#restore-tasks-or-move-them). |
| `orbit task publication status\|inspect\|publish\|restore` | Check, read, publish, or restore a [task snapshot](/how-to/task-publication/). |

#### Change

| Command | Purpose |
|---|---|
| `orbit task update <id>` | Update fields or append a `--comment`. `--approve` takes the next approval step. Closing a `review` task when nothing landed requires `--lands-nothing <reason>`. `--status` follows the [transition rules](/concepts/tasks/#transition-rules) (see [human-crew rules](/concepts/tasks/#human-crew-tasks)) unless you pass `--force`. Set `--hold-reason` and `--hold-until` together to hold from drains; `--release-hold` clears it. `--delivery-pr` with `--delivery-head` links a pull request you opened by hand, so its merge settles the task (operator only by default; optional owning-host opt-in via `machine.delivery.agent_link` — see [Recover a failed delivery](/how-to/recover-delivery/#deliver-with-a-pull-request-you-opened)). |
| `orbit task repilot <id>` | Request one new [task-pilot](/how-to/continuous-delivery/#1-prepare-proposed-work) assessment. `--full` runs a full assessment instead of a re-check. |
| `orbit task locks list\|contention\|reserve` \| `release <reservation_id>` | Inspect, reserve, and release the file locks that gate parallel dispatch. |
| `orbit task review-reset <id> --lineage <lineage> --reason <text>` | Reset one review lineage's budget. |
| `orbit task reconcile-review inspect\|status <id>` \| `submit <id> --request <key>` \| `accept-baseline <id>` | Let a `review` task complete when a recovered follower's delivery already merged. `accept-baseline` records a required command already failing at base. |
| `orbit task retry-handoff <handoff_id>` | Retry a stopped authorized handoff through normal owner landing. |
| `orbit task recover-claim <claim_id>` | Operator only, on the owner: recover a live follower claim to a lifecycle-valid status. |
| `orbit task requeue <id> --reason <text>` | Return a blocked task to the queue onto its published candidate. `--discard-candidate` reruns it from scratch. |
| `orbit task recheck-blocked` | List tasks blocked by a missing provider launcher or transient infrastructure. `--confirm` returns the cleared ones to `backlog`. |
| `orbit task reindex` | Rebuild the task index from on-disk task bundles. |

#### Finish

| Command | Purpose |
|---|---|
| `orbit task revoke-handoff <handoff_id>` | Operator only, on the owner: revoke an accepted handoff's completion authority. |
| `orbit task settle-merged [id]` | Settle tasks to `done` whose delivery pull request merged outside Orbit, or whose hand-opened pull request was linked with `orbit task update --delivery-pr` — by an operator by default, or by an identified agent session when the owning host enables `machine.delivery.agent_link` (see [settlement conditions](/how-to/recover-delivery/#when-the-linked-task-settles)). `--recovered-claim` settles a follower delivery rescued by hand. |
| `orbit task archive <id> [--force]` | Archive a task in any status. A live local run requires `--force`. Restore with `orbit task update <id> --status <status> --force`. |

For when to use the recovery commands, see
[Recover a failed delivery](/how-to/recover-delivery/) and
[Stop, cancel, and settle](/how-to/distributed-drain/#stop-cancel-and-settle).

### Scheduled tasks

A [schedule](/concepts/scheduling/#scheduled-tasks) is an earliest start, not
an exact time.

| Command | Purpose |
|---|---|
| `orbit task update <id> --not-before <time>` | Set the earliest start: an RFC 3339 instant or local `YYYY-MM-DDTHH:MM`. `--clear-not-before` clears it. |
| `orbit task list --scheduled` | List future schedules, soonest first. |
| `orbit run ship <id>` | Start the named tasks now, even before their scheduled time. Records `schedule_overridden` and `readiness_overridden` history events. |

### Friction

| Command | Purpose |
|---|---|
| `orbit friction list` \| `show <id>` \| `stats\|tags` \| `add --body <text> --model <model>` \| `update <id>` \| `rehome <id> --to-workspace <workspace>` \| `resolve <id>` | [Report and triage friction](/how-to/friction/) records. `rehome` moves a record to the workspace that owns it. |

### Decision requests

With `decision_channel.enabled` on, work held on a human decision raises a
[decision request](/how-to/decision-channels/).

| Command | Purpose |
|---|---|
| `orbit decision list` | List open decision requests. `--all` adds closed ones; narrow with `--state`, `--gate`, `--task`, `--topic`, or `--q`. See [Filter and page decision lists](#filter-and-page-decision-lists). |
| `orbit decision show <id>` | Show one request with its allowed answers. |
| `orbit decision council show` | Show the act council's settings, the global `config.toml` that holds them and whether the council is on. |
| `orbit decision council on` \| `off` | Turn the act council on or off in this workspace. `on` is refused while `decision.council.crews` is empty. Operator only. |
| `orbit decision council report` | Show how often the act council agreed with the operator, by request, act kind and ballot. Operator only. |
| `orbit decision raise --task <id> --question <text> --options <json>` | [Raise a multiple-choice decision](/how-to/decision-channels/#decisions-and-acts-an-agent-raises) on a human-crew task. |
| `orbit decision digest --channel <channel>` | Raise any missing approval requests for a channel and show its decision digest. |
| `orbit decision reverse <id>` | Re-open a request that a precedent or model answer settled. Operator only. |
| `orbit decision channel list` \| `register <channel> --human <human> --plugin <plugin>` \| `rotate-key\|revoke <channel>` | List, register, rotate, and revoke this host's decision channels. |
| `orbit decision rule-auto <rule> <on\|off>` | Turn auto on or off for one corpus rule. |
| `orbit decision apply-tool list` \| `allow\|revoke <ns>.<verb>` | Manage plugin tools a plugin decision answer may apply on this host. Each entry pins the plugin's manifest digest; upgrades suspend it until re-allowed. |
| `orbit decision answer <id> <answer>` | Answer an open decision request as the operator. |
| `orbit decision submit <id> <answer> --channel <channel> --token <token>` | Submit a human's answer through a registered decision channel. |

#### Filter and page decision lists

- `--all` adds answered, superseded, and expired requests. Any listing that
  includes a closed state sorts newest first and shows 50 requests per page by
  default.
- Narrow results with `--state` (repeatable), `--gate`, `--task`, `--topic`, or
  `--q` (every term must match).
- Pass `--projection summary` for one row per request.
- Page with `--limit` (1 to 200) and `--offset`. With `--json`, the response
  reports `total` and `truncated`.

### Fleet notices

| Command | Purpose |
|---|---|
| `orbit notice list` \| `show <id>` | List open notices, or show one. |
| `orbit notice post --kind <warn\|incident\|maintenance\|info> --title <title>` | Post a [fleet notice](/how-to/fleet-notices/), or update the open one with the same key. |
| `orbit notice close [id] --reason <text>` | Close a notice by ID or `--dedupe-key`. |

### Attention

| Command | Purpose |
|---|---|
| `orbit attention` | [List what waits on an operator](/how-to/attention/): pilot holds, blocked tasks, failed runs, open decisions, review waits, red CI, and more. `--all` reads every workspace and host. |
| `orbit attention wait --since <cursor>` | Block until the attention list changes, with no model turn. `--timeout` defaults to `30m`. See [Wait for attention changes](#wait-for-attention-changes). |

#### Wait for attention changes

`orbit attention wait` requires a wait grant. Call `orbit_attention` with
`wait_grant: true` over MCP from a session bound to the intended host's
workspace (a federated fan-out read does not mint one) and export the returned
token as `ORBIT_ATTENTION_WAIT_TOKEN`.

| Exit code | Meaning |
|---|---|
| `0` | Attention items changed. |
| `3` | Timed out with no change. |
| `4` | The degraded source set changed. |
| `5` | The final read failed (every read failed, or only the last after earlier reads succeeded). Prints no envelope. |

### Search

| Command | Purpose |
|---|---|
| `orbit search <query>` | Search tasks, frictions, and decision requests. Decisions default to answered; `--all` adds every status. `--workspaces <selector>` or `--all-workspaces` searches other workspaces. |
| `orbit search reindex` | Rebuild the task search index after an import or restore. |

## Operate

### Workflows

#### Read

| Command | Purpose |
|---|---|
| `orbit run show [run_id]` | State and step summary for a run, the most recent by default. `-s <step_id>` shows one step. |
| `orbit run history` | Recent job runs. Filter with `-j <job_id>`, `--task`, `--state`, and `--since`; `--failures` shows one row per task and root cause. |
| `orbit run logs [run_id]` | Raw stdout and stderr captured for a run. `--follow` streams it. |
| `orbit run events\|trace [run_id]` | Audit events recorded for a run, as a list or a parent/child tree. |
| `orbit run settlements` | On an owner, the failure and release settlements that claimed leaves on follower hosts sent it. |
| `orbit run readiness [task_id ...]` | [Explain](/how-to/continuous-delivery/#3-check-what-will-actually-start), read-only, why backlog tasks can or cannot start. |
| `orbit run profiles` | What each delivery kind costs on this host in CPU and memory, minute by minute. `--accuracy` compares admission forecasts with measured load. |

#### Create

| Command | Purpose |
|---|---|
| `orbit run auto [--for <duration>] [--concurrency <n>]` | [Drain the backlog](/how-to/continuous-delivery/) for a time window; one pass without `--for`. |
| `orbit run auto --approve-proposed` | Also [approve `proposed` tasks](/how-to/continuous-delivery/#2-authorize-the-backlog) that pass task-pilot verification. |
| `orbit run auto --auto-fix` | Also [repair failing checks and conflicts](/how-to/continuous-delivery/#repair-blocked-pull-requests) on the pull requests the drain opens. |
| `orbit run auto --pull <selector>` | On a replica, [claim work from the owner's backlog](/how-to/distributed-drain/) and hand results back as pull requests. |
| `orbit run auto --stop` | Stop admitting new work while running tasks finish. A hand stop also pauses the opt-in [standing drain](/how-to/standing-drain/); only a hand start resumes it. |
| `orbit run ship [task_id ...]` | [Ship](/getting-started/workflows/) the named tasks, or the ready backlog, through the gated pipeline. `--mode pr\|local` chooses a pull request or local delivery. See [Shipping named tasks](#shipping-named-tasks). |
| `orbit run ship\|auto --complete` | Also [finish delivery](/getting-started/workflows/#completing-work-with---complete) and move shipped tasks to `done` instead of `review`. |
| `orbit run ship\|auto --review <layer>` | [Add `before-landing` review](/concepts/tasks/#adding-review-to-one-run) to this run when workspace policy applies none. |
| `orbit run ship\|auto --allow-crew <crew>` | Restrict the run to tasks on these crews. |
| `orbit run task-pilot [task_id ...]` | Preflight `proposed` and `backlog` tasks and save validated selectors. Omit IDs to discover tasks automatically. |
| `orbit run job <job_id>` | Run any job by ID or YAML path, with `--input key=value`. |

#### Change

| Command | Purpose |
|---|---|
| `orbit run concurrency <run_id> --set <n>` \| `extend <run_id> --for <duration>` | Change how many tasks stay in flight, or lengthen a live drain's window, without restarting it. |
| `orbit run settlements-hydrate --follower-workspace <workspace>` | Operator only, on the owner: keep each settled claim's leaf run, read from its follower, as evidence. Narrow with `--claim`, `--task`, `--machine`, and `--since`. |
| `orbit run cancel <run_id> --confirm` | Cancel a pending, running, or retrying run. A cancelled task returns to `backlog`, to `blocked` with `--block`, or to `review` if delivery landed. |

#### Shipping named tasks

Named tasks passed to `orbit run ship` start even when a drain would wait on
them. That overrides a scheduled start, unassessed complexity, missing context
files, and context locks held by another in-flight task. Their history records
the overridden gates and lock holders.

Other holds, including an active pilot, still apply. A wholly held request
reports known holds immediately. A mixed request starts eligible tasks and
records undispatched IDs and reasons in `orbit run show`. Check that run for
holds that arise after submission, and retry held tasks when ready.

### Jobs

| Command | Purpose |
|---|---|
| `orbit job list` \| `show <job_id>` \| `replay\|resume <run_id>` | List and show [job definitions](/concepts/activities-jobs/), replay a run from step 0, or resume an interrupted run from its checkpoints. Run a job with `orbit run job <job_id>`. |

### Scripts

| Command | Purpose |
|---|---|
| `orbit script list` \| `show\|history\|grant\|revoke <name>` | Grant and inspect the [workspace scripts](/reference/job-scripts/) a job step may run. Editing a script makes its grant stale. |

### Tools

| Command | Purpose |
|---|---|
| `orbit tool list` \| `show <name>` \| `doctor [name]` | List, inspect, and health-check registered tools. |
| `orbit tool call-state [--key <key>]` | Inside a run, show what the host recorded for its tool calls, by the key a lost answer named. |
| `orbit tool add <path>` \| `enable\|run\|disable\|remove <name>` | Register, enable, run (`run --input '<json>'`), disable, or remove an external tool. |

### Experiments

| Command | Purpose |
|---|---|
| `orbit experiment list` \| `show <id>` \| `readout <id>` | List the workspace's experiments, show one with its arms and event log, or show per-arm outcomes, intervals, and the [verdict](/how-to/experiments/#read-the-readout). |
| `orbit experiment add <name>` \| `clone <id> --name <name>` | Define or copy a draft [experiment](/how-to/experiments/): `--arms <json>`, `--hypothesis`, `--primary-metric`, `--mode shadow\|live`, and more. |
| `orbit experiment update\|start\|pause\|resume\|reweight <id>` | Edit or move an experiment through its lifecycle (operator only). `start` needs `experiments.enabled`; `pause` and `reweight` need `--reason <text>`. |
| `orbit experiment assign <id> --task <task> --arm <arm>` | Force a task into an active arm of a running experiment. |
| `orbit experiment conclude\|abandon <id>` | Finish an experiment (operator only). `conclude --arm <arm>` records the winner; both need `--reason <text>`. |
| `orbit experiment remove <id> --reason <text>` | Remove an eligible draft, concluded or abandoned experiment; refused if it ran live and assigned tasks or concluded with an arm (even shadow). [Complete removal restrictions](/how-to/experiments/#remove-a-finished-experiment). |

### Residents

| Command | Purpose |
|---|---|
| `orbit resident list [--all]` \| `show <task-or-seat>` | List mandates and the workspace's configured seat (even when empty), or show a [mandate](/reference/resident-mandates/#inspect-a-mandate) or [standing seat](/reference/resident-mandates/#standing-seats) with its authority and state. `--all` includes done, archived, or rejected assignments within the same workspace. |
| `orbit resident digest\|metrics` | Report resident [digest or metrics](/how-to/run-a-resident/#digest-and-metrics): interventions, escalations, and reversals. |
| `orbit resident checkpoint <task> --record <json>` | Append the live cycle's checkpoint record. |
| `orbit resident grant <task>` | [Widen](/reference/resident-authority/#widen-the-authority) (`--add`, `--add-workspace`) or [narrow](/reference/resident-authority/#narrow-the-authority) (`--remove`, `--drop-workspace`, `--deadline`) a mandate's authority. |
| `orbit resident relay <task> --quote <words> --source <json>` | [Relay a human's words](/reference/resident-authority/#relay-a-humans-words) to a resident, verbatim. It never changes authority. |
| `orbit resident control <task-or-seat> <pause\|resume\|stop\|wake\|takeover\|release> --reason <why>` | Control when a resident fires. `pause` and `resume` accept a seat name; other actions need the task ID. `stop` ends the mandate and leaves its seat empty until `resume` names the seat. |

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
while it is on; a config change and store GC run on the
operator's approval.

### Standing acts

A standing act is a command line the operator approves ahead of time on one
host. Only the operator adds or changes one. These commands are not MCP tools.

| Command | Purpose |
|---|---|
| `orbit decision act list` | List this host's standing acts, on or off. |
| `orbit decision act add '<line>' --cwd <dir>` | Add a standing act. Narrow or widen it with `--branch`, `--resident-only`, `--require-approval` and `--timeout-seconds`. |
| `orbit decision act update <id>` | Change a standing act; fields not named stay as they are. |
| `orbit decision act on <id>` \| `off <id>` \| `remove <id>` | Turn a standing act on or off, or remove it. |
| `orbit decision act check '<line>' --cwd <dir>` | Print the standing act a command line would match in a directory and the words it would run, or why it matches none. Changes nothing. |

Add `--host <name>` to run any of them on another registered host.

## Scheduler

| Command | Purpose |
|---|---|
| `orbit clock tick` | Run one scheduler pass: fire due [routines](/concepts/scheduling/#routine) and mint due [auto-tasks](/concepts/scheduling/#auto-task). `--dry-run` fires nothing, but persists checkout validation and opens the scheduler store. |
| `orbit clock install [--dry-run]` | Install the OS clock unit; `--dry-run` only prints this machine's name and ID. |
| `orbit clock status\|enable\|disable\|repair` \| `set --cadence-seconds <n>` | Inspect and control the [host scheduler clock](/concepts/scheduling/#the-host-scheduler-clock). `repair` rewrites a clock unit that names a missing, moved, or stale program. |
| `orbit routine list` \| `show <name>` | List routines with their next-due time and last fire, or show one. |
| `orbit routine enable\|disable\|pause\|resume <name>` | `enable` and `disable` change the versioned definition (operator only); `pause` and `resume` act on this host only. |
| `orbit routine breaker reset\|bypass <name>` | [Reset or bypass a routine's host-local circuit breaker](/how-to/recurring-work/#recover-a-tripped-routine). |
| `orbit auto-task list` \| `show <name>` | List auto-task definitions, or show one. |
| `orbit auto-task add --name <name> --title <title>` \| `mint <name>` | Define an auto-task template, or mint a task now ignoring schedule, dedupe, and `enabled`. |
| `orbit auto-task update <name>` \| `enable\|disable <name>` | Edit a definition, or enable/disable it. Any change to a [review Orbit ships](/how-to/recurring-work/#change-turn-off-or-remove) that does not tighten it is operator only. |
| `orbit auto-task restore <name>` \| `recover\|reset <name>` \| `remove <name>` | Reinstate a removed shipped default, preview or apply an [audited repair](/how-to/recurring-work/#repair-a-delivery-triggered-definition) of a delivery-triggered definition, or remove a definition. |
| `orbit automation explain <definition>` | Show what a routine's or auto-task's [condition trigger](/reference/scheduling-yaml/#condition-triggers) matches over live state, writing nothing. |
| `orbit automation clear-stall <definition> --reason <text>` | Clear a stalled condition on the workspace owner. |

See [Schedule recurring work](/how-to/recurring-work/).

## Observe

The [dashboard](/how-to/dashboard/analytics/#agents) shows the same rankings.

| Command | Purpose |
|---|---|
| `orbit audit list` \| `show <id>` \| `stats` \| `export --output <file>` | Query and export the audit event log. |
| `orbit audit resolve <execution_id> --finding <made\|not-made\|partial> --note <text>` | Operator only: settle an unresolved call, or one with an unknown step, with what you found it did. |
| `orbit audit prune --older-than <duration> --confirm` | Prune old audit events. |
| `orbit log` | Print recent lines of the unified Orbit log feed. `-f` follows it. |
| `orbit agent show --role <role> --crew <crew>` | Show one row's terms and the tasks behind each count. |
| `orbit agent scorecard --role <implementers\|reviewers\|pilots>` | Score one role's rows by model and recorded effort. `--window` (default `30d`), `--until`, and `--min-support` select; `--by-type` and `--per-task` break implementers down. |
| `orbit agent ci-failures` | List required-check failures on candidate heads by cause: `code`, `flaky`, `infrastructure`, or `unknown`. |
| `orbit codebase show <path>` \| `analytics` | Show one path's place in every ranking with backing tasks, or rank risky repository paths. `--window` (default `90d`), `--min-support`, and `--rollup file\|dir\|crate` select. |
| `orbit codebase related <path>` | List files that usually change alongside one file. `--window` (default `30d`), `--min-support`, and `--top` select. |

See [Investigate failures from the terminal](/how-to/diagnostics/).

## Upkeep

Each `orbit gc` command reports what it would remove; `--confirm` removes it.

| Command | Purpose |
|---|---|
| `orbit doctor` | List workspace findings in one line each. Use `--all` for the full table, `--check <name>` for details, or `--deep` for deferred checks and a SQLite page scan. |
| `orbit doctor providers` | Show each executor's provider CLI, sandbox readiness, and usage limits. |
| `orbit doctor fs-access <profile> <path>` | Dry-run a path against a [filesystem profile's](/reference/policy-format/) read and modify rules. |
| `orbit doctor admission-receipts [--compact]` | Show owner admission receipt counts and sizes. `--compact` replaces idle and settled receipts with tombstones. |
| `orbit doctor artifact-blobs` | Preview missing task artifact payloads and recovery-source mismatches. Use `--confirm` with `--source <PATH>` to restore verified bytes, with `--acknowledge-loss --reason <TEXT>` to record unrecoverable loss, or with both. |
| `orbit ps [--all] [--json]` | List live Orbit processes: role, PID, image start, and `same` or `other` executable. `--all` adds one-shot commands and clock ticks. See [Read the process list](#read-the-process-list). |
| `orbit gc worktrees` | Job-run worktrees whose task has settled. `--reclaim` removes only `worktree.reclaim` paths and keeps the checkout. |
| `orbit gc tmp` | This checkout's scratch contents (`.orbit/tmp/`), when no job runs are active. |
| `orbit gc deployments` | Deployment directories, executable backups, and store backups beyond the newest `--keep <n>` (default 2) of each. |
| `orbit gc audit` | Audit rows older than `retention.audit_days`; with `--confirm`, first deletes audit reservations whose row exists and marks unresolved those whose call's process ended. Reservations are never pruned. |
| `orbit gc runs` | Pipeline state of terminal runs older than `retention.runs_days` (run and step rows stay), plus old backlog forecasts. See [Backlog forecast retention](#backlog-forecast-retention). |
| `orbit gc journal` | Applied task commit journal rows older than 14 days, except each task's newest. |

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

### Backlog forecast retention

`orbit gc runs` also prunes stored backlog forecasts older than 90 days. It
keeps each workspace's newest 60 forecasts, plus its newest 60 forecasts at
least 90 days old per model version 9 and later.

## Integration

| Command | Purpose |
|---|---|
| `orbit mcp init` | Register an [MCP client integration](/how-to/mcp-integration/): `--client <name>`, `--all`, or `--auto`, with `--scope workspace\|home`. `init --operator` registers operator authority. |
| `orbit mcp serve` | Serve the MCP tool surface over stdio. `--mode remote <ssh-host>` or `--mode federated` relays to other servers; `--role` and `--toolset` choose the surface ([roles](/how-to/mcp-integration/#roles), [toolsets](/how-to/mcp-integration/#toolsets)). |
| `orbit mcp listen [addr]` | Serve the same surface on a TCP socket, `127.0.0.1:7879` by default. |
| `orbit mcp remove` | Unregister an MCP client integration using the same `--client`, `--all`, `--auto`, and `--scope` flags as `init`. |
| `orbit web serve` | Serve the [dashboard](/how-to/dashboard/) on `127.0.0.1:7878`. `--operator` grants operator capability for governed controls. |
| `orbit web connect <ssh-host>` | Open a remote host's dashboard over an SSH tunnel. |
| `orbit web open` | [Enrol a browser](/how-to/dashboard/#enrol-a-browser) to write on this host's dashboard. `--no-open` prints the ticket URL, `--host <name>` uses a trusted host, and `--reset` revokes enrolled browsers. |

Enabled plugins add command groups under a `Plugins:` heading in `orbit --help`. With more than ten groups, the heading splits into numbered sections, `Plugins 1:`, `Plugins 2:` and so on, with up to ten groups in each.

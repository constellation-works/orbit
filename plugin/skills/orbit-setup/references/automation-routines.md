# Automation: routines

## Contents

- [The seeded routines](#the-seeded-routines)
- [Authoring a routine](#authoring-a-routine)
  - [Changing a routine's trigger](#changing-a-routines-trigger)
  - [Condition triggers](#condition-triggers)
- [Routines a plugin seeds](#routines-a-plugin-seeds)

## The seeded routines

`orbit workspace init` seeds the routines `seeding.routines` selects (`"all"` by
default), named `<base>-<workspace>`; see [Seeding
policy](configuration-layers.md#seeding-policy) to change the selection or
reconcile a workspace.

All start disabled except `worktree-gc` and `task-pilot`, which start enabled
only when the policy selects them; a workspace seeded while they shipped
disabled keeps its `enabled` value. The `host-health` auto-task is seeded
disabled, like every shipped auto-task ([Auto-tasks](auto-tasks-authoring.md)).
Cron routines resolve nothing per machine, so two hosts seed identical bytes.

The state-triggered `task-pilot`, `resident-cycle` and `act-council` also pin this host's
machine id (`trigger.state.owner_machine`) and the registered base branch
(`trigger.state.branch`); a second host registering the workspace seeds itself
owner of its own copy. `orbit routine list` shows their names here.

| Base name | Cadence | Target | What it does |
|---|---|---|---|
| `worktree-gc` | hourly | `worktree_gc_pipeline` | Reclaims worktrees whose task settled to done, rejected or archived, or sat in someday 336 hours (14 days); prunes `.orbit/tmp` entries untouched 24 hours (`scratch_older_than_hours`). |
| `task-pilot` | state trigger (`preparation_eligible`) | `task_pilot_pipeline` | Fingerprints eligible proposed/backlog tasks each tick and preflights a batch with no fresh assessment (seeded `batch_size` 5, mixed crews included); quiet while the backlog is unchanged. |
| `resident-cycle` | state trigger (`resident_due`) | `resident_cycle_pipeline` | Disabled by default. Starts one bounded cycle per active resident mandate when something it acts on changed (a change to a task in its `watch`, a state change of a task its cycles acted on, an answered decision request, an operator comment, a warn, incident or maintenance notice opening or clearing, except resident-keyed notices and those authored by the mandate's assignment task, or a qualifying attention item in a covered workspace that its rights can act on appearing or changing fingerprint after standing for the 10-minute hold), or its heartbeat expired, or its `sweep_minutes` elapsed with no model cycle started for that long, or its planned next wake came. That wake is an independent reason only when the latest cycle's own checkpoint plan, clamped between the cadence floor and the heartbeat, falls strictly before the heartbeat; with no usable checkpoint of its own (none, or one that ended `incomplete`) the heartbeat is the planned check, and a plan clamped to the heartbeat adds no reason, so that heartbeat can take the unchanged skip when its guards pass. An unchanged heartbeat check starts no model cycle and does not reset the sweep clock; never inside its cadence floor or beside a live cycle. Tool calls are scoped to the mandate's granted rights and workspaces; an open maintenance notice makes it observe-only. Plain lint only reads; `orbit task lint --restore-pruned` (one task or a sweep) is refused inside a cycle because no right grants context maintenance: restore as an operator outside it. |
| `act-council` | state trigger (`act_requested`) | `act_council_pipeline` | Disabled by default. The act council's only switch: the operator sets it with `orbit decision council on` and `off`. Seats one council run on each open act request a council may approve: one read-only member per crew in the host's global `decision.council.crews`, each casting one ballot, and all must approve. Starts nothing while that list is empty. Compare its approvals with the operator's answers with `orbit decision council report`. |
| `ci-failure-sweep` | hourly at :05 | `ci_failure_sweep_pipeline` | Files deduped proposed CI findings, pilots them, admits only current warning-free repairs to backlog. |
| `dependabot-alert-sweep` | daily at 03:25 host-local time | `dependabot_alert_sweep_pipeline` | Files remediation tasks for Dependabot, code-scanning and secret-scanning findings. |
| `store-gc` | daily at 04:17 | `store_gc_pipeline` | Applies `orbit gc audit`, `orbit gc runs`, and `orbit gc journal`: prunes audit rows older than `retention.audit_days` (this workspace and unregistered workspace ids) and unreferenced audit blobs; drops terminal-run pipeline state older than `retention.runs_days`, and per-minute resource history and admission forecasts older than 30 days, except the newest counted rows; prunes stored backlog forecasts (`backlog_forecasts`, not admission forecasts) older than 90 days whatever `retention.runs_days` says, except each workspace's newest 60 and its newest 60 forecasts at least 90 days old per model version 9 and later; deletes applied task commit journal rows older than 14 days, keeping each task's newest applied row. Other workspaces keep their own window. Review all three plans first — [maintenance-storage.md](maintenance-storage.md#store-retention). The default run window is 30 days; smaller is refused, to keep 30-day reliability and forecast evidence. |
| `task-publication` | weekly Sunday at 04:47 host-local time (`47 4 * * 0`) | `task_publication_pipeline` | Disabled by default (publishing task prose to a remote is an operator decision). Publishes only this owned workspace; unbound ones record `skipped: publication_unbound`; unchanged content is a recorded no-op; attachments always omitted. Replicas report it owner-only, never fire it. Missed runs skip; overlaps forbidden — [publication-bind.md](publication-bind.md#weekly-publication-routine). |

`finding-verification`, `evolution-pass` (with the evolution ledger) and `ux-rules` were removed;
`pilot-warning-triage` was retired via its `pilot_warnings_held` trigger, not
its job. `orbit workspace sync` retires seeded copies. A definition targeting
`finding_verification_pipeline`, `evolution_pass_pipeline` or
`ux_rules_pipeline` loads as retired and never fires, unless the workspace
defines a job of that name, which resolves first and stays active.

A definition on `pilot_warnings_held` loads as retired though its
`escalation_triage_pipeline` target still ships; a cron definition targeting
that job stays active. Triage a pilot-warning hold with the dashboard's Triage
action (runs `escalation_triage_pipeline`). Nothing runs the UX rules; Orbit
runs no UI rule checks and files no tasks from them.

Leftover keys: [Maintenance — Retired features](maintenance-retired-features.md#retired-features-and-their-keys).

## Authoring a routine

Only a `job:` target is accepted; wrap a single activity in a one-step job
(`activity:` is rejected).

```yaml
schemaVersion: 1
name: <routine-name>              # unique across every routine source on the host
enabled: true                      # kill-switch in the definition file
trigger:
  cron: "0 22 * * *"              # 5-field, host-local time
  missed_run: skip                 # skip | catch_up_once
target: job:<job-name>
policy:
  timeout_minutes: 10
  retries: { max: 2, backoff_minutes: 2 }
  overlap: forbid                  # forbid | allow
```

Parsing is fail-closed: a bad schema version, unknown field, unresolvable
target or unparsable cron makes *that routine* absent with a load error; it
never fires with defaults. `orbit routine show <name>` gives an installed
example and effective state; `orbit routine --help` lists commands. Copy the
schema version and field names from an installed definition.

### Changing a routine's trigger

An operator can replace the `trigger:` block without opening the file: the
**edit** link beside the cadence in **Automation › Routines**, or
`orbit.routine.control` with `action: "set_trigger"`, the observed `target` and
`expected_trigger`, and the new `trigger`.

Both refuse a target or trigger changed since read, check the trigger as the
loader would (exactly one of `cron`, `state`, `deliveries_landed` or
`condition`; a parsing cron; a state kind whose job is the routine's target;
`overlap: forbid` for state and delivery triggers; a type-checking condition
or `when` guard), and rewrite only the `trigger:` block, dropping its comments.

Name, target, policy and `enabled` are not editable this way. Editing a seeded
routine makes it a local edit that `orbit workspace sync` keeps and stops
refreshing from the template.

### Condition triggers

A routine's `trigger.condition` or an auto-task's `schedule.condition` is a CEL
predicate over task and workspace state.

It is type-checked on load; a file is refused for an unknown field, a
non-`bool` result, a computed `tasks[...]` or `board.by_tag[...]` index, a task
scope without a top-level status or literal-tag conjunct, an optional field
(`task.origin`, `task.crew`, `self.last_fired`, ...) read without `has()`,
`matches()`, or an expression over 4 KiB, 200 nodes or two nested
comprehensions. The error names file, clause and line:column.

Only the workspace owner fires; followers and replicas write and admit nothing.
A `task` or `workspace` subject fires once per edge (true for `for_minutes`,
then held until `rearm`), under a durable fire ID no crash, restart or second
clock can repeat. An auto-task files one task; a routine submits one job run
with subject and fire in its input. Unknown values never fire.

Enabling baselines subjects already true unless `on_enable: fire_existing`;
`orbit auto-task enable <name> --dry-run` previews the count, and an enable
over `max_matches` is refused (a routine stalls as `too_many_matches`).

Fire caps and cooldown defer fires; a match storm, a chain deeper than 5
(`loop_suspected`) or a subject flipping more than three times an hour stalls
the definition until `orbit automation clear-stall <name> --reason <text>`
(operator, audited). `host` and `file` scopes are refused.

`orbit automation explain <name>` (MCP `orbit.automation.explain`, `--toolset
automation`) shows read-only: matches with arm state and holds, closest misses,
one subject's clause tree, and tracking (stall, last pass and skip, recent fires
with chain, `self`). `orbit auto-task list`, `orbit routine list` and the
dashboard show condition state and stalls.

Cron, interval, delivery and state triggers also take a `when` guard (a
workspace predicate without `self`). A false or unknown guard holds the fire: a
cron or interval slot waits (`guard_miss: wait`, default) or skips
(`guard_miss: skip`), delivery debt and state members are kept, and the skip
records `guard_false` or `guard_unknown`. Schema: the website's Scheduling YAML
reference, Condition triggers.

A job step may target an auto-task (`target: auto-task:<name>`) with CEL
`wait_until`, `expire_when` and `reuse_when`, checked on load and explained by
`orbit automation explain job:<name>`. An enabled job declares `schemaVersion:
3` and runs detached; a waiting step parks the run durably until the owner clock
revisits it.

A step with `require_result` also needs a matching `completion` block
([auto-tasks](auto-tasks-authoring.md#proving-a-job-step-with-a-completion-contract))
or holds. Under `schemaVersion: 2` these fields fail to load, even when null, so
an older Orbit refuses the file rather than drop its waits. Keys: the website's
Activity and job YAML reference, Auto-task steps.

## Routines a plugin seeds

`orbit plugin enable <ns>` seeds each plugin routine as
`.orbit/routines/<ns>-<name>.yaml` with `enabled: false` and a
`# provenance: plugin:<ns>@<version>` header; a plugin never ships a schedule
already on, and may target only its own jobs or a shipped default. Turning one
on is the ordinary reviewed edit.

An upgrade re-seeds a file only while it matches what the plugin wrote; an
edited file is kept with a warning until `orbit plugin enable <ns> --force`.
Disabling or removing the plugin (host-wide, or `--scope workspace`) leaves the
file: the tick skips it without a load error, and `orbit routine list` and the
dashboard hide it. `orbit routine list --all` shows it `inactive` with a reason
naming the plugin; `orbit routine show <name>` still resolves it. Re-enabling
restores it without re-seeding.

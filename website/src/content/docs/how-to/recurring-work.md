---
title: Schedule recurring work
description: "Install the host scheduler clock, turn on routines that start jobs, and define auto-tasks that file tasks on a schedule."
reader: "an operator scheduling recurring jobs or tasks on a machine"
question: "how do I install the clock, run routines, and schedule auto-tasks?"
---

Install the host scheduler clock, then choose what it runs: **routines** start
jobs on a schedule, and **auto-tasks** file tasks on a schedule. For the model
behind them, see [Routines and auto-tasks](/concepts/scheduling/).

:::tip[Let your agent set it up]
Ask your agent to **install the Orbit clock and turn on worktree GC**, or to
**file a dependency audit every Monday**; the `orbit-setup` skill does both.
After that, the dashboard's [Automation view](/how-to/dashboard/automation/#automation) toggles
routines and auto-tasks and controls the clock.
:::

## 1. Install the clock

```bash
orbit clock install
```

This installs a per-user unit (launchd on macOS, a systemd user timer on
Linux) that runs `orbit clock tick` at the configured cadence, one minute by
default. Each tick reads the routines and auto-tasks of every registered owner
checkout on this machine. Nothing is
scheduled until the clock runs.

```bash
orbit clock status
orbit clock disable                       # stop scheduled ticks
orbit clock enable
orbit clock set --cadence-seconds 300   # whole minutes only
```

Pausing the clock leaves each routine's own pause state alone, and a manual
`orbit clock tick` still works.

To see what a change would do, run a tick by hand:

```bash
orbit clock tick --dry-run --verbose     # what would fire; dispatches nothing
orbit --workspace <name> clock tick      # only that workspace's schedules
```

A dry-run tick dispatches no routine and mints no auto-task, but it is not
write-free. It still persists the validation status of registered checkouts and
opens or migrates the host's scheduler store.

The clock starts runs without your login shell. If scheduled runs need a
provider token or a `GITHUB_TOKEN`, set up
[scheduled credentials](#scheduled-credentials).

### If the Orbit binary moves

The unit runs Orbit by absolute path. If that binary moves or is removed,
ticks stop while `orbit clock status` can still report the clock as enabled.
`orbit update` repairs the unit; after installing Orbit another way, run
`orbit clock repair`. Repair never resumes a clock you paused.

## 2. Turn on routines

`orbit workspace init` seeds the shipped routines into `.orbit/routines/`.
`orbit workspace sync` refreshes them after an upgrade and keeps your edits.

| Routine | Ships | What it does |
|---|---|---|
| `worktree-gc` | Enabled | Removes worktrees left by settled tasks. Start here. |
| `task-pilot` | Enabled | Pilots eligible new tasks. |
| `store-gc` | Disabled | Daily audit, run-state and applied journal retention (14-day fixed journal window), plus pruning stored backlog forecasts older than 90 days. See the retention note below. |
| `ci-failure-sweep` | Disabled | Files failing CI runs as proposed repair tasks. |
| `dependabot-alert-sweep` | Disabled | Files Dependabot, code-scanning, and secret-scanning alerts as tasks. See [Security alert sweeps](#security-alert-sweeps). |
| `resident-cycle` | Disabled | Runs a cycle for each [resident](/reference/resident-mandates/) that is due. |
| `act-council` | Disabled | Seats a council of models on each open act request a council may approve. `orbit decision council on` and `off` switch it. It starts nothing while `decision.council.crews` is empty. |
| `task-publication` | Disabled | [Publishes task snapshots](/how-to/task-publication/#scheduled-publication) weekly, Sunday at 04:47 host-local time. Leave it off until you opt into publishing task prose. |

For stored backlog forecasts, `store-gc` keeps each workspace's newest 60
forecasts and its newest 60 forecasts at least 90 days old per model version 9
and later.

Seeding appends the workspace name to each routine's name, so the routines of
a workspace called `my-project` are `worktree-gc-my-project`,
`task-pilot-my-project` and so on. Use that full name in the commands below;
`orbit routine list` shows it.

Turn a routine on or off with its switch in **Automation → Routines**, or from
the CLI as an operator:

```bash
orbit routine list            # enabled, paused, next due, last fire
orbit routine show <name>
orbit routine enable <name>
orbit routine disable <name>
```

Git ignores `.orbit/`, so the change applies to this checkout on this machine.
No routine ships work; for that, see [Ship unattended](#ship-unattended).

![Automation → Routines, with For you in the navigation rail, the sweep clock, routine filter, Next hour timeline, two enabled routines, and the Paused group collapsed.](../../../assets/dashboard/dashboard-automation.png)

### Write a routine

Add a YAML file under `.orbit/routines/`:

```yaml
schemaVersion: 1
name: ci_failure_sweep_myrepo
description: File failing CI runs as proposed repair tasks.
enabled: true
trigger:
  cron: "5 * * * *"     # 5-field cron, host-local time
  missed_run: skip      # or catch_up_once: one make-up run after downtime
target: job:ci_failure_sweep_pipeline
policy:
  timeout_minutes: 30
  overlap: forbid       # skip a fire while the previous one runs; or allow
  retries:
    max: 0
    backoff_minutes: 15
```

- `target` must be a job. To schedule one activity, wrap it in a one-step job.
- Orbit skips an invalid file; it never fires with defaults.
- `orbit doctor` warns when an enabled cron routine's last success is older
  than three times its schedule interval.

Every field and trigger type is in
[Scheduling YAML](/reference/scheduling-yaml/).

### Keep a routine off one machine

A routine has no host field. Every machine with a registered owner checkout
and a running clock evaluates it. To keep it off one machine, pause it there:

```bash
orbit routine pause <name>
orbit routine resume <name>
```

Pauses stay on that machine, are never synced, and survive reboots.

### Security alert sweeps

The `dependabot-alert-sweep` routine watches three alert families on your Git
host — Dependabot, code scanning, and secret scanning — and files one bounded
set of remediation tasks per run. It ships disabled and fires once a day after
you enable it. It is separate from the
[`dependency-freshness`](#built-in-maintenance-sweeps) auto-task, which skips
dependencies under a security advisory and leaves them to this sweep.

Each run collects up to 100 open alerts per family, then files at most 10
tasks. Dependabot alerts are grouped by package, and code-scanning alerts that
share a cause are filed as one group. An alert that an open sweep task already
covers stays with that task, and the skip names the covering task. Dependabot
and code-scanning alerts below moderate severity are left out; secret-scanning
alerts are always filed.

Each family reports collection and capability on its own. A family the host
cannot read is reported as unavailable coverage, never as a clean bill of
health. Collection runs on the host, outside worker sandboxes: host
credentials never reach workers, and secret values are stripped from the
snapshot before anything is filed.

The seeded routine name carries your workspace name
(`dependabot-alert-sweep-<workspace>`); `orbit routine list` shows the full
name. The shortest route from inspection to filed tasks is:

```bash
orbit routine show <name>   # installed definition, effective state, recent fires
orbit clock status          # the clock must be installed and enabled (see above)
orbit routine enable <name>
orbit clock enable
```

Scheduled runs need the host's GitHub access, so set it up under
[Scheduled credentials](#scheduled-credentials) first. Then find what the
sweep filed:

```bash
orbit task list --tag security            # every task the sweep files
orbit task list --tag dependabot-sweep    # or code-scanning-sweep, secret-scanning-sweep
orbit run history                         # recent runs, including sweep runs
```

## 3. Define recurring chores as auto-tasks

An auto-task is a task template that the clock files on a schedule. A new
chore is a new definition; there is no routine to enable. For ready-made
repository audits, start from a
[built-in maintenance sweep](#built-in-maintenance-sweeps).

```bash
orbit auto-task add \
  --name weekly-dep-audit \
  --cron "0 9 * * 1" \
  --title "Audit outdated dependencies" \
  --body "Audit the lockfile and file follow-up tasks." \
  --acceptance-criteria "List outdated packages and their latest versions." \
  --acceptance-criteria "File follow-up tasks for known advisories." \
  --tag maintenance
```

Each fire files one task. This definition files it as `proposed`, so you
approve it before it runs.

Give exactly one trigger:

| Trigger | Fires | Starts |
|---|---|---|
| `--cron "<expr>"` | On a 5-field cron schedule, host-local time. | Enabled |
| `--every-minutes <n>` | Every `n` elapsed minutes. | Enabled |
| `--deliveries-landed '<JSON>'` | Once verified deliveries land on a branch. | Disabled. Check it with `orbit auto-task show <name> --preview`, then enable it. |

| Option | Effect |
|---|---|
| `--status` | Status of filed tasks. With the default `backlog`, a task is filed as `proposed` unless the definition is tagged `no-diff-expected`. Any other status is used as given. |
| `--dedupe` | `skip-if-open` (default) skips a fire while the previous task is still open. `always` files regardless. |
| `--crew` | [Crew](/concepts/agents/) for filed tasks. |
| `--priority` | `low`, `medium` (default), `high` or `critical`. |
| `--tag` | Extra tag on each filed task, beside the `auto-task:<name>` tag. Repeatable. |
| `--required-tools` | Exact tool names copied to each filed task. |

The definition file's fields, dedupe and preconditions are in
[Scheduling YAML](/reference/scheduling-yaml/).

### Mint one now

```bash
orbit auto-task mint weekly-dep-audit
```

This files one task immediately, like **Mint now** in the dashboard. It
ignores the schedule, the dedupe policy and `enabled`, and does not move the
next scheduled fire. Use it to see what a definition produces before you leave
it running.

### Change, turn off, or remove

```bash
orbit auto-task list --enabled
orbit auto-task show weekly-dep-audit
orbit auto-task update weekly-dep-audit --cron "0 9 * * 2"   # only the fields you pass
orbit auto-task disable weekly-dep-audit                  # keeps definition and history
orbit auto-task remove weekly-dep-audit --reason "moved to Renovate"
```

`remove` refuses while a task filed from the definition is still open, and
names those tasks. `--force` removes anyway and leaves them alone.

Removing a shipped definition also opts out of it: later
`orbit workspace init --force` and `orbit workspace sync` runs leave it out.
`orbit auto-task restore <name>` brings it back with its shipped settings.

Agents can only tighten a review Orbit ships: `code-review`,
`delivery-code-review`, `full-code-review` and `security-review`. Without
operator authority a call may:

- switch it on;
- run it more often: a shorter interval, a lower delivery threshold, or a cron
  expression that keeps every old time and adds more;
- append all the parts of the shipped task body that the definition omits, in
  their shipped order.

Every other change is refused and nothing changes, including switching it off,
removing it, editing its text, and adding a definition under its name. The refusal names the
command to run yourself. A change Orbit cannot compare is refused too, such as
moving to another kind of trigger, or changing between a cron with one fixed
daily time and any other. A call that names an agent or model, such as
`orbit tool run --model <model>`, counts as an agent's. Every other definition
stays open to agents.

### Repair a delivery-triggered definition

A `--deliveries-landed` definition keeps a ledger of the deliveries it still
owes a review. `recover` and `reset` only preview until you pass `--reason`:

```bash
# Resume after a settings change; this keeps the debt.
orbit auto-task recover <name> --adopt-settings --reason "<why>"
# Reconcile a rebased branch; this keeps the debt.
orbit auto-task recover <name> --replay-history --reason "<why>"
# Re-file a settled action that closed without accepted evidence.
orbit auto-task recover <name> --reissue-action --reason "<why>"
# Forget the debt and re-baseline at the branch head.
orbit auto-task reset <name> --reason "<why>"
# Waive one settled failed batch (operator only).
orbit auto-task update <name> \
  --waive-batch <batch-id> \
  --waiver-reason "<why>"
```

`reset` refuses while an action is executing; `reset --force` abandons that
action instead of cancelling it. Removing the definition runs the same reset,
so `remove` refuses whenever `reset` would. The trigger's fields are in
[Scheduling YAML](/reference/scheduling-yaml/).

#### Move to a new security policy

`recover --adopt-settings` never adopts a changed `security_policy`: it
refuses with `security_policy_changed`, because the new path rules would
reclassify the retained debt. To move to a new policy without discarding
old-policy debt, settle the debt first under the recorded definition:
restore the recorded policy, let the consumer settle every pending landing
and evidence obligation, then update the file to the new policy and preview
the new baseline with `orbit auto-task reset <name> --json`. Apply the
reasoned `orbit auto-task reset <name> --reason "<why>"` only after
confirming the preview discards no outstanding obligation; the reset starts
the new consumer at the branch head.

## 4. Watch it work

A routine fire is an ordinary run, and a filed task is an ordinary task. The
**Automation** view shows each routine's and auto-task's next fire and last
result; `orbit routine list` and `orbit auto-task list` show the same. Find
what was filed by its tag:

```bash
orbit task list --tag maintenance
orbit task list --tag auto-task:weekly-dep-audit
```

Approve anything filed as `proposed`, then let a
[delivery window](/how-to/continuous-delivery/) pick it up.

### Check routine health over HTTP

The dashboard reads routine health from `GET /api/routines` on the dashboard
server. Query it directly when you want the same read in a script or from
another machine:

```bash
curl -s http://127.0.0.1:7878/api/routines | python3 -m json.tool
```

This reaches the dashboard server already running on this host (see
[Open the dashboard](/how-to/dashboard/)); it starts nothing. The server only
listens on loopback and refuses non-loopback binds. From another machine,
connect first with [`orbit web connect`](/how-to/dashboard/access/#open-it-over-ssh)
or [Tailscale Serve](/how-to/dashboard/access/#open-it-over-tailscale-serve),
then query the loopback URL that connection prints.

The response is host-scoped: `generated_at` stamps the read (served from a
memo a few seconds old), `clock` reports the scheduler clock, and `routines`
holds one row per routine. Each row carries the routine `name`, its display
`state` (`scheduled`, `disabled`, `paused`, `waiting`, `never_observed`,
`unavailable`, or `tripped`), whether it is `enabled`, the next scheduled
slot in `next_due`, and the most recent fire in `last_fire`:

```json
{
  "generated_at": "2026-12-14T01:00:00Z",
  "machine_name": "my-server",
  "clock": { "health": "healthy" },
  "routines": [
    {
      "name": "worktree-gc-my-project",
      "state": "scheduled",
      "enabled": true,
      "next_due": "2026-12-14T02:00:00+01:00",
      "last_fire": {
        "state": "succeeded",
        "ok": true,
        "started_at": "2026-12-14T01:00:03+01:00",
        "finished_at": "2026-12-14T01:00:41+01:00",
        "duration_ms": 38000
      }
    }
  ]
}
```

`last_fire.state` is the fire lifecycle (`intent`, `dispatched`,
`succeeded`, `skipped`, `failed`, `timed_out`, or `error`); `ok` is `true`
on success, `false` on failure, and null for anything else. `started_at` is
when the fire was recorded, `finished_at` is its last update (null while the
fire is still in flight), and `duration_ms` is its wall-clock duration (null
while in flight). A routine that has never fired reports `last_fire: null`
and a cron routine with no computable slot reports `next_due: null`.

A successful HTTP response — or a loaded dashboard, or `ok` from the
server's liveness probe — proves only that the server answers. It does not
prove the scheduler is firing. Confirm that instead: `last_fire` timestamps
advancing on schedule, `next_due` set for cron routines, and `clock.health`
`healthy`. A stale or missing `last_fire` on a routine that should have
fired means the scheduler is not firing it — work through
[If nothing fires](#if-nothing-fires). A `clock.health` of `unknown` means
the clock itself could not be inspected; the routine rows are still returned
rather than failing the whole read, so check the clock separately instead of
treating the rows as proof it runs.

## Ship unattended

No routine ships work. To ship while you are away, start an `orbit run auto`
drain for a window, or run `orbit run ship` yourself. A drain without
`--complete` leaves shipped work in `review` for you. Turn on worktree GC
first.

The `ship-sweep` routine and the `workflow.auto_ship` setting were removed. A
config that still sets the key loads with the ordinary unknown-key warning and
never ships.

## Scheduled credentials

The clock starts `orbit clock tick` with no login shell, so a variable you
export interactively never reaches a scheduled run. Put those credentials in
`~/.orbit/clock.env` instead. The file is machine-global, never synced, and
never copied into the unit file.

1. Installing the clock creates the file, owner-only and holding only
   comments, and never overwrites an existing one. The tick
   refuses a file that is a symlink, owned by another user, or readable by
   group or others, so keep it that way:

   ```bash
   chmod 600 ~/.orbit/clock.env
   ```

2. Add one `NAME=value` per line:

   ```ini
   # ~/.orbit/clock.env — never commit or share this file
   CLAUDE_CODE_OAUTH_TOKEN=<token-from-claude-setup-token>
   ANTHROPIC_CREDITS_API_KEY_1=<api-key-for-the-credits-crew>
   GITHUB_TOKEN=<github-token>
   ```

3. Admit each name. A name that nothing admits is loaded for nobody.

   - **For every crew:** add it to the workspace's
     [`execution.env.pass`](/reference/config/#settable-keys). The list
     replaces the default, so restate the baseline names:

     ```bash
     orbit config set execution.env.pass \
       '["HOME", "PATH", "CODEX_HOME", "TMPDIR", "USER", "__CF_USER_TEXT_ENCODING", "CLAUDE_CODE_OAUTH_TOKEN", "GITHUB_TOKEN"]'
     ```

     Once a workspace `config.toml` exists, its list is the one that counts
     for that workspace, not the global one.
   - **For one crew:** map it in the crew's `env` (global config only). This
     crew's agents receive `ANTHROPIC_API_KEY` with the value of the
     `ANTHROPIC_CREDITS_API_KEY_1` line; other crews are unaffected:

     ```bash
     orbit config set --global crews.<name>.env \
       '["ANTHROPIC_API_KEY=ANTHROPIC_CREDITS_API_KEY_1"]'
     ```

4. Verify. These commands print names, never values:

   ```bash
   orbit clock tick --json   # a real tick; clock_env_loaded lists the loaded names
   orbit doctor --all        # env-pass row, and claude-worker-token on macOS
   ```

A drain or ship command started from a shell uses that process as its base,
then fills admitted names and crew sources it lacks or leaves empty from
`clock.env` when the owner runtime opens. A non-empty process value wins; file
values are child-environment defaults and are not exported into the shell.
Dashboard and MCP owner jobs fill the same admitted defaults from their
service process, and clock-started runs read the file too. The `orbit doctor --check env-pass`
diagnostic checks the doctor process, counts file values for pass-listed names,
and checks crew `env` sources against that process; it does not inspect a
particular job's resolved environment.
A dry-run tick loads nothing. The full loading rules are
in the [`clock.env` reference](/reference/config/#scheduled-credentials-clockenv).

### Claude on macOS

On macOS, give scheduled Claude runs a dedicated credential:

```bash
claude setup-token   # requires a Claude subscription; prints the token once
```

Store the token as `CLAUDE_CODE_OAUTH_TOKEN` in `~/.orbit/clock.env` and admit
that name as above. An admitted `ANTHROPIC_API_KEY`, or a per-crew `env`
mapping that supplies either name, also works.

Without one of them, Orbit refuses a Claude activity before `claude` starts,
and a drain on that host excludes the Claude crews. It does not fall back to
the Claude Desktop login, which the Desktop revokes mid-run. `orbit doctor`'s
`claude-worker-token` row names what is missing.

## Built-in maintenance sweeps

Three shipped auto-tasks find maintenance work in your repository. They
discover its languages, manifests, conventions and CI configuration instead of
assuming a toolchain.

| Definition | Finds | Shipped schedule | Output |
|---|---|---|---|
| `code-health-sweep` | Dead code, duplication, needless complexity, local architectural drift, and compatibility paths ready to retire. | Every 4,320 minutes (3 days) | `code-health.json` and up to six proposed tasks. Confirmed bugs are filed separately. |
| `architecture-audit` | Dependency cycles, layering drift, misplaced abstractions, and packages to split or merge, from a module dependency graph. | Every 20,160 minutes (14 days) | `architecture.json` and up to three proposed tasks. |
| `dependency-freshness` | Outdated, unused and duplicate dependencies. | `0 9 1 * *` (09:00 on the first of each month) | `dependency-freshness.json` and up to three proposed tasks. |

All three ship disabled, with `skip-if-open` dedupe. The clock only files the
assessment task; an agent runs it through your normal workflow. The assessment
gathers evidence and files follow-up tasks. It edits no source, dependencies,
tests or CI configuration.

### Try one, then enable it

Run these from your registered owner checkout, with the
[clock installed](#1-install-the-clock):

```bash
orbit workspace sync --check                 # after an upgrade; exits 3 when changes are pending
orbit workspace sync
orbit auto-task show dependency-freshness --json
orbit auto-task mint dependency-freshness    # file one assessment now
# After reviewing that task, optionally change the cadence, then enable.
orbit auto-task update dependency-freshness --cron "0 9 * * 1"
orbit auto-task enable dependency-freshness
```

- An open minted task blocks later scheduled copies under `skip-if-open`.
- Turning a definition off does not cancel tasks already filed.
- `workspace sync` refreshes a shipped definition's instructions and keeps
  your cadence, enabled state, crew, priority and complexity. If you edit its
  body or criteria, it becomes a local fork that sync no longer refreshes.
- `structure-sweep`, `flaky-test-hunt` and `ci-budget-watch` are no longer
  shipped. If your workspace has them, sync keeps them as your own
  definitions.

### Read the results

```bash
orbit task list --tag auto-task:dependency-freshness
```

Open the assessment task's artifacts and execution summary in the
[dashboard](/how-to/dashboard/tasks/#tasks). The assessment checks existing work before it
files, and a run with no findings still succeeds. Review and approve the
proposed follow-ups yourself; enabling a sweep does not approve them.

### What a sweep needs

- The executing agent needs repository access, the installed Orbit skills, and
  the definition's required tools.
- `code-health-sweep` and `architecture-audit` read a pinned revision of the
  integration branch. They run no builds or tests.
- `dependency-freshness` needs ecosystem tooling and registry access. It
  reports missing tools as gaps, and without registry access it ends with no
  proposals. It leaves dependencies under a security advisory to security
  work.

## Built-in reviews and hygiene

These shipped auto-tasks cover documentation, code and security review,
and QA. Every definition below ships disabled. Cron times use the
owner host's local clock.

- `doc-duties` runs daily at 06:30, checking the oldest documentation batch
  against current behavior and fixing verified drift. It files a proposed
  task and attaches `doc-duties-ledger.json`; an accurate batch is a successful
  no-diff result.
- `code-review` runs every six hours at minute 40, rotating through the two
  least recently reviewed modules so it covers the whole tree over time. It
  files confirmed findings as tasks and attaches `reviewed-modules.json` and
  `sweep-cursor.json`. `delivery-code-review` becomes due when three eligible
  pending deliveries are available or when its oldest eligible pending delivery
  has waited six hours. Other admission gates can defer a due batch; once
  admitted, it reviews the frozen batch and attaches its coverage record. Both
  are disabled until enabled.
- `security-review` runs Mondays at 08:00. It pins the reviewed commit, checks
  trust boundaries (role and room authorization, secret handling in shipped
  procedures, update provenance, command rendering, and generated context
  trust), dependencies, secret handling, configuration, and prior confirmed
  misses from private owner records, attaching `security-review-evidence.json`
  and filing a task for each actionable finding. A review with zero findings
  succeeds as `clean` only when every applicable guarantee and prior-miss guard
  has evidence; missing evidence records `incomplete` with explicit gaps and
  follow-up owners.
- `qa-sweep` runs hourly at minute 50 and hands-on checks recent changes
  through their real user paths; it records the checked revision in
  `sweep-cursor.json` and files issues as tasks.
  `qa-full-sweep` runs on the 15th of each month at 03:00. It coordinates
  whole-product QA by pinning a revision, inventorying user-facing areas, and
  filing one task per area plus a roll-up. The area tasks do the hands-on work;
  the coordinator attaches `qa-full-sweep-inventory.json`.

The clock only files each task; it does not perform or approve the review or
QA. Each task runs through the normal workflow. For example, `doc-duties`
creates a proposed task that needs approval. Findings are separate Orbit
tasks; reports, cursors, inventories, and execution summaries are attached to
the auto-task instance. Find instances with their `auto-task:<name>` tag.

Inspect and try one definition before scheduling it:

```bash
orbit auto-task list --disabled
orbit auto-task show doc-duties
orbit auto-task mint doc-duties
orbit task list --tag auto-task:doc-duties
orbit auto-task enable doc-duties
```

`mint` files one task immediately even while its definition is disabled; it
does not run the task or advance the schedule. Review that task through the
normal workflow before enabling recurring fires. The host clock must also be
enabled (see [Install the clock](#1-install-the-clock)). Clean assessments are
valid outcomes: when the evidence supports a no-finding or no-drift result,
record it with the required artifacts rather than editing code or documents
just to create a diff.

## Blind regression-label audit

Check whether recorded regression labels would be labeled the same way by
someone who has not seen them. A regression link's escape, nature and
severity decide which role is charged and how much, and the agent that filed
the link sets all three. Use this audit when you want a second opinion on
that accuracy without touching the recorded data.

It ships disabled, as a medium-priority chore that files weekly on Monday at
07:30 host-local time, with `skip-if-open` dedupe. Each pass samples up to
10 regression links filed in the previous 7 days and reports how often an
independent re-judgement disagrees on escape, nature and severity. A short
sample still succeeds and names its eligible population, and a first pass
with no prior artifact succeeds as a baseline.

Run it from your registered owner checkout, with the
[clock installed](#1-install-the-clock):

```bash
orbit workspace sync --check                 # after an upgrade; exits 3 when changes are pending
orbit workspace sync
orbit auto-task show regression-label-audit
orbit auto-task mint regression-label-audit   # file one audit now
# After reviewing that pass, optionally change the cadence, then enable.
orbit auto-task update regression-label-audit --cron "30 7 * * 1"
orbit auto-task enable regression-label-audit
```

Minting files one pass immediately. It ignores the schedule, the dedupe
policy and `enabled`, and does not move the next scheduled fire. Turning the
definition off does not cancel passes already filed. `workspace sync`
refreshes the shipped instructions and keeps your cadence, enabled state,
crew, priority and complexity. Editing its body or criteria makes it a local
fork that sync no longer refreshes.

The pass stays blind: a different model family re-labels each sampled link
from an evidence packet of titles, descriptions, acceptance criteria and
context files only. The packet carries neither the recorded labels nor any
model, provider or crew name, and the second labels are saved before
anything is compared. A link whose packet leaks that information is excluded
and replaced, and links your own family filed or a previous pass already
judged are left out of the draw.

Find the passes and read the result:

```bash
orbit task list --tag auto-task:regression-label-audit
```

Open the pass task's artifacts and execution summary in the
[dashboard](/how-to/dashboard/tasks/#tasks). Each pass attaches
`regression-label-audit.json` with the sampled links, the second labels, the
recorded labels and agreement per field. It also records the three
disagreement rates for escape, nature and severity, each with its disagreed
and judged counts. The execution summary reports the sample size, the eligible
population and the same three rates.

The audit changes nothing it measures: it edits no regression link and no
scorecard or rank number.

## Host-health auto-task

`host-health` reads a machine's health and files tasks for what it finds. It
ships disabled; turn it on with `orbit auto-task enable host-health`. When
enabled on the workspace owner, it runs weekly on Monday at 07:10 host-local
time. It never repairs anything: it restarts no service, changes no config and
reads no credentials.

```bash
orbit auto-task disable host-health
orbit auto-task enable host-health
orbit auto-task update host-health --cron '10 7 * * 1'
orbit auto-task update host-health --every-minutes 10080
```

The clock files a pass task and an agent runs it like any other task. The
pass reads three sources:

| Source | What qualifies |
|---|---|
| `orbit doctor --json` | Any error or warning qualifies on first sight, except a `provider-limits:*` warning with a gate deadline (recorded in the report and cursor, filed only if it still warns on a later pass after that deadline, or if it has no deadline), and a finding only the pass's sandbox can see, such as a credential or write-access fault, which is recorded as `unconfirmed` unless a host log agrees. |
| Host user services and logs (systemd user units on Linux, LaunchAgents on macOS), plus Orbit's own logs | Qualifies after three distinct events across two collection windows within 14 days. A single error files nothing. |
| Installed version, available updates and pending workspace migrations | Recorded in the pass; installs nothing. |

Orbit takes service names from the host's service manager, so there is nothing
to configure. Unreadable logs or a failed doctor run are reported as missing
coverage, never as a healthy pass.

### What it files

A pass files at most five tasks. It first searches open tasks, tasks closed
within 30 days and open frictions. It comments on a covering task instead of
filing a copy, and does not refile a finding you rejected.

| Finding | Filed as |
|---|---|
| An Orbit code or default defect with a verified mechanism in an Orbit source checkout | A bug for an agent crew, with file and function evidence quoted at the inspected commit. This needs this workspace to be an Orbit source checkout itself, with the mechanism verified there. |
| The same defect outside an Orbit source checkout | No agent task. Redacted evidence in the pass report, with disposition `upstream`, naming the Orbit issue tracker, [https://github.com/constellation-works/orbit/issues](https://github.com/constellation-works/orbit/issues). |
| An actual defect in `orbit update` or `orbit migrate` (JSON that contradicts the text output, or a refusal with no remediation) | The same split: a verified-mechanism bug only in an Orbit source checkout, otherwise a redacted `upstream` report entry and no agent task. A network failure, a missing checkout or a preflight naming a blocking process is not that defect. |
| A host, credential, service or operator-only finding | A task for a [human crew](/reference/config/#human-crews). Pending migrations, authority gaps, available updates and lagging source commits stay on this human route; they are standing host work, not code defects. |
| The same, when no human crew can be chosen | A `proposed` chore tagged `needs-operator` and `no-auto-approve`. |

:::caution
Do not approve a `needs-operator` chore before an operator assigns it a human
crew. The tags alone do not stop dispatch.
:::

Every filing has a `## Resolve` section with exact commands or numbered steps
for that host, and a command that verifies the result. You run them; the pass
never does.

Each pass task attaches `host-health-report.json`, with the findings and
coverage gaps. Find the pass tasks and the filings that need you:

```bash
orbit task list --tag auto-task:host-health
orbit task list --tag needs-operator
```

### Other hosts

A pass covers only the workspace owner, and reports every other host as
missing coverage. A [follower](/how-to/multi-host/) is not offered the pass.
Follower collectors are unavailable, so do not add a collector definition for
one on the owner or on the replica.

## Recover a tripped routine

When a routine keeps failing, Orbit stops firing it on that machine until one
trial fire succeeds. Check whether the breaker tripped, fix the underlying
failure, then close the breaker or let one trial through.

After 3 fires in a row fail with the same error class, the scheduler stops
firing the routine on this host. It tries one trial fire after a backoff that
grows each time a trial fails (15 minutes up to 4 hours), or at the first tick
after Orbit is upgraded.

A successful trial closes the breaker, and the routine fires as scheduled
again. Breakers are host-local: other machines keep firing their copies, and
every trip, trial, reset and bypass is recorded.

```bash
orbit routine list
orbit routine show <name>
```

`list` marks a tripped routine with its error class, its next trial and the
reset command. `show` reports `Next due: tripped (fires only as a breaker
trial)`, the breaker line with the same details, and the recent breaker
events.

Fix the root cause before you recover: read the recent fires and the run
output, and repair what keeps failing (a missing credential, for example; see
[Scheduled credentials](#scheduled-credentials)). A reset without a fix trips
the breaker again.

```bash
orbit routine breaker reset <name>    # close the breaker now; fires as usual
orbit routine breaker bypass <name>   # fire once on the next tick as a trial
```

`reset` closes a tripped routine's breaker now so the scheduler fires it as
usual. `bypass` lets the scheduler fire a tripped routine once on its next
tick. A trial that succeeds closes the breaker; one that fails leaves it open
with a longer backoff.

A tripped breaker is neither a pause nor a disabled definition.
`orbit routine pause` and `orbit routine resume` are a deliberate stop you
control on this host, and `orbit routine enable` and `orbit routine disable`
change the versioned definition. Tripping changes neither, and resetting or
bypassing changes neither back.

## If nothing fires

Check in this order:

1. The clock is enabled: `orbit clock status`.
2. This checkout is registered as an owner: `orbit workspace list`.
3. The definition has `enabled: true`.
4. The routine is not paused on this machine: `orbit routine list`.
5. Fires start but fail on a missing credential: see
   [Scheduled credentials](#scheduled-credentials).
6. The routine tripped its circuit breaker: `orbit routine list` names the
   error class and the next trial; [recover it](#recover-a-tripped-routine).

`orbit clock tick --dry-run --verbose` shows the decision for every routine
and auto-task without dispatching any of them. It is not write-free. It still
persists the validation status of registered checkouts and opens or migrates
the scheduler store. The [CLI reference](/reference/cli/#scheduler) lists every
scheduler command.

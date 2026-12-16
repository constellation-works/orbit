---
type: context
summary: "Operational settings and fixed limits: store retention, worktree reclamation, operator acts, CI retries, residents, consensus lists, failing-job warnings, fleet notices, the GitHub run-log cache and the security alert sweep."
created_date: 2026-12-10
reader: "an operator configuring housekeeping, operator acts, residents, consensus or CI retries, or checking fixed operational limits"
question: "what operational settings can I change, and what limits are fixed?"
---

# Operational settings and limits

This page lists the operational settings you can change in `config.toml` and the fixed limits Orbit enforces for housekeeping, operator acts, failing-job warnings, fleet notices, the GitHub run-log cache, the security alert sweep and resident consensus.

A *workspace* is a repository registered with Orbit. A *crew* is a named provider and model; see [Crews and crew selection](06-crews.md). *Admission* is when a drain (`orbit run auto`) or `orbit run ship` takes a task and starts a run. A *routine* or *auto-task* is scheduled work Orbit starts for you.

A *resident* is a long-running agent mandate that oversees a workspace in scheduled shifts. A *decision request* is a hold waiting on a human or peer verdict. A *fleet notice* is a shared operational message visible across the workspace or host.

**On this page**

- [Configure store retention](#configure-store-retention)
- [Reclaim worktrees and set task IDs, seeding and decision notices](#reclaim-worktrees-and-set-task-ids-seeding-and-decision-notices)
- [Configure operator acts](#configure-operator-acts)
- [Retry CI infrastructure failures and auto-archive sweep tasks](#retry-ci-infrastructure-failures-and-auto-archive-sweep-tasks)
- [Configure resident seats and default rights](#configure-resident-seats-and-default-rights)
- [Control resident actions with consensus lists](#control-resident-actions-with-consensus-lists)
- [Check fixed housekeeping bounds and log rotation](#check-fixed-housekeeping-bounds-and-log-rotation)
- [Read failing-job warnings](#read-failing-job-warnings)
- [Check fleet notice limits](#check-fleet-notice-limits)
- [Check GitHub run-log cache limits](#check-github-run-log-cache-limits)
- [Configure and understand the security alert sweep](#configure-and-understand-the-security-alert-sweep)

<a id="other-sections"></a>
<a id="housekeeping"></a>

## Configure store retention

Store retention controls how long audit rows and terminal run state stay in the host SQLite store before garbage collection (`orbit gc`) may drop them.

```toml
[retention]
audit_days = 60
runs_days = 30
```

| Key | Default | Allowed | What it sets |
|---|---|---|---|
| `retention.audit_days` | `60` | `1..=36500` days | Days `orbit gc audit` keeps audit rows before they become reclaimable |
| `retention.runs_days` | `30` | `30..=36500` days | Days after a terminal run finishes before `orbit gc runs` may drop its pipeline state |

Nothing is deleted until you run `orbit gc audit --confirm`, run `orbit gc runs --confirm`, or enable the opt-in `store-gc` routine.

### What `orbit gc audit` reclaims

Rows older than `retention.audit_days` become reclaimable across four groups:

- Host-wide command audit rows.
- This workspace's run audit rows.
- Unregistered workspaces' run audit rows.
- Unreferenced audit blobs.

Another registered workspace keeps its own retention window.

| Surface | After audit rows are pruned |
|---|---|
| Health > Events, Incidents, Denials, `orbit audit`, diagnostics friction view | Raw history older than the cutoff is gone, with no rollups |
| Lock contention | Keeps durable denial facts alongside reservation history |
| Cost, task-store Codebase rankings, friction stats, auto-concurrency profiles, forecast accuracy | Keep working |

### What `orbit gc runs` reclaims

`retention.runs_days` sets the age at which a finished run's raw pipeline checkpoints may be dropped. `--older-than-days` enforces the same 30-day minimum.

- The 30-day floor protects Reliability > Pipeline echo dedupe and forecast-accuracy per-drain limiter shares.
- Existing global or workspace files below 30 load with an effective value of `30` and a warning, without rewriting the file.
- Repair an old file with `orbit config set retention.runs_days 30` (add `--global` for the global file). New writes below 30 are refused.
- The 30-day default can reclaim more terminal state than a longer configured window.

| Data | What `orbit gc runs` does |
|---|---|
| Raw pipeline checkpoints past the cutoff | Dropped for terminal runs in this workspace and unregistered workspace IDs |
| Run rows, steps, summaries and commit outcomes | Kept; `implement_one` duration (`outcome=succeeded`), run history, Cost, Codebase rankings and friction stats keep working |
| Held and non-terminal runs | Kept |

The same `orbit gc runs` pass also prunes two forecast and resource tables on fixed cutoffs that `retention.runs_days` does not change.

### Fixed resource-history and forecast windows

| Table | Cutoff | Rows kept at any age | Scope |
|---|---|---|---|
| Run and host resource minutes | 30 days | Newest 200 deliveries per workspace, work class and complexity; host minutes from the oldest kept forecast onward | Host-wide |
| Admission forecasts | 30 days | Newest 10,000 admission forecasts | Host-wide |
| Stored backlog forecasts (`backlog_forecasts`) | 90 days | Newest 60 rows per workspace, plus newest 60 mature rows (at least 90 days old) per model version 9 and later | This workspace and unregistered IDs |

Auto-concurrency profiles and forecast accuracy keep working on the kept resource-history and admission-forecast rows. Older raw samples outside those sets are lost.

`backlog_forecasts` is a separate table from admission forecasts. Its mature rows are the samples calibration scores.

### How store retention batches and locks

Store retention avoids holding long SQLite write locks while pruning large histories.

- Resource-history candidates are selected once on a read connection, including the deliveries kept for each profile key and crew model. History ranking holds no writer lock.
- Candidates are deleted by key in batches of at most 1,000 rows, yielding 20 ms between batches.
- Audit, run-state, resource-history and journal write batches retry SQLite busy or locked failures within a one-minute contention window per batch.
- Each retry releases its transaction and connection lock before a 20 ms pause. An in-flight SQLite busy wait can finish after that window; other errors and longer contention fail the pass.
- The blob-reference scan stops at each table's initial maximum rowid. Pending markers and a 24-hour blob grace protect concurrent publications.
- Freed database pages remain available for reuse. Retention does not run `VACUUM`.

## Reclaim worktrees and set task IDs, seeding and decision notices

These keys control worktree cleanup, local task numbering, shipped automation defaults and decision-channel notices.

| Key | Default | What it does |
|---|---|---|
| `tasks.id_start` | unset | Forward-only floor for this machine's task-ID allocator; raised on every runtime build and never lowered |
| `worktree.reclaim` | `["target", ".orbit/tmp/*-target", ".orbit/tmp/base-wt"]` | **Advanced.** Relative rebuildable path globs reclaimed in kept terminal worktrees; `[]` disables |
| `worktree.reclaim_below_free_mib` | unset | **Advanced.** Reclaim terminal worktrees during admission while free space under the state directory is below this MiB value |
| `seeding.routines` | `"all"` | Shipped default routines this workspace seeds: `"all"`, `"none"` or a list of file stems |
| `seeding.auto_tasks` | `"all"` | Shipped default auto-tasks this workspace seeds: `"all"`, `"none"` or a list of names |
| `decision_channel.enabled` | `false` | Raise decision requests for work held on a human decision |
| `decision_channel.notice_after` | `"60m"` | How long a non-operator warn notice stands before a `notice_standing` state routine observes it |

### Task ID floor

Setting `tasks.id_start` lets separate machines hold disjoint task-ID ranges. For the first seed, prefer `orbit workspace init --task-id-start N`. See [task migration](../design/task-migration/1_overview.md).

### Worktree reclamation rules

- An explicit `worktree.reclaim` list replaces earlier config layers rather than appending to them.
- `*` stays within one path component, and a whole-component `**` spans components.
- Absolute, parent (`..`) or root-matching patterns fail config load.
- Registration, worker, symlink, confinement and Git content gates protect candidates and tracked files. Only ignored or untracked paths are deleted.
- Inspect what would go with `orbit gc worktrees --reclaim`, and delete it by adding `--confirm`.
- When `worktree.reclaim_below_free_mib` triggers during admission, Orbit reclaims the oldest terminal worktrees first and keeps active runs protected.

See [worktree reclamation](../runbooks/RB-24-worktree-reclaim.md).

### Seeding and decision-channel notices

- Full seeding rules and preset behavior are under [Choose which shipped defaults a workspace seeds](14-extensions.md#choose-which-shipped-defaults-a-workspace-seeds).
- `decision_channel.notice_after` accepts a duration from `1m` to `30d` (such as `60m`), or `"off"` to observe none.

## Configure operator acts

The `[acts]` section configures host-level settings for operator act requests (`act_request` decisions whose options carry `orbit`, `script` or `free_form` acts): where they live, what a command line may be passed, and the approval table that says who may approve each kind.

```toml
[acts]
host_workspace = "ws_01abc..."
env_pass = ["GH_TOKEN"]
machine_approval = "off"     # off | shadow | on
orbit = "single"             # single | quorum | all
script = "single"
free_form = "all"
council = []                 # crews, for example ["crew-a", "crew-b", "crew-c"]
council_runs = "sandbox"     # sandbox | host

[acts.council_ceiling]
write_roots = []
network = "none"             # none | https | any
env_pass = []

# [[acts.allow]] entries: command lines approved ahead of time. None by default.
```

| Key | Default | Allowed | What it sets |
|---|---|---|---|
| `acts.host_workspace` | unset | Owned workspace name or `ws_*` ID | Workspace this machine owns that holds act requests about the machine itself or raised from a replica checkout |
| `acts.env_pass` | `[]` | Environment variable names, none starting `ORBIT_` | Names a `free_form` act may ask to have passed to its command line |
| `acts.machine_approval` | `off` | `off`, `shadow`, `on` | Whether a council reads the approval table |
| `acts.orbit` | `single` | `single`, `quorum`, `all` | Council approval an `orbit` act needs |
| `acts.script` | `single` | `single`, `quorum`, `all` | Council approval a `script` act needs |
| `acts.free_form` | `all` | `single`, `quorum`, `all` | Council approval a `free_form` act needs |
| `acts.council` | `[]` | Crew names the host-global crew registry admits (see [The act council](#the-act-council)) | The council: one member per crew |
| `acts.council_runs` | `sandbox` | `sandbox`, `host` | What a council-approved `free_form` act runs with |
| `acts.council_ceiling.write_roots` | `[]` | Absolute paths with no `..` | Directories a council-approved `free_form` act may write in the script sandbox |
| `acts.council_ceiling.network` | `none` | `none`, `https`, `any` | Network it may reach there |
| `acts.council_ceiling.env_pass` | `[]` | Environment variable names, none starting `ORBIT_` | Names it may be passed there |
| `acts.allow` | `[]` | `[[acts.allow]]` tables (see [Pre-approve command lines](#pre-approve-command-lines)) | Command lines approved ahead of time for `free_form` acts |

- `[acts]` is read from the host's global `~/.orbit/config.toml` only. A workspace `config.toml` that sets `[acts]`, `[acts.council_ceiling]` or `[[acts.allow]]` is refused at load, and `orbit config set` requires `--global` (`orbit config set --global acts.host_workspace <workspace>`).
- An act request targeting a task lives in that task's workspace on the host that owns it, and an act request raised inside an owned workspace lives there.
- When routing by task without an explicit workspace, all known task targets must belong to the same host, and a requested host must match that owner. Mixed owners are refused before delivery.
- A raise with no task and no owned workspace — such as an unbound MCP session raising a host-level act, a raise from a replica checkout, or a call naming `host` without `workspace` or a target task — lives in `acts.host_workspace`.
- Without `acts.host_workspace`, a raise that needs it is refused, naming `acts.host_workspace`. Setting it to a missing workspace or a replica checkout this machine does not own is also refused.
- Every `[acts]` key sits on the resident configuration floor: a resident agent's write is refused.

### The approval table

The table says who may approve an act while the operator is away. With `machine_approval = "off"`, the default, the table is not read: every act waits for the operator's press and no council run starts. Fill in the table ahead, then set `machine_approval` when you leave.

| Approval | Releases the act |
|---|---|
| `operator` | One press of yours, from the dashboard's operator session or `orbit decision answer`. Accepted under every table |
| `single` | One council member approves and none declines |
| `quorum` | A majority of the council approves |
| `all` | Every council member approves |

- `shadow` keeps every act yours. A council's ballots are only recorded beside your answer, so you can compare them before turning machine approval `on`.
- `on` lets the council release an act at its kind's value.
- `machine_approval` set to `shadow` or `on` with an empty `acts.council` fails the load, naming both keys. Each council entry is admitted against the host-global crew registry, at the definition the global config gives it (a workspace overlay of that crew does not change it); a crew only a workspace file defines, an unknown crew or one listed twice also fails the load, naming `acts.council` and the crew. The registry is the global config's `[crews.<name>]` agent tables when it defines any. With no `[crews]` table, or one holding only [human crews](18-human-crews.md) whose names do not collide with built-in crews, it is the shipped [built-in crews](06-crews.md#the-crews-orbit-ships), so `acts.council = ["sol"]` admits the built-in `sol` with no `[crews.sol]` table in the global file. A human crew name that collides with a built-in crew refuses configuration loading before council seating. A global agent table replaces the built-ins, so a built-in name that table does not define is refused. An entry may be `<crew>@<effort>`; seating resolves its effort against the crew's workspace settings before checking whether the crew is enabled. An unsupported-effort refusal names the qualified entry, the workspace model, and accepted efforts; a disabled-crew refusal names the base `[crews.<crew>]` table. A raiser on any effort of a crew sits out for every effort of it. Set `acts.council` before `acts.machine_approval`.
- `orbit decision show <id>` prints each act's `approval` line: who may approve it now and why. A host whose `[acts]` table cannot be read shows `operator`.
- A council sits only while the `act-council` routine is enabled in the workspace that holds the request. See [The act council](#the-act-council).

**What no table lowers.** Whatever the table says, these acts stay `operator`:

- An `orbit` act on the operator-only floor (see [The operator-only floor](#the-operator-only-floor)), or one that sets a `consensus.*`, `acts.*` or `resident.*` key or a credential key.
- A `script` act whose approval would first grant the script ("Grant and run").
- A `free_form` act whose line names an `ORBIT_*` variable, such as the operator override. The name is checked after the shell removes quotes and backslashes, and a word containing `ORBIT_` anywhere counts: `ORB\IT_OPERATOR=1 true`, `'ORB''IT_OPERATOR=1' true` and `"ORB""IT_OPERATOR=1" true` all name it.
- A `free_form` act whose shell words cannot be read, so its eligibility is not established. That covers a `$` or backtick the shell would expand outside single quotes, such as `echo "$HOME"` or `echo $HOME`; an unclosed quote; a trailing backslash; and a control character. Single quotes keep `$` literal, so `echo '$HOME'` is read normally. The floor refuses no other character: a redirect, a glob or `&&` alone does not put a line on it.
- An act with `needs`. Such an act is refused at the raise today.

With `machine_approval = "on"` and `acts.free_form = "quorum"`, `echo "$HOME"` gets no council and stays yours, while an ordinary line such as `echo ready` keeps the quorum threshold, subject to the sandbox limits below.

`council_runs = "host"` is the bypass mode. A council-approved line then runs unconfined, as your own press runs it, and can edit this table, the store and the grants. With `sandbox`, the default, it runs in the script sandbox at `[acts.council_ceiling]`, which by default can write nowhere and reach no network.

The sandbox masks registered workspaces' Orbit state. If the host's workspace registry exists but cannot be read or validated, the line is refused and nothing runs. A host without a registry can still run sandboxed lines.

### The act council

The council is the shipped `act_council_pipeline` job, started by the `act-council` routine. `orbit workspace init` seeds the routine disabled, pinned to this host. Turning the council on takes three steps, in this order:

```bash
orbit config set --global acts.council '["crew-a","crew-b","crew-c"]'
orbit config set --global acts.machine_approval shadow
orbit routine enable act-council
```

The task holding the decision can belong to a human. Its owner does not select the council or run a ballot. Each seated member uses its own crew from `acts.council`.

Admission does not make a crew dispatchable, so a built-in crew admitted at load can still be refused at seating. Each council crew must also be dispatchable in the workspace that holds the request: enabled (`enabled = true`), and, on a provider with a CLI runtime, an executor that declares `inspection_args`. This holds whether or not the workspace is a Git checkout, because members read the source with native tools (a pinned checkout in a Git workspace). Only the shipped `codex` and `claude` executors declare `inspection_args`. A council refuses to seat when a listed crew is unknown or disabled, or when it cannot inspect and the raiser does not run on it. The request then stays yours, and the run's seat step reports the reason.

| Step | What happens |
|---|---|
| Start | One run for each open act request whose recommended option carries only acts the table gives to a council. A request with no recommended option, or with one act on the floor, stays yours |
| Members | One for each crew in `acts.council`, on that crew, with read tools only: tasks, artifacts, requests, search and read-only access to the source (a pinned checkout in a Git workspace). A crew the raiser runs on sits out |
| Ballot | `approve`, `decline` or `pass_up`, each with `checked`: the records the member opened and what each confirmed. Admitted only from the member's own council run |
| Threshold | The strictest value among the option's acts, counted against the members who sat |
| To you | Any `pass_up`, a decline under `all` or `single`, a split that cannot reach the threshold, or two hours. The request stays open with the tally |
| Approved, under `on` | The request is answered by `act:council`, with the council run as provenance. Each `orbit` call is audited as `act.council_call` |

- Your answer wins at any time. The ballots stay on the record.
- Ballots are sealed while the request is open: `orbit decision show <id> --json` gives the members and the count cast under `act_council`, and the ballots once the request closes.
- A member is told the raiser's role only. Orbit hides crews, models and providers from the task and request records it reads; text the raiser wrote can still name one.
- With `council_runs = "sandbox"`, a `free_form` line that asks for a name outside `acts.council_ceiling.env_pass` gets no council, and neither does any line on a host with no script sandbox.
- Changing any `[acts]` key while a council sits voids its approval: the request stays open for you.

`orbit decision council-report` compares the council with you over every act request both judged. Read it in `shadow` before you set `machine_approval = "on"`:

```bash
orbit decision council-report
orbit decision council-report --json
```

| Row | Counts |
|---|---|
| Requests | Requests where the council and you both approved the judged option, or neither did |
| Requests in shadow | The same, for councils that sat under `shadow` |
| Requests with a `<kind>` act | The same, by the kinds of the judged option's acts |
| Ballots | Each ballot against your answer, split by whether the member shares the raiser's model family |

A council that passed the request up, or had not settled when you answered, counts as not approving. The report is yours alone: an agent session is refused.

### Let a command line ask for an environment variable

A `free_form` act is one command line. When you approve it on its card, Orbit runs it once with `/bin/sh -c`, in the directory the act names, as the OS user the Orbit host process runs as, with no sandbox profile, no stdin and no terminal. A council-approved line runs under the script profile at `[acts.council_ceiling]`, unless the host sets `acts.council_runs = "host"`; that setting lets it run as your press does.

- An operator-approved line (pressed, or pre-approved under `[[acts.allow]]`) and a council-approved line under `acts.council_runs = "host"` run with a cleared environment, then given `HOME`, `LANG`, `LC_ALL`, `LOGNAME`, `PATH`, `SHELL`, `TERM`, `TMPDIR`, `TZ` and `USER` from the Orbit process. For `USER` and `LOGNAME`, if the process value is missing or empty, Orbit fills it with the OS login name when that lookup succeeds; a non-empty process value is preserved, and a failed lookup leaves the name unset. It never gets an `ORBIT_*` variable.
- A council-approved line under the default `acts.council_runs = "sandbox"` does not get that baseline. It runs with the script profile's fixed environment: `PATH=/usr/bin:/bin`, `HOME` and `TMPDIR` in the line's scratch directory, `LANG=C.UTF-8`, and `TZ` from the Orbit process or `UTC`. Passed `env` names are added after these and cannot replace them. `LC_ALL`, `LOGNAME`, `SHELL`, `TERM` and `USER` reach the line only when it asks for them and the ceiling passes them. For a requested `USER` or `LOGNAME`, Orbit uses a non-empty process value or, if it is missing or empty, the OS login name when lookup succeeds; a backfilled value reaches the sandboxed line only when the act requests that name and both `acts.env_pass` and `acts.council_ceiling.env_pass` admit it.
- An act may list more names in its `env`. Each must be in `acts.env_pass`, or the raise is refused naming it. With the default `acts.council_runs = "sandbox"`, every requested name for a council-approved line must also be in `acts.council_ceiling.env_pass`; a name outside that ceiling prevents council approval. A name absent from `acts.council_ceiling.env_pass` when the approved act runs also fails it as `script_act_unavailable` with nothing run. If `acts.council_runs = "host"`, only the `acts.env_pass` rule above applies. A name removed from `acts.env_pass` after the raise fails the approved act as `script_act_unavailable` and runs nothing.
- Other listed names the Orbit process does not hold are left unset. The values of passed names are redacted from the run's log and record.
- The act's directory must be inside a checkout registered on this host (`orbit workspace list`) or one of its linked worktrees, after symlinks are resolved.

### Pre-approve command lines

Each `[[acts.allow]]` entry is a `free_form` command line you approve ahead of time, for one directory. A raised `free_form` act whose line matches a live entry needs no press: the raise records the request as answered by `act:allow`, naming the entry and the matched words, and starts the act's run at once. The run executes the words directly, with no shell, with the same environment, user and record as a pressed line.

A raise settles only when all of these hold. Otherwise the request waits for its approval as usual and nothing runs.

- The request's recommended option is its only option with acts, and carries exactly one act: a `free_form` line.
- The line names no `ORBIT_*` variable, even one an entry spells out.
- The line is plain, and the first entry for its exact directory that its words match has `approval = "none"`. An entry with `single`, `quorum` or `all` waits for your press; no council approves a pre-approved line yet.
- When the entry sets `branch`, the checkout is on that branch with nothing uncommitted, untracked files included.
- When `by = "resident"`, a resident cycle raised the act through its broker, under a mandate in the workspace it raised in, and the line's directory is in that workspace's own checkout or one of its linked worktrees. Any other caller waits.

The act's run reads the list and the checkout again before it starts, and runs nothing, failing as `script_act_unavailable`, when the entry no longer releases the line, or when the entry at that place in the list changed since the raise: another `line` pattern or another `timeout_seconds`. It also runs nothing when the entry is `by = "resident"` and the stored citation does not record that a resident raised the act. A citation from before that record existed, and one written for any other caller, both omit it, so the run does not read the live entry as proof of who raised the act. The failure says resident origin could not be verified and that fresh settlement is required. A run whose line fails, times out or ends with no outcome is an `act_failed` attention item. The request lists with the other answered decisions (`orbit decision list --state answered`). `orbit decision show` prints the entry and the approved words; it says the words ran only when the act's row records an outcome from the line (`applied`, or `failed` after the line exited, timed out or was signalled). A pending row, or one refused before the line started, claims no run, and the row's state and code say how it ended.

The line runs with the `PATH` of the Orbit process that handled the raise, so a program the line names must be on that process's `PATH`. A long-running `orbit mcp serve` or `orbit web serve` keeps running the binary it started with after `make install` replaces it; restart it to use the new one.

```toml
[[acts.allow]]
line     = "git tag -a v* * -m **"
cwd      = "/srv/checkouts/orbit"   # required, matched exactly
branch   = "agent-main"             # optional: the checkout is on this branch and clean
by       = "resident"               # resident (default) | any
approval = "none"                   # none (default) | single | quorum | all
timeout_seconds = 1800
```

| Field | Default | Allowed | What it sets |
|---|---|---|---|
| `line` | required | A pattern (below) | The line it approves |
| `cwd` | required | An absolute path with no `.` or `..` | The directory the line runs in, compared with the act's directory exactly |
| `branch` | unset | A branch name | The branch the checkout must be on, clean |
| `by` | `resident` | `resident`, `any` | `resident`: a caller holding a resident mandate in the checkout's workspace. `any`: any caller that may raise an act there |
| `approval` | `none` | `none`, `single`, `quorum`, `all` | `none`: the entry is your standing consent. Otherwise the raise waits for your press; no council approves a pre-approved line yet |
| `timeout_seconds` | unset | 1 to 3600 | Seconds a matched line may run |

**A line is read into words, never matched as text.** Spaces separate words, single and double quotes group them, and a backslash escapes the next character. Nothing is expanded. A line is *plain* when, outside quotes, it has none of ``; & | < > ( ) { } $ ` * ? [ ] ~ # !``, it has no `$` or backtick inside double quotes, it carries no control character, and its first word is not a `NAME=value` assignment. Only a plain line can match, so `git tag v1 && rm -rf x` never does. A quoted `&&` reaches the program as an argument.

**A pattern** is written as a line and read into words the same way. It matches a line with the same number of words, word by word:

| In a pattern word | Matches |
|---|---|
| `*` | Any run of letters, digits, `.`, `_`, `-` and `/` |
| `?` | One such character |
| A word that is exactly `**` | One word of any content, for a message |
| Anything else | Itself |

A word matched by `*` or `?` cannot begin with `-` and cannot contain `..`, so an option, a `src:dst` refspec, a `NAME=value` and a path that climbs out never match a wildcard. A quoted `*` or `?` is itself. Spell out what a wildcard cannot match.

| Entry `line` | Matches | Does not match |
|---|---|---|
| `make install` | That line | `make install PREFIX=/x`, `make install -f other.mk` |
| `git tag -a v* * -m **` | An annotated tag on one commit, with a message | `git tag -d v0.53.0`, `git tag -f …` |
| `git push origin refs/tags/v*` | Pushing one tag | `--force`, `refs/tags/v1:refs/heads/main`, a branch |

The load fails, naming the entry as `acts.allow[<n>]` (1-based), when an entry has a wildcard in its first word, a shell operator or other non-plain text in its `line`, no `cwd` or a relative one, a value outside a field's vocabulary, or an unknown field.

`orbit act check` prints the entry a line would match in a directory and the words it would run, or why it matches none: the line is not plain, no entry names the directory, or each entry there and where the words differ. It reads the global config and changes nothing. A relative `--cwd` is read from the current directory, and symlinks are resolved as a raise resolves them.

```bash
orbit act check 'git tag -a v1 abc123 -m "msg"' --cwd /srv/checkouts/orbit
orbit act check 'git tag -d v0.53.0' --cwd /srv/checkouts/orbit --json
```

## Retry CI infrastructure failures and auto-archive sweep tasks

These advanced `[workflow]` keys tell Orbit when a failed CI job is an infrastructure error to rerun, and when passing base runs resolve a CI-sweep repair task.

```toml
[workflow]
ci_infrastructure_signatures = ["ci-download: outcome=failed class=transient"]
ci_sweep_resolution_runs = 2

[workflow.ci_infrastructure_retry]
max_attempts = 3
backoff_seconds = 60
handoff_steps = ["Download nextest archive part *", "Await the *"]
```

| Key | Default | Allowed | What it sets |
|---|---|---|---|
| `workflow.ci_infrastructure_signatures` | `[]` | Line prefixes | **Advanced.** Log-line prefixes emitted by failed CI jobs when infrastructure, not the change, failed |
| `workflow.ci_infrastructure_retry.max_attempts` | `3` | `0..=10` | **Advanced.** Total failed-job reruns for one PR head whose authenticated failure set is infrastructure or transient (`0` disables) |
| `workflow.ci_infrastructure_retry.backoff_seconds` | `60` | `1..=3600` seconds | **Advanced.** Initial delay between infrastructure reruns, doubled after each reservation |
| `workflow.ci_infrastructure_retry.handoff_steps` | `[]` | Step patterns (`*` wildcard) | **Advanced.** Failed-step name patterns for CI dependency handoffs (awaiting or downloading another job's output) |
| `workflow.ci_sweep_resolution_runs` | `2` | `0..=10` | **Advanced.** Consecutive passing base runs before admission archives a CI-sweep repair (`0` disables) |

### Match infrastructure log signatures

A log line emitted by the job must start with an entry in `workflow.ci_infrastructure_signatures`. A run step's script text or a test quoting that line does not match.

- Declare only failures a rerun can clear: no repair agent runs for a match.
- Empty declares none, so failures take their usual route.
- A completion, landing or review watcher treats a match like a network failure. It reruns failed jobs within `workflow.ci_infrastructure_retry`, starts no repair agent, and records an exhausted-budget hold in review if they keep failing.
- The CI failure sweep lists a matching job under `infrastructure` instead of filing a task.
- The CI failure sweep never reruns jobs itself. A failed landing-branch run stays red until a rerun or a newer push.

### Retry budget and backoff

`workflow.ci_infrastructure_retry.max_attempts` bounds reruns per PR head. A new head gets a fresh budget.

- Reservations count across completion, landing and watch restarts and across workflow runs on that head, including unknown send outcomes. An unchanged provider attempt is never resent.
- Candidate failures are excluded, including a candidate sibling beside a transient failure.
- Flaky failures, conclusion-only cancellation or timeout sets, and a failure whose log is only a `ci-await` timeout keep their existing single rerun.
- Once the budget is spent, `orbit task show` history records `ci_infrastructure_retry_exhausted` with `classification=transient` and `attempts=<n>`. The hold reason names `limit=<n>`, and no repair agent runs.

By default (`backoff_seconds = 60`), the first rerun is immediate, then waits are 60 and 120 seconds.

- The existing watch or completion deadline is never extended.
- When admission returns a backoff, Orbit records `ci_infrastructure_retry_backoff`.
- Backoff uses durable reservation timestamps and avoids re-reading completed-job logs or authenticating another rerun while a wait is owed.
- Provider throttling uses the recorded GitHub read deferral and spends no rerun attempt.
- A passing retry resumes the existing landing, completion or review observation and preserves its merge authority.

### Classify dependency handoff steps without logs

Each entry in `workflow.ci_infrastructure_retry.handoff_steps` matches the whole failed-step name, case-sensitively. `*` matches any characters. Empty declares none.

When every failed job on a PR head failed in exactly one step (as reported by the provider's job listing) and that step matches a pattern:

- Orbit treats the failure set as transient from the step names alone.
- No job log is read, so a truncated or unreadable log cannot make the set unclassified or inconclusive.
- Orbit reruns the failed jobs within `max_attempts` using the same backoff, starts no repair agent, and records `ci_infrastructure_retry_exhausted` if the budget runs out.

A failed job in any other step, a job with several failed steps, or failed jobs across more than one workflow run fall back to normal classification. Cancelled or timed-out jobs keep their own conclusion route.

### Auto-archive resolved CI-sweep repairs

Before admission archives a CI-sweep repair task as resolved elsewhere, each job named by that repair must pass in `workflow.ci_sweep_resolution_runs` consecutive completed runs.

- The latest sweep must observe the newest run of each affected workflow on the integration tip.
- Earlier runs in the streak may sit on earlier commits of the same branch.
- Only distinct branch-event runs newer than the failure count.
- Pending runs, skipped or missing jobs, and missing evidence interrupt the streak.
- The archive comment records the sweep, base commit and passing jobs.

## Configure resident seats and default rights

These keys configure standing resident shifts (seats), their local start schedule, the owner-clock keeper and the rights each keeper-opened shift starts with.

```toml
[resident]
default_rights = []
shift_start = "07:00"

[resident.seats]
orbit = "sol@high"

[resident.keeper]
enabled = false
```

| Key | Default | What it does |
|---|---|---|
| `resident.default_rights` | `[]` | Rights from `ResidentRight` a keeper-opened resident shift starts with; empty leaves shifts observe-only |
| `resident.seats` | `{}` | Table mapping owned workspace names to accepted crew references (including effort suffixes such as `sol@high`) |
| `resident.shift_start` | `"07:00"` | Local 24-hour time of day (`HH:MM`) when the first seat in workspace-name order starts; each later seat starts one hour later |
| `resident.keeper.enabled` | `false` | Whether the owner clock opens standing resident shifts for configured seats; off reads and writes nothing |
| `resident.shortfall_deferral_warn_cycles` | `3` | **Advanced.** Consecutive cycle deferrals (`1..=100`) of an eligible partial shortfall (`unmet_criteria_held`) under `accept_shortfall` before one warn is posted on the task, without posting it again each cycle |

`resident.seats` refuses workspaces this host does not own and crew references Orbit does not accept.

### Resident rights and authorization rules

`resident.default_rights` accepts any of the 13 `ResidentRight` values:

`dispatch`, `promote`, `merge`, `plugin_upgrade`, `refresh`, `recover`, `promote_held`, `answer_triage`, `jobs`, `config`, `auto_task`, `accept_shortfall` and `archive_superseded`.

- `auto_task` authorizes definition add and update calls (not an immediate task mint) in covered workspaces when the cycle activity's tool policy admits them. Both `orbit.auto_task.add` and `orbit.auto_task.update` default to leader approval.
- Adding a right, or writing one into a config file that does not hold it yet (even when the global file already supplies it), applies at once only from a native human terminal (`ORBIT_OPERATOR=1`, outside agent context).
- Any other caller attempting to widen rights raises a `resident_authority` decision request and leaves config unchanged until the human answers.
- Narrowing rights applies immediately for any caller allowed to write config.

<a id="consensus--resident-consensus-lists"></a>

## Control resident actions with consensus lists

Consensus lists decide whether a resident write or tagged decision proceeds alone, waits for peer approval, or goes straight to the operator. See [resident consensus](../design/resident-consensus/2_design.md).

```toml
[consensus]
quorum = "majority"   # or "all"
leader = []           # seats preferred as leader, in order
shadow = true

[consensus.tools]
quorum_approval = ["orbit.task.update status=done"]

[consensus.decisions]
quorum_approval = ["irreversible", "spend"]
operator_only = ["authority"]
```

Only the operator edits `[consensus]`, directly in `config.toml`. `orbit config set` does not write these keys.

| Key | Default | What it does |
|---|---|---|
| `consensus.quorum` | `"majority"` | Votes needed to settle a quorum panel: `"majority"` (more than half) or `"all"` (every voter). Recorded when the panel opens |
| `consensus.leader` | `[]` | Preferred leader seats, in order. A preferred seat can take the lease from a lower-ranked holder at cycle start, not from an elected holder |
| `consensus.shadow` | `true` | While true, peers record verdicts or ballots and the operator decides. While false, a leader verdict or quorum settles the request. Recorded when the request opens |
| `consensus.tools.<list>` | `[]` | Selectors placed in `<list>`. Each selector sits in one list |
| `consensus.decisions.<list>` | `[]` | Decision tags placed in `<list>`. Each tag sits in one list; `election` is built in and refused here |

### How writes are classified and routed

Orbit checks the mandate's rights before classifying a resident write into one of four lists. The cycle's action row (`consensus`) and log record the classification.

| List | What happens |
|---|---|
| `no_approval` | Proceeds without a consensus hold (`orbit.resident.checkpoint` always proceeds without a hold) |
| `leader_approval` | Returns `consensus_held`, opens a `consensus_call` request, and waits for a peer leader verdict when seated |
| `quorum_approval` | Returns `consensus_held`, opens a `consensus_call` request, and goes to every other seat in a group of at least three seats |
| `operator_only` | Returns `consensus_held`, opens a `consensus_call` request, and goes straight to the operator |

Unseated requests also go straight to the operator.

### Deadlines, disputes and elections

- The leader has one hour to record a verdict, and a quorum panel has two hours.
- A split vote, any dissent under `quorum = "all"`, or two hours without a result sends the request and its tally to the operator.
- A seat can dispute a peer settlement. If the call has not run, the request moves up one list and extends its expiry to at least 72 hours after the latest dispute; moving onto the leader list also starts a new hour.
- If a disputed call already ran, the dispute appears under `consensus_disputes` in `orbit resident digest`.
- A seat can call a leader election citing a disputed request with `answer = "elect"`. The winner holds the lease until the end of its shift, even against a seat named in `consensus.leader`.

### Tagged resident decisions

`[consensus.decisions]` maps decision tags to the same four lists.

- A seated cycle raises a tagged request with `orbit.decision` action `raise`, `gate = "consensus_decision"` and its own mandate task ID.
- Unknown tags are refused. An empty tag list uses `leader_approval`, and multiple tags use the strictest list.
- Readers can add tags to an open request. Core records `no_approval` decisions in the checkpoint and the resident digest.
- `election` is built in, so no list in either file may hold it. A config file listing `election` fails to load, naming the file and entry, until removed.

### Selectors, defaults and layering

A tool selector is an operation ID plus optional `name=value` pairs matched against the call's named input, where `*` matches any value the call sets.

- The operation must be a write in the catalogue `orbit consensus show` prints, and each name must be one of its inputs. Anything else fails load naming the entry.
- Across global and workspace files, `[consensus.tools]` and `[consensus.decisions]` layer by entry rather than replacing whole arrays.
- Duplicate selectors or decision tags within either file are refused. When the same entry appears in both files, the workspace list wins; all other entries from both files remain.
- Every catalogued write ships a default list. Catalog job invocation and run cancellation default to `no_approval`; `orbit.pipeline.invoke job_name=store_gc_pipeline`, `orbit.auto_task.add` and `orbit.auto_task.update` default to `leader_approval`.
- An operation outside the catalogue (such as a plugin tool) needs `leader_approval`. Reads are never classified.
- When multiple selectors match, the most specific wins: more pairs beat fewer, an exact value beats `*`, ties go to the stricter list, and file order does not matter.

### The operator-only floor

Some calls stay `operator_only` no matter what `[consensus]` lists say:

- **Consensus-table floor:** granting or widening resident rights, a configuration write to an `acts` or `consensus` key, answering a `resident_authority` decision request, granting a script, allowing or revoking a plugin apply tool, registering a decision channel, and enabling a plugin from the dashboard. A selector placing any of these on a weaker list loads with a warning, repeated by `orbit consensus show`. An operator act on any of them stays the operator's under every `[acts]` table.
- **Resident config floor:** when a resident calls `orbit.config.set`, Orbit always refuses writes to `acts.*`, `consensus.*`, `resident.seats`, `resident.default_rights`, `resident.keeper.*`, and credential keys (`execution.env.login_auth` or any key with a segment containing `token`, `secret`, `credential`, `password` or `api_key`), whatever its rights or lists say.

### Inspect consensus and name a leader

| Command | What it does |
|---|---|
| `orbit consensus show` | Prints the effective table, marking each line `default` or `override`, plus any floor warnings |
| `orbit consensus explain <operation> [name=value...]` | Prints the list and deciding selector; reads print `only reads, never classified` (`"list": null`, `"decided_by": "read"` in JSON) |
| `orbit consensus lead <seat>` | Names a leader for an active shift from the operator terminal and ends any open election |
| `orbit consensus stats` | Reports shadow agreement by model family |

If `<seat>` has a stopped, paused, taken-over or expired shift, `orbit consensus lead` refuses and leaves any open election and the current lease unchanged.

## Check fixed housekeeping bounds and log rotation

These housekeeping bounds are fixed. Their former keys warn as unknown settings and have no effect; see [Unknown keys and tables](15-validation.md#unknown-keys-and-tables).

| Area | Fixed bound | Former key |
|---|---|---|
| CI failure suppression | 6 hours after archive or rejection without `covered_by` | — |
| Automation stalls | 60 minutes on a stuck deferral | `automation.stall_window_minutes` |
| Operational log (`orbit.jsonl`) | 100 MiB active, 500 MiB archives, 7-day archive age | — |
| Agent relay log (`orbit-agent.jsonl`) | 50 MiB active, 200 MiB archives, 7-day archive age | — |
| Commit journal (`orbit gc journal`) | 14 days after a task commit is applied | `retention.journal_days` |
| Host store size warning (`orbit doctor`) | 1 GiB without an enabled `store-gc` routine | — |
| Parked worktrees (`someday`) | 336 hours (14 days) after parking | `worktree.parked_reclaim_after_hours` |

### CI failure suppression

- A CI sweep finding archived or rejected without `covered_by` suppresses recurrences of its evidenced cause for 6 hours from that status event.
- An archive made by admission as resolved elsewhere (see `workflow.ci_sweep_resolution_runs`) does not suppress recurrences, so the cause files again.
- A recurrence with a different retained diagnostic files again.
- A recurrence whose cause cannot be established stays held: within the 6-hour window for a plain archive, and with no expiry under a cover.
- An explicit task or GitHub PR cover holds that cause while open, or until its landed commit is observed in the failing checkout. If it fails to hold, later completed repairs still own duplicates or defer older failures until their landing is tested.

### Automation stalls

A delivery-automation consumer that sits on a stuck deferral for 60 minutes logs a warning and files one deduped friction. Stuck deferrals are `history_diverged`, `repository_changed`, `provider_identity_missing` and `state_missing`. Transient backpressure never escalates. See [auto-tasks](../../plugin/skills/orbit-setup/references/auto-tasks-authoring.md).

### Operational and agent logs

Operational logs (`orbit.jsonl`) and agent relay output (`orbit-agent.jsonl`) use separate byte budgets so agent output cannot evict operational logs.

- Active `orbit.jsonl` rolls past 100 MiB, and its archives prune oldest first past 500 MiB total.
- Active `orbit-agent.jsonl` rolls past 50 MiB, and its archives prune oldest first past 200 MiB total.
- Archives older than 7 days are deleted from both feeds; each feed prunes by its own size and age limits.
- A full agent queue blocks the relay instead of dropping lines. The operational feed can still drop a line when its queue is full.
- The dashboard and `orbit log tail` merge both active feeds.
- Full rotation runs at startup in long-lived processes: `orbit mcp serve`, `orbit mcp listen`, `orbit web serve`, and `orbit clock tick` (compatibility spelling `orbit sweep`). Other commands open the log on the first record they emit and roll the active file only when it exceeds its budget.

### Commit journal and host store size

- `orbit gc journal` may delete an applied task commit's journal row 14 days after it was applied, for this workspace and unregistered IDs.
- Recovery replays only prepared and committed rows. Prepared, committed, aborted and each task's newest applied row stay.
- Older raw transition diagnostics are lost, while published task history, Codebase rankings, friction stats, Cost, auto-concurrency profiles and forecast accuracy keep working.
- `orbit gc journal --confirm` applies immediately. When enabled, the daily `store-gc` routine runs the same 14-day sweep.
- `orbit doctor` warns when the host store file exceeds 1 GiB and this workspace has no enabled `store-gc` routine. The check stays ok under 1 GiB or while the routine is enabled.

### Parked worktrees

Worktree GC removes a terminal run's worktree serving a task parked in `someday` once the task has stayed parked for 336 hours (14 days) from that status change.

- A live worker, an unsettled claim or a Git worktree lock keeps the worktree.
- A clean worktree whose run branch holds commits no other ref reaches and `origin` lacks stays with its branch (`skipped:unpublished_commits`).

See [parked tasks](../runbooks/RB-24-worktree-reclaim.md#worktrees-of-parked-tasks).

<a id="jobs--failing-job-warning"></a>

## Read failing-job warnings

A job's failure streak is its newest finished runs in a row with state `failed` or `interrupted`, counted back to the first `success`. The warning threshold is fixed at 5; `jobs.failure_streak_warn` is now an ordinary unknown setting.

The warning is display only. It never pauses, disables or changes a job, and it sends no notification outside the dashboard.

### How streaks are counted

- Operator cancels, designed holds (`held`), timeouts and skipped runs are neither failures nor successes: they neither extend nor break a streak.
- The run-failure-patterns pass also counts a `cancelled` run with a non-null `error_code` as a failure. The streak never reads those runs, so the two counts can differ.
- The streak reads at most the newest 100 finished runs of the job. A streak that fills that window reads `at least 100`.

### Dashboard badges and API payloads

When a job's streak reaches 5, the dashboard's **Jobs › Catalogue** row shows a `Failing: N in a row since <day>` badge with the latest error, whether the streak shares one error, and a link to the latest failed run. Below 5, nothing is shown.

Errors are compared across the newest 25 runs of the streak only. Payloads report `error_agreement`, `errors_inspected` and `same_error` (true only for `same`).

| `error_agreement` | Dashboard text | Meaning |
|---|---|---|
| `same` | `same error ×N` | Every run in the streak was read and matched |
| `partial` | `same error in latest 25` | All 25 read runs matched, but older runs were not read |
| `different` | `errors vary` | At least two read runs had different errors |
| `unknown` | `error unknown` | At least one read run recorded no error, with no difference seen |

- The **Jobs** navigation item counts failing manual-runnable jobs shown in the Catalogue. Delivery and other non-runnable jobs do not count toward that badge.
- `GET /api/jobs` reports each job's streak whatever the threshold.
- `GET /api/jobs/failure-streaks` returns manual-runnable jobs at or above the threshold of 5.

<a id="fleet-notices--fixed-limits"></a>

## Check fleet notice limits

Fleet notices have no configuration keys. Former `notice.*` keys or a `[notice]` table warn as unknown settings and have no effect; see [Unknown keys and tables](15-validation.md#unknown-keys-and-tables).

### Expiry limits

| Poster and notice kind | Default expiry | Maximum expiry |
|---|---|---|
| Operator (`warn`, `incident`) | 72 hours | 720 hours |
| Operator (`maintenance`) | 12 hours | 720 hours |
| Operator (`info`) | 168 hours | 720 hours |
| Orchestrator (`warn`, `incident`) | 72 hours | 168 hours |
| Orchestrator (`maintenance`) | 12 hours | 72 hours |
| Orchestrator (`info`) | 168 hours | 168 hours |
| Managed agent | 24 hours | 24 hours |
| Resident cycle `warn` | 72 hours from each post | 168 hours |
| Resident cycle status line | Twice the mandate's heartbeat | — |
| Orbit line for a paused, taken-over or stopped mandate | 168 hours | — |

For a resident warning with structured evidence, changing only the body does
not renew the notice. Change the title when the ask changes. A new cycle
can renew an unchanged warning after 24 hours. Within those 24 hours, a
repost of the same ask with the same expiry request (`expires_in_hours` or
`expires_at`) writes nothing; a repost that names a different expiry applies
it, so a shorter expiry takes effect at once. Checkpoints still record
standing asks for escalation. Resident metrics report `warnings.actions`
and `warnings.unique_issues` (distinct warning keys in the window).

The workspace notice sweep runs even when a resident cannot cycle. It closes
task-only warnings when every cited local task is done. For warnings with
decision evidence, the cited decisions take precedence over related tasks
and pull requests. All must be answered, with successful application records
for executable requests. A failed or uncertain application leaves the warning
open with a next step. The sweep never retries an action or infers a forge
outcome from a pull request number.

### Size, count, rate and retention limits

| Limit | Fixed value |
|---|---|
| Title length | Up to 120 characters |
| Body size | Up to 4,096 UTF-8 bytes |
| Evidence references | At most 8 |
| Open notices per workspace | 20 |
| Open global notices per owner host | 10 |
| Open notices per managed task | 2 |
| Open non-status notices per resident mandate | 10 asks; a warn and the incident it escalated into count as one (its mandatory status line is exempt here, but still counts toward the workspace limit) |
| Post rate per managed task | 5 in 24 hours (corroborations included) |
| Post rate per orchestrator crew | 30 per hour |
| Post rate per resident mandate | 30 per hour |
| Retention after close or expiry | Listable for 30 days, then purged |

### Agent access and prompt briefs

- Managed agents always may post and close their own notices through their bound task.
- An opted-in activity's prompt quotes at most 5 open notices, excluding `warn` notices and residents' status lines, with each body cut to 600 characters.
- A notice read that takes more than 2,000 ms yields an `unavailable` brief instead of delaying dispatch.

<a id="github-run-log-cache--fixed-limits"></a>

## Check GitHub run-log cache limits

`github.run.logs` caches the log of a completed GitHub Actions job or run on the host so paging by byte window, line window or step downloads it once. It has no settings; all limits are fixed.

### Storage and redaction

- **Location:** `<Orbit data root>/state/github-run-logs/` (`$ORBIT_ROOT` when set, else `~/.orbit`), a `0700` directory holding `0600` files.
- **Atomic writes:** each file is written through a staging file and renamed into place, so a partial download is never read as an entry.
- **Sandbox isolation:** every agent sandbox masks the cache directory, so an agent reads a cached log only through the tool's bounded, redacted response.
- **Redacted before storing:** before any byte is written (staging files included), every span the response redactor would rewrite is overwritten with `*` bytes of the same length. Byte and line coordinates stay identical to GitHub's log.
- **Consistent reads:** every read of a completed log, including the read that fills the cache, renders from that masked copy so cold and warm reads match.
- **Legacy cleanup:** earlier releases stored unredacted logs in `cache/github-run-logs/`. Orbit never reads that directory and removes it when the cache is next opened or an agent sandbox is prepared.

### Cache keys and status checks

Every read still checks GitHub first under the caller's current credential and checkout. Access is never served from the cache: a refused status request (lost access, a different repository or a different credential) falls through to the plain `gh` read and returns the provider's own error. Windows read under the same resolved repository and a valid credential share one download.

| Read mode | Cache key | Verification before hit or store |
|---|---|---|
| Job-scoped (`job` given) | Resolved host and repo (from status answer's `url`, never request `repo` text or `{owner}/{repo}`), run, job, scope | One `gh api` status check must succeed and report the job completed for this run |
| Run-scoped | Resolved host and repo, run, run attempt, scope | One `gh api` status and attempt check; miss binds `--attempt` and re-checks completed attempt before storing so a rerun never overwrites an earlier attempt |
| Job-log fallback (`job_api_log`) | Resolved host and repo, run, job (not scope; separate from run-scoped entry) | Same `gh api` job status check; caches whole completed job log when run-scoped read is empty, incomplete or returns an invalid zip |

Fallback reads keep the selection, excerpt and redaction rules of an uncached fallback read, and still report the job and its `job_api_log` source.

### What is never cached and size bounds

Orbit never caches any of the following:

- A log of a job or run that is not completed.
- An empty log, or a log over the 8 MiB source read limit.
- A log with a secret the redactor finds only across lines.
- A read whose status request failed, or a status answer naming no host and repository.

A failed status request or cache file falls back to the plain read; the cache never turns a read into an error.

- **Age and size limits:** entries older than 24 hours are not served. Successful stores best-effort prune expired entries and staging files, then oldest entries above 256 MiB.
- **Locking:** publication and cleanup share one `0600` lock beside the cache directory. Each store waits at most 2 seconds regardless of cache contents; if unavailable, the store and cleanup are skipped, so the directory can temporarily exceed 256 MiB. Cleanup preserves entries replaced since classification.

<a id="security_alert_sweep--security-finding-severity"></a>

## Configure and understand the security alert sweep

`dependabot_alert_sweep_pipeline` files Dependabot and Code scanning findings at `moderate` severity and above, and always files Secret scanning findings. The floor is fixed; `security_alert_sweep.min_severity` is now an ordinary unknown setting ([Unknown keys and tables](15-validation.md#unknown-keys-and-tables)).

### Override severity for one run

Pass the `min_severity` job input (`low`, `moderate`, `high` or `critical`) to override the floor for one run:

```bash
orbit run job dependabot_alert_sweep_pipeline --input min_severity=critical
```

- The file step records `min_severity`, `min_severity_source` (`input` or `built-in`; older runs before the floor was fixed may record `workspace` or `global`) and `excluded_below_min_severity`.
- `orbit run show <RUN_ID>` summarizes the filed count, floor and source, and excluded alert count and numbers, even when the sweep succeeded.

### Local CodeQL bundle checks

Code scanning repairs are confirmed with the repository's local CodeQL procedure on the owner host. At filing, the sweep asks the `codeql` CLI on the owner's [validation PATH](05-workflow-validation.md#set-the-validation-environment) which rule IDs its installed bundle offers (`codeql resolve queries` over each language's `security-and-quality` suite).

- Rules the local bundle offers file normally.
- A CodeQL alert whose rule the bundle lacks — or any CodeQL alert when no CLI answers — is still filed, but depends on one proposed prerequisite: `CodeQL bundle <hosted version> needed on <host>`.
- That prerequisite is reused while open, and no drain admits the repair until it is done.
- The sweep also files one open friction record per host and version pair naming both versions, which `orbit.attention` reports as `friction_untriaged`.
- The file step lists these holds under `codeql_bundle_prerequisites`.

### Repair dispositions artifact

Code scanning repair briefs ask the executor to attach one `code-scanning-dispositions.json` task artifact via `orbit.task.artifact:put` before handoff. It carries `schema_version: 1` and a `dispositions` array with one entry per alert owned by the task.

| Field | Required | Rules |
|---|---|---|
| `alert_number` | Yes | Positive, unique alert number |
| `disposition` | Yes | `fixed`, `already-covered` or `not-reproducible-in-source` |
| `evidence` | Yes | What the executor verified in source |
| `covering_revision` | For `already-covered` | Full covering commit SHA; optional on `fixed` when already known |

### Deferring alerts awaiting a post-fix scan

The sweep defers an uncovered alert in `awaiting_post_fix_scan` when all of these hold:

- Exact repository, ref and alert number match a `fixed` or `already-covered` entry on a completed (`done`) repair.
- Authoritative delivery evidence proves the fix landed on the same branch after the alert's analyzed commit.
- Any reported `covering_revision` is the landed commit or its ancestor.

When deferred, the sweep records the alert, analyzed SHA, covering task and landed SHA.

- New alerts, alerts from a scan containing the fix, and missing or contradictory evidence stay eligible for filing.
- The sweep falls back to the legacy execution summary only when the artifact is absent. An unreadable or invalid report supplies no deferral evidence.
- If the task store rejects the entire bundle as corrupt, the sweep reports a retryable lookup error.
- Hosted rescans still determine whether the hosted alerts close.

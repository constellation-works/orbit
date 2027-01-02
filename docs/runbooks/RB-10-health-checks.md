---
id: RB-10-health-checks
type: runbook
summary: Check Orbit workspace, database, dashboard, log-sink, job-run, and routine-clock health.
reader: "an operator who suspects Orbit is unhealthy on this host or workspace"
question: "what is unhealthy in Orbit, and what do I run to fix it?"
tags: [operations, health, doctor, dashboard, routines]
paths: ["crates/orbit-core/src/app/doctor/mod.rs", "crates/orbit-core/src/app/run/record/reconcile.rs"]
related_features: [orbit-core, activity-job, routines]
related_artifacts: [ORB-10005, ORB-10070, ORB-10473, ORB-10501, ORB-10558, ORB-10986, ORB-11791, ORB-12109, ORB-12223, ORB-12244, ORB-12968]
last_validated: 2026-12-23
created_date: 2026-07-16
---

# Check Orbit Health

Run `orbit doctor` to see what is unhealthy in your workspace or host and which command fixes it. Use this runbook for local diagnosis, readiness monitoring, or checks after an upgrade, restore or database recovery.

```sh
orbit doctor
```

**On this page**

- [Run `orbit doctor`](#run-orbit-doctor)
- [Look up an `orbit doctor` check](#look-up-an-orbit-doctor-check)
- [Check rules and edge cases](#check-rules-and-edge-cases)
- [Run an `orbit doctor` repair](#run-an-orbit-doctor-repair)
- [Read `orbit doctor` output, startup errors and timing](#read-orbit-doctor-output-startup-errors-and-timing)
- [Repair workspace config, locks, stores and catalogs](#repair-workspace-config-locks-stores-and-catalogs)
- [Probe dashboard health](#probe-dashboard-health)
- [Check the host clock](#check-the-host-clock)
- [Record evidence and escalate](#record-evidence-and-escalate)

## Run `orbit doctor`

A **workspace** is a registered repository checkout and its Orbit settings and state. A **definition artifact** is a skill, job, activity, auto-task or routine Orbit loads from disk. A **provider** is an agent CLI such as `claude` or `codex`; see [Providers and executors](../config/08-providers.md).

Without repair flags, `orbit doctor` checks workspace and host infrastructure and definition artifacts. It also checks routed provider CLIs, usage limits, Model Context Protocol (MCP) configuration, and the clock unit.

A bare `orbit doctor` only observes. A **job run** is one execution of a workflow job. Doctor does not reconcile stale runs on open, so `job-runs` reports an orphaned run and leaves it untouched.

Doctor opens the workspace write-free and upgrades no workspace layout before auditing. It never creates or migrates the **store database** (`~/.orbit/orbit.db`, for runs, audit and scheduling). It also never creates or migrates the **task registry** (`~/.orbit/tasks/index.sqlite`, for tasks and workspace bindings).

### If the workspace stores cannot open

`orbit init` and `orbit workspace init` both create the host store database (`~/.orbit/orbit.db`), and `orbit workspace init` also creates the task registry (`~/.orbit/tasks/index.sqlite`). Either file can still be missing, for example on a host where neither command ran or after a file was removed. What `orbit doctor` does depends on why the open failed.

| Store state | What `orbit doctor` does | Next step |
|---|---|---|
| A store file is missing (`orbit.db` or `tasks/index.sqlite`) and the task registry is not lost, as described in the lost-registry row below | Reports a `runtime` error row and leaves the stores untouched | Run `orbit task list` once from writable storage to create the missing store, then rerun `orbit doctor` |
| A supported store owes a migration, such as an older ledger | Runs every check, warns that a migration is pending and leaves the stores untouched | Run `orbit migrate --confirm` |
| The task registry predates its ledger and lacks task action keys | Reports a `runtime` error row and leaves the stores untouched | Run `orbit migrate --confirm`, then rerun `orbit doctor` |
| A store uses a schema newer than this binary supports | Fails with the store's own error; a read-only or writable open cannot migrate it | Upgrade the selected Orbit executable |
| The task registry is missing while task partitions remain (lost, not uncreated), whether or not `orbit.db` is also missing | Reports a `runtime` error row whose message warns against `orbit task list` as recovery: running it recreates the registry empty and does not recover the tasks | Follow the [registry-loss recovery procedure](../design/task-migration/1_overview.md#recovering-a-lost-task-registry) |
| Workspace job definitions are not installed yet | Opens and reports `pull-protocol` and `pull-gates` as `skipped` | Run `orbit init` |

Only the `--fix-*` repairs, `--remove-graph`, `doctor admission-receipts --compact`, and `doctor artifact-blobs --confirm` open the writable runtime.

The default report shows one line per finding (errors, warnings, and actionable skipped checks), counts ok, skipped, and info rows separately, and names any check deferred to `--deep`. Run `orbit doctor --check <name>` for the full finding and its remedy, or `orbit doctor --all` to run all regular checks and print their table.

### Deep database checks and structured output

Default database checks read only the header and schema ledger, without scanning data pages. Run `orbit doctor --deep` after a restore or when you suspect corruption. It runs deferred probes and adds SQLite `PRAGMA quick_check`, which reads the entire store and takes much longer on a cold cache.

The short report defers `store-retention` alone. Use `--deep` to include it in the short report or `--all` for the full table.

For machine-readable checks, `orbit doctor --json` and `--format json` run all regular checks and emit a top-level JSON array of check rows. Count rows with `status: "error"` as failures and `status: "warning"` as warnings.

`--format ndjson` emits those check rows followed by a summary record with numeric `failures` and `warnings` fields. On a healthy or warning-only run with no repair flag, doctor's own output writes nothing to stderr in all three structured modes; the default `warn` log level still prints logged warnings, such as unknown config keys, to stderr. When any check fails, they write the one-line count to stderr. Each repair flag passed (`--fix-*` or `--remove-graph`) writes one prose line to stderr when it completes, in every output mode, so a repairing run can write to stderr even when it is otherwise healthy (for example, `Removed 0 retired graph location(s).`). Those lines are not check rows. The repair's outcome is its own row in the JSON or NDJSON output, such as `remove-graph`.

## Look up an `orbit doctor` check

A **crew** is a named provider and model, and a **lane** is a workflow role that picks one ([Crews and crew selection](../config/06-crews.md)). A **drain** (`orbit run auto`) delivers queued tasks. A **pull drain** claims work from an **owner** host into a **replica** checkout ([distributed drain](./RB-37-follower-drain.md)).

Checks with deeper rules link to [Check rules and edge cases](#check-rules-and-edge-cases) or [Repair workspace config, locks, stores and catalogs](#repair-workspace-config-locks-stores-and-catalogs).

| Check | What it reports | Status and next step |
|---|---|---|
| `resource-throttle` | CPU source the resource throttle reads, prepended by the CLI to the bare report | Always `info`, naming the configured CPU source |
| `config` | Effective global and workspace configuration | `ok` when valid; `warning` for ignored crew properties or lanes naming disabled crews (possibly several rows); `error` for selection or parse failures. Fix the named field. |
| `retired-config-keys` | Retired, deprecated or unknown keys and tables still set in the global or workspace `config.toml` | `ok` when none are set; `warning` per key (naming key and file) or unreadable file (naming path). Run `orbit doctor --fix-retired-config-keys` ([details](#remove-retired-config-keys)). |
| `retired-scripts` | A script manifest from a retired routine still in `.orbit/resources/scripts/` (today `ux_rules_runner.yaml`, matching deleted `step.mjs`) | `ok` when none remain; `warning` per manifest, noting if its missing entry refuses jobs. Delete the file, then run `orbit script revoke <name>`. Doctor never deletes it. |
| `script-grants` | Workspace script grants that are missing, stale, orphaned or refused by their witness | `skipped` when the workspace declares no scripts and holds no grants; `warning` per ungranted, stale, orphaned or unavailable script; `error` when a witness refuses; `ok` when every grant is current. Run the named `orbit script grant` or `orbit script revoke` |
| `script-sandbox` | Sandbox profile this workspace's script steps run under on this host | `warning` when no profile can be applied (steps refuse with `script_sandbox_unavailable`) or strict worker containment refuses every step; `info` naming the profile's gaps against Linux; `ok` when a profile applies with no reported gaps |
| `database` | Store database readability and schema-ledger version versus this binary; `--deep` adds `PRAGMA quick_check` | `ok` when readable and matching (and `--deep` passes); `warning` for older schema or unreadable ledger; `error` for open, integrity or newer-schema failure. Newer schemas need a newer binary. |
| `disk-space` | Free space on the volume holding the local `.orbit` | `warning` below 1 GiB or 5%, or when the probe fails; `error` below 256 MiB or 1%. Free space on that volume. |
| `search-index` | Lexical index chunk and indexed-task counts versus local stored tasks (including replica bundles) | `ok` when task counts match; `warning` on mismatch, missing index over stored tasks, or read failure. Run `orbit search reindex` ([details](#search-index)). |
| `stale-locks` | Immediate `*.lock` files in workspace-local `state_dir` whose recorded holder PID is dead | `ok` with scanned count when none are stale; `warning` with holder details otherwise. Run `orbit doctor --fix-stale-locks`. Does not recurse into task, learning or ADR trees. |
| `job-runs` | Orphaned `pending` or `running` runs with no live worker process | `ok` when none; `warning` for orphans or inspection failures. Follow the named resume or cancel command; see [stuck runs](./RB-18-stuck-job-runs.md). |
| `build-budget` | Running local and pull drains whose effective concurrency exceeds this checkout's host build slots | `ok` within slots; `warning` on excess (when this checkout ships the wrapper) or unreadable settings. Set `ORBIT_BUILD_SLOTS`, edit `~/.orbit/cache/build-budget/slots`, or lower `orbit run` concurrency ([build budget](./RB-02-build-budget.md)). |
| `pull-protocol` | Typed protocol skew on the latest follower pull drain, including a failed terminal drain | `skipped` without the pull-drain job (run `orbit init`); `warning` on fingerprint mismatch or error; `ok` otherwise (including never pulled). Deploy matching builds, restart processes and start a new drain ([details](#pull-protocol-and-pull-gates)). |
| `pull-gates` | Owner `workflow.required_validation_commands`, `review.baseline_commands` and owner-decided `pr.*` settings from the latest pull drain's submission probe versus this replica's | `skipped` when the pull-drain job is absent (run `orbit init`) or no pull drain has run; `warning` on difference, missing owner report or error; `ok` when matching. Copy into `.orbit/config.toml` ([details](#pull-protocol-and-pull-gates)). |
| `pull-settlements` | Replica leaf outcomes recorded locally and not yet delivered to the owner, with count and oldest age | `warning` while delivery is owed or inspection fails; `ok` otherwise, including workspaces that never pulled. Once the owner is reachable, run `orbit run auto --stop` ([distributed drain](./RB-38-claim-recovery.md#claim-inspection-and-manual-recovery)). |
| `hosts` | Registered remote hosts, reachability, version and protocol compatibility, and missing replica-owner entries | `skipped` without machine identity; `error` on invalid registry, `host_file_conflict`, `host_identity_mismatch`, or skew on a pulled-from host; `warning` on unreachable/failed probes, other skew or missing owners; `ok` otherwise. Run `orbit host list` ([details](#hosts)). |
| `task-reservations` | Active **task reservations** (in-store task locks) whose owner run or terminal task state proves inactivity | `warning` for conclusively stale reservations or inspection failure; `ok` otherwise. Run `orbit doctor --fix-stale-task-locks` ([details](#repair-stale-task-reservations)). |
| `audit-reservations` | Mutating tool calls whose audit reservation is still held: a count still pending after 15 minutes (the process is alive: still running the call, or a server that finished it without recording its row), and a count unresolved (the process ended before the outcome was recorded), naming each unresolved call with its tool, target and the run's task. A call reserves its audit record before it runs and completes it with its row after. Reservations an older Orbit left for built-in read-only tools are not counted; the row says how many | `warning` while either count is non-zero or inspection fails; `ok` otherwise. For each unresolved call, check whether its change was made; Orbit records no outcome for it and never runs it again ([audit reservations](./RB-01-audit-trail.md#audit-reservations)). |
| `task-relations` | Relation or dependency targets in canonical **task bundles** (per-task directories) missing from the task registry | `warning` for dangling targets, incomplete concurrent-writer audits or audit errors; `ok` when every bundle passed. Drop the edge via `orbit.task.update` `relations` or restore the target ([details](#task-relations)). |
| `infra-blocked-tasks` | Tasks blocked by a missing provider launcher, splitting launchers that now resolve from ones still missing | `warning` for either group or classification failure; `ok` otherwise. Install any still-missing launcher, then run `orbit task recheck-blocked --confirm` to requeue cleared tasks. |
| `blocked-task-recovery` | Final-recovery backstop counts: pending, human-intervened, too-old, unattributed and decided block episodes | `skipped` on claimed workers, replicas or empty `workflow.purpose_crews.final_recovery`; `warning` on error or tasks still blocked after final recovery; `ok` otherwise (pending alone is `ok`). Read each `final_recovery` comment before deciding. |
| `automation-consumers` | Stalled or wedged delivery consumers, and enabled definitions with an unresolvable branch or wrong host owner | `warning` on findings or inspection failure; `ok` otherwise. Disabled definitions skip branch and owner findings. Owner-run after-landing review on a matching replica skips the ownership warning ([details](#review-and-forge-remote)). |
| `council` | Whether each configured act council crew can be dispatched and inspect source | `skipped` with no council; `warning` for disabled or non-inspecting crews, checked as if each must sit; `ok` when all pass. Choose another crew or configure supported inspection. |
| `review` | Before-PR, before-landing and after-landing review switches, sources, crew/minutes and next batch due | `error` on inspection failure or problems with enabled review or `review.before_landing_hosts` claims; `warning` on advisory `before_landing_hosts` entries; `ok` otherwise ([details](#review-and-forge-remote)). |
| `forge-remote` | Whether a PR-delivery workspace has a Git remote naming a network host (`git remote -v`, after `insteadOf`) | `skipped` outside PR delivery; `warning` when no remote names a network host (admission refuses PR runs). Run `orbit workspace ship-mode local`, add a remote, or tag `delivery:task_local_pipeline` ([details](#review-and-forge-remote)). |
| `build` | Commit this binary was built from, and whether the checkout was dirty or absent (`orbit --version` and `orbit host show` match) | Always `info`. A dirty or commit-less build cannot prove a landed fix is live, and the row says so. |
| `host-labels` | This host's capability labels (`machine.labels` plus its OS) | Always `info`; when `machine.labels` is empty the row carries the remediation to declare it |
| `host-shutdown` | Scheduled host shutdown or reboot mode and time (Linux logind `/run/systemd/shutdown/scheduled`) | `warning` inside the 180-minute hold window (unattended admissions pause); `ok` with no schedule or past 180 minutes (still naming the time). See [scheduled shutdown](./RB-42-host-shutdown-and-pressure.md#scheduled-host-shutdown-or-reboot). |
| `env-pass` | Operator-added `execution.env.pass` names and crew `env` sources missing from the judged environment (names only, never values) | `warning` naming unset variables and excluded crews; a second `env-pass-unverified` `warning` row for sources this process cannot check; `ok` otherwise. Export in a login shell or service, add to `~/.orbit/clock.env` (mode 600), or drop from `pass` ([details](#env-pass-and-claude-worker-token)). |
| `env-pass-dropped` | Provider credentials the global `execution.env.pass` lists and this workspace's config file leaves out (names only, never values) | `ok` when no routed crew loses one; `warning` naming the crews, variables, config file and key to set; `skipped` when crew routing cannot be resolved. Add the name to the workspace's `pass`, or list the provider in `execution.env.login_auth` ([details](#env-pass-dropped)). |
| `claude-worker-token` | macOS Claude worker credentials in `execution.env.pass`, crew `env`, and `~/.orbit/clock.env` (names only, never values) | `skipped` off macOS or without a routed `claude` crew; `warning` naming missing or mismatched credentials; `ok` otherwise. Add to `pass` and `clock.env` (mode 600); see [details](#env-pass-and-claude-worker-token). |
| `validation-env` | Required-validation PATH source, login-shell probe/fallback, `python3`/`git`/`make` shadowing, and agent-lane differences (including `cargo`) | `skipped` when `workflow.required_validation_commands` is empty; `warning` on probe/preflight/fallback, shadowing or lane mismatch; `ok` otherwise. Fix shell startup or `workflow.validation_env` ([details](#validation-env)). |
| `mid-run-steering` | Resolved `workflow.mid_run_steering.enabled` and `max_rounds` ([mid-run steering](../config/24-workflow-budgets-and-pilot.md#deliver-operator-comments-mid-run)) | Always `ok`, reporting the current values (including default off). Enable with `orbit config set workflow.mid_run_steering.enabled true`. |
| `pilot-notes` | `[workflow.pilot_notes]` instruction files readable at the workspace base revision | `skipped` when no pilot notes are configured; `warning` when the base branch or revision cannot resolve, or a mapped file is unusable at that revision; `ok` otherwise. Commit a usable file at the named path or switch off the affected entry |
| `orphan-task-stores` | Host-global task-store partitions, their live, missing, unreachable or absent checkout claims, and unreadable bundle inventories | `skipped` without the task-workspaces directory; `ok` when empty or all claimed; `warning` on findings or error. Reindex, restore access, or run `--fix-orphan-task-stores` with `--confirm` ([details](#reclaim-orphaned-task-stores)). |
| `tracked-orbit-files` | Git-tracked paths under `.orbit/` | `warning` when tracked (run `git rm -r --cached .orbit`); `ok` when none; `skipped` outside Git or when Git cannot answer. |
| `plugin-load` | Installed plugins whose record this host refuses at load, with when the refusal began, when it was last met and how many loads met it | `skipped` when no plugin is installed; `ok` when none is refused; `warning` naming each refused plugin and its reason. Take the step the reason names, then rerun `orbit doctor --check plugin-load`. |
| `plugin-files` | Enabled plugins whose grant records no digest of their files, and programs outside a plugin's folder that changed since they were granted or cannot be read, and followed programs whose current targets are refused or unreadable | `skipped` when no plugin is installed or inside an agent sandbox; `ok` when the checks find no problems; `warning` naming each plugin and the next step. |
| `plugin-builds` | Provenance and build drift of plugins built from source on this host | `skipped` when no plugin was built from source; `ok` for healthy or intentional findings; `warning` on actionable drift or inspection failure. Follow the row and rerun `orbit plugin doctor`. |
| `plugin-enablement` | A `[plugin_enablement]` table in the global host `config.toml`, where the layered config refuses it | `error` when misplaced there (the row names the fix); `warning` when the host config cannot be inspected; `ok` when absent |
| `browser-kit`, `browser-kit-libraries`, `browser-kit-node`, `browser-kit-backlog` | Host headless browser kit, Linux Chromium libraries, `node` on login-shell and scheduler PATH, and waiting `ui` backlog tasks | `info` when no kit is installed; `ok` when kit, libraries and `node` resolve; `warning` on kit/library/`node` issues or blocked `ui` tasks. Run `orbit config browser-kit install` ([details](#browser-kit-checks)). |
| `empty-task-stubs` | Empty task-bundle directories (or ones holding only a zero-byte `.task.yaml.lock`) that never received `task.yaml` | `warning` for stubs or scan failure; `ok` otherwise. Run `orbit task reindex` to clear stubs. Data-bearing directories appear in `unresolved-task-bundles`. |
| `unresolved-task-bundles` | Task-bundle directories missing `task.yaml` that still hold content (`events.jsonl`, `artifacts/`, and so on) | `warning` for retained unresolved data or scan failure; `ok` otherwise. Restore `task.yaml` or move the directory aside; `orbit task reindex` will not delete it. |
| `artifacts-skills`, `artifacts-jobs`, `artifacts-activities`, `artifacts-auto-tasks`, `artifacts-routines` | Missing shipped defaults, stale, forked, deprecated, residual or faulty definitions, plus provider skill discovery links | `skipped` with no files or findings; `ok` when healthy; `error` only for an unloadable or missing shipped default; `warning` otherwise. Run `orbit workspace sync` or the named fix ([details](#definition-artifact-checks)). |
| `workspace-convergence` | Read-only `--check` of registered checkouts `orbit workspace sync --all` can converge on this host (Git repo plus Orbit data directory) | `skipped` without host identity or eligible checkouts; `ok` when all match; `warning` naming checkouts with pending changes or inspection errors. Run `orbit workspace sync --all`. |
| `standing-drain` | Drain intent (`off`, `on`, or `paused` with actor and time; [standing drain](./RB-41-standing-drain.md#drain-intent-standing-drain-phase-1)), optional keeper status, and 7-day idle-with-work hours | `skipped` on a replica (the owner reports it); `warning` if the intent, enabled keeper state, or idle measure cannot be read; `ok` otherwise. Informational: nothing acts on it ([details](#standing-drain-and-retention-checks)). |
| `artifacts` | Fallback row when definition-artifact inspection itself fails | One `warning` replaces the five `artifacts-*` rows. Resolve the runtime or store error and rerun `orbit doctor --all`. |
| `seeding-policy` | Shipped default routines and auto-tasks this workspace's `seeding.routines` and `seeding.auto_tasks` leave out | No row under the default policies; `info` naming the left-out counts when non-default (they are not reported missing); `warning` when the workspace seeding policy cannot be read. Fix `seeding.routines` or `seeding.auto_tasks` in `config.toml` |
| `state-directory-permissions` | Unix group or world write bits on Orbit-owned state directories | `skipped` off Unix; `warning` for writable directories (`orbit doctor --fix-state-directory-permissions`); `error` on resolution or inspection failure; `ok` otherwise ([details](#state-directory-permissions-scan-and-repair)). |
| `git-protection` | Linux and macOS sandbox scan of `.git` for symlinks, special files and hard links | `skipped` on other platforms; `warning` naming the refused entry and remedy or scan error; `ok` otherwise. Sandboxed drains run the same scan before submission ([details](#git-protection-and-worker-containment)). |
| `worker-containment` | Detached worker limits from `machine.worker_*`: memory, task count and `machine.worker_cpu_quota` | `skipped` outside Linux/macOS; `info` on macOS watchdog or Linux without CPU quota; `ok` on Linux with `machine.worker_cpu_quota`; `warning` if macOS containment is off or config fails ([details](#git-protection-and-worker-containment)). |
| `provider:<crew>` | Executor definition and CLI lookup for each enabled crew reachable by default or positive-weight complexity routing | `ok` when the CLI resolves (auth is **not** checked); `skipped` without a CLI command or when `host_os` excludes this OS; `error` on missing crew/executor/CLI or error ([details](#provider-and-github-auth-checks)). |
| `provider-routing` | Fallback when effective routing config or a complexity crew pool cannot be inspected | One `error` replaces the `provider:<crew>` rows. Repair the named configuration. |
| `provider-auth:<provider>`, `provider-auth:<provider>/<crew>` | Provider accounts excluded from an active pull drain after an authentication failure (`/<crew>` marks a crew with its own `env`) | One `warning` per excluded account with a relogin hint (naming a crew account's `env` variables by name); a generic `provider-auth` `warning` on inspection error; omitted without exclusions. |
| `github-auth` | Workspace `gh` credential for a `github.com` `origin`: auth mode/source, login, repo reachability and per-permission probes | `skipped` without a `github.com` `origin`, or outside `orbit doctor` for a well-formed `github.com` remote (identity and permission probes run only from `orbit doctor`); `info` with no remediation when repo metadata reads, no required permission is refused or inconclusive, and only required write permissions report `read granted only`; `warning` on a `github.com` `origin` that names no `owner/repo` (on both surfaces, with no identity or permission request), on a refused required permission, on an unreachable repo, or on an inconclusive required probe (`not found`, timeout, error, or unprobed required permission), and never `error` (credential refusals report as `warning`); `ok` only when no required permission is refused or unverified and the repo metadata reads — unreachable with the current required write permissions, because a successful read of one reports `read granted only` ([details](#provider-and-github-auth-checks)). |
| `provider-limits:<provider>` | Live usage readings for each enabled crew's provider (plus `provider-limits:<provider>/<crew>` for crew `env` accounts) versus `workflow.provider_limit_*` | `ok` below threshold or when `provider:off`; `warning` while a reading gates crews; `info` without usage windows or budget. See [doctor rows](../config/21-crew-details.md#doctor-rows) and [details](#provider-limits-checks). |
| `provider-limits:workflow.purpose_crews.review`, `provider-limits:workflow.purpose_crews.pre_landing_review` | Warning that the review lane (or `pre_landing_review`, while set) uses a currently gated provider | `warning` naming the gate deadline (or one `provider-limits` `warning` if the store cannot be read). These lanes are ungated and may fail; wait or repoint ([details](#provider-limits-checks)). |
| `mcp-registration` | Recognized MCP client configuration for this workspace | `ok` when a registration is found (connection is **not** checked); `warning` naming `orbit mcp init --auto` or `orbit mcp init --client <client>` otherwise. |
| `clock-unit` | Installed `launchd` or `systemd` sweep unit's invocation, program path, `--version`, timer state and upgrade holds | `skipped` if uninstalled; `ok` when matching and active; `warning` on unit, timer or log drift or pause; `error` on version mismatch or refused hold. Run `orbit clock repair` or `orbit clock enable` ([details](#check-the-host-clock)). |
| `store-retention` | Shared store size, free pages, largest objects, workspace payload, store-GC status and audit/run/journal/blob candidates | `warning` above 1 GiB or on inspection failure; `ok` otherwise. Plan cleanup with `orbit gc audit`, `orbit gc runs` and `orbit gc journal` ([details](#standing-drain-and-retention-checks)). |
| `worktree-reclaim` | Bytes reclaimable from kept run worktrees and host validation output | `skipped` outside a Git checkout; `warning` above 10 GiB or on inspection failure; `ok` otherwise. Inspect `orbit gc worktrees --reclaim`; reclaim with `ORBIT_OPERATOR=1 orbit gc worktrees --reclaim --confirm`. |
| `routine-freshness` | Enabled cron **routines** (scheduled jobs) whose last success — or first observation, if never succeeded — exceeds 3× their interval | `skipped` without a machine identity; `warning` naming each stale routine; `ok` otherwise, including with no enabled cron routines. Inspect `orbit routine list` and run `orbit clock tick`. |

## Check rules and edge cases

### `search-index`

`search-index` compares lexical index chunk and task counts against the local tasks `orbit search reindex` indexes. Replica bundles are included.

An empty workspace with no index file yet reports `ok` with zero counts. Doctor never creates the index file. The index is created on first use, such as a search, a task write or a plugin-broker run; `orbit task list` does not create it. Matching counts prove coverage by count only.

### `pull-protocol` and `pull-gates`

On `pull-protocol`, a checkout that has the pull-drain job installed and has never pulled reports `ok`. Deploy matching owner and follower builds, restart long-lived processes, and start a new drain. A newer healthy pull window supersedes an earlier skew warning.

On `pull-gates`, a checkout where no pull drain has run yet reports `skipped`. It names `orbit init` only when the job definition itself is missing. The check warns when either command list or an owner-decided `pr.*` setting differs (naming both sides), when an older owner reported no validation gates, or when inspection fails. When an older owner or legacy drain recorded no `pr.*` settings, no warning is reported for them.

Claimed leaves already use the validation gates and [pull request settings](../config/12-delivery.md#which-hosts-settings-apply) each claim captures, so the values named here are ignored except for a claim from an older owner. Read the owner's values in the owner's checkout of the workspace, one key at a time:

```bash
orbit config get workflow.required_validation_commands
orbit config get review.baseline_commands
orbit config get pr.title_template
```

Copy them into the replica's `.orbit/config.toml` and start a new drain ([distributed drain](./RB-37-follower-drain.md#compare-validation-gates)).

### `hosts`

`hosts` reports `ok` when no remote hosts are registered or every probed host matches. Follow the row's diagnostic and check live state with `orbit host list`.

- **Retired `~/.orbit/mcp-destinations.toml` (`host_file_conflict`, `error`, alone or beside `hosts.toml`).** Move that file aside and run `orbit host add <ssh-target>` for each `ssh` row to register it in `hosts.toml`. Then delete the moved file.
- **Identity mismatch (`host_identity_mismatch`, `error`).** The remote answered, and its machine ID or task prefix differs from the `hosts.toml` entry.
- **Version or protocol skew.** Incompatible or unknown version or protocol on a host this machine pulls from is an `error`. Skew on other hosts is a `warning`.
- **Transport vs local probe failure (`warning`).** `unreachable_destination` means the transport could not reach the host. A `probe_failed` warning such as `write SSH defaults …` means local probe setup failed before SSH ran and says nothing about remote reachability.

### `task-relations`

`task-relations` opens the task registry read-only and never creates or migrates it. The warning names each source, relation type and target, and marks edges missing from the generated index. The audit reads canonical bundles, then checks generated relation rows for targets under a locally known task prefix that have no registered bundle.

Unregistering a target removes generated rows that point to it while the source bundle keeps its canonical edge, so Doctor can report that edge as missing from the index. A rebuild can index the dangling relation as written; the dangling-target warning remains, but the edge is no longer missing from the index.

A bundle held mid-write by a live writer is not audited and is marked `audit incomplete`. Doctor warns even when no dangling edge was found. Rerun `orbit doctor --all` once the writer settles, because the audit never settles its journal. `ok` requires every bundle to be audited.

Pre-ledger task registries behave as follows:

- Schema version 5 with task action keys is readable, so the audit runs.
- A missing registry never reaches this audit: doctor reports a single `runtime` error row. When task partitions remain, its message warns against `orbit task list`; otherwise its remediation names `orbit task list` to create the store.
- An older ledger, version 5 without task action keys, or version 6 warns as an audit failure. Open it once from writable storage, then rerun `orbit doctor`.
- A pre-ledger schema newer than version 6 is refused and names an upgrade without writing the registry.

Drop a dangling edge with `orbit.task.update` `relations`, or restore the target task. Until then the edge stays in the task index as written, and task reads still use the index.

### `review` and `forge-remote`

`review` checks before-PR (`review.timing = before_pr`), before-landing (`review.timing = before_landing` and `review.before_landing_hosts`), and after-landing (`delivery-code-review` **auto-task**, a rule that mints review tasks on a clock tick). This probe reads existing remote-tracking refs and never fetches.

`review` reports `error` for review problems such as a local-only route for before-PR review, a missing review crew, or an after-landing consumer that is stalled, wedged, held, or lagging `origin/<branch>` past its wait budget.

On a registered replica, `delivery-code-review` can stay enabled when its resolved owner matches both the workspace's registered owner and the replica's owner. The `review` row names the owner, and `automation-consumers` skips the ownership warning for that consumer. Attention carries neither finding for this arrangement. Check the owner for batch progress. Conflicting or unresolved ownership, other review problems, and unhealthy consumers still surface in Doctor and Attention.

Advisory `review.before_landing_hosts` entries (naming this owner or repeating workspace-wide `before_landing`) report `warning`.

`forge-remote` checks `git remote -v` after `insteadOf` rewriting, naming the remotes when none names a network host. Any network host counts, because only `gh` and `ssh` know GitHub Enterprise hosts and SSH aliases. Without one, **admission** (the check before Orbit starts a run) refuses PR deliveries.

### `env-pass` and `claude-worker-token`

`env-pass` reports operator-added `execution.env.pass` names that are unset or empty in both the evaluating process and `~/.orbit/clock.env`. Built-in defaults are omitted. Credential variables of providers in `execution.env.login_auth` (declaring CLI-login auth without reading credentials) are omitted too.

- **Clock exception for `pass`.** A non-empty `clock.env` entry counts as held for clock-started runs. That holds even when a service or MCP process running `orbit attention` lacks it.
- **Crew `[crews.<name>] env` sources.** Variable sources get no `clock.env` exception in the process check, and the managed-service check counts `clock.env` only for the sweep service. Drains exclude a crew with an unset source and refuse its activities.
- **Unverified sources.** A process inside an agent sandbox, such as a resident cycle, cannot read the service environment or `clock.env`, so its own miss is evidence about that process only. A name or crew source it cannot check, and a service whose live environment or `clock.env` is unreadable, appears in a separate `env-pass-unverified` row (`warning`, names only, prefixed `unverified, not known absent`), never as absent. A source verified absent for its launch environment stays in the `env-pass` warning. `orbit attention` carries both rows by check name; confirm an unverified one with `orbit doctor --check env-pass` from the owner's login shell.
- **Manual starts.** CLI, dashboard and MCP jobs on the owner use non-empty process values first, then admitted defaults from `~/.orbit/clock.env`. A name supplied by either source does not warn or appear as unset on the run. A separate crew process check can still flag a source missing from the shell.
- **Timer starts:** clock-started runs read `clock.env` and do not warn for those names. Both `ok` and `warning` rows name the judged environment.

#### `env-pass-dropped`

A workspace config file never inherits the global `pass` list, so a credential set and listed for the host can still reach no agent of one workspace. The CLI then falls back to whatever login it saved, and an expired one fails the run as `provider_unavailable`.

`env-pass-dropped` warns on Linux and macOS when a routed crew uses the provider of a dropped name. It does not warn for a provider in the effective `execution.env.login_auth`, or a crew whose `env` supplies its own credential. See [the config reference](../config/10-execution.md#when-a-workspace-file-drops-a-provider-credential) for the names it checks and the fix.

#### `claude-worker-token`

On macOS, `claude-worker-token` checks routed `claude` crews. Shared-login crews need `CLAUDE_CODE_OAUTH_TOKEN` (or `ANTHROPIC_API_KEY`) in effective `execution.env.pass`. When the sweep clock is installed, `~/.orbit/clock.env` must hold one that `pass` admits (`clock.env` holding only an omitted name warns as a mismatch).

A routed Claude crew whose `env` maps its own credential needs neither shared setting. For a variable source (`NAME=SOURCE`), when the sweep clock is installed, doctor checks that `clock.env` holds `SOURCE`. A `file:` source (`NAME=file:PATH`) is read by the host at spawn, so `clock.env` never needs it and this check does not cover it; its file must be owner-only ([file source rules](../config/19-crew-accounts.md#a-file-source-must-be-private)).

Without a worker token on macOS, `claude` falls back to the Claude Desktop login, which the Desktop revokes mid-run. Orbit refuses such activities, and a drain started without the token excludes Claude crews from its window rather than claim them. Add the name to `pass` and `clock.env` (mode 600); see the `orbit-setup` macOS reference.

### `validation-env`

`validation-env` resolves the required-validation `PATH`, login-shell probe mode and interactive fallback reason. It checks `python3`, `git` and `make` locations and warns when an earlier `PATH` entry shadows a later executable.

It also warns when implementer and reviewer agent sessions resolve `python3`, `git`, `make` or `cargo` to a different executable than required validation. A missing tool alone does not change the status, and this probe never executes validation commands.

### `browser-kit` checks

Many hosts never run UI checks, so a missing headless browser kit reports `info`. Run `orbit doctor --all` to see the kit (`browser-kit`), Linux Chromium system libraries (`browser-kit-libraries`), and `node` on both the login-shell and scheduler service `PATH` (`browser-kit-node`) checks.

`browser-kit-backlog` adds a `warning` when `ui` backlog tasks this host could otherwise run wait only for a verified kit. Run `orbit config browser-kit install` here, or leave them to a pull-drain follower with a verified kit.

### Definition artifact checks

`artifacts-skills`, `artifacts-jobs`, `artifacts-activities`, `artifacts-auto-tasks` and `artifacts-routines` emit one row per kind. An auto-task differing from its bundled default only in operator settings is `stale`; `orbit workspace sync` moves those settings into the settings table. One with body edits is `forked`, naming the differing fields, and is preserved.

`artifacts-skills` also scans symlinks directly under `.agents/skills` and `.claude/skills` beside the selected global root (`~/.orbit` by default, or `--root` / `ORBIT_ROOT`). A missing target warns with the link path; restore the target or remove that dangling symlink manually.

`orbit doctor --json` and the dashboard Health tab carry it in `artifacts-skills`. Diagnosis leaves discovery entries and targets untouched, and `--fix-stale-artifacts` never removes those links.

### `git-protection` and `worker-containment`

`git-protection` runs the Linux/macOS sandbox scan on `.git`. Only Git's own `tmp_obj_*`, `tmp_pack_*` and `tmp_idx_*` names hard-linked strictly inside `objects/` are excepted.

- For a leftover temporary file, delete it and run `git fsck`.
- For a hard-linked metadata file, replace it with an independent copy.
- For an object shared with a local clone, delete the clone or re-clone with `--no-hardlinks`.

A sandboxed agent run stops as `held` with code `git_object_link_escape` when a Git object has a hard link outside the object store. A claimed leaf releases its claim, and its pull drain stops claiming on that host for the rest of its window. Orbit leaves the Git objects and their links untouched.

Read the run diagnostic for the affected object and repair that host. For objects shared with a local clone, remove the clone or recreate it with `--no-hardlinks`, then run `orbit doctor` to confirm. Scheduled pilots wait for a clean scan; start a new pull drain or rerun an explicit pilot after repair.

`worker-containment` reports configured `machine.worker_*` values only, not whether the Linux systemd user manager delegates the `cpu` controller:

- **Other platforms:** `skipped` (workers run uncontained).
- **macOS:** `info` when the 1-second polling watchdog is enabled (not kernel containment); `warning` when containment is off.
- **Linux:** `info` when containment is off or `machine.worker_cpu_quota` is unset (one worker can use every core); `ok` with a CPU quota; `warning` if config load fails.

### `provider` and `github-auth` checks

`provider:<crew>` omits disabled crews. An executor with no CLI command, or whose `host_os` excludes this OS (`unsupported on this OS`, with no install advice), is `skipped`. Restore a missing crew, executor or CLI, or change routing.

`github-auth` makes GitHub requests in the CLI doctor report. Run `orbit doctor --check github-auth` to see the full row; the dashboard and workspace catalog show it as `skipped` without probing. A `github.com` `origin` that names no `owner/repo` (for example `ssh://git@github.com/owner`) reports `warning` with a remediation on both surfaces, before any identity or permission request. In [App mode](../config/32-github.md), doctor verifies a fresh installation token, reports the bot and clock offset, compares installation grants and checks repository access. In `gh` mode each permission probe is a read and names the feature that needs it (`workflows` is optional and not probed):

- A successful read proves a required read permission (`granted`), while a required write permission reports `read granted only` and stays unverified. When repo metadata reads and every required read probe succeeds with only write permissions `read granted only`, the check reports `info` with no remediation.
- A refused probe is a refusal. `not found`, a timeout, an unexpected error, or a permission with no read probe is inconclusive and stays unverified, never granted or refused. Any refused permission, unreachable repo metadata, or inconclusive required probe reports `warning` with remediation.

### `provider-limits` checks

`provider-limits:<provider>` (and `provider-limits:<provider>/<crew>` for an enabled crew whose `env` makes it its own account) compares live usage readings against `workflow.provider_limit_*`:

- **`ok`:** below threshold (listing readings), or `provider:off` (stating gating is off and listing readings that no longer limit crews).
- **`info`:** `no usage signal; Orbit learns limits from failures`, when the provider reports no usage windows and has no `workflow.provider_limit_budgets` entry. A budgeted provider lists its ledger reading instead.
- **`warning`:** a reading gates the account, naming the window, usage, gate deadline and skipped crews.

Admission retries gated crews after the gate deadline. For a ledger reading, that deadline is calculated spend expiry; for an exhausted reading, it is reset or lifetime.

For a stored non-exhausted reading, the deadline is the earlier of reset/lifetime and six hours after observation. That lets a run refresh usage without claiming an early reset. Stored non-exhausted readings remain visible until reset/lifetime and stop steering weekly pressure at that deadline.

### `standing-drain` and retention checks

`standing-drain` reports the owner's drain intent (`off`, `on`, or `paused` with who and when). When `workflow.standing_drain.enabled` is on, it also reports keeper settings, crash breaker and last decision.

It then measures the last 7 UTC days of hours and task-hours with no admission window while `backlog` or `proposed` work existed, with one figure per day. An unreadable intent row (such as a format this binary cannot read) warns. Unreadable state for an enabled keeper also warns, even when the intent and idle measure read successfully; that warning's remediation names the host store's `audit_events` and `job_runs` tables the keeper's breaker and last decision read from. When the keeper view fails on its re-read of the drain intent, the remediation instead directs you to repair or migrate the drain intent record.

In `store-retention`, candidate bytes are payload estimates, not allocated pages, and workspace payload excludes indexes and other tables. Host estimates use the current workspace's retention windows. Blob candidates are an upper bound until the reference scan, and `VACUUM` returns only free pages.

## Run an `orbit doctor` repair

### `artifact-blobs` preview, restore, and acknowledged loss

`orbit doctor artifact-blobs` lets the local operator inspect and repair missing task artifact payload blobs.

- Without `--confirm`, the preview lists missing, acknowledged-lost, and damaged entries without writing files or recording an invocation audit row. Use `--task <ID>` to narrow the scan and `--source <PATH>` to check local recovery files or directories. The preview reports source mismatches that would cause confirmation to refuse.
- With `--confirm` and `--source <PATH>`, the repair restores verified byte-identical missing blobs under the task's exclusive bundle lock. Supplied-source mismatches and containment violations cause refusal.
- With `--confirm --acknowledge-loss --reason <TEXT>`, the repair records unrecoverable missing payloads as operator-acknowledged lost in the manifest, preserving their original SHA-256, size, metadata, and task history. Bundle reads accept the acknowledged absence. An explicit `orbit task artifact get` still reports the loss, and a backlog pilot receipt that needs those bytes still has unreadable evidence.
- Combine restoration and loss acknowledgment with one `--confirm`. Confirmed invocations are audited, and each applied repair adds an `artifact_blobs_repaired` task history event. Interrupted repairs settle on the next task write or repair retry: a restoration is recorded only when its retained publication receipt identifies the verified blob. Recovery removes receipts after the history event is durable. Older pending journals without receipts cannot prove publication, so their restorations are not attributed during recovery; existing bytes are left in place.

### `state-directory-permissions` scan and repair

The `state-directory-permissions` probe resolves the global and workspace Orbit owner roots first and checks both roots. It then recurses through global `state/`, `tasks/`, `cache/`, `frictions/` and workspace `state/`, `tasks/`, `frictions/`. Missing roots and entries vanishing mid-walk are skipped; other access errors report `error`.

Child symlinks (including linked subtree roots), `state/worktrees/`, and any `target/` directory (including their own modes) are excluded. Orbit does not own run checkouts or Cargo output. Warnings count writable directories and group them by scanned root.

On Unix, the repair below sets each reported writable Orbit-owned directory to `0700`, then runs ordinary diagnostics. Missing directories are skipped, while other access errors abort the pass and may leave earlier directories repaired. The flag is CLI-only and refuses off Unix:

```sh
orbit doctor --fix-state-directory-permissions
```

The repair shares the probe's roots and exclusions: worktrees, Cargo targets, child symlinks and files stay untouched. Every path component is opened without following symlinks and changed through the directory handle, so a swapped symlink cannot redirect it. Rerunning is safe and changes nothing once clean.

The separate `stale-locks` probe scans only immediate `*.lock` files in `state_dir`. Off Unix, holder PIDs are conservatively treated as alive.

### Conditional repair rows

Do not run a repair merely to collect health evidence. Explicit repair flags open the writable runtime and prepend these rows before the diagnostics. They never appear during ordinary diagnosis, and a repair error can abort the command before any report prints.

| Conditional check | Emitted after a successful repair |
|---|---|
| `fix-missing-pr-refs` | `ok`, number of review tasks whose pull request references were restored |
| `fix-stale-locks` | `ok`, number of dead-holder records cleared (lock files preserved) |
| `fix-stale-task-locks` | `ok`, number of conclusively stale reservations released |
| `fix-state-directory-permissions` | `ok`, number of writable Orbit state directories restricted to owner-only access |
| `remove-graph` | `ok`, number of retired graph locations removed |
| `fix-stale-artifacts` | `ok`, number of deprecated Orbit-written artifacts retired |
| `fix-orphan-task-stores` | `ok`, empty and populated partition counts and deleted bundle count; requires `--confirm` |
| `fix-automation-pins` | `ok`, reclaimed owned pins and retained in-flight, live-run, legacy and foreign pins; `warning` if ownership proof was refused or a pin survived ([below](#release-leaked-automation-attempt-pins)) |
| `fix-retired-config-keys` | `ok`, retired, deprecated and unknown keys removed, replacement keys written (exact `shared` paths from `[[workflow.lock_modes]]` move to `workflow.unlocked_context_paths`, and global `[acts]` settings to `[decision]`), backup paths beside edited `config.toml` files, and the retired `tasks.id_start` floor saved to the task registry (reported as saved, or as already passed by the registry) ([below](#remove-retired-config-keys)) |

On `fix-retired-config-keys`, inert `crews.*.backend = "cli"`, empty `[runtime]`/`[operation]` tables, and other safe unknown keys are removed, and a clean config writes nothing. The only values written are the two moves in that row.

Six cases refuse before either config file is changed or backed up:

- Any layer sets boolean `machine.worker_containment` or an enabled retired review-gate key (`operation.review_policy = "before-pr"`, `review.before_pr = true`, `review.before_landing = true`) without its canonical `review.timing` in the same file (these also fail config load), or sets deprecated `machine.worker_containment_strict = true` without explicit `machine.worker_containment = "strict"` in the same file (load still warns deprecated and translates `machine.worker_containment_strict` for compatibility, while the repair refuses blind removal until `machine.worker_containment = "strict"` is set).
- Any layer sets legacy `operation.review_policy = "after-landing"` (even when masked by another config layer).
- A `[[workflow.lock_modes]]` table cannot be moved: it is not a list of tables, or an entry has no `pattern` or an unknown `mode`. A table with `shared` entries also refuses when it is in the global file, also has `exclusive` entries, has a pattern that does not name exact paths, has a path that a `!` pattern keeps locked, or when `workflow.unlocked_path_validation_commands` is set or the `workflow.unlocked_context_paths` in force is invalid ([what to do](../config/22-workflow-concurrency.md#move-workflowlock_modes-to-unlocked-paths)).
- The global file's `[[acts.allow]]` list still settles lines. Add each one you need with `orbit decision act add`, or delete the tables.
- Removing retired keys would leave a workspace file holding only `[plugin_enablement]`, stopping it from overriding replace-only execution keys.
- Any layer sets `tasks.id_start` to a value that is not a whole number from `0` to `4294967295`, the floor cannot be saved to the task registry, or the floor is above `0` on a machine with no `[machine]` identity and no issued task IDs (saving it would fix the task prefix).

A floor above `0` is saved to the task registry before any config file is backed up or edited, so the key is never the only copy of the floor. The repair reads every layer first, so one refusal stops the whole run. An edited file that would fail config validation also stops it before any write.

To clear an after-landing refusal:

1. Set the consumer state with `orbit auto-task enable delivery-code-review` or `orbit auto-task disable delivery-code-review`.
2. Set `review.timing` and `review.minutes` explicitly as needed.
3. Delete `operation.review_policy` from the file manually, then rerun `orbit doctor --fix-retired-config-keys`.

To clear a `tasks.id_start` refusal:

1. Fix the reported registry error, or run `orbit init` first on a machine with no identity. For an invalid value, delete the key by hand, then run `orbit init --task-id-start <N>` if this machine needs a floor. Never delete a valid `tasks.id_start` by hand: leave it for the repair to save.
2. Rerun `orbit doctor --fix-retired-config-keys`.

## Read `orbit doctor` output, startup errors and timing

Example table excerpt (other checks omitted; counts vary by workspace):

```text
$ orbit doctor --all --format table
│ CHECK         STATUS    DETAILS                                           │
│ database      ok        database readable (integrity scan: orbit doctor --deep); schema version 37 matches this binary │
│ search-index  ok        26430 chunks, 3707 indexed tasks / 3707 stored tasks │
│ stale-locks   ok        3 lock file(s) scanned, none stale                  │
…
```

`orbit doctor` exits nonzero only when at least one check is `ERROR`; `warning` and `skipped` exit zero. The `--all` table sorts rows by severity (`ERROR`, `warning`, `ok`, `info`, `skipped`), keeping report order within each severity. It prints guidance as an `Action:` line and appends elapsed seconds when a row exceeds one second.

In `--json`, each object carries `check`, `status` (lowercase), `message`, `remediation`, and `duration_ms`. `remediation` is a string when guidance exists and `null` otherwise (skipped rows such as `pull-protocol` and `pull-gates` without `orbit init` can carry a string). A row whose remediation is one Orbit write with complete input also carries `call`: its `command` as the remediation spells it, and the `tool` and `input` that make it. The dashboard's Doctor page runs it with a Run button, as the operator, after showing its card; every other remediation stays text.

Full-report JSON keeps execution order rather than severity order:

1. `resource-throttle` (`info`, `duration_ms` `0`).
2. Requested repair rows, in the order they ran.
3. Workspace probe rows.
4. Report probe rows, starting with host-level checks such as `build-budget`.

Match JSON rows by `check` name, never by array position.

### Degraded startup reports

A plain `orbit doctor` has no repair flags or subcommands. With or without `--json`, it emits a degraded report instead of a bare bootstrap error in two cases:

- **Missing or unmigrated workspace stores:** emits one `runtime` `error` row (see [If the workspace stores cannot open](#if-the-workspace-stores-cannot-open)).
- **Misplaced global `[plugin_enablement]` in host config:** reads the table from the file and emits `plugin-enablement` (location and fix), then `runtime` (with the bootstrap error, noting no other check ran).

Degraded `--json` output holds only those one or two rows, with no `resource-throttle`, repair or probe rows, and exits 1. On this path `--check` accepts only the emitted row names (`runtime`, and `plugin-enablement` when present). Repair flags and focused subcommands never take this path and fail with the bootstrap error.

### Probe durations and worker threads

Each probe runs once per invocation, and `duration_ms` is its wall time, including failed and skipped probes. A probe that emits multiple rows (such as `retired-config-keys` finding two keys) copies its one duration onto every row. Row durations are therefore not additive, and summing them overcounts even in serial mode.

With more than one CPU, `orbit doctor` runs read-only probes on up to eight threads. That pool is the calling thread plus up to seven scan workers, starting slow probes first. With one CPU, or if the CPU query fails, probes run serially in report order.

- **Serial wall time:** tracks the sum of distinct probe durations plus command overhead.
- **Parallel wall time:** at least the longest single probe duration and, apart from overhead, at most that sum.
- **Refused worker threads:** on a thread-limited OS, surviving workers and the calling thread share the slow-first queue without failing. Fewer workers reduce overlap toward the serial sum.
- **All workers refused:** the calling thread runs the whole queue alone in slow-first order. Rows still emit in report order, so output order never shows thread count or mode.

## Repair workspace config, locks, stores and catalogs

### Clear stale filesystem lock holders

`stale-locks` includes holder PID, operation and timestamp diagnostics. Do not delete `.lock` files by hand: queued openers and new openers must contend on the same inode.

Run `orbit doctor --fix-stale-locks` to acquire the advisory lock, recheck that the recorded holder is still dead, and clear the holder record while preserving the lock file.

<a id="remove-retired-config-keys"></a>

### Remove retired config keys

`retired-config-keys` warns for keys load still recognizes for compatibility, such as `machine.worker_containment_strict` (deprecated, translated on load when `machine.worker_containment` is unset) or removed keys such as `tasks.id_start` and `pr.publish_held_task_text` (removed, ignored). It also warns for unknown keys and tables with no open recognition window, such as `workflow.system_crew`, `[routines]`, `[duel]`, `[docs]` or `[scoring]`, marked `(unknown and ignored)`. Diagnosis never writes either file.

The repair backs up each edited file to `config.toml.bak` (or `config.toml.bak.N` when taken) before rewriting:

```sh
orbit doctor --fix-retired-config-keys
```

Before removing `[[workflow.lock_modes]]`, it adds the exact paths of its `shared` entries to `workflow.unlocked_context_paths`. Before removing global `[acts]` keys, it writes the `[decision]` settings that replace them. The [refusal cases](#conditional-repair-rows) change no file.

Otherwise it removes only those keys and unknown tables, keeping comments, neighboring keys, untouched files and emptied parent tables in place. Rerunning when none remain writes nothing. `orbit config get` and `orbit config set` still refuse retired keys.

<a id="repair-stale-task-reservations"></a>

### Repair stale task reservations

`task-reservations` is read-only and narrower than task-lock listing. It warns only when Orbit proves one of four conditions:

- the recorded owner run no longer exists;
- the recorded owner run is terminal;
- the run-owner classifier proves a `pending` or `running` owner orphaned; or
- an unowned reservation has one or more associated tasks and every one is `done`.

Fresh reservations, reservations owned by live or inconclusively probed runs, and unowned reservations with empty, missing, mixed or non-terminal tasks stay untouched. Release proven candidates with:

```sh
orbit doctor --fix-stale-task-locks
```

The repair re-reads and reclassifies each `reservation-…` candidate immediately before release, records audit reason `doctor_stale_task_lock`, and is idempotent. Unlike `--fix-stale-locks`, it releases in-store reservations rather than filesystem `.lock` files.

There is deliberately no blanket `--fix` flag. Each repair has its own evidence and safety gate: config keys, database recovery, job cancellation, graph cleanup, ID-allocation retirement, locks, reservations, activity backends, orphan partitions and attempt pins.

To converge shipped definitions after upgrading Orbit or restore a hand-deleted default, use `orbit workspace sync` (or `orbit init`) rather than a doctor flag. Doctor reports a missing shipped default as an `artifacts-*` `error` without consulting the warm-open defaults stamp or rewriting files.

- `orbit workspace sync` creates new defaults, refreshes or retires unedited Orbit-written files via managed manifests, migrates legacy routine provenance and preserves operator edits.
- `orbit --workspace <name> workspace sync` selects that registered workspace’s checkout on this host, regardless of the current directory. An unknown name, a workspace without a local checkout, or a checkout whose Orbit data directory is missing or not initialized is refused. Without `--workspace`, sync uses the current checkout.
- `orbit workspace sync --check` inspects without writing, and `orbit workspace sync --all` converges every registered checkout on the host (`--check --all` previews it, matching `workspace-convergence`). Neither command upgrades the binary or pulls a remote repository.

<a id="reclaim-orphaned-task-stores"></a>

### Reclaim orphaned task stores

To delete a live workspace and its task partition cleanly, run `orbit workspace teardown <workspace> --confirm`. Pass an explicit registered name, `ws_*` ID or absolute checkout path; it is never inferred from `cwd`.

Teardown prints the resolved catalog name/ID, checkout root and partition path. It deletes the bound global task-store partition, owned legacy skill links and the checkout's `.orbit/`, then saves catalog deregistration and retires `~/.orbit/tasks/index.sqlite` bindings.

The summary names the catalog workspace the deleted partition belonged to. Failed or crashed runs survive between deletion and deregistration, remain retryable with the same selector, and accept already-removed files.

#### How Orbit classifies partitions

Each directory under `~/.orbit/tasks/workspaces/` is named for a **task-store partition ID** (`workspace_bindings.workspace_id` in `~/.orbit/tasks/index.sqlite`), minted as `<slug>-<hash>` when a checkout binds without an explicit ID.

That differs from the workspace-registry `ws_*` ID in `~/.orbit/workspaces.json`. The two match only when `orbit workspace init` passed `ws_*` in; legacy `<slug>-<hash>` and synthetic `ws_unbound-data-dir` partitions have no catalog row.

Ownership is always resolved through the task registry. A catalog checkout supplies per-checkout evidence when `workspace init` left a path-free task-registry binding, while a shared `--root <data-dir>` never counts as checkout evidence. `orphan-task-stores` names each reported workspace ID, partition path and bundle count.

| Partition class | Reported as and filesystem evidence | What `--fix-orphan-task-stores` does |
|---|---|---|
| Live claim | Bound `repo_root` exists on disk, checkoutless catalog entry, or synthetic `ws_unbound-data-dir` for `--root <data-dir>` | Preserves the partition and registry binding |
| Unreadable | No live claim, and the partition listing, an entry or a task-named entry cannot be read; reported without a bundle count | Preserves partition, bundles and binding, whatever the checkout evidence says |
| Empty unclaimed | No live claim and a complete scan finds zero task bundles | Deletes the empty directory and retires stale registry rows |
| Confirmed stale (populated) | Reported as stale: `repo_root` returns `ENOENT`, and its immediate parent exists, lists cleanly, holds another entry, and lacks the checkout | **Deletes the partition and its task bundles**, and retires stale registry rows |
| Unreachable (populated) | Reported as unreachable: empty or missing parent (unmounted volume or removed mount point), still-listed/dangling entry, non-directory parent, or `EACCES`/`EIO`/`ENOTCONN` | Preserves partition, bundles and binding (doctor never walks higher ancestors) |
| Unowned (populated) | Holds task bundles with no checkout binding (indistinguishable from a lost or recreated empty `~/.orbit/tasks/index.sqlite`) | Preserves partition and bundles; rebind with `orbit task reindex` |

#### Rebind, restore or delete a partition

- **Unowned populated partition:** bare `orbit doctor` is observational: it
  reports a missing task registry without creating it. A writable Orbit
  command can create an empty `index.sqlite`, making other checkouts look
  abandoned. Follow the [lost task-registry recovery procedure](../design/task-migration/1_overview.md#recovering-a-lost-task-registry),
  then rebind once per owning checkout:

  ```sh
  cd <the checkout that owns the bundles>
  orbit task reindex
  ```

- **Unreadable partition:** restore read access to the partition (fix permissions or the failing storage) and rerun `orbit doctor`, which then classifies it from a complete scan.
- **Unreachable populated partition:** restore access first (remount the volume or fix permissions) and rerun `orbit doctor`. A reachable checkout becomes a live claim, while a missing one beneath a populated, readable parent becomes confirmed stale.
- **Deleted parent or mount point:** if the checkout's immediate parent is also empty or gone, doctor keeps the partition unreachable. Reclaim it manually, or run `orbit workspace teardown` before deleting checkouts.
- **Confirmed-stale or empty partition:** doctor classifies a deleted checkout as stale even while the catalog still lists it. You may repair immediately, or deregister the catalog entry first:

  ```sh
  ORBIT_OPERATOR=1 orbit workspace remove <workspace-name-or-id-or-absolute-checkout-path>
  ```

`workspace remove` deregisters the workspace and preserves `.orbit` and the task bundles. If its task-store partition exists, the command prints its full path, even when the partition is empty. It retains the task-registry binding and copies the catalog checkout into it so `orbit doctor` can still classify the partition. The bundles stay on disk and become unreachable by the removed workspace selector.

Warning: `--fix-orphan-task-stores --confirm` permanently deletes task bundles in confirmed-stale partitions. Do not run it for unknown or unreachable populated partitions. Remount removable or network-mounted volumes first, because an unmounted mount point exposing other entries looks like a populated parent directory:

```sh
orbit doctor --fix-orphan-task-stores --confirm
```

Without `--confirm`, `orbit doctor` refuses before any other requested repair runs, leaving all targets unchanged. With `--confirm`, it resolves claims once, deletes empty unclaimed and confirmed-stale partitions, retires their registry rows, and is idempotent.

<a id="stale-managed-workspace-catalog-copies"></a>

### Refresh stale managed workspace catalog copies

Older releases seeded workspace copies under `.orbit/resources/activities/` and `.orbit/resources/jobs/`. Writable workspace opens (even when global defaults are current) and `orbit workspace sync` refresh any still-shipped copy matching `.orbit-managed-assets.json`. Run `orbit workspace sync --check` to preview without writing; observation-only reads never refresh.

Doctor names an unrefreshed unmodified file a **stale managed workspace copy**. Check that the catalog and manifest are writable. Fix any path or malformed legacy manifest error (which warns at startup without blocking unrelated jobs), then run `orbit workspace sync`.

Modified managed files and user-authored files stay untouched. Modified copies of removed defaults move to `.retired-managed/` (destination printed by sync), and no missing workspace activity or job default is created.

<a id="repair-retired-activity-backends"></a>

### Repair retired activity backends

`artifacts-activities` validates all catalog roots (including `.orbit/resources/activities/`) using production catalog loading and tool-allowlist rules:

- Duplicate activity names within one catalog root warn with both paths (rename or remove one). Same-name overrides across precedence roots remain legal, and retired schemaVersion 1 files are skipped.
- A schemaVersion 2 `agent_loop` declaring `spec.backend: http` or `spec.backend: auto` warns with the file, rejected field and parse error. Remove the obsolete key manually and rerun `orbit doctor`.
- Configured catalog roots may be symlinks. Below a root, doctor reports linked directories and linked `.yaml`/`.yml` entries without following or reading them, and reports special `.yaml`/`.yml` entries without reading them. Other non-YAML file links and special entries are skipped. Unreadable directories or entries report their path and I/O error; absent catalog directories are optional.

<a id="release-leaked-automation-attempt-pins"></a>

### Release leaked automation attempt pins

Admitting a state-routine attempt (task-pilot) pins its frozen commit at `refs/orbit/pins/v1/<owner digest>/<attempt id>`, backed by owner record `refs/orbit/pin-owners/v1/<owner digest>`. Settlement, terminal failure or retirement releases the pin, though a crash or missing ownership proof can leave one behind.

Older releases wrote unowned shared pins under `refs/orbit/automation/<attempt id>` and never released them. Count both namespaces with:

```sh
git for-each-ref 'refs/orbit/pins/v1/' | wc -l          # owned, all roots and workspaces
git for-each-ref 'refs/orbit/automation/*' | wc -l      # legacy shared attempt pins
```

Orbit never deletes legacy shared pins automatically because another Orbit root or older client sharing the repository may still need them. Delete legacy pins by hand only once every sharing root and client is retired. Reclaim this root and workspace's unused owned pins with:

```sh
orbit doctor --fix-automation-pins
```

The repair shares the routine sweep lock with sweeps and other pin cleanups; if busy, it refuses without deleting pins. It requires `pin-owners` to match this root, workspace, machine and Git directory, refusing and retaining all owned pins on mismatch.

It lists owned pins and inventories this owner's consumers plus pending or running task-pilot runs. In-flight, retrying and live-run pins stay, while pins named only by accepted assessments are reclaimed. Other owned pins are compare-and-deleted only at their listed commit (repointed refs survive and are reported), and any inventory failure deletes nothing.

Legacy shared pins, foreign namespaces, delivery batch pins (`refs/orbit/automation/<consumer digest>/<batch>/…`) and any other ref are never deleted. The report counts legacy shared attempt pins (top-level `refs/orbit/automation/<attempt id>`) and other owners' pin namespaces, one per owner record, and names the top-level refs in the legacy or this owner's namespace that begin with a lowercase hex digit but are not 64-hex attempt ids. Delivery batch pins, refs nested below a top-level name, and top-level refs beginning with any other character, such as `g`, are retained but neither counted nor named. Refused ownership over owned pins or undeleted pins produce a `warning` row.

### Remove retired graph state

Code-graph state was retired by the "Retire and delete Orbit's code-graph subsystem" decision ([ORB-10491]) and is not checked by ordinary `orbit doctor`. Without `--remove-graph`, `orbit doctor` leaves both graph locations untouched.

`orbit doctor --remove-graph` opens the writable runtime. It deletes `.orbit/graph` in this worktree and `.orbit/knowledge/graph` in the shared workspace when each stays inside its resolved root.

Intermediate symlinks are never followed: missing targets no-op, while existing targets are reported and preserved. A final `graph` symlink is unlinked without following. `--remove-graph --json` writes its JSON result, with the `remove-graph` row, to stdout and one stderr line, `Removed N retired graph location(s).`, where N counts the locations removed. N is 0 when none existed, and the line is still written.

## Probe dashboard health

The loopback-only dashboard (`orbit web serve`, default `127.0.0.1:7878`) exposes a cheap liveness endpoint and a readiness endpoint whose checks cover each open workspace and the host:

```sh
curl -s localhost:7878/healthz                       # -> "ok"; cheap liveness, always 200
curl -s 'localhost:7878/healthz?detailed=true' | jq  # readiness; HTTP 503 if any check fails
```

Example detailed response:

```json
{
  "status": "ok",
  "workspaces_open": 1,
  "checks": [
    {"name": "sqlite_writable", "status": "ok",   "detail": "store database accepts writes", "workspace": "ws_orbit"},
    {"name": "log_sink",        "status": "ok",   "detail": "~/.orbit/state/logs/orbit.jsonl accepts appends"}
  ]
}
```

Each detailed check has a two-second timeout. The checks have two scopes:

- **Per workspace:** `sqlite_writable` runs once for each open workspace, tagged with that workspace's ID (for example, `ws_orbit`; embedded single-workspace mode uses `default`). It runs `BEGIN IMMEDIATE; ROLLBACK` without mutating data. With no open workspace, the response has no `sqlite_writable` rows and `workspaces_open` is `0`.
- **Host-wide:** `log_sink` runs once per response, with no `workspace` field, even when no workspace is open. It checks the one shared JSONL log sink, so its row describes the host, not any one workspace, and it never repeats per workspace.

Point uptime monitoring at `/healthz?detailed=true`.

## Check the host clock

Routines are Orbit's scheduling surface; install or refresh the OS sweep clock with `orbit clock install`. Check the native clock unit separately from routine due state:

```sh
orbit clock status
orbit routine list
orbit clock tick --json
orbit doctor
```

`orbit clock status` prints the unit's program path and `--version` beside `platform:` and a separate `launch readiness:` line (`ready`, `degraded` or `unknown`). Version skew shows as `mismatch: running <version> at <path>`, and units still invoking the hidden legacy `orbit sweep` compatibility alias for `orbit clock tick` show as stale (the remedy is `orbit clock repair`). `orbit clock status --format json` returns one JSON object with `state` (`enabled`, `paused` or `unhealthy`), cadence, platform, health fields, `program` (`path`, `version`, `verdict`), and name-only `launch_readiness` (`status`, `checked_env_vars`, `missing_env_vars`, `unverified_env_vars`, `login_auth_providers`, `clock_env`, `service_env`, `summary`). Scheduler `enabled`/`running`/`schedulable` reflect only the native timer unit and are never altered by missing launch-env variables; providers declared in `execution.env.login_auth` and omitted optional variables are not flagged as degraded.

For an idle Linux service, Orbit applies the unit's settings in systemd's order: `Environment=`, each `EnvironmentFile=`, then `UnsetEnvironment=`. The answer is `unknown` when names alone cannot settle it, for example with a file over 64 KB, a file pattern, a value that spans lines, `PassEnvironment=` or `UnsetEnvironment=NAME=value`.

### Read the pass timing line

Every `orbit clock tick` pass that ends by itself prints one line saying where its time went. Find it in `journalctl --user -u orbit-sweep.service` on Linux or `~/.orbit/logs/sweep.log` on macOS. The numbers below are invented:

```text
clock tick timing: 164.2s wall, 13.3s cpu, 0.4s lock wait, 71.0s lock records; 3 deferred; slowest workspace orbit 38.2s; slowest step auto_tasks in orbit 21.4s; steps wall/cpu: discovery 1.9/0.8, routines 9.8/3.1, auto_tasks 60.3/4.0, other 0.3/0.1
```

| Part | Meaning |
|---|---|
| `wall`, `cpu` | Elapsed time, and CPU time of the pass and the child processes it waited for. Detached runs are not counted. |
| `lock wait` | Time the pass waited to acquire locks. |
| `lock records` | Time spent creating and deleting the `<lock>.holder-*` files that shared holders keep beside a lock. |
| `deferred` | Workspaces the five-minute deadline left work of for the next pass. |
| `slowest workspace` | The workspace with the most time across all its steps, routines included. |
| `slowest step` | The longest single step, naming its workspace when it ran for one. |
| `steps wall/cpu` | Seconds per step, in pass order. Steps under 0.1 s are added up as `other`. |

To find what a slow pass waited for, look for the step whose wall time is far above its CPU time. Lock wait and lock records count only the pass's own thread. A long workspace name is cut short in the line.

| Step | What it covers |
|---|---|
| `setup` | Log rotation, the sweep lock, the scheduler store and the cadence |
| `discovery`, `routine_collection` | Opening workspaces, then loading their routines |
| `pull_settlements`, `external_merges`, `auto_landing` | Delivering pull settlements, settling merged pull requests, landing authorized ones |
| `act_withdrawal` | Withdrawing open act requests whose target task moved to a terminal status |
| `approval_labels` | Labelling pull requests that wait only for a person's approval |
| `clock_env`, `provider_usage` | Loading `clock.env`, reading provider usage |
| `notice_closure`, `mandate_expiry` | Closing fleet notices, ending resident mandates |
| `landing_dispatch` | Dispatching owner landings |
| `settle_fires`, `routines` | Settling open routine fires, evaluating and firing routines |
| `auto_tasks` | The auto-task schedulers |
| `upgrade_resume`, `drain_keeper`, `resident_keeper` | Resuming interrupted runs and the two keepers |
| `forge_held_runs`, `parked_runs`, `blocked_recovery`, `review_evidence` | Resuming, waking and recovering runs and reviews |
| `backlog_forecast`, `baseline_holds` | Submitting the due `backlog_forecast_pipeline` run and baseline-red re-checks |

A pass that finds another pass holding the lock still prints the line. A table or plain pass that fails before it has a report also prints it, with `0 deferred`. With `--json`, `--format json` or `--format ndjson`, a pass that fails before it has a report prints no timing line: standard output stays empty and standard error carries the JSON error object. A pass that exits 1 with a report (no workspace loaded, or the deadline ran out) keeps the report on stdout, prints no JSON error object, and reports the workspaces it deferred. A pass that is killed, for example at the systemd ten-minute timeout, prints nothing.

A successful `orbit clock tick --json` has the same values as `timing`, in milliseconds, and `elapsed_ms` on each routine row. A routine the pass reports without evaluating has `0`.

### What `clock-unit` statuses mean

| `clock-unit` status | When `orbit doctor` reports it | Fix |
|---|---|---|
| `ok` | Unit invokes this binary (canonical path and version match), Linux `orbit-sweep.timer` is enabled and active, or macOS `com.orbit.sweep` is loaded with a fresh sweep log | None |
| `warning` | Different path with matching `--version`, missing/unrunnable program, stale `orbit sweep` alias, inspection error, disabled/inactive Linux timer, unloaded macOS agent, missing/stale `~/.orbit/logs/sweep.log`, or ticks waiting behind another live binary generation | Run `orbit clock enable` for an unarmed/paused/stale-log clock, or `orbit clock repair` for unit drift |
| `ERROR` | Unit's program reports a different version (row names unit, both paths and both versions), or upgrade admission refused ticks while breaking-migration processes live | Run `orbit clock repair` (or repoint the package-manager binary), or let blocking Orbit processes finish |
| `skipped` | No `launchd` plist or `systemd` user service is installed | Install with `orbit clock install` when needed |

On macOS, `~/.orbit/logs/sweep.log` must be within the configured tick interval plus the 300-second tick deadline. While log rotation briefly removes the active file, doctor accepts the newest rotated archive within that window. No prior log or a stale archive still warns.

`orbit clock status` reports an operator pause as `paused` (not a failure). `orbit doctor` has no separate pause record and warns in `clock-unit` whenever unattended sweeps are not running.

### Repair a drifted clock unit

`orbit clock repair` rewrites a unit whose program path, invocation or recovery settings drifted to this binary and re-registers it with `launchd` or `systemd`. It leaves an already-matching unit untouched, never resumes a paused clock (use `orbit clock enable` for that), and exits nonzero if the manager refuses to reload.

A failed reload writes `~/.orbit/clock.reload-pending` so rerunning `orbit clock repair` (or `orbit update`) retries `launchctl load` or `systemctl --user restart`, printing `reloaded` once accepted. Explicit `orbit clock enable` and `orbit clock disable` clear `~/.orbit/clock.reload-pending` so your chosen state wins.

- **After `orbit update`:** `orbit update` runs `orbit clock repair` after its workspace steps. On hosts with the bundled Bubblewrap, a final `orbit init --host-prerequisites-only --non-interactive` step follows it ([Upgrade Orbit Safely](./RB-20-upgrades.md#bundled-bubblewrap-step)). Installs via `brew`, `cargo install` or a checkout build need a manual `orbit clock repair`.
- **Check after upgrading:** `orbit update --check` inspects only `PATH` and cargo installs, not the clock unit. Run `orbit doctor --check clock-unit` or `orbit clock status` to confirm unattended sweeps use the new binary.
- **Wrong-binary warning:** running `orbit clock tick` from another binary prints one stderr warning naming the unit and both binaries. With `--json`, `--format json` or `--format ndjson` it prints only when the pass exits 0. A pass that fails before it has a report leaves stderr as its one JSON error object; a pass that exits 1 with a report does not (see the next bullet). Scheduled passes never print it.
- **Workspace load errors:** a sweep that finds workspaces and fails to open *every* one exits nonzero with `sweep.no_workspace_loaded` (version and first error). Partial failures print `load error […]` per workspace and exit 0; a host with no workspaces is a clean no-op. In `--json`, `--format json` or `--format ndjson`, a pass that exits 1 for `sweep.no_workspace_loaded`, or because the deadline ran out, keeps its report on stdout and prints no JSON error object. Its stderr holds only plain-text lines (the `sweep.no_workspace_loaded` row or `load error` lines), as [RB-12](./RB-12-logging.md) and [RB-20](./RB-20-upgrades.md) describe.

### Fix an unhealthy clock on Linux (`systemd`)

A healthy enabled Linux clock has an active timer with a finite next trigger. An in-flight oneshot tick (systemd assigns the next trigger after completion) also counts while its service is `activating` or `active` with no health issue. The timer schedules its first sweep on timer activation and recurs from service activation.

`clock: unhealthy` with an inactive effective cadence means the timer is elapsed, unscheduled, inactive or unprobeable. It also triggers when the service reports a tick past deadline, a failed last tick, or missing finite `TimeoutStartSec` or `KillMode=mixed`:

1. Read the printed diagnostic, then run `orbit clock enable`. It rewrites stale unit files, restarts the timer even if enabled, resumes a paused clock, and verifies schedulability (`orbit clock repair` never resumes).
2. If post-activation verification fails, inspect the `systemctl --user status` and `journalctl --user` commands named in the error instead of repeating `enable`.

If a disabled systemd timer is still active, `orbit clock status` reports `unhealthy` with `running: true` and its next trigger, and the dashboard offers **Pause clock**. Run `orbit clock disable` (which verifies an inactive timer with no future trigger, failing if ambiguous or unavailable), or `orbit clock enable` to re-arm it.

### Fix an unhealthy clock on macOS (`launchd`) and stuck routines

On macOS, `launchd` keeps reporting a loaded agent long after its program breaks, so `clock: enabled` alone does not prove sweeps fire. The dashboard's Host Sweep Clock card badges a degraded clock `missed`, not `healthy`, and `orbit clock status` marks it `unhealthy` when:

- the plist's program fails the 3-second version probe (with process-group cleanup);
- `launchctl print gui/<uid>/com.orbit.sweep` shows a nonzero `last exit code` or `penalty box` under `properties`, or cannot be read.

Run `orbit clock enable` to repair it. Debug tracing logs the health reason, and `enable` rewrites and reloads an unhealthy unit. A healthy loaded agent keeps running untouched, while `orbit clock disable` unloads without rewriting. Doctor's `clock-unit` also warns if `launchctl list com.orbit.sweep` is unloaded or `sweep.log` (and its newest rotated archive) is stale.

Downtime ticks are not replayed in bulk. `missed_run: catch_up_once` (used by seeded worktree GC) fires once after a gap. `skip` records each missed past-grace slot as a skipped fire ([why a slot was skipped](#why-a-routine-slot-was-skipped)). `routine-freshness` warns past 3× an enabled routine's interval.

If an `overlap: forbid` routine stays `overlap_in_flight` after a restart, run `orbit clock tick --json` and inspect the named run. The tick releases the fire immediately only when the recorded owner process is conclusively gone; live or unprobeable owners stay protected until completion or routine timeout. Use `orbit doctor` and [RB-25](./RB-25-orphaned-and-stuck-runs.md) if the run is orphaned.

The dashboard also serves `GET /api/routines`. `qa-sweep` and other auto-task files under `.orbit/auto_tasks/` run in-process during the host tick and mint due tasks. The tick creates no scheduler run and edits no docs, design records, learnings, frictions or comments.

### Why a routine slot was skipped

`orbit routine show <name>` and `orbit routine list --json` give a missed slot's `detail` as `missed_run: skip (<reason>)`. The reason comes from the passes that ran around the slot's time, not from the pass that wrote the row. A routine that comes back writes all its missed slots at once, so read the reason before counting rows as slow passes.

| Reason | What happened | What to check |
|---|---|---|
| `routine off` | The routine was disabled in its file or paused on this host. | Who switched it: `orbit audit list --json` (below). |
| `workspace not loaded` | Passes ran without loading the routine's workspace: it failed to open, was inactive or its checkout was missing. | `load error […]` lines in the pass output, and `orbit doctor` in that workspace. |
| `no pass in time` | No pass started within two clock intervals of the slot: a long pass, a stopped clock, a host that was down, or ticks refused by an upgrade hold before a pass began. | The [pass timing line](#read-the-pass-timing-line), `orbit clock status` and `orbit doctor --check clock-unit`. |
| `reason not known` | The history does not settle it. | See the causes below. |

`reason not known` covers: a slot older than the history (from before the upgrade, or more than 90 days old); a routine or workspace whose state changed during a gap with no pass; passes that started in time but failed before evaluating routines; and a pass that started in time but did not fire for another cause, such as an unfinished earlier fire, an owed retry, an open breaker, a host-shutdown hold or an exhausted tick budget. Passes run with `--workspace` or `--dry-run` are not added to the history. A row that reads `missed_run: skip` with no reason was written by an older binary.

A failed pass is one that started and then returned an error or died, for example on an unreadable workspace registry, host settings or scheduler store. It saw nothing, so it never explains a slot: the slot reads `reason not known`, unless the passes on both sides saw the routine off or its workspace not loaded. Look for the error in the pass output (`journalctl --user -u orbit-sweep.service` on Linux, `~/.orbit/logs/sweep.log` on macOS). Start times are kept in `~/.orbit/state/routine-pass-starts.json`. If the pass output reports `sweep.pass_starts_unreadable`, missed slots that would read `no pass in time` read `reason not known` until you remove that file.

In the audit, a CLI pause or resume is a `routine` row whose `target_id` is the routine. An `enable` or `disable` is the same. A toggle through `orbit.routine.control` is a `tool` row whose `arguments_json` holds the action, routine name and requested `enabled` state. `role` says who acted.

<a id="verification-and-escalation"></a>

## Record evidence and escalate

Before changing state or escalating, record the failing check name, full details, `orbit --version`, config path, workspace selector and active `ORBIT_*` environment overrides.

- For SQLite open or integrity failures, follow [Recover a corrupted database](./RB-06-database-recovery.md).
- For orphaned `pending` or `running` runs, follow [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md).

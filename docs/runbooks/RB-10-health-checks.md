---
id: RB-10-health-checks
type: runbook
summary: Check Orbit workspace, database, dashboard, log-sink, job-run, and routine-clock health.
tags: [operations, health, doctor, dashboard, routines]
paths: ["crates/orbit-core/src/app/doctor/mod.rs", "crates/orbit-core/src/app/run/record/reconcile.rs"]
related_features: [orbit-core, activity-job, routines]
related_artifacts: [ORB-10005, ORB-10070, ORB-10473, ORB-10501, ORB-10558, ORB-10986, ORB-11791, ORB-12109, ORB-12223, ORB-12244, ORB-12968]
last_validated: 2026-12-04
---

# Check Orbit Health

Use this runbook for local diagnosis, readiness monitoring, or verification after a restore,
database recovery, or upgrade.

## Run `orbit doctor`

Without repair flags, `orbit doctor` diagnoses workspace and host infrastructure, definition
artifacts, routed provider CLIs and usage limits, MCP configuration, and the clock unit.
A bare `orbit doctor` only observes: it does not reconcile stale job runs on open, so an
orphaned run is reported by `job-runs` and left as it was found. It opens the workspace
write-free: it never creates or migrates the store database or the task registry, and it
upgrades no workspace layout, before it audits. A workspace whose stores were never created
(`orbit init` and `orbit workspace init` do not create them), or whose stores exist but fail the
open because a supported store still owes a writable migration, such as a ledger older than the
binary, reports a `runtime` error row naming the setup step (run any ordinary command such as
`orbit task list` once, then rerun `orbit doctor`); doctor leaves the stores as it found them. A
store this binary cannot read, such as a registry schema newer than it supports, is not
migratable that way: doctor fails with the store's own error, which says to upgrade the selected
Orbit executable. A missing task registry while task partitions remain was lost, not never
created: its `runtime` row carries the registry-loss recovery
([procedure](../design/task-migration/1_overview.md#recovering-a-lost-task-registry)) and no
longer names the listing. A workspace whose job definitions are not
installed yet reports `pull-protocol` and `pull-gates` as `skipped` and names `orbit init`.
Only the `--fix-*` repairs, `--remove-graph`, and `doctor admission-receipts --compact` open the
writable runtime.
An `info` row is a fact about the setup, neither a pass nor a problem; like `ok`, it is
left out of the findings section. Individual probes
normally report a row on failure; runtime/store startup failures can prevent a report.
Default database checks read the header and schema ledger without scanning data pages.
Use `orbit doctor --deep` after a restore or when corruption is suspected to also run
SQLite `PRAGMA quick_check`; it reads the entire store and can take much longer on a cold cache.

For machine-readable checks, `orbit doctor --json` and `--format json` keep
their top-level array of check rows. Count rows with `status: "error"` as
failures and `status: "warning"` as warnings. `--format ndjson` emits those
rows followed by a summary record with numeric `failures` and `warnings`
fields. On a healthy or warning-only run all three structured modes write nothing
to stderr; when a check fails they write the one-line count to stderr.

| Check | What it reports | Status and next step |
|---|---|---|
| `config` | Effective global + workspace configuration | `ok` when valid; `warning` for ignored crew properties or lanes pointing at disabled crews (possibly several rows); `error` for selection/parse failures. Correct the named config field. |
| `retired-config-keys` | Retired or deprecated registry keys still set in the global or workspace `config.toml` | `ok` when none are set; one `warning` per key, naming the key and the file that sets it. `orbit doctor --fix-retired-config-keys` backs up that file and removes the keys while migrating translated review values within the same layer. A deprecated boolean `machine.worker_containment` is rewritten in place and its key kept. A legacy after-landing policy requires manual migration before any config write. A workspace file that would be left holding only `[plugin_enablement]` is refused the same way, because it would stop overriding the replace-only execution keys. A file that cannot be read is a `warning` and names the path. |
| `retired-scripts` | A script manifest from a retired routine still in `.orbit/resources/scripts/` (today `ux_rules_runner.yaml`, recognised by its entry naming the routine's deleted `step.mjs` adapter) | `ok` when none remain; one `warning` per manifest, naming the file and whether its missing entry refuses jobs that reference the script. Delete the named manifest, then run `orbit script revoke <name>`. Doctor never deletes it. |
| `database` | Store DB readability and schema-ledger version versus this binary; `--deep` adds `PRAGMA quick_check` | `ok` when readability and version match (and integrity passes with `--deep`); `warning` for an older schema or unreadable ledger; `error` for open/integrity failure or a newer schema. Follow the diagnostic; newer schemas need a newer binary. |
| `disk-space` | Free space on the volume holding the local `.orbit` | `warning` below 1 GiB or 5%, or when the probe fails; `error` below 256 MiB or 1%. Free space on that volume. |
| `search-index` | Lexical index chunk count and indexed-task count compared with the local tasks that `orbit search reindex` uses, including bundles stored on a replica | `ok` when task counts agree, including an empty workspace with no index file yet; doctor reports zero counts without creating the file. Opening a writable runtime can create the empty index before any task write, including for `orbit task list` on an empty workspace. A mismatch warns and recommends `orbit search reindex`. A missing index file over stored tasks warns the same way. A read failure also warns. Matching counts establish coverage by count only. |
| `stale-locks` | Immediate `*.lock` files in the workspace-local `state_dir` whose recorded holder PID is dead | `ok` with the number scanned when none are stale; otherwise `warning` with holder details and `orbit doctor --fix-stale-locks`. No recursive scan of task, learning, or ADR trees. |
| `job-runs` | Orphaned `pending` or `running` runs with no live worker process | `warning` for orphans or inspection failures; otherwise `ok`. Follow the named run's resume/cancel guidance; see [stuck runs](./RB-18-stuck-job-runs.md). |
| `build-budget` | Running local and pull drains whose effective concurrency exceeds this checkout's host build slots | `ok` when no running drain exceeds the slots; `warning` for an excess or an inspection error. Set `ORBIT_BUILD_SLOTS` or edit the named `~/.orbit/cache/build-budget/slots` file, or lower `orbit run` concurrency. The concurrency warning applies when this checkout ships the build-budget wrapper; unreadable settings still warn. See [build budget](./RB-02-build-budget.md). |
| `pull-protocol` | The latest follower pull drain's typed protocol skew, including a failed terminal drain | `skipped` when the pull drain job is not installed, so there is no pull history to inspect (run `orbit init`); `warning` when its request fingerprint differs from the owner's or inspection fails; otherwise `ok`, including a checkout that has the job and has never pulled. Deploy matching owner/follower builds, restart long-lived processes and start a new drain. A newer healthy window supersedes the warning. |
| `pull-gates` | The latest follower pull drain's owner `workflow.required_validation_commands` and `review.baseline_commands`, recorded from the owner probe at submission, versus this replica's | `skipped` when the pull drain job is not installed, so no pull drain has run here (run `orbit init`); `warning` when either list differs (naming each list on both sides), the owner reported none (an older build) or inspection fails; otherwise `ok`. Claimed leaves already validate against the gates each claim captures, so copy the owner's values into this replica's `.orbit/config.toml` and start a new drain ([distributed drain](./RB-07-distributed-drain.md)). |
| `pull-settlements` | Replica leaf outcomes recorded locally but not delivered to the owner, including count and oldest age | `warning` while delivery is owed or inspection fails; otherwise `ok`, including workspaces that never pulled. Once the owner is reachable, `orbit run auto --stop` flushes pending delivery ([distributed drain](./RB-07-distributed-drain.md#claim-inspection-and-manual-recovery)). |
| `hosts` | Registered remote hosts, their reachability and version/protocol compatibility, plus missing entries for owners of local replica checkouts | `skipped` without a local machine identity; `error` for an invalid registry; a retired `~/.orbit/mcp-destinations.toml` (`host_file_conflict`, alone or beside `hosts.toml`), whose remedy is to move it aside, run `orbit host add <ssh-target>` for each `ssh` row to register it in `hosts.toml`, then delete the moved file; a remote identity mismatch (`host_identity_mismatch`: the remote answered, but its machine ID or task prefix differs from the entry); or incompatible/unknown version or protocol on a host this machine pulls from. `warning` for an unreachable transport (`unreachable_destination`), a local or other probe failure (`probe_failed`), other version/protocol mismatches, or missing replica owners. A `probe_failed` warning such as `write SSH defaults …` means local probe setup failed before SSH ran; it says nothing about destination reachability. Otherwise `ok`, including when no remote hosts are registered. Follow the diagnostic; `orbit host list` shows live state. |
| `task-reservations` | Active reservations whose owner run or terminal task association proves inactivity | `warning` for conclusively stale reservations or inspection failure; otherwise `ok`. `orbit doctor --fix-stale-task-locks` rechecks before releasing; see below. |
| `task-relations` | Relation/dependency targets in canonical task bundles that resolve to no registered task and so block a task-index rebuild (task reads then serve from a bundle scan) | `warning` for dangling targets or an audit failure, naming each edge's source, relation type and target and marking edges the generated index no longer holds. A bundle a live writer holds mid-write is not audited: the row names it as `audit incomplete` and warns even with no edge found, so rerun doctor once the writer settles (the audit never settles its journal). Otherwise `ok`, only when every bundle was audited. The registry is opened read-only and the report never creates or migrates it. A pre-ledger registry at schema version 5 that already has task action keys is readable, so the audit runs. A missing registry, a ledger version older than this binary, or another pre-ledger shape (schema version 5 without task action keys, or a recognized version 6) is an audit failure: the reported error includes its own setup guidance (a missing registry says any writable Orbit command creates it; an older or legacy registry says to open it once from writable storage, then retry the observation), followed by the generic remediation to resolve the reported audit error and rerun `orbit doctor`. A pre-ledger schema newer than version 6 is refused: the audit message names an upgrade, and the report still does not write the registry. Drop the edge through `orbit.task.update` `relations` or restore the target; reads repair the index without a restart. |
| `infra-blocked-tasks` | Tasks blocked by a missing provider launcher, distinguishing launchers that now resolve from ones still missing | `warning` for either group or classification failure; otherwise `ok`. Install a still-missing launcher, then use `orbit task recheck-blocked --confirm` to requeue cleared infrastructure blocks. |
| `blocked-task-recovery` | Final-recovery backstop: pending, human-intervened, too-old, unattributed, and decided block episodes | `skipped` for claimed workers, replicas, or empty `workflow.purpose_crews.final_recovery`; `warning` on inspection failure or tasks still blocked after final recovery; otherwise `ok` (pending recovery alone does not warn). Read each named task's `final_recovery` comment before a manual decision. |
| `automation-consumers` | Stalled/wedged delivery consumers and enabled definitions with an unresolvable branch or an owner this host cannot serve | `warning` for findings or inspection failure; otherwise `ok`. Follow the row's recover/reset, branch, ownership, or disable guidance; disabled definitions do not trigger branch/ownership findings. |
| `review` | Before-PR and after-landing review switches, sources, crew/minutes, and next batch due | `error` if inspection fails or enabled review cannot run here: incompatible local ship route, missing crew, or an unhealthy after-landing consumer (missing, wrong owner, stalled, wedged, held, unresolved branch/crew, or remote-tracking lag beyond its wait budget). Otherwise `ok`, including disabled review. Fix the named review configuration/consumer; this probe does not fetch. |
| `forge-remote` | Whether a workspace registered for PR delivery has a Git remote naming a network host (`git remote -v`, after `insteadOf` rewriting) | `skipped` when the workspace is not registered for PR delivery; `warning` when no remote names a network host, naming the remotes. Admission refuses such PR deliveries before any run starts. Run `orbit workspace ship-mode local`, add a remote on the forge host, or tag one task `delivery:task_local_pipeline`; otherwise `ok`. Any network host counts, since GitHub Enterprise hosts and SSH aliases are known only to `gh` and `ssh`. |
| `build` | The commit this binary was built from, and whether the build was dirty (uncommitted changes) or had no Git checkout; `orbit --version` and `orbit host show` report the same commit | Always `info`: a dirty or commit-less build cannot prove a landed fix is live, and the row says so. |
| `host-shutdown` | Scheduled host shutdown/reboot, with mode and time (Linux logind's `/run/systemd/shutdown/scheduled`) | `warning` while a schedule is inside the fixed 180-minute hold and holds unattended admissions; `ok` when there is no schedule or it is further away (the row still names the time). Admissions resume once the schedule is beyond the horizon or clears; see [scheduled shutdown](./RB-07-distributed-drain.md#scheduled-host-shutdown-or-reboot). |
| `env-pass` | Operator-added `execution.env.pass` names that neither the evaluating process's environment nor a non-empty `~/.orbit/clock.env` value supplies (unset or empty); names only, never values. A name `clock.env` supplies counts as held for clock-started runs even when the evaluating process (a service or MCP process for `orbit attention`, which never loads `clock.env`) does not hold it. Crew `[crews.<name>] env` sources get no `clock.env` exception in this row: they are judged against the evaluating process's environment, and the managed-service check counts `clock.env` only for the sweep service. The built-in defaults are not reported, nor are the credential variables of a provider named in `execution.env.login_auth` (a declaration that the provider authenticates through its CLI login; no credential is read) | `warning` naming each still-unset variable, and each crew with its unset source (drains exclude that crew and its activities are refused); otherwise `ok`. Both outcomes name the judged environment (evaluating process, plus `clock.env` for `pass` names). Agents inherit the launching shell's environment, so start drains from a login shell or export the variable in the service's environment, put clock-needed names in `clock.env` (mode 600), or drop the name from `execution.env.pass`. Manual drain and ship starts (CLI, MCP and dashboard) and `run job` judge only their own launching environment and do not read `clock.env`. They report the same warning at start and record it on the run, so a name `clock.env` supplies can be `ok` here and still warn there. Timer-started runs read `clock.env` and do not warn for those names. |
| `claude-worker-token` | macOS only, when a routed crew uses `claude`: the workspace's effective `execution.env.pass` names `CLAUDE_CODE_OAUTH_TOKEN` (or `ANTHROPIC_API_KEY`), and, with the sweep clock installed, `~/.orbit/clock.env` holds one that the same `pass` names. A `clock.env` holding only a name the `pass` omits warns as a mismatch. A routed Claude crew whose `env` maps its own credential needs neither; the row checks that `clock.env` holds its source instead. Names only, never values | `warning` naming what is missing; `skipped` off macOS or with no routed Claude crew; otherwise `ok`. Without the token `claude` falls back to the Claude Desktop login, which the Desktop revokes mid-run, and Orbit refuses such activities; a drain started without the token excludes the Claude crews from its window rather than claim them. Add the name to `pass` and to `clock.env` (mode 600); see the orbit-setup macOS reference. |
| `validation-env` | Required-validation PATH source, login-shell probe mode/fallback, `python3`/`git`/`make` locations and shadowing, and any of `python3`/`git`/`make`/`cargo` that implementer and reviewer agent sessions resolve to a different executable | `skipped` when `workflow.required_validation_commands` is empty; `warning` for probe/preflight/fallback, shadowing or agent-session resolution concerns; otherwise `ok`. Correct shell startup or `workflow.validation_env` as advised. A listed missing tool alone does not change the status, and this row does not execute validation commands. |
| `mid-run-steering` | The resolved `workflow.mid_run_steering.enabled` and `max_rounds` ([mid-run steering](../config/03-workflow.md#workflowmid_run_steering--operator-comments-after-dispatch)) | Always `ok`; the row reports the values, including the default off. Enable steering with `orbit config set workflow.mid_run_steering.enabled true`. |
| `orphan-task-stores` | Host-global task-store partitions and their live, missing, unreachable, or absent checkout claims | `skipped` when the task workspaces directory does not exist; `ok` when it exists but has no partitions or when all partitions are claimed; `warning` for findings or inspection failure. Reindex unowned populated stores, restore unreachable checkouts, or use the confirmed repair for empty and confirmed-absent partitions; see below. |
| `tracked-orbit-files` | Git-tracked paths under `.orbit/` | `warning` when tracked (`git rm -r --cached .orbit`); `ok` when none; `skipped` outside Git or when Git cannot answer. |
| `plugin-builds` | Host source-built plugin provenance and build drift | `skipped` when no plugin was built from source; `ok` for healthy or intentional findings; `warning` for actionable drift or inspection failure. Follow the plugin row's step and rerun `orbit plugin doctor`. |
| `browser-kit`, `browser-kit-libraries`, `browser-kit-node`, `browser-kit-backlog` | The host's headless browser kit for UI checks, the Linux libraries Chromium needs, `node` on the login-shell and scheduler PATH, and `ui` backlog tasks waiting for a verified kit this host lacks | `info` when no kit is installed (many hosts never run UI checks); `ok` when the kit, its libraries and `node` resolve; `warning` for a kit or library problem, a missing `node`, or `ui` backlog tasks this host could otherwise start that wait only for its kit. Run `orbit config browser-kit install` on this host, or leave those tasks to a pull-drain follower that has a verified kit. |
| `empty-task-stubs` | Empty task-bundle directories, or ones holding only a zero-byte `.task.yaml.lock`, that never received `task.yaml` | `warning` for stubs or scan failure; otherwise `ok`. `orbit task reindex` clears stubs. Data-bearing directories are handled by the next row. |
| `unresolved-task-bundles` | Directories missing `task.yaml` that still hold bundle content (`events.jsonl`, `artifacts/`, …) | `warning` for retained unresolved data or scan failure; otherwise `ok`. Restore `task.yaml` or move the directory aside; reindex will not delete it. |
| `artifacts-skills`, `artifacts-jobs`, `artifacts-activities`, `artifacts-auto-tasks`, `artifacts-routines` | One row per definition kind: missing shipped defaults, stale, forked, deprecated, residual, or faulty catalog content; the skills row also inspects provider discovery links. An auto-task file that differs from its bundled default only in operator settings is `stale` (`orbit workspace sync` moves the settings into the settings table); one with body edits is `forked`, naming the differing fields, and is preserved | `skipped` for no files/findings, `ok` for healthy content, `error` only for an unloadable/missing shipped default, `warning` for other findings. Each finding names its remedy; use `orbit workspace sync` for shipped-default convergence and the scoped repair/manual edit when advised. |
| `workspace-convergence` | A read-only `--check` of the registered checkouts `orbit workspace sync --all` can converge on this host. A checkout needs a Git repository and an Orbit data directory. | `ok` when all inspected checkouts match; `warning` naming each workspace with pending managed-artifact changes (or one it cannot inspect); `skipped` with no host identity or no eligible checkout. Run `orbit workspace sync --all` on this host. |
| `standing-drain` | The workspace's drain intent (`off`, `on`, or `paused` with who and when; see [standing drain](./RB-07-distributed-drain.md#drain-intent-standing-drain-phase-1)) and, over the last 7 UTC days, the hours with no admission window while `backlog` or `proposed` work existed, its task-hours, and one figure per day | `skipped` on a replica checkout (the owner reports it); `warning` when the intent (for example, a row this binary cannot read) or the measure cannot be read; otherwise `ok`. Informational: nothing acts on it. |
| `artifacts` | Fallback when the definition-artifact inspection itself fails | One `warning` replaces the per-kind rows. Resolve the runtime/store error and rerun doctor. |
| `state-directory-permissions` | Unix group/world write bits on Orbit-owned state directories | `warning` for writable directories (`orbit doctor --fix-state-directory-permissions`); `error` for resolution/inspection failure; otherwise `ok`. `skipped` on non-Unix platforms. See scan and repair scope below. |
| `git-protection` | The Linux/macOS sandbox's Git metadata scan on the registered checkout: symlinks, special files and hard links in `.git`, `objects/` excepted for Git's own `tmp_obj_*`, `tmp_pack_*` and `tmp_idx_*` names linked only inside the store | `skipped` on other platforms; `warning` naming the refused entry and its fix (delete a leftover temporary file and run `git fsck`; replace a hard-linked metadata file with an independent copy; for an object shared with a local clone, delete the clone or re-clone with `--no-hardlinks`) or the inspection failure; otherwise `ok`. A drain on a host with an OS-sandboxed executor runs the same scan before it is submitted and is refused with that message. |
| `worker-containment` | The `machine.worker_*` limits detached workers launch under: memory, task count and `machine.worker_cpu_quota` | `skipped` on platforms other than Linux and macOS (workers run uncontained); on macOS, `info` when the watchdog is enabled (polling, not kernel containment) and `warning` when containment is off; on Linux, `info` when containment is off or no CPU quota is set (one worker can then use every core; set `machine.worker_cpu_quota`) and `ok` with a CPU quota; `warning` when the config cannot be read. Shows the configured values, not whether the user manager delegates the cpu controller. |
| `provider:<crew>` | One row per enabled crew selected by default/positive-weight complexity routing: executor definition and CLI lookup | `ok` when the CLI resolves (authentication is **not** checked); `skipped` for an executor without a CLI command, or whose `host_os` excludes this host (`unsupported on this OS`, no install advice); `error` for missing crew/executor/CLI or inspection failure. Restore the named dependency or change routing. Disabled crews are omitted. |
| `provider-routing` | Fallback when effective routing config or a complexity crew pool cannot be inspected | One `error` replaces the per-crew rows. Repair the named configuration. |
| `provider-auth:<provider>`, `provider-auth:<provider>/<crew>` | Provider accounts excluded from an active pull drain after an authentication failure; the `/<crew>` form is a crew that sets `env`, its own account | One `warning` per excluded account, with a relogin hint (for a crew account, the variables its `env` passes, by name); an inspection failure produces a generic `provider-auth` warning. No row is emitted when there are no exclusions. |
| `github-auth` | The GitHub credential the workspace's `gh` uses, for a checkout whose `origin` is on github.com: auth mode and where it was set, the login, whether the repository is reachable, and one probe per permission Orbit needs, each naming the feature that needs it | `ok` only when every required permission is verified at its required level; `warning` naming each refused permission and its feature, each required permission left unverified, or an unreachable repository, with what to grant or confirm. `skipped` without a GitHub `origin`. Only `orbit doctor` makes these GitHub requests; the dashboard and the workspace catalog show the row without probing. A read that succeeds shows read access: a required read permission is `granted`, a required write permission is `read granted only` and stays unverified, because the probe is a read. A refused probe is a refusal; a timeout, an unexpected error, `not found` or a permission with no probe is unverified, never a grant or a refusal. `workflows` is optional and not probed. |
| `provider-limits:<provider>` | One row per provider an enabled crew uses, and a `provider-limits:<provider>/<crew>` row per enabled crew that sets `env` and so is its own account: this host's live usage readings of that account against its `workflow.provider_limit_*` threshold | `ok` below the threshold, listing the readings; `ok` and says gating is off when the override is `provider:off`, listing readings that no longer limit crews; `warning` while a reading gates the provider, naming the window, use, gate deadline and skipped crews (admission retries them after that deadline—at calculated spend expiry for a ledger reading, at reset/lifetime for an exhausted reading, or at the earlier of reset/lifetime and six hours after observation for a stored non-exhausted reading so a run refreshes usage, without claiming the account has already reset; stored non-exhausted readings stay visible until their reset/lifetime and stop steering weekly pressure at that deadline); `info` (`no usage signal; Orbit learns limits from failures`) for a provider that reports no usage windows and has no `workflow.provider_limit_budgets` entry (a budgeted provider lists its ledger reading). See [provider usage limits](../config/06-crews.md#provider-usage-limits). |
| `provider-limits:workflow.purpose_crews.review`, `provider-limits:workflow.purpose_crews.pre_landing_review` | That lane's crew uses a provider a reading gates (the pre-landing row only while that pool is set) | `warning` with the gate deadline. This lane is not gated, so its runs may fail while the limit stands; wait until the limit clears (the gate expires or the provider resets), or point the setting at a crew on another provider. A single `provider-limits` `warning` replaces every row when the store cannot be read. |
| `mcp-registration` | Recognized client configuration for this workspace | `ok` when a registration is found (connection is **not** checked); otherwise `warning` naming `orbit mcp init --auto` or `orbit mcp init --client <client>`. |
| `clock-unit` | Installed launchd/systemd sweep unit's invocation, program path, `--version`, and whether that timer is armed | `skipped` when no unit is installed; `ok` when the unit matches and, on Linux, `orbit-sweep.timer` is enabled and active, or, on macOS, `com.orbit.sweep` is loaded and its sweep log is within the configured tick interval plus the 300-second tick deadline. If the active log is absent, a rotated archive within that same window is accepted; without one (no prior log or a stale archive), it warns. A stale active log also warns. Other warnings cover a different path, stale invocation, unrunnable program, inspection failure, a disabled or inactive timer, or an unloaded agent; `error` means version mismatch. `orbit clock repair` rewrites the unit file. `orbit clock enable` is the fix when the timer is not armed. An operator pause stays `paused` on `orbit clock status` and is still this warning. |
| `store-retention` | Host store size, free pages and largest tables/indexes; workspace payload and GC routine status; audit, run and journal retention candidates | `warning` when the shared store exceeds 1 GiB or inspection fails. Candidate bytes are payload estimates, not allocated pages; workspace payload excludes indexes and other tables. Host estimates use the current workspace windows. Plan with `orbit gc audit`, `orbit gc runs`, and `orbit gc journal`. Blob candidates are an upper bound until the reference scan; VACUUM returns only free pages. |
| `worktree-reclaim` | Bytes reclaimable from kept run worktrees and host validation output | `warning` above 10 GiB or when inspection fails; otherwise `ok`. Inspect `orbit gc worktrees --reclaim`; to reclaim the declared output, run `ORBIT_OPERATOR=1 orbit gc worktrees --reclaim --confirm`. `skipped` outside a Git checkout. |
| `routine-freshness` | Enabled cron routines whose last success — or first observation, when none has succeeded — is older than three times that routine's schedule interval | `warning` naming each stale routine; `ok` otherwise, including when no enabled cron routine is scheduled; `skipped` when this host has no machine identity. Inspect `orbit routine list` and run `orbit clock tick`. |

A sandboxed task-pilot run stops as `held` with the code
`git_object_link_escape` when a Git object has a hard link outside the
protected object store. Look at the run diagnostic for the affected object and
the repair to make on that host. For objects shared with a local clone,
remove the clone or recreate it with `--no-hardlinks`. Run `orbit doctor` to
confirm the repair. Scheduled pilots and drains that encountered the hold
wait for a clean Git protection scan before trying to pilot again. For an
explicit pilot, rerun it after repairing the checkout. Orbit leaves the
Git objects and their links in place.

The skills check also scans symlinks directly under `.agents/skills` and `.claude/skills`
beside the selected global root (`~/.orbit` by default, or the root selected with
`--root` / `ORBIT_ROOT`). A missing link target produces a warning naming the link
path and advising you to restore the target or manually remove that dangling symlink.
`orbit skill doctor` reports the same warning; `orbit doctor --json` and the dashboard
Health tab carry it in the skills row. Diagnosis leaves discovery entries and targets
untouched, and `--fix-stale-artifacts` does not remove these links.

The state-permission probe checks the global and workspace Orbit roots themselves, then
recurses through global `state/`, `tasks/`, `cache/`, `frictions/` and workspace `state/`,
`tasks/`, `frictions/`. Missing roots are ignored. The global and workspace owner roots
are resolved first; child symlinks, including linked subtree roots, are not followed.
The scan excludes `state/worktrees/` and any
`target/` directory, including those directories' own modes: Orbit does not own run
checkout contents or Cargo output. Entries disappearing during a walk are skipped; other
access errors still report an error. Warnings count writable Orbit-owned directories and
group them by distinct scanned roots so an operator can find the actionable subtrees.
To repair legacy writable directories in one pass, run:

```sh
orbit doctor --fix-state-directory-permissions
```

On Unix, this sets each reported writable directory to `0700` and then runs
the ordinary diagnostics. It uses the same roots and exclusions as the probe:
run worktrees, Cargo target trees, child symlinks and files are untouched.
Every path component is opened without following symlinks, and permissions
are changed through the opened directory handle, so a symlink swapped in
after scanning cannot redirect the repair. Missing directories are skipped;
other access errors abort the repair and may leave earlier directories repaired.
Running it again is safe and changes nothing when no writable directories remain.
The flag is CLI-only and refuses on non-Unix platforms.

The separate filesystem-lock probe scans only immediate
files in `state_dir`; on non-Unix platforms holder PIDs are conservatively treated as alive.

Explicit repair flags prepend these additional rows before the diagnostics. They are not
emitted during ordinary diagnosis; a repair error can abort the command before a report.
Do not run a repair merely to collect health evidence.

| Conditional check | Emitted after a successful repair |
|---|---|
| `fix-stale-locks` | `ok`, number of dead-holder records cleared (lock files preserved) |
| `fix-stale-task-locks` | `ok`, number of conclusively stale reservations released |
| `fix-state-directory-permissions` | `ok`, number of writable Orbit state directories restricted to owner-only access |
| `remove-graph` | `ok`, number of retired graph locations removed |
| `fix-stale-artifacts` | `ok`, number of deprecated Orbit-written artifacts retired |
| `fix-orphan-task-stores` | `ok`, empty/populated partition and deleted bundle counts; requires `--confirm` |
| `fix-automation-pins` | `ok`, reclaimed owned attempt pins and the in-flight, live-run, legacy and foreign-owner pins retained; `warning` when ownership was refused while owned pins exist or a pin could not be deleted (see [below](#release-leaked-automation-attempt-pins)) |
| `fix-retired-config-keys` | `ok`, the retired and deprecated keys removed, their translated values written under the replacement keys in the same layer (a deprecated boolean `machine.worker_containment` is rewritten in place and kept), and the original backup written beside each edited `config.toml`. Explicit modern values win. A run that finds none writes nothing; any legacy after-landing policy refuses before either config is changed or backed up |

For an after-landing refusal, choose the intended consumer state with
`orbit auto-task toggle delivery-code-review on` or `off`, set `review.timing`
and `review.minutes` explicitly as needed, then remove the legacy
`operation.review_policy` manually and rerun the repair. This also applies to
a legacy policy masked by another config layer.

Example excerpt (other checks omitted; counts vary by workspace):

```text
$ orbit doctor --format table
│ CHECK         STATUS    DETAILS                                           │
│ database      ok        database readable (integrity scan: orbit doctor --deep); schema version 37 matches this binary │
│ search-index  ok        26430 chunks, 3707 indexed tasks / 3707 stored tasks │
│ stale-locks   ok        3 lock file(s) scanned, none stale                  │
…
```

The command exits nonzero only when at least one check is `ERROR`; warnings and skips exit
zero. `--json` emits an array of objects with `check`, `status`, `message`, `remediation`, and `duration_ms`
fields; statuses are lowercase and `remediation` is nullable: a string when the row carries
guidance, otherwise `null`. Healthy rows normally have `null`, but a skipped row can carry a
string too. For example, a workspace without the pull-drain job reports `pull-protocol` and
`pull-gates` as `skipped` with a remediation that names `orbit init`. In the full report, the array starts with the `resource-throttle` info row, whose `duration_ms` is `0`.
Repair rows requested on the same invocation follow it, in the order the command runs them, and
appear only when repair flags are passed. Then come the workspace probe rows, followed by the
report probe rows, which begin with host-level checks such as `build-budget`. The full report's
JSON array keeps this order, which differs from the table's. Human-readable rows are sorted by
severity (`ERROR`, then `warning`, `ok`, `info` and `skipped`, the labels the table prints),
retaining report order within each severity. Human output prints the same guidance as an
`Action:` line and includes elapsed seconds on rows that take more than one second.

A plain `orbit doctor`, with or without `--json`, has one degraded exception to that full
report. If a misplaced global `[plugin_enablement]` table in the host config stops the runtime
from opening, the command reads that table from the config file instead of failing with the
bootstrap error. It then reports exactly two error rows, in this order: `plugin-enablement`,
with the table's location and remediation, and `runtime`, whose message says no other check ran
and carries the bootstrap error. In `--json`, the output is a two-element array with no
`resource-throttle` row, no repair rows and no probe rows, and the command exits 1. On this
path, `--check` can name only `plugin-enablement` or `runtime`. Repair flags and focused
subcommands never take this path; they fail with the bootstrap error. Consumers should match
rows by `check` name rather than by position.

Each probe runs once per invocation, and its `duration_ms` is that invocation's wall time.
A probe that emits several rows copies that one duration onto each row. For example, a
`retired-config-keys` probe that finds two unknown keys produces two rows that both carry
its duration. Row durations therefore repeat the same measurement and are not additive:
summing them overcounts, including in serial mode. Durations include unsuccessful and
skipped probes. When the host reports more than one available CPU, the CLI runs read-only
probes on up to eight threads, dispatching the slow probes first. The calling thread is one
of those threads and starts up to seven scan workers beside it. With one available CPU, or
when the CPU-count query fails, it runs probes serially in report order, still invoking each
probe once. Describe wall time per distinct probe invocation in both modes: in serial mode,
elapsed time tracks the sum of those invocation durations plus command overhead. In parallel
mode the invocations overlap, so elapsed time is at least the longest single probe duration
and, apart from command overhead, at most the sum of the invocation durations.

On a thread-limited host the operating system can refuse some or all of those scan workers.
The command does not fail or fall back to report-order dispatch: the calling thread and any
workers that did start share the same slow-first queue, so every probe still runs exactly
once. With fewer successful spawns, fewer invocations overlap and elapsed time moves toward
the sum of the invocation durations. When every spawn is refused, the calling thread runs
the whole queue alone, one probe after another in slow-first order, so elapsed time tracks
that sum plus command overhead, as in serial mode. In every case the rows are emitted in
report order, not in the order the probes ran, so output order alone does not show which
dispatch mode or how many threads a run used.

Lock files flagged by `stale-locks`
include holder diagnostics. Run `orbit doctor --fix-stale-locks` to clear a dead holder's
record after acquiring the advisory lock and rechecking the holder. The repair preserves
the lock file so queued openers and new openers share the same inode; do not delete it.

### Remove retired config keys

`retired-config-keys` warns while the global or workspace `config.toml` still
sets a registry key that load accepts only so an older file keeps working.
Each warning names the key and the file. An example is `workflow.system_crew`
(deprecated, ignored).
Diagnosis does not write either file. `[routines]` is an unknown table: it has
no recognition window, so this check names it as `(unknown and ignored)`, and
the repair removes it with the other unknown paths. A section whose recognition
window has closed, such as `[duel]`, `[docs]` or `[scoring]`, is an unknown
table in the same way.

```sh
orbit doctor --fix-retired-config-keys
```

For each file that still sets such a key or unknown table, the repair copies
the current bytes to `config.toml.bak` beside that file, or to
`config.toml.bak.N` when the name is already taken, then removes only those
keys and tables. Comments, neighboring keys and a file that has none of them
stay as they are. Emptied parent tables are left in place. A later run finds
nothing to remove and does not write again. `orbit config get` and
`orbit config set` still refuse the keys.

### Repair stale task reservations

The `task-reservations` check is read-only and intentionally narrower than task-lock listing.
It warns only when Orbit can prove one of these conditions:

- the recorded owner run no longer exists;
- the recorded owner run is terminal;
- the existing run-owner classifier proves a pending/running owner orphaned; or
- an unowned reservation has one or more associated tasks and every one is `done`, Orbit's
  terminal task status.

Fresh reservations, reservations owned by live or inconclusively probed runs, and unowned
reservations with empty, missing, mixed, or non-terminal task associations remain untouched.
Each warning names the `reservation-…` id, its task/run context, the stale reason, and the exact
repair command:

```sh
orbit doctor --fix-stale-task-locks
```

The repair re-reads and reclassifies each candidate immediately before releasing it, uses the
normal task-lock release audit path with the `doctor_stale_task_lock` reason, and is idempotent.
This is distinct from `--fix-stale-locks`, which handles dead-holder filesystem `.lock` files.

There is deliberately no blanket `--fix` or resolve-all option. Configuration repair, database
recovery, job cancellation, graph cleanup, id-allocation retirement, cleanup of filesystem holder records,
task-reservation release, retired activity-backend cleanup, orphan task-store deletion,
retired config-key removal, and automation attempt-pin release have different evidence and
safety gates, so each repair remains explicit and safety-scoped.

For definition convergence after installing a new Orbit binary, or to restore a shipped
default that was deleted by hand, use `orbit workspace sync` rather than a doctor repair.
Sync uses managed manifests to create newly shipped definitions, refresh or retire only
provably unedited Orbit-written instances, migrate legacy routine provenance, and preserve
operator content. `orbit workspace sync --check` is the read-only fleet inspection form;
`orbit workspace sync --all` converges every workspace registered on the host in one run
(`--check --all` previews it), and the `workspace-convergence` row names any workspace still behind.
Doctor reports a missing shipped default as an `artifacts-*` error (it does not consult the
warm-open defaults stamp, and it does not rewrite the file); run `orbit init` or
`orbit workspace sync` to restore it. Doctor performs only the specific repair named by an
individual flag; neither command upgrades the binary or pulls a remote repository.

### Reclaim orphaned task stores

`orbit workspace teardown <workspace> --confirm` requires an explicit registered name,
`ws_*` id, or absolute checkout path — it never infers the target from cwd. It prints the
resolved catalog name and id, checkout root, and task-store partition path, then deletes
the global task-store partition its task state is bound to, the owned legacy skill links,
and the checkout's `.orbit/` before saving the workspace deregistration. Task-registry
bindings in `~/.orbit/tasks/index.sqlite` are retired only after their partition deletion
succeeds. If deletion fails, correct the filesystem error and retry with the same name,
id, or absolute checkout path. The saved workspace binding also survives a crash between
deletion and deregistration; a retry accepts already removed files. The summary names
the catalog workspace the deleted partition belonged to.

A partition directory is named for a **task-store partition id**
(`workspace_bindings.workspace_id` in `~/.orbit/tasks/index.sqlite`), minted as `<slug>-<hash>`
for a checkout that binds without an explicit id. That is a different namespace from the
workspace-registry id in `~/.orbit/workspaces.json`: `orbit workspace init` passes its catalog
`ws_*` id in as the partition id, so those workspaces spell both the same, while a legacy
`<slug>-<hash>` partition and the synthetic `ws_unbound-data-dir` partition have no catalog row at
all. Partition ownership is therefore always resolved through the task registry. A task-registry checkout claim is live while its recorded `repo_root`
is present on disk; a catalog checkout supplies the same per-checkout evidence when `workspace init`
has only a path-free task-registry registration. The shared external Orbit root (`--root
<data-dir>`) is not used as checkout evidence because several checkouts may share it. A missing
checkout beneath a populated, readable immediate parent is reported as stale. An unreadable path,
a dangling checkout entry, an empty parent, or a missing parent is reported as unreachable.
Checkoutless
catalog entries and the synthetic `ws_unbound-data-dir` partition every `--root <data-dir>` write
lands in remain claims. `orphan-task-stores` names each
reported workspace id, its partition path, and its task-bundle count.

**Evidence rule for deleting task bundles.** A partition that holds task bundles is deleted by the
repair only when its bound checkout is *confirmed gone*: `repo_root` stats as plain absent
(`ENOENT`), and its **immediate parent directory** exists, can be fully listed, contains at least
one other entry, and has no entry for the checkout. An empty immediate parent may be the directory
exposed by an unmounted volume; a missing immediate parent may be a removed mount point. Neither
confirms deletion, and doctor never walks farther up to infer absence from a higher ancestor. A
still-listed entry (for example a dangling symlink or a concurrent recreation), any listing
failure, or any other filesystem answer — `EACCES` from an unsearchable parent, `EIO` or
`ENOTCONN` from a dropped mount, a path that resolves through a non-directory, a dangling parent
symlink — classifies the
binding as **unreachable**: the checkout may still exist on an offline volume or behind the
failure, so the partition, its task bundles, and its registry binding are retained, reported with
the failing path and error, and never deleted by
`--fix-orphan-task-stores`. A partition with **no task bundles** carries nothing to recover, so the
older rule still applies to it: any binding that is not a live claim reclaims the empty directory.

An unclaimed partition that **still holds task bundles** and has no checkout binding at all is
likewise never deleted by the repair. On disk it is indistinguishable from a live checkout's
partition whose registry row was lost, and every `orbit` subcommand recreates an empty
`~/.orbit/tasks/index.sqlite` before any check runs — so a lost or restored-without `index.sqlite`
registry makes every checkout other than the one you are standing in look abandoned. That warning
points at recovery instead:

```sh
cd <the checkout that owns the bundles>
orbit task reindex
```

`orbit task reindex` rebuilds the registry rows for one partition from its bundle directories, so
it must be run once per affected checkout.

For an **unreachable** partition, restore access first — remount the volume, repair the directory
permissions that hide the checkout — and re-run `orbit doctor`. A reachable checkout becomes a live
claim again and the row clears itself. A checkout that is genuinely gone beneath a populated,
readable immediate parent becomes a confirmed-stale binding, which the repair can then remove. A
deleted checkout whose immediate parent is now empty or was also deleted stays unreachable so
offline mounts are preserved; reclaim its task partition manually, or use
`orbit workspace teardown` before deleting the checkout.

For a partition whose binding is confirmed stale, the missing `repo_root` is the evidence that the
checkout is gone. The confirmed repair removes that partition, including its task bundles, and
retires the stale registry rows — as it does for every empty unclaimed partition.

**Recovery ordering for a deleted checkout.** Doctor can already classify the partition as stale
while the workspace is still in the catalog (the catalog checkout's `repo_root` is the evidence).
When absence is confirmed, you may either run the repair immediately, or first deregister the dead workspace:

```sh
ORBIT_OPERATOR=1 orbit workspace remove <workspace-name-or-id-or-absolute-checkout-path>
```

`workspace remove` changes only the catalog; it does not delete `.orbit` or task bundles. It
**retains** the task-registry workspace binding and copies the catalog checkout into that
registry so the leftover partition remains classifiable rather than flipping back to a claimed
imported archive. A populated leftover is reported with its path, bundle count, and conditional
repair guidance. After removal, `orbit doctor` still warns on that partition; it must not report `ok`.

```sh
orbit doctor --fix-orphan-task-stores --confirm
```

For a confirmed-stale binding, either order works: repair while the catalog still lists the
checkout, or `workspace remove` then the same repair. If absence cannot be confirmed, including
when the immediate parent is empty or missing, the partition and binding remain unreachable and
the repair preserves them. Skipping the repair after `workspace remove` leaves the bundles on
disk and unreachable through workspace selectors.

Do not use that repair for an unknown or unreachable populated partition; reindex or restore it
first. Empty and removed mount points are preserved, along with unreadable and dangling parents,
but bindings contain paths rather than a persisted mount identity. A mount point that exposes
other entries after unmounting can still be mistaken for a populated checkout parent. Remount
before running the repair on a host with removable or network-mounted checkouts; directory
contents alone cannot prove a volume is mounted.

The repair deletes partition directories, so it refuses to run without `--confirm` before any
other requested repair runs, leaving their repair targets unchanged. It resolves the
claims once, deletes empty unclaimed partitions and populated partitions whose checkout is
confirmed gone, retires any registry rows naming them, and is idempotent: running it again after a partition is gone is a
no-op.

### Stale managed workspace catalog copies

Older releases seeded workspace copies under `.orbit/resources/activities/`
and `.orbit/resources/jobs/`. Normal writable workspace opening automatically
refreshes a still-shipped copy only when its bytes match the SHA-256 recorded
in that directory's `.orbit-managed-assets.json`. This also runs when the
host-global defaults are already current. `orbit workspace sync` runs the same
refresh; `orbit workspace sync --check` previews it without writing.

Doctor names a remaining unmodified copy as a **stale managed workspace copy**.
Check that the named catalog and manifest are writable, repair any reported
path or manifest error, then run `orbit workspace sync`. Observation-only reads
do not perform the automatic refresh. Modified managed files and user-authored
files remain untouched; modified copies of removed defaults move to the
catalog's `.retired-managed/` area with the destination reported by sync. No
missing workspace activity/job default is created. A malformed legacy manifest
warns during startup rather than preventing unrelated jobs from opening, and
doctor reports that manifest.

### Repair retired activity backends

`artifacts-activities` uses the same load and tool-allowlist path as production activity
catalog construction, including workspace-local `.orbit/resources/activities/` files.
Duplicate activity names within one catalog directory tree are reported with both file
paths; rename one activity or remove the unintended definition. The same name in different
precedence roots remains a legal override, and retired schemaVersion 1 definitions are
skipped as they are during catalog loading. A schemaVersion 2 `agent_loop` activity that
still declares `spec.backend: http` or
`spec.backend: auto` is a warning that names the file, the rejected field/value, and the catalog
parse error. Remove the obsolete key manually, then rerun `orbit doctor`. Each configured
catalog directory is a root even when it is a link, but links and special files below it are
reported rather than followed or read. Replace a link with a regular file to inspect it.

If a catalog directory cannot be listed, or a directory entry cannot be read or
its type inspected, doctor reports the affected directory or entry path and the I/O error.
Check permissions and availability at that path, then rerun `orbit doctor`.
Genuinely absent catalog directories remain optional and do not produce findings.

### Release leaked automation attempt pins

Admitting a state-routine attempt (the task-pilot routine) pins the commit it froze in a
namespace owned by this Orbit root and workspace, `refs/orbit/pins/v1/<owner digest>/<attempt id>`,
whose owner record is `refs/orbit/pin-owners/v1/<owner digest>`. Settlement, terminal failure
or retirement releases the pin. A crash between the checkpoint and the
release, or a release refused for want of ownership proof, can leave an owned pin behind.

Earlier releases pinned every attempt in one shared namespace,
`refs/orbit/automation/<attempt id>`, and never released them. Those legacy pins record no
owner: another Orbit root or an earlier client sharing the repository may still need one, so
Orbit never deletes them. Count each kind with:

```sh
git for-each-ref 'refs/orbit/pins/v1/' | wc -l          # owned, all roots and workspaces
git for-each-ref 'refs/orbit/automation/*' | wc -l      # legacy shared attempt pins
```

and reclaim this root and workspace's unreferenced pins with:

```sh
orbit doctor --fix-automation-pins
```

The repair shares the routine sweep lock with sweeps and other pin cleanups. If the lock is
busy, it refuses without deleting pins; retry when the lock is available. It first requires this namespace's owner record to match
this root, workspace, machine and Git directory; a missing or conflicting record refuses and
retains every owned pin. It lists the owned pins, then inventories this owner's consumers and
this workspace's pending or running task-pilot runs. A pin is kept when an attempt is still in
flight or retrying, or a live run carries it. A pin that only an accepted assessment names is
reclaimed. Every other owned pin is deleted only while it still names the commit it was listed
with, so a ref repointed meanwhile survives and is reported. Any inventory failure deletes
nothing, and the repair is idempotent.

Everything else is retained and reported, never deleted: legacy shared pins, the namespaces of
other Orbit roots and workspaces sharing the Git directory, delivery batch pins
(`refs/orbit/automation/<consumer digest>/<batch>/…`), and refs that are not 64-hex attempt
ids. Legacy pins can only be deleted by hand once every root and client that shares the
repository is known not to need them. The row is a warning when ownership was refused while
owned pins exist or a pin could not be deleted.

Graph is retired under the "Retire and delete Orbit's code-graph subsystem" decision ([ORB-10491]) and is not inspected by ordinary health checks. To remove
leftover state explicitly, run `orbit doctor --remove-graph`. That flag is a writable repair and opens the writable runtime, the same way the `--fix-*` repairs do. It deletes only the current
worktree's `.orbit/graph` and the shared workspace's `.orbit/knowledge/graph`, and only when
each path stays inside its resolved root. An intermediate symlink is not followed: a missing
target is left alone, and a target that exists is reported and preserved, including files
outside the root. A symlink at the final `graph` component is unlinked without being followed.
The command is idempotent when either location is absent. Combine it with `--json` for a
single JSON result with no cleanup prose on stdout. Without `--remove-graph`, `orbit doctor`
leaves both locations untouched.

## Probe dashboard health

The loopback-only dashboard (`orbit web serve`, default `127.0.0.1:7878`) exposes liveness
and readiness:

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
    {"name": "sqlite_writable", "status": "ok",   "detail": "store database accepts writes", "workspace": "default"},
    {"name": "log_sink",        "status": "ok",   "detail": "~/.orbit/state/logs/orbit.jsonl accepts appends"}
  ]
}
```

Each detailed check is time-bounded to two seconds and runs per workspace.
`sqlite_writable` executes `BEGIN IMMEDIATE; ROLLBACK` without mutation. Point uptime
monitoring at the detailed form.

## Check the host clock

Routines are Orbit's scheduling surface. Install or refresh the host clock with
`orbit routine init --install-clock`. Verify the native clock separately from routine due
state:

```sh
orbit clock status
orbit routine list
orbit clock tick --json
orbit doctor
```

`orbit clock status` prints the unit's program path and the version that program
reports next to `platform:`. A version that does not match this binary is flagged on the
same line as `mismatch: running <version> at <path>`. A unit that still invokes the
compatibility alias `orbit sweep` is reported as stale. `orbit clock status --format json`
emits the same report as one JSON object: the clock's `state` (`enabled`, `paused`, or
`unhealthy`), cadence, platform, and health fields, plus a `program` object with the unit's
program path, version, and comparison `verdict`. `orbit doctor`'s `clock-unit` row is the
same comparison in check form:

- **ok** — the unit invokes this binary (canonical path and version match)
- **warning** — the unit's program path differs but `--version` matches (two installs; the
  clock can drift), the named program is missing/unrunnable, the Linux timer is disabled
  or inactive, the macOS agent is not loaded, or `~/.orbit/logs/sweep.log` is older than
  the configured tick interval plus the 300-second tick deadline. A missing active log
  also warns when no rotated archive is within that same window (including when no log
  has ever been written). The fix for an unarmed timer is `orbit clock enable`
- **ERROR** — the unit's program reports a different version than this binary. The row names
  the unit file, both program paths, and both versions. Rewrite the unit with
  `orbit clock repair`, or repoint the package-manager install the unit
  names so it is this version
- **skipped** — no launchd plist or systemd user service is installed

When a unit is installed, a matching program is not enough for `ok`. On Linux the systemd user timer must be enabled and active. On macOS the launchd agent must be loaded, and the active `~/.orbit/logs/sweep.log` must be no older than the configured tick interval plus the 300-second tick deadline. Rotation can briefly remove the active path: while it is absent, doctor accepts the newest rotated archive if it is within that same window. A missing first log (no archive exists), a stale active log, or a missing active log whose newest archive is stale still warns; this distinguishes a temporary rotation gap from a clock that has stopped producing evidence. A disabled or inactive timer, an unloaded agent, or one of those log conditions is a warning, and the fix is `orbit clock enable`. `orbit clock status` still reports an operator pause as `paused`: a stopped clock is not a clock-status failure, and there is no separate pause record that would let doctor tell a pause from a timer that was never enabled. Doctor warns in both cases because unattended sweeps are not running.

`orbit clock repair` is the repair for a unit whose program or recovery settings drifted. It does not resume a paused clock. It rewrites the installed unit
to this binary and re-registers it with launchd/systemd, prints what it changed, and exits
non-zero when the manager would not reload the rewritten unit. A unit that already names this
binary is left alone, and a paused clock is corrected on disk without being resumed — use
`orbit clock enable` to resume it.

A failed reload is remembered in `~/.orbit/clock.reload-pending`: re-running `orbit clock
repair` (or `orbit update`) retries the `launchctl load` / `systemctl --user restart` even
though the unit file already names this binary, reports `reloaded` once the manager accepts
it, and keeps exiting non-zero until then. `orbit clock enable` and `orbit clock pause` clear
the pending retry — the operator's explicit choice wins over a repair that is still catching up.

Operators do not have to reach for it after an ordinary upgrade: `orbit update` runs
`orbit clock repair` as its last convergence step, so a unit orphaned by an install at a new
path is repaired in the same command that moved the binary. The path that still needs a
manual run is a binary installed by something other than `orbit update` (`brew`, `cargo
install`, a checkout build) while the unit names the old one.

A hand-run `orbit sweep` / `orbit clock tick` from a binary the unit does not name prints one
warning line to stderr naming the unit, the program it runs, and this binary. The scheduled
pass never prints it — it *is* the program the unit names — so seeing it means unattended
sweeps are running a different build than the one you just invoked.

`orbit update --check` reports the binary on `PATH` / the cargo install; it does not inspect
what the clock unit invokes. After an upgrade, run `orbit doctor` or `orbit clock
status` before assuming unattended sweeps are running the new binary.

A sweep that discovers workspaces but fails to open every one of them exits non-zero and
prints a single `sweep.no_workspace_loaded` row naming this binary's version and the first
load error. Partial load errors still print one `load error […]` line per workspace and
exit 0. An unconfigured host (no registered workspaces) remains a clean no-op.

On Linux, a healthy enabled status has an effective cadence. That means an active timer with a
finite next systemd trigger, or an active timer whose tick is in flight (systemd assigns no next
trigger until the oneshot finishes) while its service is `activating` or `active` with no
service-health issue. `clock: unhealthy` with an inactive effective cadence means the timer is
enabled but elapsed, unscheduled, inactive, or could not be probed, or its service reports a
health issue: a tick past its deadline, a failed most recent tick, or a missing finite
`TimeoutStartSec` or `KillMode=mixed`. Inspect the printed diagnostic, then run `orbit clock
enable`: it rewrites stale installed service and timer files if needed, restarts the timer even
when it is already enabled, and returns success only after verifying that the timer is
schedulable under the same rules. (`orbit clock enable` resumes a paused clock;
`orbit clock repair` only repoints a unit whose program moved, and never resumes one.) If that verification fails, inspect the
`systemctl --user status` and `journalctl --user` commands in the error rather than repeating
enable. The generated timer schedules its first sweep from every timer activation and then
recurs from service activation; installation and cadence changes perform the same
post-activation verification.

Systemd enablement and runtime activity can differ. A disabled timer that is still active is
reported as `unhealthy` with `running: true` and its next trigger when known. Run `orbit clock
pause` to stop it. A disabled or inactive timer is a `clock-unit` warning in `orbit doctor`;
run `orbit clock enable` to arm it again. Pause checks the resulting inactive state and absence of a future trigger
before reporting success; an unavailable manager or ambiguous state makes pause fail. The
dashboard also marks this state unhealthy and offers **Pause clock**.

On macOS, launchd keeps reporting a loaded agent as loaded long after its program stops
working, so `clock: enabled` is not on its own evidence that sweeps are firing. An enabled
launchd clock is `unhealthy` with an inactive effective cadence when the plist names a
program that cannot report a version (the same detection behind `orbit doctor`'s
`clock-unit` row), when `launchctl print gui/<uid>/com.orbit.sweep` reports a non-zero
`last exit code` for the most recent run, when that dump lists `penalty box` under
`properties`, or when the dump cannot be read at all. Each case prints the reason and the
same recovery: `orbit clock enable` rewrites the unit to this binary and reloads it.
Enable checks these signals even when the agent is already loaded; a healthy loaded
agent keeps running without a rewrite or reload. `orbit doctor`'s `clock-unit` row is also a
warning when `launchctl list com.orbit.sweep` shows the agent is not loaded, or when
`~/.orbit/logs/sweep.log` is older than the configured tick interval plus the 300-second
tick deadline. If the active file is missing, a rotated archive within that same window
counts as recent evidence; no prior log or a stale rotated archive still warns. The version probe retains its
three-second deadline and process-group cleanup; debug tracing records the health
reason before an enable operation rewrites and reloads the agent. Pause unloads the agent without
rewriting it or trying to repair its health. The
dashboard's Host Sweep Clock card shows the same states — a degraded clock is badged
`missed`, not `healthy`, even though the launchd service itself is still enabled.
It does not replay every tick missed during host or manager downtime: on the next sweep,
routine `missed_run: catch_up_once` fires once for a gap (the seeded worktree-gc routine uses
this) while `skip` records each missed past-grace slot as a skipped fire with the reason
`missed_run: skip` and waits for the next natural cron slot. That reason is on the fire's
`detail`, readable from `orbit routine list --json` and `orbit routine show`. `orbit doctor`'s
`routine-freshness` row warns when an enabled routine's last success is older than three times
its schedule interval.

If an `overlap: forbid` routine remains `overlap_in_flight` after a restart, run one explicit
`orbit clock tick --json` and inspect the referenced run. The tick releases a dispatched in-flight
fire immediately only when the recorded owner process is conclusively gone; a live or
unprobeable owner remains protected until terminal or until the routine timeout. Use
`orbit doctor` and the stuck-job-run runbook below when the run itself remains orphaned.

The dashboard also exposes `GET /api/routines`. `qa-sweep` and other auto-task
definitions are ordinary workspace data under `.orbit/auto_tasks/`, evaluated in-process
by the host tick. It mints tasks from every due, enabled definition and creates no
scheduler run; it does not itself edit docs, design records, learnings, friction records,
or comments.

## Verification and escalation

Record the exact failing check, full details, binary version, config path, workspace, and
relevant environment overrides before diagnosing. Use
[Recover a corrupted database](./RB-06-database-recovery.md) for integrity failures and
[Recover stuck job runs](./RB-18-stuck-job-runs.md) for orphaned-run findings.

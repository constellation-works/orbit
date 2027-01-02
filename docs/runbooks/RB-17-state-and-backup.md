---
id: RB-17-state-and-backup
type: runbook
summary: Back up and restore Orbit state without losing committed changes, and look up where each piece of state lives and how it is kept.
reader: "an operator who needs to back up, restore or move Orbit state"
question: "how do I back up and restore Orbit state safely, and what lives where?"
tags: [operations, backup, restore, state, sqlite, task-publication]
paths: ["crates/orbit-cli/src/command/workspace/source_remote.rs", "crates/orbit-types/src/workspace/registry.rs", "crates/orbit-config/src/**", "crates/orbit-registry/**", "crates/orbit-store/**", "crates/orbit-web/src/state/**"]
related_features: [orbit-core, remote-access, task-publication]
related_artifacts: [ORB-10014, ORB-10294, ORB-10473, ORB-11077, ORB-11376, ORB-11426]
last_validated: 2026-10-19
created_date: 2026-07-16
---

# Back Up and Restore Orbit State

Back up Orbit state before an upgrade or machine move, or restore the store database after a loss. Never copy a live `*.db` file alone, even with its `-wal` and `-shm` files: use one of these three options.

```sh
# 1. Cold copy—no Orbit processes running (stop orbit-web and timers first):
cp -a ~/.orbit ~/orbit-backup-$(date +%F)

# 2. Live, consistent single-DB snapshot (works while Orbit runs):
sqlite3 ~/.orbit/orbit.db "VACUUM INTO '/backups/orbit.db'"
# or: sqlite3 ~/.orbit/orbit.db ".backup /backups/orbit.db"

# 3. Portable task backup or machine migration (tasks only):
orbit task export --all -o tasks-backup.tar.zst
```

**On this page**

- [Back up Orbit](#back-up-orbit)
- [Restore Orbit](#restore-orbit)
- [Verify the restore](#verify-the-restore)
- [Find where Orbit keeps state](#find-where-orbit-keeps-state)
- [Trim old history from the store](#trim-old-history-from-the-store)
- [Fix a refused SQLite permission repair](#fix-a-refused-sqlite-permission-repair)
- [Recover a missing or corrupt checkout identity](#recover-a-missing-or-corrupt-checkout-identity)
- [Bind a first source remote after registration](#bind-a-first-source-remote-after-registration)
- [Move a local checkout directory](#move-a-local-checkout-directory)
- [Rebind the source remote after a repository move](#rebind-the-source-remote-after-a-repository-move)
- [Remove retired graph state](#remove-retired-graph-state)
- [Keep `.orbit/` out of Git](#keep-orbit-out-of-git)
- [Notes on registry and managed resources](#notes-on-registry-and-managed-resources)
- [Terms](#terms)
- [Related references](#related-references)

## Back up Orbit

Options 1 to 3 above are in order of preference. A backup has two roots, [workspace and global state](#find-where-orbit-keeps-state), and the next section says what each needs.

<a id="what-to-back-up"></a>

### Choose what to back up

- **Workspace:** the `.orbit/` directory.
  - You may skip the retired `graph/` and `knowledge/graph/` locations plus regenerable state.
  - Preserve `state/audit/blobs/` with the matching database when detailed audit output matters.
  - Retain legacy `state/job-runs/` if its old run evidence matters.
  - Git already backs up any selected artifacts the repository deliberately commits.
- **Global root:** `~/.orbit/config.toml` (settings and the `[machine]` identity), `workspaces.json`, `tasks/` (canonical bundles and the `index.sqlite` task-id allocator), `orbit.db`, `frictions/`, and `resources/` whenever it contains operator-authored YAML or `.retired-managed/` recovery copies. The database holds non-derivable audit and run history.
- **Safe to lose or regenerate:** retired `graph/` and `knowledge/graph/`, `state/semantic.db`, `~/.orbit/embed/`, `~/.orbit/state/logs/`, retired `state/scoreboard/` counters.

<a id="preserve-sqlite-consistency"></a>

### Why a live copy is not a backup

All Orbit databases run in WAL mode, so a committed change can sit in `-wal` until SQLite checkpoints it. Copying a live `*.db` is not a safe backup, even with its `-wal` and `-shm` copied too. A checkpoint between the copies can leave committed changes out of the copy, and the copy can still pass `quick_check`.

Both `VACUUM INTO` and `.backup` produce a checkpointed, sidecar-free file. Plain file copies of database files (`cp`, `rsync`, or a backup agent) are safe in only two cases:

- no Orbit process is writing; or
- the copy comes from one atomic filesystem snapshot of the volume that holds `~/.orbit`, taken at a single instant.

Copying `-wal` and `-shm` beside a live database is not enough.

### Name store copies so deployment GC keeps them together

Take a store copy named `~/.orbit/orbit.db.bak-<date>` only from a stopped or atomically snapshotted set. Keep its sidecars as `orbit.db.bak-<date>-wal` and `orbit.db.bak-<date>-shm` beside it.

Deployment GC counts these files as one backup for `--keep`, ordered by the newest modification time in the set, and keeps or removes them together. It still reports each path and its bytes separately. Keep recovery copies outside `~/.orbit` to exclude them from deployment GC.

### Know what task export leaves behind

Task export builds a temporary archive beside the output, finishes compression, and syncs the file before atomically replacing the destination. A failed export preserves an existing backup and removes its temporary file.

Abrupt process termination can leave a `.orbit-task-export-*` temporary file beside the backup. The destination remains unchanged until replacement. On Unix, new archives use private file permissions, and replacing a regular backup preserves its permissions.

<a id="publish-task-snapshots-to-a-dedicated-repository"></a>

### Publish task snapshots to a dedicated repository

Task publication is an explicit, task-only durability channel. It does not replace the global-root and database backup above. Audit events, run history, claims, reservations, configuration, machine identity, and runtime caches are not published.

No task mutation publishes automatically. `orbit workspace init` seeds the weekly `task-publication-<workspace>` routine disabled, and `orbit workspace sync` adds it to existing workspaces disabled.

After reviewing the bound repository, credentials, and attachment policy, opt in by setting `enabled: true` in `.orbit/routines/task_publication.yaml`. It runs Sundays at 04:47 host-local time.

Follow [Publish Orbit tasks to a dedicated repository](./RB-19-task-publication.md) for the complete binding, SSH and HTTPS authentication, attachment policy, status verification, inspection, same-authority recovery, and workspace-identity troubleshooting procedure.

## Restore Orbit

Stop local Orbit workers, MCP servers, and dashboards before restoring. The commands below overwrite the current store database, so retain a copy until verification succeeds.

1. Put the snapshot back and drop stale sidecars from the old incarnation:

   ```sh
   cp /backups/orbit.db ~/.orbit/orbit.db
   rm -f ~/.orbit/orbit.db-wal ~/.orbit/orbit.db-shm
   ```

2. Rebuild derived indexes as needed:

   ```sh
   orbit task reindex
   orbit search reindex      # rebuild lexical task chunks
   orbit doctor --remove-graph # remove retired local/shared graph state, if present
   ```

3. Check health, as [Check Orbit health](./RB-10-health-checks.md) describes:

   ```sh
   orbit doctor
   ```

Task bundles restored by file copy, such as an rsync of `~/.orbit/tasks/`, need `orbit task reindex` afterward.

A copy without its `tasks/index.sqlite` loses the allocator's high-water mark, so Orbit refuses new task ids until it is set again. Follow the [registry-loss procedure](../design/task-migration/1_overview.md#recovering-a-lost-task-registry).

For cross-machine moves, prefer `orbit task export` / `orbit task import --on-conflict=renumber`.

<a id="verification"></a>

## Verify the restore

1. Run `orbit doctor --deep --check database` and confirm that the check reports `ok`. [Check Orbit health](./RB-10-health-checks.md) gives the exit-code semantics.
2. Show or search a known task to confirm that task bundles were reindexed.

<a id="state-inventory"></a>

## Find where Orbit keeps state

Two roots hold Orbit state. **Workspace state** lives in `<repo>/.orbit/`. **User/machine state** lives in `~/.orbit/`, which `--root <dir>` overrides with the highest precedence.

The path layout is defined in `crates/orbit-types/src/workspace/registry.rs` (`WorkspacePaths`) and `crates/orbit-config/src/persistence.rs` (`PersistenceConfig`).

Explicit `--root` and `ORBIT_ROOT` values expand `~` to the process home, including quoted values such as `ORBIT_ROOT='~/.orbit'`. Repeated slashes after `~/` keep that home prefix (`~//data` means `$HOME/data`). Relative roots are anchored to the command's current directory.

Workspace discovery, executable generation participation and update admission, host and plugin commands, registry sweeps, and MCP setup use this same path interpretation.

<a id="workspace-orbit"></a>

### Workspace `.orbit/`

`orbit workspace init` scaffolds `.orbit/resources/` plus `.orbit/state/{audit,job-runs,logs,worktrees}`. It does not create `.orbit/knowledge` or `.orbit/state/diagnostics`; leftover copies from older inits are unused. Empty directories may be `rmdir`'d. Init tolerates both absence and presence. Path fields live on `WorkspacePaths` in `crates/orbit-types/src/workspace/registry.rs`.

| Path | What it is | Authoritative or regenerable |
|---|---|---|
| `config.yaml` | workspace identity (`workspace_id`) | authoritative |
| `config.toml` | optional workspace runtime config (layers over global per key, with security-sensitive exceptions—see [configuration reference](../config/README.md#where-config-lives)) | authoritative |
| `frictions/` | workspace friction tag taxonomy (`tags.yaml`) plus legacy friction import/rollback records | preserve customized taxonomy; keep legacy records until migration evidence is no longer needed |
| `resources/` | workspace overrides for activities/jobs/executors/policies | authoritative |
| `graph/`, `knowledge/graph/` | retired graph state left by older Orbit versions | non-authoritative; remove explicitly with `orbit doctor --remove-graph` |
| `state/layout.version` | plain-text workspace layout version marker | regenerable marker (see [upgrades](./RB-48-version-ledgers-and-migrations.md#understand-the-version-ledgers)) |
| `state/layout.lock` | advisory lock taken during layout upgrades | transient |
| `state/semantic.db` | lexical task index (FTS5 chunks) | regenerable (`orbit search reindex`) |
| `state/scoreboard/` | retired scoreboard counters left by older Orbit versions; nothing reads or writes them | non-authoritative; safe to delete |
| `state/job-runs/` | run-definition snapshots (`jrun-*.job.yaml`); new run history lives in SQLite | retain if old run evidence matters |
| `state/audit/blobs/` | redacted content-addressed blobs referenced by global `v2_audit_events` | preserve with audit history when detailed output matters |
| `state/logs/` | workspace-local worker stdio logs | disposable; retain when needed for operational evidence |
| `state/worktrees/` | linked run worktrees; active or failed runs can retain uncommitted candidates | preserve active worktrees and retained dirty candidates; use [worktree GC](./RB-24-worktree-reclaim.md#dirty-worktrees-of-settled-tasks) only after its terminal-run and candidate-recovery checks |

<a id="global-orbit"></a>

### Global `~/.orbit/`

| Path | What it is | Authoritative or regenerable |
|---|---|---|
| `config.toml` | global runtime config **and** this machine's stable identity in its `[machine]` table (`id`, `name`, `task_prefix`), both created by `orbit init` | authoritative |
| `workspaces.json` | registry of workspaces on this machine (logical workspaces + local checkouts, including declared owner and `owner`/`replica` role) | authoritative |
| `registry-cache.json` | legacy file from the removed fleet-registry path | inert; no live reader or refresher, so remove only after backup if cleanup is desired |
| `orbit.db` (+ `-wal`, `-shm`) | **the** store database: audit, job runs, task reservations, indexes, routine state and the migration ledger. See [the store database](#the-store-database) | **authoritative** for retained live history |
| `tasks/index.sqlite` (+ `-wal`, `-shm`) | global task-ID allocator and registry index, plus a cache of which `task.yaml` files already match the index. See [the task index](#the-task-index) | **authoritative** for the allocator's issued-id high-water mark and workspace bindings |
| `tasks/workspaces/<ws-id>/<task-id>/` | canonical task bundles (survive repo moves) | **authoritative** |
| `frictions/workspaces/<ws-id>/` | published legacy record tree used for one-time import/rollback | legacy evidence after SQLite import |
| `resources/activities/`, `resources/jobs/` | managed defaults plus operator-authored activity/job YAML; hidden manifests retain managed content provenance | mixed: current defaults are regenerable, but untracked YAML and `resources/.retired-managed/` backups are **authoritative until reviewed** |
| other `resources/`, `skills/` | default executor/policy defs and skills; `resources/.orbit-global-defaults.json` records which embedded default set was last reconciled here | regenerable (`orbit init` reseeds) |
| `state/logs/orbit.jsonl`, `state/logs/orbit-agent.jsonl` (+ rotated archives) | Operational and separately budgeted agent relay JSONL feeds | disposable |
| `state/task-publication/` | private Git object/work-tree caches plus pending-push reconciliation records | regenerable after a cleanly recorded success; retain during push-success/local-record recovery |
| `embed/` | retired search downloads | removable after stopping older binaries; see upgrades |
| `bin/` | installed Orbit binary (when installed via `install.sh`), its `orbit.previous` rollback copy, and any older copies a deploy left | reinstallable; keep `orbit.previous` until the upgrade is verified, then `orbit gc deployments` removes older copies past its retention ([upgrades](./RB-47-mirror-and-candidate-deploys.md#reclaim-old-deployments-and-backups)) |
| `deployments/`, `orbit.db.bak*` | build directories and store copies left by deploys | disposable once the deploy is verified; `orbit gc deployments` keeps the newest and anything that built the installed or rollback executable |

### The store database

`orbit.db` holds these tables, among others:

- audit events: `audit_events`, `v2_audit_events`;
- job runs and checkpoints: `job_runs`, `job_run_steps`, retained `job_run_states`, and `job_run_id_allocations`, which keeps archived and deleted run ids reserved;
- task reservations, indexes and routine state; and
- the `schema_meta` migration ledger.

Old host and profile tables may remain from shipped migrations. They are not registry, routing, health, or authorization authority.

### The task index

`tasks/index.sqlite` also holds `task_envelope_stamps`, a cache of which `task.yaml` files already match the index.

- Index rows are regenerable with `orbit task reindex`.
- The next listing re-records the stamps.
- Losing the file needs the [registry-loss procedure](../design/task-migration/1_overview.md#recovering-a-lost-task-registry).

### Policy files

Policy definitions under global or workspace `resources/policies/` may use `.yaml` or `.yml`. Named lookup, listing, and updates use the same file for a given name.

If both variants exist, `.yaml` takes precedence and the `.yml` file remains untouched. When only `.yml` exists, updates keep that extension, so `orbit init` can add shipped default rules without discarding operator rules.

### Task bundles and the layout-v3 upgrade

Task bundles are not projected into workspace `.orbit/` directories. During the layout-v3 upgrade, Orbit removes only checkout task links that match the legacy canonical target shape and leaves ambiguous entries untouched.

Stop all older Orbit processes before installing the upgraded binary, then open each workspace once with the new binary. An older process left running can recreate the retired links until it is restarted.

## Trim old history from the store

Store retention can remove old history from `orbit.db`. `retention.audit_days` and `retention.runs_days` default to 60 and 30 days. They define eligibility but do not delete data by themselves. See [runtime configuration](../config/13-operations.md#configure-store-retention) for the retention settings.

A longer runs window retains more terminal run state than the default. Values below 30, including the `--older-than-days` override, are refused. Reliability > Pipeline echo dedupe and forecast-accuracy per-drain limiter shares still read 30 days of run state. Audit retention can stay at 60.

### Choose a sweep

Cleanup happens only after an operator applies a GC command or enables the daily `store_gc` routine. The seeded routine is disabled by default.

`orbit doctor --check store-retention` warns when the store file exceeds 1 GiB, whether or not the `store-gc` routine is enabled. The routine changes remediation, not the warning. Freed pages stay in the file until `VACUUM`.

| Command | What it prunes |
|---|---|
| `orbit gc audit --confirm` | Old command-audit rows, audit rows and orphaned blobs. See [audit sweep](#audit-sweep). |
| `orbit gc runs --confirm` | Pipeline state, resource history and forecasts. See [runs sweep](#runs-sweep). |
| `orbit gc journal --confirm` | Applied task commit journal rows. See [journal sweep](#journal-sweep). |

<a id="audit-sweep"></a>

### What the audit sweep deletes

`orbit gc audit --confirm` prunes:

- old command-audit rows;
- this workspace's run-audit rows;
- run-audit rows whose workspace id is no longer registered; and
- audit blobs no remaining row or pending write references.

Another registered workspace keeps its own window.

<a id="runs-sweep"></a>

### What the runs sweep deletes

`orbit gc runs --confirm` drops pipeline state for terminal runs past the run window, including those unregistered ids, while keeping their run and step rows. It also prunes:

- the per-minute run and host resource history (`run_resource_minutes`, `host_resource_minutes`) older than 30 days; and
- the admission forecasts checked against that history (`admission_forecasts`) older than 30 days.

Rows kept at any age by count are exempt:

- the newest 200 deliveries per workspace, work class and complexity;
- the newest 10,000 forecasts; and
- host minutes from the oldest kept forecast onward.

The same pass prunes stored backlog forecasts (`backlog_forecasts`, not `admission_forecasts`) older than a fixed 90 days, whatever `retention.runs_days` is. Two groups of rows stay:

- each workspace's newest 60 rows, kept at any age; and
- its newest 60 rows per model version (9 and later) at least 90 days old, the mature samples calibration scores.

The backlog sweep covers this workspace and unregistered ids, so the `store_gc` routine deletes them too.

<a id="journal-sweep"></a>

### What the journal sweep deletes

`orbit gc journal --confirm` deletes applied rows of the task commit journal (`task_commit_journal`) older than 14 days, for this workspace and unregistered ids.

Recovery replays only prepared and committed rows, so those, aborted rows and each task's newest applied row stay. The journal grows fastest, at about 600 rows of about 80 KB a day, which is why its window is shorter than the others. The daily `store_gc` routine applies this sweep with its fixed 14-day window when enabled.

### What each setting costs

- `retention.audit_days`: Health > Events, Incidents, Denials, `orbit audit` and the diagnostics friction view lose raw history older than the cutoff. There are no rollups for those views.
  - Lock contention keeps durable requester/path/time denial facts alongside reservation history.
  - Upgrade backfills the denials still present. Audit history deleted before the upgrade cannot be recovered.
- `retention.runs_days`: archived runs lose raw pipeline checkpoints. Run rows, steps, summaries and commit outcomes stay.
  - implement_one duration with outcome=succeeded still includes committed candidates and excludes runs that did not commit.
  - Upgrade backfills outcomes from existing state before pruning. Already-pruned state cannot supply an unknown outcome.
  - Resource minutes and admission forecasts older than 30 days are pruned except rows kept at any age by count, so older raw samples outside those counts disappear.
  - Auto-concurrency profiles and forecast accuracy keep working on the rows the counts keep.
- The fixed 14-day journal window: older applied transition diagnostics disappear, while published task history and recovery inputs stay.

Across these settings, Cost, the task-store Codebase rankings and friction stats keep working. These read retained invocation, task, reservation and friction records rather than the deleted audit payloads or checkpoints.

<a id="private-sqlite-permissions"></a>

## Fix a refused SQLite permission repair

If Orbit reports that safe SQLite permission repair is unavailable, restrict the files yourself:

1. Stop every process using the database.
2. Offline, restrict the main file and each existing WAL/SHM sidecar to owner-only access: `chmod 600` for writable state, or retain `chmod 400` for a read-only publication.
3. Do not create missing sidecars.
4. Restart only after checking the actual file set. Do not substitute an ordinary-descriptor fallback while clients run.

An operator's pre-upgrade permission preflight runs separately from SQLite. After quiescence, pin each known regular file without following symlinks, verify the opened inode with `fstat`, and change its mode through that handle. This is not an in-library fallback or permission to inspect arbitrary paths from a SQLite connection process.

### Why Orbit refuses

SQLite observation reads the main-file header through SQLite's own VFS handle before starting a schema query. It never opens an ordinary extra database descriptor for this inspection. Published WAL/SHM sets remain live. Incomplete sidecars still refuse or yield the explicitly warned main-file-only observation described by the storage API.

Already-private `0600` writable files and `0400` read-only publications need no online permission change. New databases are published privately only after their staging data descriptor is closed, including when another constructor wins the publication race.

Repairing an existing permissive SQLite database or sidecar now requires a safe pinned path-only mechanism. Linux x86-64 uses `O_PATH` plus `fchmodat2(AT_EMPTY_PATH)`.

Kernels without that operation, and other Unix platforms and architectures, including macOS and Linux ARM64, refuse the repair before mutation. This is an intentional breaking change from automatic ordinary-descriptor repair. It does not change generic lock-file permission repair.

| Platform | Already-private `0600` / `0400` | Existing permissive SQLite file |
|---|---|---|
| Linux x86-64 | Available | Pinned online repair when `fchmodat2` is supported; otherwise explicit offline-repair refusal |
| Other Unix, including macOS and Linux ARM64 | Available | Explicit offline-repair refusal before mutation |
| Non-Unix | Existing platform policy | No new Unix-mode repair policy |

## Recover a missing or corrupt checkout identity

Do not hand-create `.orbit/config.yaml` or edit `workspaces.json`. First preserve any incident evidence outside the checkout when an investigation requires an operator-owned copy. Then, from the registered checkout root, rerun the original initializer arguments with `--force`, including the registered `--name`:

```bash
orbit workspace init --name <registered-name> --force
```

Recovery is accepted only when the global registry unambiguously matches both that logical workspace and the current checkout's repository and data-root paths. A missing or malformed identity is restored atomically from that binding.

Malformed bytes (including a zero-byte file) are first archived beneath `.orbit/state/recovery/workspace-identity/config.yaml.<timestamp>.corrupt`. A missing file has no bytes to archive.

A parseable identity naming another workspace is still refused, even with `--force`. Valid identity, parent-workspace identity, and unrelated registry records are not recovery inputs and are not rewritten. [ORB-11376]

## Bind a first source remote after registration

If a workspace was registered before its checkout had a Git `origin`, set a portable origin on the declared owner's checkout, then reconcile that existing registration:

```sh
git remote add origin git@github.com:example/source.git
orbit workspace init --name example --force
orbit workspace source-remote show --json
```

Use the existing registered workspace name with `--name`. This records only a missing source identity. It preserves the workspace ID, owner, task partition, and publication bindings while refreshing the usual initialization defaults.

- Repeating the command preserves the source identity, including the task-store fingerprint recorded when publication was bound.
- Equivalent portable URL spellings also keep the registered URL, so publication fingerprints remain unchanged.
- An absent origin leaves the registered identity intact.
- First binding refuses credentials, invalid or local remotes, replica checkouts, and a different declared owner before initialization writes.
- `workspace sync` does not bind a missing source identity.

### When the origin already matches

When the detected origin exactly matches the registered remote, reconciliation preserves it without applying first-binding portability or owner checks. This includes registrations that already contain a local path, `file://` URL, or credentials. `--force` can still refresh initialization defaults and recover a missing or malformed checkout identity.

This compatibility does not make those remotes valid for publication or permit a source-identity change.

If no source identity is registered, a refused first binding stops initialization before identity recovery or other initialization writes. Use a portable origin and the declared owner's checkout before retrying.

### When the origin names a different repository

An already registered source identity cannot be changed through `workspace init --force`. If the checkout's origin names a different repository, use the explicit audited rebind workflow in [Rebind the source remote after a repository move](#rebind-the-source-remote-after-a-repository-move). No workspace removal is needed for first binding or a repository move.

## Move a local checkout directory

Before moving a registered checkout, do all of these:

- stop the workspace's runs;
- settle execution and pulled claims;
- release workspace claims and path reservations; and
- remove retained Orbit-managed worktrees.

Then move the entire repository, including `.git` and `.orbit`, and rebind this host from any directory. The host store `~/.orbit/orbit.db` (or `orbit.db` under the selected `--root`) must already exist.

`orbit init` and `orbit workspace init` both create the host store. If it was removed or initialized by an older Orbit version, run a runtime command such as `orbit tool run orbit.task.list --input '{}'` from a registered checkout before moving it. If the store is absent, both apply and `--dry-run` refuse with `workspace_rebind_host_store_required`, name the missing store, and write nothing.

If the checkout is already moved, temporarily move it back to its registered path, run the runtime command, then move and rebind again:

```bash
mv /old/checkout /new/checkout
orbit --workspace <registered-name-or-id> workspace rebind --path /new/checkout --dry-run --json
orbit --workspace <registered-name-or-id> workspace rebind --path /new/checkout --json
cd /new/checkout
orbit workspace show --json
orbit tool run orbit.task.list --input '{}'
```

### What the rebind checks and changes

The command supports owner and replica checkouts, retaining their role and owner. It validates the primary Git root, the registered origin (equivalent SSH and HTTPS URLs are accepted), and the existing `.orbit/config.yaml` task-store identity.

It refuses targets claimed by another workspace and leaves the registry unchanged on validation failures. It never moves files or changes the source remote. External Orbit data roots are refused, because this workflow moves a checkout-local `.orbit`.

Keep the host store outside the moved directory: task partitions coordinated with it retain its absolute journal path. Moving that journal too is refused. Checkout rebind does not rewrite task-store coordination metadata.

Only this host's checkout paths and the corresponding task-registry checkout projection change. Logical workspace records, task bundles, publication settings, and other hosts stay as they were. Both catalog paths are saved together under the registry lock.

### If the rebind is interrupted

A durable rebind decision precedes the catalog, task checkout, and audit writes. If interrupted, runtime opens refuse until the same rebind command finishes recovery.

Finish recovery before issuing another rebind. A dry run performs validation without writing the decision or either registry. Completed decisions are retained under the selected host root's `workspace-rebinds/` directory, and successful rebinds appear in `orbit audit list --json`.

## Rebind the source remote after a repository move

Use the source-remote command when a Git repository moves to a different owner, name, or host but remains the same logical Orbit workspace. Do not rerun `workspace init`, edit `workspaces.json`, or perform a broad URL replacement.

The supported operation changes only the logical workspace's registered `git_remote` and task-registry source pairing. Workspace ID, owner identity, task bundles, checkout roles, and checkout/path registrations remain unchanged.

Run the commands from the owner's registered checkout or select its absolute checkout path with `--workspace`. A typed name or ID is refused if it also matches another registered workspace.

Inspect the current registration and save the old URL for rollback:

```sh
ORBIT_WORKSPACE=ws_example
NEW_SOURCE_REMOTE=git@github.com:new-owner/new-repository.git

orbit --workspace "$ORBIT_WORKSPACE" workspace show --format json
orbit --workspace "$ORBIT_WORKSPACE" workspace source-remote show --json
orbit --workspace "$ORBIT_WORKSPACE" workspace publication show --json
```

Only the declared owner machine can rebind the source remote. Replica checkouts fail closed. The new value must be a portable Git URL without embedded credentials. Local paths and checkout-local aliases such as `origin` are refused.

First preview the exact old and new repository identities without writing:

```sh
orbit --workspace "$ORBIT_WORKSPACE" workspace source-remote rebind \
  --remote "$NEW_SOURCE_REMOTE" --dry-run --json
```

An existing task-publication binding prevents the write, because its stored source fingerprint is part of that local binding. Orbit does not rewrite publication lineage or old snapshots as part of a source move.

Record the complete `workspace publication show --json` output, then remove the binding explicitly before retrying:

```sh
orbit --workspace "$ORBIT_WORKSPACE" workspace publication remove --confirm --json
orbit --workspace "$ORBIT_WORKSPACE" workspace source-remote rebind \
  --remote "$NEW_SOURCE_REMOTE" --json
```

After the repository provider transfer succeeds, update the checkout's Git `origin` separately, because Orbit does not mutate `.git/config`. Verify both identities and normal workspace resolution:

```sh
git remote set-url origin "$NEW_SOURCE_REMOTE"
git remote get-url origin
orbit --workspace "$ORBIT_WORKSPACE" workspace source-remote show --json
orbit --workspace "$ORBIT_WORKSPACE" workspace show --format json
orbit --workspace "$ORBIT_WORKSPACE" task list --limit 1 --format json
```

### Restore publication after a source move

If publication was previously configured, restore it after the source rebind and Git-origin update. Review the dedicated publication remote captured before removal, choose a new publication ID and confirm the publication branch is absent from that repository, then bind:

```sh
orbit --workspace "$ORBIT_WORKSPACE" workspace publication bind \
  --remote "<reviewed-publication-remote>" \
  --publication-id "<new-publication-id>" \
  --branch "<unused-publication-branch>" --json
orbit --workspace "$ORBIT_WORKSPACE" workspace publication show --json
```

`bind` creates the missing binding. `publication rebind` requires an existing binding and replaces its lineage.

This creates a fresh local binding and clears local last-success metadata. It does not move, rewrite, or delete snapshots in the publication repository. Follow the publication runbook's verification procedure before the next publish.

### Finish a transfer done with an older Orbit version

Pairing comparison normalizes existing raw URLs: SSH and HTTPS URLs for the same host, owner and repository are equivalent. A different owner or repository still requires this explicit source rebind.

To finish a transfer performed with an older Orbit version, repeat the rebind using the currently registered URL. It repairs a stale task pairing even when the source reports `unchanged`.

The workspace registration is saved before the task pairing, so repeat the command if the pairing write fails or the process is interrupted. A dry run changes neither registration nor pairing.

### Roll back a source rebind

To roll back, run the same source-remote command with the saved old URL, then restore the checkout's `origin`. If a publication binding was already recreated, remove it explicitly first. Source rebinding never changes that binding automatically.

Recreate the old binding from the captured settings only after the old source identity is restored.

<a id="retired-graph-state-and-task-selectors"></a>

## Remove retired graph state

The "Retire and delete Orbit's code-graph subsystem" decision ([ORB-10491]) retired graph as an Orbit capability. Task `symbol:<path>#<symbol>:<kind>` context selectors now use only `<path>` as a canonical workspace-contained file anchor. The symbol and kind are opaque descriptive metadata. No health, task, or dashboard path probes graph state or resolves symbols through it.

Older worktrees may still contain worktree-local `.orbit/graph`, while the shared workspace may contain `.orbit/knowledge/graph`. `orbit doctor --remove-graph` removes exactly those two locations when each is reached without an intermediate symlink, and is safe to repeat.

An intermediate symlink is reported and left unfollowed, so a directory outside the resolved root is not deleted. A symlink at the final `graph` component is unlinked without being followed. Ordinary `orbit doctor` is read-only with respect to both.

<a id="per-user-orbit-state"></a>

## Keep `.orbit/` out of Git

`orbit workspace init` manages a `.gitignore` block that ignores the whole of `.orbit/` as per-user checkout state. There are no `!` re-includes. Seeded defaults for routines, auto-tasks, and resources come from the binary via `init` / `workspace sync`, not from git. Task publication is the mechanism for sharing task records across owners.

```gitignore
# Orbit per-user state — not a repository artifact.
.orbit/
```

The block is written even when `--root` keeps Orbit's data directory outside the checkout, because delivery worktrees are still created under `<checkout>/.orbit/state/worktrees/`. Unignored, each one is an untracked nested checkout and the run's primary-checkout snapshot fails. `orbit workspace sync` adds the block to a checkout that lacks it.

If git still tracks files under `.orbit/` from an older block, `orbit doctor` reports them. Sync rewrites the ignore block but does not run git. Untrack once with `git rm -r --cached .orbit`.

### What init writes into the checkout

`orbit workspace init` updates `.gitignore` and writes definition files under `.orbit/`. Those files are ignored, so they do not dirty the checkout. Orbit intentionally does not auto-commit, stash, or discard operator modifications.

With `--mcp`, it also writes the detected clients' repo-local MCP configuration files (for example `.mcp.json` and `.claude/settings.json`). The init report lists every checkout file it wrote. Review and commit the listed files before the first local ship.

### What local delivery refuses

Local delivery refuses tracked modifications and unresolved merge conflicts in the base checkout at setup and before landing. Untracked files, including ignored files, may remain when they do not overlap the incoming changes from the owner branch to the candidate.

The merge-time check names only conflicting paths, including file/directory collisions. Files created during the run are checked again before each merge, and Git's overwrite refusal remains a backstop. PR delivery uses a separate worktree and does not impose that local landing check.

## Notes on registry and managed resources

### Registry compatibility residue

The immutable Store migration ledger can leave `hosts`, `host_aliases`, `workspace_ownership`, `host_workspace_presence`, `workspace_execution_profiles`, and `hub_registry_metadata` tables in `orbit.db`. Current `orbit-registry` has no SQLite dependency and no production path reads or writes those tables. They are not runtime authority for identity, workspace routing, health, crew discovery, or authorization.

### Live registry refresh (ORB-10294)

A running `orbit web serve` no longer needs a restart to pick up `workspaces.json` changes. Request handlers `stat` the registry file and reload it only when mtime or length has changed.

A native `orbit workspace init` / `remove`, or a re-pointed checkout binding, becomes visible through `/api/workspaces` and routable through the workspace-scoped API on the next request after that write. A removed workspace's cached runtime is evicted without disturbing the others.

Unchanged requests do not re-read or re-validate the file and do not serialize on the refresh lock. The server samples the registry fingerprint before each load. If a native write lands during startup or refresh, the next request reloads the newer file.

**Operator recovery semantics:**

- A checkout path that disappears after a registry write that `orbit web` reloads is reported `invalid` (inactive) rather than deleted. Restoring the path changes its checkout fingerprint, so the next request can re-activate it. Re-pointing a binding requires rewriting `workspaces.json`.
- A malformed or half-written `workspaces.json` (for example an editor mid-save) never replaces the last good in-memory set. The server keeps serving the previous workspaces and logs a credential-safe diagnostic (the registry path plus the parse error, never the file contents) until the file parses again.
- A malformed registry present *at server startup* is still fatal. Fix the file before launching.
- If an identified machine reports a missing checkout role, stop local Orbit workers, MCP servers, and dashboards and keep a copy of the current registry. Restore a known-good `workspaces.json` from the same machine with the checkout's declared role and current bindings, then run `orbit workspace show` from the checkout to verify it.

See [remote-access design §2.1](../design/remote-access/2_design.md) and [Registry snapshots are authoritative; runtimes are cached](../design/remote-access/4_decisions.md#registry-snapshots-are-authoritative-runtimes-are-cached).

### Managed activity and job refresh (ORB-10684)

This follows [Track bundled activity and job ownership by content digest before retirement](../design/activity-job/4_decisions.md#track-bundled-activity-and-job-ownership-by-content-digest-before-retirement). `orbit init` records the digest it wrote for each bundled activity and job in the resource directory's `.orbit-managed-assets.json`.

A later refresh deletes a retired file only when it still matches that digest. Locally modified retired files move to `resources/.retired-managed/{activities,jobs}/`, outside active catalogs. Back up and review those files as operator data.

On a legacy root with no manifest, non-matching YAML stays in place and init names it in a warning. Move or delete only the named stale file after confirming it came from an older release, then rerun `orbit init` and the affected list command.

A runtime open reconciles the managed catalogs only when the root does not already carry the running binary's `resources/.orbit-global-defaults.json` stamp: a fresh root, an upgrade, or a different Orbit build. Restoring a managed file removed or corrupted by hand is therefore an explicit `orbit init` / `orbit workspace sync` step rather than a side effect of the next command.

## Terms

- **Store database:** `~/.orbit/orbit.db`, which holds audit and run history.
- **WAL:** SQLite's write-ahead log. A committed change can sit in the `-wal` file until a checkpoint moves it into the main file.
- **Owner and replica:** the declared owner checkout of a workspace is the one that may publish and rebind. A replica checkout fails closed for those.
- **Task bundle:** a task's canonical directory under `~/.orbit/tasks/workspaces/`.
- **Task publication:** copying task snapshots to a dedicated Git repository. See [RB-19](./RB-19-task-publication.md).

## Related references

[Recover a corrupted database](./RB-06-database-recovery.md) · [Upgrade Orbit safely](./RB-20-upgrades.md).

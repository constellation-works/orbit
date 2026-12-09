---
id: RB-17-state-and-backup
type: runbook
summary: Locate Orbit state and perform WAL-safe backups, explicit task publication, restores, and task migrations.
tags: [operations, backup, restore, state, sqlite, task-publication]
paths: ["crates/orbit-cli/src/command/workspace/source_remote.rs", "crates/orbit-common/src/types/workspace.rs", "crates/orbit-config/src/**", "crates/orbit-registry/**", "crates/orbit-store/**", "crates/orbit-web/src/state/**"]
related_features: [orbit-core, remote-access, task-publication]
related_artifacts: [ORB-10014, ORB-10294, ORB-10473, ORB-11077, ORB-11376, ORB-11426]
last_validated: 2026-10-19
---

# Inventory and Protect Orbit State

Use this runbook to determine what Orbit state is authoritative, choose what to back up,
restore a store database, or move task bundles between machines.

SQLite observation reads the main-file header through SQLite's own VFS handle before
starting a schema query. It never opens an ordinary extra database descriptor for this
inspection. Published WAL/SHM sets remain live; incomplete sidecars still refuse or yield
the explicitly warned main-file-only observation described by the storage API.

## Private SQLite permissions

Already-private `0600` writable files and `0400` read-only publications need no online
permission change. New databases are published privately only after their staging data
descriptor is closed, including when another constructor wins the publication race.

Repairing an existing permissive SQLite database or sidecar now requires a safe pinned
path-only mechanism. Linux x86-64 uses `O_PATH` plus `fchmodat2(AT_EMPTY_PATH)`; kernels
without that operation and other Unix platforms/architectures, including macOS and
Linux ARM64, refuse the repair before
mutation. This is an intentional breaking change from automatic ordinary-descriptor
repair. It does not change generic lock-file permission repair.

| Platform | Already-private `0600` / `0400` | Existing permissive SQLite file |
|---|---|---|
| Linux x86-64 | Available | Pinned online repair when `fchmodat2` is supported; otherwise explicit offline-repair refusal |
| Other Unix, including macOS and Linux ARM64 | Available | Explicit offline-repair refusal before mutation |
| Non-Unix | Existing platform policy | No new Unix-mode repair policy |

If Orbit reports that safe SQLite permission repair is unavailable, stop every process
using the database first. Then, offline, restrict the main file and each existing WAL/SHM
sidecar to owner-only access (`chmod 600` for writable state, or retain `chmod 400` for a
read-only publication). Do not create missing sidecars. Restart only after checking the
actual file set; do not substitute an ordinary-descriptor fallback while clients run.
An operator's pre-upgrade permission preflight runs separately from SQLite: after
quiescence, pin each known regular file without following symlinks, verify the opened
inode with `fstat`, and change its mode through that handle. This is not an in-library
fallback or permission to inspect arbitrary paths from a SQLite connection process.

## State inventory

Two roots hold Orbit state. **Workspace state** lives in `<repo>/.orbit/`;
**user/machine state** lives in `~/.orbit/` (override with `--root <dir>`, highest
precedence). Path layout is defined in
`crates/orbit-types/src/workspace/registry.rs` (`WorkspacePaths`) and
`crates/orbit-config/src/persistence.rs` (`PersistenceConfig`).

Explicit `--root` and `ORBIT_ROOT` values expand `~` to the process home,
including quoted values such as `ORBIT_ROOT='~/.orbit'`. Repeated slashes after
`~/` keep that home prefix (`~//data` means `$HOME/data`). Relative roots are
anchored to the command's current directory. Workspace discovery, executable
generation participation and update admission, host and plugin commands,
registry sweeps, and MCP setup use this same path interpretation.

### Workspace `.orbit/`

`orbit workspace init` scaffolds `.orbit/resources/` plus
`.orbit/state/{audit,job-runs,logs,worktrees}`. It does not create
`.orbit/knowledge` or `.orbit/state/diagnostics`; leftover copies from
older inits are unused. Empty directories may be `rmdir`'d. Init tolerates
both absence and presence. Path fields live on `WorkspacePaths` in
`crates/orbit-types/src/workspace/registry.rs`.

| Path | What it is | Authoritative or regenerable |
|---|---|---|
| `config.yaml` | workspace identity (`workspace_id`) | authoritative |
| `config.toml` | optional workspace runtime config (layers over global per key, with security-sensitive exceptions—see [configuration reference](../config/README.md#where-config-lives)) | authoritative |
| `frictions/` | workspace friction tag taxonomy (`tags.yaml`) plus legacy friction import/rollback records | preserve customized taxonomy; keep legacy records until migration evidence is no longer needed |
| `resources/` | workspace overrides for activities/jobs/executors/policies | authoritative |
| `graph/`, `knowledge/graph/` | retired graph state left by older Orbit versions | non-authoritative; remove explicitly with `orbit doctor --remove-graph` |
| `state/layout.version` | plain-text workspace layout version marker | regenerable marker (see [upgrades](./RB-20-upgrades.md)) |
| `state/layout.lock` | advisory lock taken during layout upgrades | transient |
| `state/semantic.db` | lexical task index (FTS5 chunks) | regenerable (`orbit search reindex`) |
| `state/scoreboard/` | retired scoreboard counters left by older Orbit versions; nothing reads or writes them | non-authoritative; safe to delete |
| `state/job-runs/` | run-definition snapshots (`jrun-*.job.yaml`); new run history lives in SQLite | retain if old run evidence matters |
| `state/audit/blobs/` | redacted content-addressed blobs referenced by global `v2_audit_events` | preserve with audit history when detailed output matters |
| `state/logs/` | workspace-local worker stdio logs | disposable; retain when needed for operational evidence |
| `state/worktrees/` | linked run worktrees; active or failed runs can retain uncommitted candidates | preserve active worktrees and retained dirty candidates; use [worktree GC](./RB-24-worktree-reclaim.md#dirty-worktrees-of-settled-tasks) only after its terminal-run and candidate-recovery checks |

### Global `~/.orbit/`

| Path | What it is | Authoritative or regenerable |
|---|---|---|
| `config.toml` | global runtime config **and** this machine's stable identity in its `[machine]` table (`id`, `name`, `task_prefix`), both created by `orbit init` | authoritative |
| `workspaces.json` | registry of workspaces on this machine (logical workspaces + local checkouts, including declared owner and `owner`/`replica` role) | authoritative |
| `registry-cache.json` | legacy file from the removed fleet-registry path | inert; no live reader or refresher, so remove only after backup if cleanup is desired |
| `orbit.db` (+ `-wal`, `-shm`) | **the** store DB for audit events (`audit_events`, `v2_audit_events`), job runs + checkpoints (`job_runs`, `job_run_steps`, retained `job_run_states`, and `job_run_id_allocations`, which keeps archived and deleted run ids reserved), task reservations, indexes, routine state, and the `schema_meta` migration ledger | **authoritative** for retained live history; old host/profile tables may remain from shipped migrations but are not registry, routing, health, or authorization authority |
| `tasks/index.sqlite` (+ `-wal`, `-shm`) | global task-ID allocator + registry index, plus `task_envelope_stamps`, a cache of which `task.yaml` files already match the index | **authoritative** for the allocator's issued-id high-water mark and workspace bindings; index rows are regenerable (`orbit task reindex`) and stamps are re-recorded by the next listing. Losing it needs the [registry-loss procedure](../design/task-migration/1_overview.md#recovering-a-lost-task-registry) |
| `tasks/workspaces/<ws-id>/<task-id>/` | canonical task bundles (survive repo moves) | **authoritative** |
| `frictions/workspaces/<ws-id>/` | published legacy record tree used for one-time import/rollback | legacy evidence after SQLite import |
| `resources/activities/`, `resources/jobs/` | managed defaults plus operator-authored activity/job YAML; hidden manifests retain managed content provenance | mixed: current defaults are regenerable, but untracked YAML and `resources/.retired-managed/` backups are **authoritative until reviewed** |
| other `resources/`, `skills/` | default executor/policy defs and skills; `resources/.orbit-global-defaults.json` records which embedded default set was last reconciled here | regenerable (`orbit init` reseeds) |
| `state/logs/orbit.jsonl`, `state/logs/orbit-agent.jsonl` (+ rotated archives) | Operational and separately budgeted agent relay JSONL feeds | disposable |
| `state/task-publication/` | private Git object/work-tree caches plus pending-push reconciliation records | regenerable after a cleanly recorded success; retain during push-success/local-record recovery |
| `embed/` | retired search downloads | removable after stopping older binaries; see upgrades |
| `bin/` | installed Orbit binary (when installed via `install.sh`), its `orbit.previous` rollback copy, and any older copies a deploy left | reinstallable; keep `orbit.previous` until the upgrade is verified, then `orbit gc deployments` removes older copies past its retention ([upgrades](./RB-20-upgrades.md#reclaim-old-deployments-and-backups)) |
| `deployments/`, `orbit.db.bak*` | build directories and store copies left by deploys | disposable once the deploy is verified; `orbit gc deployments` keeps the newest and anything that built the installed or rollback executable |

Store retention can remove old history from this database. `retention.audit_days` and
`retention.runs_days` default to 60 and 30 days respectively; they define eligibility but do not delete data
by themselves. A longer runs window retains more terminal
run state than the default. Values below 30, including the `--older-than-days` override,
are refused: Reliability > Pipeline echo dedupe and forecast-accuracy per-drain limiter
shares still read 30 days of run state. Audit retention can stay at 60.
`orbit gc audit --confirm` prunes old
command-audit rows, this workspace's run-audit rows, run-audit rows whose workspace id is
no longer registered, and audit blobs no remaining row or pending write references.
Another registered workspace keeps its own window. `orbit gc runs --confirm` drops pipeline
state for terminal runs past the run window, including those unregistered ids, while
keeping their run and step rows, and prunes the per-minute run and host resource history
(`run_resource_minutes`, `host_resource_minutes`) and the admission forecasts checked
against it (`admission_forecasts`) older than 30 days, except rows kept at any age by
count: the newest 200 deliveries per
workspace, work class and complexity, the newest 10,000 forecasts, and host minutes
from the oldest kept forecast onward. The same pass prunes stored backlog forecasts
(`backlog_forecasts`, not `admission_forecasts`) older than a fixed 90 days, whatever
`retention.runs_days` is, except each workspace's newest 60 rows, kept at any age, and its newest 60 rows per
model version (9 and later) at least 90 days old, the mature samples calibration scores; it
covers this workspace and unregistered ids, so the `store_gc` routine deletes them too.
`orbit gc journal --confirm` deletes
applied rows of the task commit journal (`task_commit_journal`) older than
14 days, for this workspace and unregistered ids. Recovery
replays only prepared and committed rows, so those, aborted rows and each task's newest
applied row stay. The journal grows fastest, at about 600 rows of about 80 KB a day, which
is why its window is shorter than the others; the daily `store_gc` routine applies this
sweep with its fixed 14-day window when enabled. The seeded `store_gc` routine is
disabled by default,
so cleanup happens only after an operator applies a GC command or enables that routine.
`orbit doctor` warns when the store file exceeds 1 GiB and that routine is not
enabled. Freed pages stay in the file until `VACUUM`.
See [runtime configuration](../config/13-operations.md#housekeeping) for the retention settings.

The cost of each retention setting:

- `retention.audit_days`: Health > Events, Incidents, Denials, `orbit audit` and the
  diagnostics friction view lose raw history older than the cutoff. There are no
  rollups for those views. Lock contention keeps durable requester/path/time denial
  facts alongside reservation history. Upgrade backfills the denials still present;
  audit history deleted before the upgrade cannot be recovered.
- `retention.runs_days`: archived runs lose raw pipeline checkpoints. Run rows, steps,
  summaries and commit outcomes stay, so implement_one duration with outcome=succeeded
  still includes committed candidates and excludes runs that did not commit. Upgrade
  backfills outcomes from existing state before pruning. Already-pruned state cannot
  supply an unknown outcome. Resource minutes and admission forecasts older than 30
  days are pruned except rows kept at any age by count, so older raw samples outside
  those counts disappear; auto-concurrency profiles and forecast accuracy keep working
  on the rows the counts keep.
- The fixed 14-day journal window: older applied transition diagnostics disappear,
  while published task history and recovery inputs stay.

Across these settings, Cost, the task-store Codebase rankings and
friction stats keep working. These read retained invocation, task, reservation and
friction records rather than the deleted audit payloads or checkpoints.

Policy definitions under global or workspace `resources/policies/` may use
`.yaml` or `.yml`. Named lookup, listing, and updates use the same file for a
given name. If both variants exist, `.yaml` takes precedence; the `.yml` file
remains untouched. When only `.yml` exists, updates keep that extension, so
`orbit init` can add shipped default rules without discarding operator rules.

Task bundles are not projected into workspace `.orbit/` directories. During
the layout-v3 upgrade, Orbit removes only checkout task links that match the
legacy canonical target shape and leaves ambiguous entries untouched. Stop all
older Orbit processes before installing the upgraded binary, then open each
workspace once with the new binary. An older process left running can recreate
the retired links until it is restarted.

> **Registry compatibility residue.** The immutable Store migration ledger can leave
> `hosts`, `host_aliases`, `workspace_ownership`, `host_workspace_presence`,
> `workspace_execution_profiles`, and `hub_registry_metadata` tables in `orbit.db`.
> Current `orbit-registry` has no SQLite dependency and no production path reads or writes
> those tables. They are not runtime authority for identity, workspace routing, health,
> crew discovery, or authorization.

> **Live registry refresh (ORB-10294).** A running `orbit web serve` no longer needs a
> restart to pick up `workspaces.json` changes. Request handlers `stat` the registry file
> and reload it only when mtime or length has changed, so a native `orbit workspace init` /
> `remove` — or a re-pointed checkout binding — becomes visible through `/api/workspaces`
> and routable through the workspace-scoped API on the next request after that write; a
> removed workspace's cached runtime is evicted without disturbing the others. Unchanged
> requests do not re-read or re-validate the file and do not serialize on the refresh
> lock. The server samples the registry fingerprint before each load; if a native
> write lands during startup or refresh, the next request reloads the newer file.
> **Operator recovery semantics:** a checkout path that disappears after a registry
> write that `orbit web` reloads is reported `invalid` (inactive) rather than deleted —
> restoring the path changes its checkout fingerprint, so the next request can
> re-activate it; re-pointing a binding requires rewriting `workspaces.json`.
> A malformed or half-written `workspaces.json` (e.g. an editor mid-save) never
> replaces the last good in-memory set:
> the server keeps serving the previous workspaces and logs a credential-safe diagnostic
> (the registry path plus the parse error, never the file contents) until the file parses
> again. A malformed registry present *at server startup* is still fatal — fix the file
> before launching. See [remote-access design §2.1](../design/remote-access/2_design.md) and
> [Registry snapshots are authoritative; runtimes are cached](../design/remote-access/4_decisions.md#registry-snapshots-are-authoritative-runtimes-are-cached).

> **Managed activity/job refresh (ORB-10684 / [Track bundled activity and job ownership by content digest before retirement](../design/activity-job/4_decisions.md#track-bundled-activity-and-job-ownership-by-content-digest-before-retirement)).** `orbit init` records
> the digest it wrote for each bundled activity and job in the resource
> directory's `.orbit-managed-assets.json`. A later refresh deletes a retired
> file only when it still matches that digest. Locally modified retired files
> move to `resources/.retired-managed/{activities,jobs}/`, outside active
> catalogs; back up and review those files as operator data. On a legacy root
> with no manifest, non-matching YAML stays in place and init names it in a
> warning. Move or delete only the named stale file after confirming it came
> from an older release, then rerun `orbit init` and the affected list command.
> A runtime open reconciles the managed catalogs only when the root does not
> already carry the running binary's `resources/.orbit-global-defaults.json` stamp — a
> fresh root, an upgrade, or a different Orbit build. Restoring a managed file
> removed or corrupted by hand is therefore an explicit `orbit init` /
> `orbit workspace sync` step rather than a side effect of the next command.

### Retired graph state and task selectors

The "Retire and delete Orbit's code-graph subsystem" decision ([ORB-10491]) retired graph as an Orbit capability. Task `symbol:<path>#<symbol>:<kind>` context
selectors now use only `<path>` as a canonical workspace-contained file anchor; the symbol and
kind are opaque descriptive metadata. No health, task, or dashboard path probes graph state or
resolves symbols through it.

Older worktrees may still contain worktree-local `.orbit/graph`, while the shared workspace may
contain `.orbit/knowledge/graph`. `orbit doctor --remove-graph` removes exactly those two
locations when each is reached without an intermediate symlink, and is safe to repeat. An
intermediate symlink is reported and left unfollowed, so a directory outside the resolved root
is not deleted. A symlink at the final `graph` component is unlinked without being followed.
Ordinary `orbit doctor` is read-only with respect to both.

### Per-user `.orbit/` state

`orbit workspace init` manages a `.gitignore` block that ignores the whole of
`.orbit/` as per-user checkout state. There are no `!` re-includes. Seeded
defaults for routines, auto-tasks, and resources come from the binary via
`init` / `workspace sync`, not from git. Task publication is the mechanism for
sharing task records across owners.

```gitignore
# Orbit per-user state — not a repository artifact.
.orbit/
```

The block is written even when `--root` keeps Orbit's data directory outside
the checkout, because delivery worktrees are still created under
`<checkout>/.orbit/state/worktrees/`. Unignored, each one is an untracked nested
checkout and the run's primary-checkout snapshot fails. `orbit workspace sync`
adds the block to a checkout that lacks it.

If git still tracks files under `.orbit/` from an older block, `orbit doctor`
reports them. Sync rewrites the ignore block but does not run git; untrack once
with `git rm -r --cached .orbit`.

`orbit workspace init` updates `.gitignore` and writes definition files under
`.orbit/`. Those files are ignored, so they do not dirty the checkout. Orbit
intentionally does not auto-commit, stash, or discard operator modifications.
With `--mcp`, it also writes the detected clients' repo-local MCP configuration
files (for example `.mcp.json` and `.claude/settings.json`). The init report
lists every checkout file it wrote. Review and commit the listed files before
the first local ship. Local delivery refuses tracked modifications and unresolved
merge conflicts in the base checkout at setup and before landing. Untracked
files, including ignored files, may remain when they do not overlap the incoming
changes from the owner branch to the candidate; the
merge-time check names only conflicting paths, including file/directory
collisions. Files created during the run are checked again before each merge,
and Git's overwrite refusal remains a backstop. PR delivery uses a separate
worktree and does not impose that local landing check.

### Recover a missing or corrupt checkout identity

Do not hand-create `.orbit/config.yaml` or edit `workspaces.json`. First preserve any
incident evidence outside the checkout when an investigation requires an operator-owned
copy. Then, from the registered checkout root, rerun the original initializer arguments
with `--force`, including the registered `--name`:

```bash
orbit workspace init --name <registered-name> --force
```

Recovery is accepted only when the global registry unambiguously matches both that logical
workspace and the current checkout's repository/data-root paths. A missing or malformed
identity is restored atomically from that binding. Malformed bytes (including a zero-byte
file) are first archived beneath
`.orbit/state/recovery/workspace-identity/config.yaml.<timestamp>.corrupt`; a missing file
has no bytes to archive. A parseable identity naming another workspace is still refused,
even with `--force`. Valid identity, parent-workspace identity, and unrelated registry
records are not recovery inputs and are not rewritten. [ORB-11376]

### Bind a first source remote after registration

If a workspace was registered before its checkout had a Git `origin`, set a portable
origin on the declared owner's checkout, then reconcile that existing registration:

```sh
git remote add origin git@github.com:example/source.git
orbit workspace init --name example --force
orbit workspace source-remote show --json
```

Use the existing registered workspace name with `--name`. This records only a missing
source identity; it preserves the workspace ID, owner, task partition, and publication
bindings while refreshing the usual initialization defaults. Repeating the command
preserves the source identity, including the task-store fingerprint recorded when
publication was bound. Equivalent portable URL spellings also keep the registered URL
so that publication fingerprints remain unchanged. An absent origin leaves the registered
identity intact. First binding refuses credentials, invalid or local remotes, replica
checkouts, and a different declared owner before initialization writes. `workspace sync`
does not bind a missing source identity.

When the detected origin exactly matches the registered remote, reconciliation
preserves it without applying first-binding portability or owner checks. This includes
registrations that already contain a local path, `file://` URL, or credentials:
`--force` can still refresh initialization defaults and recover a missing or malformed
checkout identity. This compatibility does not make those remotes valid for publication
or permit a source-identity change. If no source identity is registered, a refused first
binding stops initialization before identity recovery or other initialization writes;
use a portable origin and the declared owner's checkout before retrying.

An already registered source identity cannot be changed through `workspace init --force`.
If the checkout's origin names a different repository, use the explicit audited rebind
workflow below. No workspace removal is needed for first binding or a repository move.

### Move a local checkout directory

Stop the workspace's runs, settle execution and pulled claims, release workspace
claims and path reservations, and remove retained Orbit-managed worktrees before
moving a registered checkout. Then move the entire repository, including `.git`
and `.orbit`, and rebind this host from any directory. The host store
`~/.orbit/orbit.db` (or `orbit.db` under the selected `--root`) must already
exist. On a newly initialized host, run a runtime command such as
`orbit tool run orbit.task.list --input '{}'` from a registered checkout
before moving it. If the store is absent, both apply and `--dry-run` refuse
with `workspace_rebind_host_store_required`, name the missing store, and
write nothing. If already moved, temporarily move the checkout back to its
registered path, run the runtime command, then move and rebind again:

```bash
mv /old/checkout /new/checkout
orbit --workspace <registered-name-or-id> workspace rebind --path /new/checkout --dry-run --json
orbit --workspace <registered-name-or-id> workspace rebind --path /new/checkout --json
cd /new/checkout
orbit workspace show --json
orbit tool run orbit.task.list --input '{}'
```

The command supports owner and replica checkouts, retaining their role and owner.
It validates the primary Git root, registered origin (equivalent SSH and HTTPS URLs
are accepted), and the existing `.orbit/config.yaml` task-store identity. It
refuses targets claimed by another workspace and leaves the registry unchanged on
validation failures. It never moves files or changes the source remote. External
Orbit data roots are refused; this workflow moves a checkout-local `.orbit`.
Keep the host store outside the moved directory: task partitions coordinated
with it retain its absolute journal path. Moving that journal too is refused;
checkout rebind does not rewrite task-store coordination metadata.

Only this host's checkout paths and the corresponding task-registry checkout
projection change. Logical workspace records, task bundles, publication settings,
and other hosts stay as they were. Both catalog paths are saved together under
the registry lock. A durable rebind decision precedes the catalog, task checkout,
and audit writes. If interrupted, runtime opens refuse until the same rebind
command finishes recovery. Completed decisions are retained under the selected
host root's `workspace-rebinds/` directory, and successful rebinds appear in
`orbit audit list --json`. Finish recovery before issuing another rebind. A dry
run performs validation without writing the decision or either registry.

### Rebind the source remote after a repository move

Use the source-remote command when a Git repository moves to a different owner, name, or
host but remains the same logical Orbit workspace. Do not rerun `workspace init`, edit
`workspaces.json`, or perform a broad URL replacement: the supported operation changes only
the logical workspace's registered `git_remote` and task-registry source pairing. Workspace ID,
owner identity, task bundles, checkout roles, and checkout/path registrations remain unchanged.

Inspect the current registration and save the old URL for rollback:

```sh
ORBIT_WORKSPACE=ws_example
NEW_SOURCE_REMOTE=git@github.com:new-owner/new-repository.git

orbit --workspace "$ORBIT_WORKSPACE" workspace show --format json
orbit --workspace "$ORBIT_WORKSPACE" workspace source-remote show --json
orbit --workspace "$ORBIT_WORKSPACE" workspace publication show --json
```

Only the declared owner machine can rebind the source remote. Replica checkouts fail closed.
The new value must be a portable Git URL without embedded credentials; local paths and
checkout-local aliases such as `origin` are refused. First preview the exact old and new
repository identities without writing:

```sh
orbit --workspace "$ORBIT_WORKSPACE" workspace source-remote rebind \
  --remote "$NEW_SOURCE_REMOTE" --dry-run --json
```

An existing task-publication binding prevents the write because its stored source fingerprint
is part of that local binding. Orbit does not rewrite publication lineage or old snapshots as
part of a source move. Record the complete `workspace publication show --json` output, then
remove the binding explicitly before retrying:

```sh
orbit --workspace "$ORBIT_WORKSPACE" workspace publication remove --confirm --json
orbit --workspace "$ORBIT_WORKSPACE" workspace source-remote rebind \
  --remote "$NEW_SOURCE_REMOTE" --json
```

After the repository provider transfer succeeds, update the checkout's Git `origin` separately;
Orbit does not mutate `.git/config`. Verify both identities and normal workspace resolution:

```sh
git remote set-url origin "$NEW_SOURCE_REMOTE"
git remote get-url origin
orbit --workspace "$ORBIT_WORKSPACE" workspace source-remote show --json
orbit --workspace "$ORBIT_WORKSPACE" workspace show --format json
orbit --workspace "$ORBIT_WORKSPACE" task list --limit 1 --format json
```

If publication was previously configured, use `workspace publication rebind` with the captured
remote, a new publication ID, and an empty publication branch after reviewing the intended
dedicated publication repository. This creates a fresh local binding and clears local
last-success metadata; it does not move, rewrite, or delete snapshots in the publication
repository. Follow the publication runbook's verification procedure before the next publish.

Pairing comparison normalizes existing raw URLs: SSH and HTTPS URLs for the same
host/owner/repository are equivalent. A different owner or repository still requires this
explicit source rebind. To finish a transfer performed with an older Orbit version, repeat
the rebind using the currently registered URL; it repairs a stale task pairing even when
the source reports `unchanged`. The workspace registration is saved before the task pairing,
so repeat the command if the pairing write fails or the process is interrupted. A dry run
changes neither registration nor pairing. Verify with `workspace publication bind` (or
`rebind` when replacing lineage) and `workspace publication show --json`.

To roll back, run the same source-remote command with the saved old URL, then restore the
checkout's `origin`. If a publication binding was already recreated, remove it explicitly
first; source rebinding never changes that binding automatically. Recreate the old binding
from the captured settings only after the old source identity is restored.

## Back up Orbit

### What to back up

- **Workspace:** the `.orbit/` directory. You may skip the retired `graph/` and
  `knowledge/graph/` locations plus regenerable state. Preserve `state/audit/blobs/` with
  the matching database when detailed audit output matters, and retain legacy
  `state/job-runs/` if its old run evidence matters. Git already backs up any selected
  artifacts the repository deliberately commits.
- **Global root:** `~/.orbit/config.toml` (settings and the `[machine]` identity), `workspaces.json`, `tasks/`
  (canonical bundles and the `index.sqlite` task-id allocator), `orbit.db`, `frictions/`, and `resources/` whenever it contains operator-authored YAML or
  `.retired-managed/` recovery copies. The database holds non-derivable audit and run history.
- **Safe to lose or regenerate:** retired `graph/` and `knowledge/graph/`, `state/semantic.db`,
  `~/.orbit/embed/`, `~/.orbit/state/logs/`, retired `state/scoreboard/` counters.

### Preserve SQLite consistency

All Orbit DBs run in WAL mode, so a committed change can sit in `-wal` until SQLite checkpoints
it. Copying a live `*.db` is not a safe backup, even with its `-wal` and `-shm` copied too: a
checkpoint between the copies can leave committed changes out of the copy, and the copy can still
pass `quick_check`. Use one of these options, in order of preference:

```sh
# 1. Cold copy—no Orbit processes running (stop orbit-web and timers first):
cp -a ~/.orbit ~/orbit-backup-$(date +%F)

# 2. Live, consistent single-DB snapshot (works while Orbit runs):
sqlite3 ~/.orbit/orbit.db "VACUUM INTO '/backups/orbit.db'"
# or: sqlite3 ~/.orbit/orbit.db ".backup /backups/orbit.db"

# 3. Portable task backup or machine migration (tasks only):
orbit task export --all -o tasks-backup.tar.zst
```

Both `VACUUM INTO` and `.backup` produce a checkpointed, sidecar-free file. Plain file copies
of DB files (`cp`, `rsync`, or a backup agent) are safe only when no Orbit process is writing, or
when they come from one atomic filesystem snapshot of the volume that holds `~/.orbit`, taken at a
single instant. Copying `-wal` and `-shm` beside a live database is not enough.

For a store copy named `~/.orbit/orbit.db.bak-<date>` taken from a stopped or atomically
snapshotted set, keep the corresponding sidecars as `orbit.db.bak-<date>-wal` and
`orbit.db.bak-<date>-shm` beside it. Deployment GC
counts these files as one backup for `--keep`, ordered by the newest modification
time in the set, and keeps or removes them together. It still reports each path and
its bytes separately. Keep recovery copies outside `~/.orbit` to exclude them from
deployment GC.

Task export builds a temporary archive beside the output, finishes compression,
and syncs the file before atomically replacing the destination. A failed export
preserves an existing backup and removes its temporary file. Abrupt process
termination can leave a `.orbit-task-export-*` temporary file beside the backup;
the destination remains unchanged until replacement. On Unix, new archives use
private file permissions; replacing a regular backup preserves its permissions.

### Publish task snapshots to a dedicated repository

Task publication is an explicit, task-only durability channel. It does not
replace the global-root/database backup above: audit events, run history,
claims, reservations, configuration, machine identity, and runtime caches are not
published. No task mutation publishes automatically. `orbit workspace init`
seeds the weekly `task-publication-<workspace>` routine disabled, and
`orbit workspace sync` adds it to existing workspaces disabled. After reviewing
the bound repository, credentials, and attachment policy, opt in by setting
`enabled: true` in `.orbit/routines/task_publication.yaml`; it runs Sundays at
04:47 host-local time.

Follow [Publish Orbit Tasks to a Dedicated Repository](./RB-19-task-publication.md) for the complete
binding, SSH and HTTPS authentication, attachment policy, status verification, inspection,
same-authority recovery, and workspace-identity troubleshooting procedure.

## Restore Orbit

Stop local Orbit workers, MCP servers, and dashboards before restoring. The commands below
overwrite the current store database; retain a copy until verification succeeds.

```sh
# Put the snapshot back and drop stale sidecars from the old incarnation.
cp /backups/orbit.db ~/.orbit/orbit.db
rm -f ~/.orbit/orbit.db-wal ~/.orbit/orbit.db-shm

# Rebuild derived indexes as needed.
orbit task reindex
orbit search reindex      # rebuild lexical task chunks
orbit doctor --remove-graph # remove retired local/shared graph state, if present

orbit doctor              # verify; see health-checks.md
```

Task bundles restored by file copy (for example, an rsync of `~/.orbit/tasks/`) need
`orbit task reindex` afterward. A copy without its `tasks/index.sqlite` loses the
allocator's high-water mark, so Orbit refuses new task ids until it is set again; follow the
[registry-loss procedure](../design/task-migration/1_overview.md#recovering-a-lost-task-registry). For cross-machine moves, prefer
`orbit task export` / `orbit task import --on-conflict=renumber`.

## Verification

Run `orbit doctor --deep` and confirm that the `database` row reports `ok`; see
[Check Orbit health](./RB-10-health-checks.md) for exit-code semantics. Then show or search a
known task to confirm that task bundles were reindexed.

Related: [Recover a corrupted database](./RB-06-database-recovery.md) ·
[Upgrade Orbit safely](./RB-20-upgrades.md).

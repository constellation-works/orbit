---
title: Back up and move Orbit state
description: "Back up the Orbit state you cannot regenerate, verify a restore, and move tasks between machines with export and import."
reader: "an operator protecting Orbit's state or moving tasks to another machine"
question: "which files do I back up, how do I restore them, and how do I move tasks?"
---

Back up the files Orbit cannot regenerate, check a restore, and pick the right
command when you want to move tasks instead of restoring a machine.

## Where state lives

Machine state is under `~/.orbit/`, or the directory you pass as `--root`.
Workspace state is under `.orbit/` in each checkout. Back up these; you
cannot regenerate them.

| Path | Holds |
|---|---|
| `~/.orbit/config.toml` | Global settings and this machine's identity in `[machine]`: `id`, `name`, `task_prefix`. |
| `~/.orbit/workspaces.json` | The workspaces registered on this machine, with owner and replica roles. |
| `~/.orbit/tasks/workspaces/<ws-id>/<task-id>/` | The task bundles. |
| `~/.orbit/tasks/index.sqlite` | The task-ID allocator, its highest issued ID, and workspace bindings. |
| `~/.orbit/orbit.db` | Audit events, job runs and checkpoints, reservations, routine state, and friction records. |
| `~/.orbit/frictions/workspaces/<ws-id>/` | Published legacy friction record tree kept as import and rollback evidence after SQLite migration. |
| `~/.orbit/resources/` | The YAML you wrote. `orbit init` reseeds the shipped defaults. |
| `~/.orbit/state/plugin-secrets/`, `~/.orbit/state/plugins/` | [Plugin secret values](/how-to/plugins/#set-secrets) and each plugin's own state. |
| `<repo>/.orbit/config.yaml`, `config.toml` | Workspace identity and settings. |
| `<repo>/.orbit/auto_tasks/`, `<repo>/.orbit/routines/` | Auto-task and routine definitions: the ones you wrote and what you enabled. |
| `<repo>/.orbit/frictions/` | Workspace friction tag taxonomy (`tags.yaml` — preserve customized tags) and legacy import/rollback records. |
| `<repo>/.orbit/resources/` | Workspace overrides for activities, jobs, executors and policies. |
| `<repo>/.orbit/state/audit/blobs/` | Captured output that rows in `orbit.db` point to. Keep it with `orbit.db`. |
| `<repo>/.orbit/state/worktrees/` | Run worktrees. They can hold uncommitted work from active or failed runs. |

You can lose `<repo>/.orbit/state/semantic.db` (rebuilt by
`orbit search reindex`) and `~/.orbit/state/logs/`. [Where state
lives](/reference/scoping/#where-state-lives) shows the two roots.

[Task publication](/how-to/task-publication/) is not a full backup: it covers
task records only.

## Take a backup

:::caution
Do not copy `orbit.db` or `tasks/index.sqlite` while Orbit is running, even
with their `-wal` and `-shm` files. The copy can miss committed changes and
still pass an integrity check.
:::

Keep backups outside `~/.orbit`. `orbit gc deployments` treats
`orbit.db.bak*` files there as disposable.

**Cold copy.** Stop Orbit first: the dashboard, MCP servers, scheduled timers
and any running drain. Then copy the whole directory. An atomic filesystem
snapshot of the volume that holds `~/.orbit` is equally safe.

```bash
cp -a ~/.orbit ~/orbit-backup-$(date +%F)
```

**Live snapshot of one database.** This works while Orbit runs. It needs the
`sqlite3` shell, which Orbit does not install.

```bash
sqlite3 ~/.orbit/orbit.db "VACUUM INTO '/backups/orbit.db'"
# or
sqlite3 ~/.orbit/orbit.db ".backup /backups/orbit.db"
```

## Restore and verify

Stop Orbit first. The restore overwrites the current database, so keep a copy
of it until verification passes.

```bash
cp /backups/orbit.db ~/.orbit/orbit.db
rm -f ~/.orbit/orbit.db-wal ~/.orbit/orbit.db-shm   # stale sidecars from the old file

orbit task reindex        # rebuild task index rows from the bundles
orbit search reindex      # rebuild the task search index
orbit doctor --deep --check database   # scan every database page
```

The `database` check should report `ok`. Then run
`orbit task show <id>` on a task you know exists.

If you restore task bundles by copying `~/.orbit/tasks/`, restore
`tasks/index.sqlite` with them and run `orbit task reindex`. Without that
file Orbit refuses to issue new task IDs; see
[Recover a lost task registry](#recover-a-lost-task-registry).

## Recover a lost task registry

`tasks/index.sqlite` is not a disposable cache. One registry serves every
workspace under the Orbit root. Only it records the highest task ID issued, the
minting prefix, and each workspace and checkout binding. Bundles can restore the
bindings and index rows, but not the highest ID: the IDs of deleted tasks and of
reservations that never landed leave no bundle behind. Never delete the registry
to fix drift; reindexing one workspace after deleting it is not a recovery.

When the registry is missing or unusable:

1. Stop every Orbit process that uses the root: MCP servers, the dashboard,
   scheduled routines and running jobs.
2. Move the registry aside; do not delete it. Keep `index.sqlite`,
   `index.sqlite-wal` and `index.sqlite-shm` together. If you have a backup of
   all three, restore it, then do step 5 as well if IDs may have been issued
   after the backup.
3. Run any Orbit command. A registry created while `tasks/workspaces/` already
   holds partitions starts with an unknown highest ID, and every task-ID
   allocation is refused until step 5. Reindex still works.
4. From each workspace's checkout, run `orbit task reindex` (with `--root` for
   an external root). Every workspace's tasks become visible again.
5. From one checkout, set the highest ID. Choose `N` above every ID this machine
   has ever issued, not just the highest surviving bundle. Use the moved-aside
   registry, publication mirrors, other machines' records or delivery history
   as evidence, and leave a margin when in doubt.

```bash
orbit workspace init --force --task-id-start <N>
```

The counter only moves forward. This explicit seed is what lifts the refusal; a
floor saved from a retired `[tasks] id_start` key does not.

## Restore tasks, or move them

| You want to | Use |
|---|---|
| Recover the same machine and workspace from a publication snapshot | [`orbit task publication restore`](/how-to/task-publication/#restore) |
| Copy tasks to a different machine or workspace | `orbit task export`, then `orbit task import` |
| Keep read-only copies of another machine's tasks current | `orbit task import --on-conflict owner-wins`, repeated |

Publication restore needs the original machine ID, workspace and source
remote, and an empty task store. Export and import need none of that.

## Export tasks to an archive

`orbit task export` packs one workspace's task bundles into a `tar.zst`
archive. It leaves out audit events, run history, configuration and machine
identity. Task text and attachments can hold sensitive detail, so protect the
archive as you protect the task store.

```bash
orbit task export --output tasks.tar.zst                  # every task in the current workspace
orbit task export --ids BOX-00012,BOX-00040 -o some.tar.zst  # only these tasks
orbit task export --task-workspace <ws-id> -o other.tar.zst  # another workspace on this machine
```

Export fails if the workspace has no tasks or does not hold an ID you named.
A failed export leaves an existing archive at the same path untouched.

## Import tasks

Import an archive that renumbers only once. The default policy mints a new ID
for each collision, so a second run mints another. Keep the `.idmap.json` as
the record of what landed.

```bash
orbit task import tasks.tar.zst
orbit task import tasks.tar.zst --task-workspace <ws-id> --on-conflict renumber
```

Import validates the whole archive before it writes anything. Without
`--task-workspace`, tasks go to the archive's source workspace; import
registers that workspace, without a checkout, if this machine does not know
it. To target an existing workspace, pass its `workspace_id` from
`.orbit/config.yaml` in that checkout.

A task collides when its ID already exists locally with different content.
`--on-conflict` decides what happens:

| Value | Behavior |
|---|---|
| `renumber` (default) | Gives the incoming task a new local ID, rewrites relations among the imported tasks, and writes the old-to-new map to `<archive>.idmap.json`. |
| `skip` | Keeps the local task and drops the incoming one. |
| `fail` | Aborts the whole import at the first collision. |
| `owner-wins` | Replaces mirrors, keeps your own tasks, never renumbers. See below. |

Under every policy, a task with a free ID keeps it, and a task that is
already present with identical content is reported `already-present`.

```text
$ orbit task import tasks.tar.zst
imported into workspace 'ws_proj'
  already-present  BOX-00000
  renumbered  BOX-00001 -> DEV-00002
  id mapping written to tasks.tar.zst.idmap.json
```

### Keep mirrors current with `owner-wins`

The machine whose prefix a task carries is its only writer. A copy on another
machine is a read-only mirror. `owner-wins` refreshes mirrors from the owner's
export:

```bash
# On the machine that mints BOX- tasks
orbit task export --output box-tasks.tar.zst

# On the machine holding the mirror
orbit task import box-tasks.tar.zst --on-conflict owner-wins
```

| Colliding task's prefix | Result |
|---|---|
| Another machine's | Replaced by the incoming copy; reported `updated`. |
| This machine's | Left alone; reported `skipped-local-owned`. |

Running the same archive again reports `already-present`, so you can repeat
the import on a schedule. Import the tasks that others depend on first: a
cross-machine dependency resolves only after its target's mirror has landed.

## Check the result

```bash
orbit task list --workspace <name>
orbit doctor
```

If `orbit task list` reports bundles missing from the index, run
`orbit task reindex` before you treat an empty list as lost tasks.
[Run Orbit across hosts](/how-to/multi-host/) explains how a task ID routes
to its owner.

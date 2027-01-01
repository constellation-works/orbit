---
id: RB-06-database-recovery
type: runbook
summary: Recover a corrupted Orbit SQLite database from backup, salvage, or regeneration.
reader: "an operator whose Orbit database fails its integrity check or will not open"
question: "how do I get a working database back, and what history do I lose?"
tags: [operations, sqlite, corruption, recovery]
paths: ["crates/orbit-store/**", "crates/orbit-core/src/app/doctor/mod.rs"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-10473]
last_validated: 2026-10-19
created_date: 2026-07-16
---

# Recover a Corrupted Database

Run `orbit doctor --deep --check database` to start restoring a working Orbit database from a backup, a salvage or a rebuild. Use it when the integrity check fails or Orbit cannot open one of its databases.

```sh
orbit doctor --deep --check database
```

## Recognize the failure

`orbit doctor --deep --check database` runs `PRAGMA quick_check` on the store database, `~/.orbit/orbit.db`. Both common failure shapes exit 1.

Page-level corruption, where the store still opens:

```text
Check: database
Status: ERROR
Details: integrity check failed: store error: quick_check: database disk image is malformed
```

Severe corruption, where the store cannot open and doctor aborts before it prints the check result:

```text
error: store error: database disk image is malformed
```

<a id="safety-prerequisites"></a>

## Before you replace anything

Stop Orbit workers, MCP servers, timers and dashboards before you replace a database.

Keep the damaged main file and any `-wal` and `-shm` files together, before you try a salvage. Do not overwrite the last known-good backup.

Do not open and close an extra ordinary file descriptor on an active SQLite database. That applies to header inspection and to permission repair. POSIX record locks belong to the process, so an uncoordinated close can cancel locks that another connection holds.

Orbit's own header inspection uses handles that SQLite owns. Safe permission repair depends on the platform, and Orbit refuses with an offline-repair message where it cannot do it. See [private SQLite permissions](./RB-17-state-and-backup.md#private-sqlite-permissions).

Removing that hazard from the source does not establish the cause of a corruption you saw. A salvaged database that is structurally valid does not prove every payload survived.

## Recover in priority order

Work through these in order and stop at the first one that works.

### 1. Restore from backup

Prefer a consistent backup of `~/.orbit/orbit.db`. Audit and run history are authoritative and cannot be regenerated.

1. Follow [Inventory and protect Orbit state](./RB-17-state-and-backup.md).
2. Run `orbit doctor --deep --check database`.

### 2. Salvage with `sqlite3`

Use salvage only when no suitable backup exists. Rows on corrupted pages are lost. In one verified test, a corrupted `job_runs` table came back empty while the other tables survived.

1. Recover the readable rows into a new file:

   ```sh
   sqlite3 ~/.orbit/orbit.db ".recover" | sqlite3 ~/.orbit/orbit.recovered.db
   ```

2. Check the new file. The expected answer is `ok`:

   ```sh
   sqlite3 ~/.orbit/orbit.recovered.db "PRAGMA integrity_check;"   # expect: ok
   ```

3. Do not install the recovered database unless `PRAGMA integrity_check` returns `ok`.

4. The next commands replace the active store, and `rm` deletes the old `-wal` and `-shm` files. Keep the damaged copy you made above, then run them:

   ```sh
   # The next commands replace the active store. Keep the damaged backup made above.
   mv ~/.orbit/orbit.recovered.db ~/.orbit/orbit.db
   rm -f ~/.orbit/orbit.db-wal ~/.orbit/orbit.db-shm
   orbit doctor --deep --check database
   ```

### 3. Regenerate a derivable database

Only some databases can be rebuilt from other state.

| Database | Can it be rebuilt? | How |
|---|---|---|
| `<ws>/.orbit/state/semantic.db` | Yes | Delete the file, then run `orbit search reindex`. |
| `~/.orbit/tasks/index.sqlite` | The index rows, yes. The allocator high-water mark, no. | For drift, run `orbit task reindex`. After a loss, restore it, or follow the [registry-loss procedure](../design/task-migration/1_overview.md#recovering-a-lost-task-registry). |
| `~/.orbit/orbit.db` | **No**: it holds audit and run history. | Restore or salvage it. Deleting it is a last resort that loses history, although task content survives in file bundles and decision reasoning survives in `docs/`. |

## Remove leftover graph state

Graph is not a recoverable database subsystem. The "Retire and delete Orbit's code-graph subsystem" decision ([ORB-10491]) retired it.

An older checkout may have left `.orbit/graph` or shared `.orbit/knowledge/graph` state behind. Remove both with `orbit doctor --remove-graph`. The command is explicit and idempotent. Ordinary `orbit doctor` does not read or modify either location.

Task symbol selectors keep working from their workspace-contained file anchors alone. Orbit treats the symbol and kind text as opaque metadata.

<a id="verification"></a>

## Verify the recovery

1. Run `orbit doctor --deep --check database` and require the `database` check to report `ok`.
2. Inspect a known task, and a recent run or audit record, to see which authoritative history survived.

Related: [Check Orbit health](./RB-10-health-checks.md) ·
[Inspect the audit trail](./RB-01-audit-trail.md).

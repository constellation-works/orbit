---
id: RB-50-schema-migration-notes
type: runbook
summary: Look up what each store schema migration, the lexical search migration and the context creation grants change, and what that means for older binaries and rollback.
reader: "an operator checking what one schema migration changed, or rolling back after it"
question: "what did this migration change, and what must I do before or after it?"
tags: [operations, upgrades, migrations]
paths: ["crates/orbit-store/src/migrate/layout/**", "crates/orbit-store/src/driver/sqlite/host/**", "crates/orbit-search/src/lexical/**"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-11280, ORB-11344, ORB-11695, ORB-11753, ORB-12013, ORB-12434, ORB-13631, ORB-14320, ORB-20262, ORB-20272, ORB-20980, ORB-24410, ORB-24411]
last_validated: 2026-11-14
created_date: 2026-12-10
---

# Look Up What a Schema Migration Changed

Look up what a store schema migration, the lexical search migration or the context creation grants changed for older binaries, and what to do before or after it. Use this when a migration is pending or when rolling back after one.

```sh
orbit migrate --dry-run
```

The dry run lists pending migrations by version without applying them, and exits 1 when any are pending. Find each version in the table below.

**On this page**

- [Find a migration in the table](#find-a-migration-in-the-table)
- [Lexical search: what the upgrade changes](#lexical-search-what-the-upgrade-changes)
- [Store v38: what the job run state move costs](#store-v38-what-the-job-run-state-move-costs)
- [Additive migrations: v39 to v43, v89 and v90](#additive-migrations-v39-to-v43-v89-and-v90)
- [Crew memory: what v87, v88 and v105 change](#crew-memory-what-v87-v88-and-v105-change)
- [Context creation grants across upgrades and rollback](#context-creation-grants-across-upgrades-and-rollback)
- [Changelog correction](#changelog-correction)

## Find a migration in the table

| Migration | Older binaries | Detail |
|---|---|---|
| Lexical search index in `state/semantic.db` | Must not write the migrated database. Stop them first. | [Lexical search](#lexical-search-what-the-upgrade-changes) |
| Store v38, `job_run_states` | Breaking. A newer writer waits for them to quiesce. | [Store v38](#store-v38-what-the-job-run-state-move-costs) |
| Store v39 to v43 | Additive. They keep reading and writing, and nothing waits. The v41 caveat applies. | [Additive migrations](#additive-migrations-v39-to-v43-v89-and-v90) |
| Store v87 and v88, crew memory and session model | Additive. An older binary that supports schema 86 can still read and write. | [Crew memory](#crew-memory-what-v87-v88-and-v105-change) |
| Store v89 and v90, indexes | Additive and index-only. Nothing waits. | [Additive migrations](#additive-migrations-v39-to-v43-v89-and-v90) |
| Store v105, crew memory removal | Breaking for an older binary that reads the dropped tables. Archive the rows first. | [Crew memory](#crew-memory-what-v87-v88-and-v105-change) |
| `memory` field on `CapturedExperiment` | Older consumers reject a populated memory block. | [Crew memory](#crew-memory-what-v87-v88-and-v105-change) |
| Context creation grants and the envelope seal | Rolling back the binary alone can make affected tasks unreadable. | [Context creation grants](#context-creation-grants-across-upgrades-and-rollback) |

Other store versions have no note here. [Review migrations and recover version ledgers](./RB-48-version-ledgers-and-migrations.md) covers the rest of the pending list.

<a id="lexical-search-migration"></a>
## Lexical search: what the upgrade changes

Task search uses SQLite FTS5 BM25 for token matches; an FTS5 trigram index supplements it with substring matches BM25 cannot see. During index coverage gaps, a bundle matcher also checks task data. The `orbit semantic` commands (install, uninstall, stats, index), `orbit search --hybrid`, `orbit search similar` and the `orbit.semantic.*` tools are removed. `orbit.search` rejects `semantic` and `hybrid` inputs.

Use distinctive query terms. Run `orbit search reindex` to rebuild task chunks after imports or restores. A chunk is one indexed piece of text from a task field. `orbit search reindex` works on the current workspace only and takes no query.

The search database keeps its `state/semantic.db` filename, so existing backup and sandbox paths still work. Each workspace keeps its own file at `.orbit/state/semantic.db`.

### What the first writable open does

On the first writable open, Orbit keeps `chunks` and `corpus_fts`, and migrates older inline FTS tables, which held their own copy of the text. It creates `source_index_coverage` and the trigram `corpus_substring_fts` index; tasks without current coverage still use the bundle matcher until a reindex or task write covers them. It drops the obsolete `embeddings` table and its indexes, plus `id_allocations`. It runs `VACUUM` to reclaim disk space only when one of those two obsolete tables existed before the open. Read-only opens do not migrate.

Task create, update and delete refresh chunks after releasing task and admission locks; when indexing is busy or sidecars are unreadable, Orbit keeps the task change and marks it for pending repair so the next sweep or write retries. `orbit doctor --check search-index` (or `--all`) reports `search-index` counts.

### Before the first writable open

The index migration is forward-only: older binaries must not write the migrated database. Do these steps first.

1. Stop every older Orbit writer.
2. Align `PATH` and any explicit `ORBIT_BIN` setting with the installed release.
3. Upgrade and restart the MCP servers (the Model Context Protocol servers agents call), the dashboard and the pipeline processes together. The pipeline runs tasks and owns their delivery.

### Clean up retired search files and config

The `orbit-search-companion` binary and downloaded models are no longer used or shipped. Orbit does not delete the global `~/.orbit/embed/` directory automatically.

1. After stopping the old processes, inspect `~/.orbit/embed/`.
2. Manually remove that dedicated directory, including `bin/`, `models/` and the active-model file, to reclaim the former model downloads.

This does not affect task records or the lexical index.

Legacy `[semantic]` configuration and `search.model` are ordinary unknown settings. Loading ignores them with the generic unknown-key warning.

1. Run `orbit doctor --all` (or `--json`). It names the file that holds them.
2. Delete them from `config.toml`, or run `orbit doctor --fix-retired-config-keys`. That command backs the file up and removes the unknown table with the other unknown paths.

`orbit config get` and `set` report an unknown key for them. The runtime no longer honors `ORBIT_SEARCH_COMPANION*` environment overrides.

## Store v38: what the job run state move costs

Store schema v38 (`job_run_states`) moves every run's pipeline state out of `job_runs` into a 1:1 side table, and drops the old column. Run listings then stop reading each checkpoint's overflow pages, the extra pages SQLite uses for data too large for one page.

It is breaking. Older binaries read the dropped column, so a newer writer waits for them to quiesce (stop using the store). See [the quiesce wait](RB-45-upgrade-refusal-and-recovery.md#a-migration-older-processes-cannot-keep-the-quiesce-wait).

- **Duration.** About 18 s per GB of pipeline state on SSD storage, so roughly 40 s for a 2.3 GB `job_runs`. It takes longer when its pages are cold.
- **Lock.** The open that applies it holds the store write lock throughout. Another process that opens the store gives up after the 5 s busy timeout, with a SQLite contention error. It succeeds once the migration commits.
- **Disk.** The move runs in one transaction, so the WAL (SQLite's write-ahead log) grows by about the size of the moved state before it is checkpointed. Keep at least that much free space beside `orbit.db`. The database file itself barely grows.
- **Interruption.** An interrupted migration rolls back to v37, with every state still in `job_runs`. The next store open starts it again.
- **Freelist.** The `orbit.store.sqlite` log line `moved job run pipeline state into job_run_states; VACUUM reclaims the freelist` reports `moved_runs`, `elapsed_ms` and `freelist_bytes`.
- **Reclaim.** The freelist (pages SQLite has freed but not returned to the file) left behind is small, about one 64-run batch. Reclaiming it takes `VACUUM`, which needs exclusive access and is never run automatically.

## Additive migrations: v39 to v43, v89 and v90

Each migration here is additive. Older binaries keep reading and writing, and nothing waits. The caveat is on v41.

**v39, job run recency indexes.** Adds two expression indexes (indexes on a computed value) on `job_runs`, keyed by workspace (and state) and by the run's recency, `COALESCE(finished_at, started_at, created_at)`. Recency-ordered pages, such as the dashboard's all-workspace Recent Runs, read only their own page. Building the indexes reads `job_runs` once while the opening process holds the store write lock. That takes well under a second for tens of thousands of runs.

**v40, provider limit observations.** Adds the `provider_limit_observations` table. A run records there the usage limit its provider reported, one row per provider, model and window (see [what a usage-limit failure records](../config/07-crew-recovery.md#what-a-usage-limit-failure-records-on-this-host)). The migration creates an empty table and rewrites nothing.

**v41, provider usage-window readings.** Adds `used_percent`, `window_minutes` and `gating` (default 1) to `provider_limit_observations`. After every Codex or Claude run, the run records the provider's own usage-window readings there, with source `event`. The migration adds nullable or defaulted columns and rewrites nothing.

**Caveat.** An older binary that updates an existing row leaves these columns from the earlier reading, so trust them only on a row whose `source` is `event`. An older binary cannot read a row whose `source` is `event`.

**v42, invocation provider.** Adds a nullable `provider` column to `invocations`, recording the provider beside the agent identity. The migration is additive, so older binaries keep inserting.

**v43, v2 audit event type and time index.** Adds an index over the v2 audit event type and timestamp, for windowed reads such as the policy-denial summary. It is index-only, so older binaries keep reading and writing.

**v89, task reservation active-row indexes.** Adds two partial indexes on `task_reservations`. A partial index covers only the rows that match its `WHERE` clause, here the rows not yet released: `(workspace_id, expires_at) WHERE released_at IS NULL` and `(workspace_orbit_dir, expires_at) WHERE released_at IS NULL`. Active lock, lease and claim reads use them. The migration is index-only, so older binaries keep reading and writing.

**v90, execution-claim indexes.** Adds partial expression indexes on coordination rows. There is one by claim task, one over claims whose phase still protects a footprint (`claimed`, `running`, `handed_off`, `repair_pending`), and three on lifecycle rows (by claim task, admission run and bound leaf run). Task writes and footprint checks use them. The migration is index-only and waits for nothing.

## Crew memory: what v87, v88 and v105 change

### Adding crew memory tables (v87 and v88)

Store schemas v87 (`crew_memory`) and v88 (`audit_session_model`) raise the store schema from 86 to 88 in the v0.48.0 release. Both are Additive in the migration registry (`crates/orbit-store/src/driver/sqlite/host/schema/mod.rs`). v87 adds new crew-memory tables that no existing row depends on. v88 adds a nullable MCP session-model column. It leaves existing rows NULL and is not part of `role`.

An older binary that supports schema 86 opens schema-88 state for reads and writes, through the forward-compatibility record (`migration.compat`). When every migration above its supported version is Additive, `evaluate_newer_database` (`crates/orbit-common/src/storage/sqlite/ledger/compatibility.rs`) returns a writable forward-compatible open. The older binary then applies no migration to the newer state. See [Additive-newer: reads and writes](RB-49-older-binary-newer-workspace.md#additive-newer-reads-and-writes).

Upgrading the store to 88 alone does not force older binaries to refuse it.

### Removing crew memory tables (v105) is breaking

Crew memory retirement first preserved the three v87 tables and their append-only triggers. Store schema v105 (`remove_crew_memory`) then drops `crew_memory_revisions`, `crew_memory_proposals` and `crew_memory_events`, with their indexes and triggers. The triggers guard `UPDATE` and `DELETE` only, so `DROP TABLE` is not blocked.

The step is breaking. An older binary that still reads those tables fails on a v105 store.

**Warning:** the migration does not copy rows. Archive them before you upgrade to v105. The 2026-12-06 cleanup exported each host's rows to JSONL under `~/.orbit/archive/2026-12-06-cleanup/`. A backup taken before v105 still holds the rows.

The optional memory member of old receipts and experiment arms (each treatment in an experiment) stays readable as opaque historical data. New arms cannot select it. Readout schema 2 (the experiment's results summary) omits the memory-specific strata and dreaming costs. Conclusion events keep their recorded readout.

### The optional memory field on experiment captures

The separate, real incompatibility in the same release is the optional `memory` capture on `CapturedExperiment`, the experiment capture record (`crates/orbit-types/src/workflow/experiments.rs`). The struct uses `deny_unknown_fields`, and `memory` is `Option<...>`, omitted from the wire when `None` (`skip_serializing_if`). An older consumer keeps accepting tasks and receipts without the field. It rejects one that carries a populated memory block.

The field need not exist in every task or receipt, so memory-free traffic stays compatible across versions.

## Context creation grants across upgrades and rollback

A task may authorize creation of specific missing context files. The envelope seal is the `context_creation_sealed_at` field on the task envelope. A revision-bound bundle written before the seal was introduced remains readable by a newer writer. A maintained update carries its grant forward and seals the new revision.

### Rolling back across the seal

**Warning:** stop older writers and upgrade all Orbit processes together. The older task envelope codec rejects the new `context_creation_sealed_at` field as unknown. An older binary therefore cannot read or rewrite a sealed bundle through that codec. Rolling back the binary alone can make affected tasks unreadable.

If rollback is required, restore a consistent backup from before the upgrade. Do not remove the seal to force an older binary to open a task.

### If a seal is lost

If a seal is lost independently after a maintained write, the carried history grant no longer matches the envelope revision. It then resolves as void, and a newer writer will not reuse it.

**Warning:** do not edit the bundle or history to restore authorization. Review the scope before you grant it again.

1. After restoring the newer binary, inspect the task's context.
2. Reauthorize each missing selector that still needs to be created. Use `orbit task update` with `--allow-missing-context` and `--context`, and pass the complete intended selector list.
3. Check the list before you send it. `--context` replaces the previous scope, so include every selector that should remain.

## Changelog correction

The frozen v0.48.0 entry in `CHANGELOG.md` overstates the database refusal. [RELEASING.md](../../RELEASING.md) says released sections are frozen and never reflowed, so the entry is left untouched. This runbook is the maintained correction.

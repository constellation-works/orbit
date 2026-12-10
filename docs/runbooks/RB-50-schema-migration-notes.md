---
id: RB-50-schema-migration-notes
type: runbook
summary: Look up what each store schema migration, the lexical search migration and the context creation grants change, and what that means for older binaries and rollback.
reader: "an operator checking what one schema migration changed, or rolling back after it"
question: "what did this migration change, and what must I do before or after it?"
tags: [operations, upgrades, migrations]
paths: ["crates/orbit-store/src/migrate/layout/**", "crates/orbit-store/src/driver/sqlite/host/**"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-11280, ORB-11344, ORB-11695, ORB-11753, ORB-12013, ORB-12434, ORB-13631, ORB-14320, ORB-20262, ORB-20272, ORB-20980, ORB-24410, ORB-24411]
last_validated: 2026-11-14
---

# Read the Notes on Individual Schema Migrations

This part collects the notes on individual schema migrations, the lexical search migration and context creation grants, one section each. It is part of [Upgrade Orbit Safely](./RB-20-upgrades.md); the ordinary procedure, with the backup and verification steps, stays there.

## Lexical search migration

Search now uses SQLite FTS5 BM25 only. `orbit semantic` (install, uninstall,
stats, index), `orbit search --hybrid`, `orbit search similar`, and the
`orbit.semantic.*` tools are removed. `orbit.search` rejects `semantic` and
`hybrid` inputs. Use distinctive query terms and `orbit search reindex` to
rebuild task chunks after imports or restores.

The search database retains its `state/semantic.db` filename so existing
backup and sandbox paths still work. On the first writable open, Orbit preserves
`chunks` and `corpus_fts`, migrates older inline FTS tables, drops the obsolete
`embeddings` table and its indexes plus `id_allocations`, and runs `VACUUM` to
reclaim disk space. Read-only opens do not migrate. Task create/update/delete
maintain chunks synchronously; `orbit doctor` reports `search-index` counts.

Stop older Orbit writers and upgrade/restart MCP, dashboard, and pipeline
processes together. The index migration is forward-only; older binaries must
not write the migrated database. Align PATH and explicit `ORBIT_BIN` settings
with the installed release before restarting those processes.

The `orbit-search-companion` binary and downloaded models are no longer used
or shipped. After stopping old processes, inspect `~/.orbit/embed/`, then
manually remove that dedicated directory (including `bin/`, `models/`, and the
active-model file) to reclaim the former model downloads. This does not affect
task records or the lexical index. No automatic deletion of that global
directory is performed.

Legacy `[semantic]` configuration and `search.model` are ordinary unknown
settings. Loading ignores them with the generic unknown-key warning; delete
them from config.toml. `orbit doctor` names the file, and `orbit doctor
--fix-retired-config-keys` backs it up and removes the unknown table with the
other unknown paths. `orbit config get` and `set` report an unknown key. The
runtime no longer honors `ORBIT_SEARCH_COMPANION*` environment overrides.

## Job run state migration (schema v38)

Store schema v38 (`job_run_states`) moves every run's pipeline state out of
`job_runs` into a 1:1 side table and drops the old column, so run listings no
longer read each checkpoint's overflow pages. It is breaking: older binaries
read the dropped column, so a newer writer waits for them to quiesce (see
[the quiesce wait](RB-45-upgrade-refusal-and-recovery.md#a-migration-older-processes-cannot-keep-the-quiesce-wait)).

- **Duration.** About 18 s per GB of pipeline state on SSD storage, roughly
  40 s for a 2.3 GB `job_runs`, longer when its pages are cold. The open that
  applies it holds the store write lock throughout; another process opening the
  store meanwhile gives up after the 5 s busy timeout with a SQLite contention
  error and succeeds once the migration commits.
- **Disk.** The move runs in one transaction, so the WAL grows by about the
  size of the moved state before it is checkpointed. Keep at least that much
  free space beside `orbit.db`. The database file itself barely grows.
- **Interruption.** An interrupted migration rolls back to v37 with every state
  still in `job_runs`; the next store open starts it again.
- **Freelist.** The `orbit.store.sqlite` log line `moved job run pipeline state
  into job_run_states` reports `moved_runs`, `elapsed_ms` and `freelist_bytes`.
  The freelist left behind is small (about one 64-run batch); reclaiming it
  takes `VACUUM`, which needs exclusive access and is never run automatically.

## Job run recency indexes (schema v39)

Store schema v39 adds two expression indexes on `job_runs`, keyed by workspace
(and state) and the run's recency, `COALESCE(finished_at, started_at,
created_at)`. Recency-ordered run pages, such as the dashboard's all-workspace
Recent Runs, then read only their page instead of sorting every run in the
workspace. The migration is additive: older binaries keep reading and writing,
so it waits for nothing. Building the indexes reads `job_runs` once while the
opening process holds the store write lock, which takes well under a second for
tens of thousands of runs.

## Provider limit observations (schema v40)

Store schema v40 adds the `provider_limit_observations` table, where a run
records the usage limit its provider reported: one row per provider, model and
window (see [what a usage-limit failure records](../config/07-crew-recovery.md#what-a-usage-limit-failure-records-on-this-host)). The
migration is additive: it creates an empty table and rewrites nothing, so
older binaries keep reading and writing and it waits for nothing.

## Provider usage-window readings (schema v41)

Store schema v41 adds `used_percent`, `window_minutes` and `gating` (default 1)
to `provider_limit_observations`. After every Codex or Claude run, the run
records the provider's own usage-window readings there, with source `event`.
The migration is additive: it adds nullable or defaulted columns and rewrites
nothing, so older binaries keep writing and it waits for nothing. An older
binary that updates an existing row leaves these columns from the earlier
reading, so trust them only on a row whose `source` is `event`. An older binary
cannot read a row whose `source` is `event`.

## Invocation provider (schema v42)

Store schema v42 adds a nullable `provider` column to `invocations`, recording the provider
alongside the agent identity. The migration is additive, so older binaries keep inserting and
it waits for nothing.

## V2 audit event window index (schema v43)

Store schema v43 adds an index over v2 audit event type and timestamp for windowed reads such as
the policy-denial summary. It is index-only, so older binaries keep reading and writing and it
waits for nothing.

## Crew memory and audit session model (schemas v87-v88)

Store schemas v87 (`crew_memory`) and v88 (`audit_session_model`) raise the store schema from 86
to 88 in the v0.48.0 release. Both migrations are classified Additive in the migration registry
(`crates/orbit-store/src/driver/sqlite/host/schema/mod.rs`): v87 adds new crew-memory
tables no existing row depends on, and v88 adds a nullable MCP session-model column that leaves
existing rows NULL and is not part of `role`. An older binary that supports schema 86 therefore
opens schema-88 state for reads *and* writes through the forward-compatibility record
(`migration.compat`): when every migration above its supported version is Additive,
`evaluate_newer_database` (`crates/orbit-common/src/storage/sqlite/ledger/compatibility.rs`)
returns a writable forward-compatible open, and the older binary applies no migration to the newer
state (see [Additive-newer: reads and writes](RB-49-older-binary-newer-workspace.md#additive-newer-reads-and-writes)). Upgrading the
store to 88 alone does not force older binaries to refuse it.

The separate, real incompatibility in the same release is the optional `memory` capture on
`CapturedExperiment` (`crates/orbit-types/src/workflow/experiments.rs`). The struct uses
`deny_unknown_fields`, and `memory` is `Option<...>` omitted from the wire when `None`
(`skip_serializing_if`); an older consumer therefore keeps accepting tasks and receipts without
the field but rejects one carrying a populated memory block. The field need not exist in every
task or receipt, so memory-free traffic stays compatible across versions.

Crew memory retirement first preserved the three v87 tables and their append-only triggers; store
schema v105 (`remove_crew_memory`) then drops `crew_memory_revisions`, `crew_memory_proposals` and
`crew_memory_events` with their indexes and triggers. The triggers guard `UPDATE` and `DELETE` only, so
`DROP TABLE` is not blocked. The step is breaking: an older binary that still reads those tables fails on
a v105 store. Rows are not copied by the migration; archive them first (the operator exported each
host's rows to JSONL under `~/.orbit/archive/2026-12-06-cleanup/`). A backup taken before v105 still holds
the rows. The optional memory member of old receipts and experiment arms stays readable as opaque historical
data. New arms cannot select it. Readout schema 2 omits the memory-specific strata and dreaming costs.
Conclusion events keep their recorded readout. The frozen v0.48.0 changelog entry overstates the database
refusal; per the RELEASING.md fix-forward policy it is left untouched, and this runbook is the
maintained correction.

## Task reservation active-row indexes (schema v89)

Store schema v89 adds two partial indexes on `task_reservations`:
`(workspace_id, expires_at) WHERE released_at IS NULL` and
`(workspace_orbit_dir, expires_at) WHERE released_at IS NULL`. Active lock,
lease and claim reads use them. The migration is index-only, so older binaries
keep reading and writing and it waits for nothing.

## Execution-claim indexes (schema v90)

Store schema v90 adds partial expression indexes on coordination rows: one by
claim task, one over claims whose phase still protects a footprint (`claimed`,
`running`, `handed_off`, `repair_pending`), and three on lifecycle rows (claim
task, admission run, and bound leaf run). Task writes and footprint checks use
them. The migration is index-only, so older binaries keep reading and writing
and it waits for nothing.

## Context creation grants across upgrades and rollback

A task may authorize creation of specific missing context files. A revision-bound
bundle written before the envelope seal was introduced remains readable by a newer
writer; a maintained update carries its grant forward and seals the new revision.

Stop older writers and upgrade all Orbit processes together. The older task envelope
codec rejects the new `context_creation_sealed_at` field as unknown, so an older
binary cannot read or rewrite a sealed bundle through that codec. Rolling back the
binary alone can therefore make affected tasks unreadable. Restore a consistent backup
from before the upgrade if rollback is required; do not remove the seal to force an
older binary to open a task. If a seal is lost independently after a maintained write,
the carried history grant no longer matches the envelope revision and resolves as
void. A newer writer will not reuse it. After restoring the newer binary, inspect the
task's context and explicitly reauthorize any missing selectors that still need to be
created using `orbit task update` with `--allow-missing-context` and `--context`
for the complete intended selector list. The list replaces the previous scope, so
include selectors that should remain. Do not edit the bundle or history to restore
authorization; review the scope before granting it again.

# orbit-store

Owns all durable state except `orbit-search`'s lexical FTS5 index. Depends only on
`orbit-types` and `orbit-common`, with no runtime, command or transport knowledge.
`orbit-core` owns policy and authorization.

## Rules

- `scripts/check-dependency-direction.sh` enforces `contract` (record shapes and query parameters without backend traits, persistence impls or `rusqlite`) ← `driver/file` | `driver/sqlite` (isolated, with private SQLite writers) ← `repository` / `store` ← `boundary` ← `task` ← `migrate`. Store types provide construction. Journal, coordination and census rows live in `repository/task_commit_journal.rs`, `repository/task_coordination.rs` and `repository/executor_census.rs`. The guard forbids retired paths, including `src/boundary/v2`.
- `repository/task_bundle/` owns bundle storage, registry bindings, row helpers and index selection. It never imports `boundary` or `migrate`. The file format lives in `driver/file/task_bundle/` and shared artifact evidence rules live in `boundary/coordination/lifecycle/evidence.rs`.
- `task/` holds `TaskV2Store` and its repositories; reservation SQL stays in `repository/task_reservation/`. Tests driving `TaskV2Store` live in `task/tests/`.
- Sequence live writes across the task bundle, registry index and host reservations in `boundary/`; one-shot task import, restore and reindex live in `migrate/task/`. Other live cross-driver writes join in `repository/`. Start one-shot data movement explicitly in `migrate/` and use the maintenance operations for bulk task writes. Opening a store must never start a one-shot migration.
- New record persistence → record shapes in `contract/`, concrete repository in `repository/<record>.rs` reached only via `Snapshot::<record>()` and `Tx::<record>()` (`Store::read` / `Store::write`), with domain rules running in the calling operation inside `write`. File mechanics → their callers or `orbit-common`. Concrete construction and migration access stay in composition/bootstrap/`maintenance`.
- A new store migration entry requires declaring and updating the exact handwritten adoption-ledger fixture in `tests/store/migration_freeze/ledger.rs` (`legacy_db_adopts_versioned_ledger`) alongside the registry entry: keep its `(migration.vNNNN, stable name)` inventory independent of the registry and asserted through `Store::open`; preserve `SHIPPED_V1_SCHEMA` and per-prefix goldens. Body-only changes need no ledger fixture edit.
- SQLite migrations are append-only: never renumber or edit a shipped entry in `driver/sqlite/host/schema/mod.rs`, `driver/sqlite/authority/schema/mod.rs`, or the task registry's own `driver/sqlite/task_index/schema/mod.rs`.
- Shipped bodies and their shape-defining helpers are frozen: each version owns private code, sharing only schema-neutral `host/schema/introspect.rs` primitives. Version-stamped data backfills may use current domain code. Behavior-preserving extraction into private copies is allowed; changing a shipped shape requires a new entry.
- `schema/` under `driver/sqlite/{host,task_index,authority}/` holds only the step list (`mod.rs`, no `fn`, `struct` or `enum`; `scripts/check-dependency-direction.sh` enforces it), the steps and the helpers only steps call. Opening, ledger running and reading, and compatibility code sits beside it: `host/ledger/`, `task_index/{ledger,open}.rs`, `authority/ledger.rs`.
- Check store and task registry goldens with `make goldens`; regenerate with `make goldens UPDATE=1`.
- The automation, review and local-pull feature registries are frozen in `host/schema/feature_ledgers/`; a change to a feature table is a store ledger entry, and no feature code creates or alters tables.
- Crate-root `tests/` exercise public store types, `contract`, `maintenance` and `migrate` with isolated child-process fixtures. Admitted unit tests live in sibling `tests/`; fixture imports may cross layers: the direction guard excludes `**/tests/**` outside `repository/` and `boundary/`.

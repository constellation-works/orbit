---
type: context
summary: "Architecture map for orbit-config: what it owns, main modules, dependencies and entry points."
last_validated: 2026-12-06
tags: [architecture, orbit-config]
created_date: 2026-11-08
---

# orbit-config

## What it owns

Owner of `config.toml`: key registry, workspace-over-global layering, provenance, resolved views, comment-preserving atomic edits via `ConfigStore`. Ordinary keys inherit per key: a workspace value overrides the matching global value, and global fills omissions. Three replace-only security keys (`execution.codex.sandbox`, `execution.codex.approval_policy`, `execution.env.pass`) never inherit from global once a workspace policy layer exists, so an omitted one takes its built-in default. A workspace file holding only `[plugin_enablement]` is not a policy layer. `[machine]` and `[acts]` are global-only: a workspace file that supplies either is refused. Callers pass explicit roots, so the crate never discovers the cwd or `$HOME`.

## Main modules and types

`registry` (`ConfigSnapshot`), `layering`, `reader` (`ConfigReader`, binds layered reads to the startup snapshot), `store` (`ConfigStore` in `crates/orbit-config/src/store/persistence.rs`), `crew`, `operation`, `provider_limit`, `pilot_note`, `document` (`paths`, `io`, `parse`), `crew_defaults`. See ``crates/orbit-config/src/lib.rs``.

## Dependencies

- Depends on (internal, production): `orbit-common`, `orbit-types`.
- Depended on by: `orbit-cli`, `orbit-cmd`, `orbit-core`, `orbit-registry`, `orbit-runtime`, `orbit-web`.

Enforced by `scripts/architecture/check-dependency-direction.sh`; table in `ARCHITECTURE.md`.

Within the crate, layering depends on resolved-config admission in one direction: `layering` builds `ResolvedConfig` through its admission constructors, and production `resolved` code never names `layering`. The public `ResolvedConfig::load` is defined beside the layered loader in `crates/orbit-config/src/layering/load.rs`.

## Entry points

Start reading at `crates/orbit-config/src/lib.rs`.

Design intent: [docs/design/orbit-core/](../../docs/design/orbit-core/) — this page describes the code as it is; the design folder holds intent.

## Ownership by module

- `act_allow`: The `[[acts.allow]]` pre-approved command lines (operator acts §5.1): the shell-quoting word reader, the plain-line test, the word-by-word pattern matcher and entry admission for the `acts.allow` registry row; imports `orbit-common` and `orbit-types` only.
- `alias`: Read-time translation aliases for deprecated configuration spellings; imports `document`, `operation`, and `orbit-common`.
- `completion_hold`: Parsing and validation for `[[completion.hold]]` rules; imports `orbit-common` and `orbit-types` only.
- `crew`: Crew admission, task types, auto-effort policies, and weighted crew pools; imports `orbit-common` and `orbit-types`.
- `crew_defaults`: Built-in default crew registry leaf; imports `orbit-common` and `orbit-types` only.
- `document`: Admitted `config.toml` document paths, no-follow I/O, and TOML parsing below layering; imports `orbit-common` only.
- `experiment_keys`: Workflow keys explicitly admitted for task-local experiment overrides; imports `orbit-common` and `serde_json` only.
- `human_crew_seed`: Global `config.toml` seeding of the operator's human crew during `orbit init`; imports `crew_defaults`, `raw`, `resolved`, `store`, `orbit-common`, and `orbit-types`.
- `layering`: Workspace-over-global configuration merging and source provenance; also defines the public `ResolvedConfig::load` convenience method in `crates/orbit-config/src/layering/load.rs`; imports lower config modules, `resolved`, `orbit-common`, and `orbit-types`.
- `lock_modes`: Ordered per-path footprint lock modes (`workflow.lock_modes`); imports `orbit-common` and `serde` only.
- `memory_limit`: Grammar and parser for worker memory limits (`machine.worker_memory_*`); imports `std` and `serde` only.
- `operation`: Typed review timing and operation preferences; imports `document`, `orbit-common`, and `orbit-types`.
- `pilot_note`: Admission of `[workflow.pilot_notes.<label>]` instruction-file mappings; imports `document`, `tag_instructions`, `orbit-common`, and `orbit-types`.
- `persistence`: Resolved persistent artifact store paths derived from explicit roots; imports `orbit-types` and `serde_json` only.
- `plugin_enablement`: Workspace-scoped `[plugin_enablement]` toggle admission; imports `roots`, `document`, `orbit-common`, and `orbit-types`.
- `plugins`: Dynamically named `[plugins.<ns>]` configuration section admission; imports `jsonschema`, `orbit-common`, and `serde_json` only.
- `provider_limit`: Provider usage-limit admission settings (`workflow.provider_limit_*`); imports `orbit-common` and `orbit-types` only.
- `raw`: Private serde schema for dynamic crew tables and retired keys; imports `serde` and `std` only.
- `reader`: Configuration reads bound to the supplied environment snapshot; imports `layering`, `resolved`, `roots`, `store`, and `orbit-common`.
- `registry`: Admission registry (`define_config_settings!`) and snapshots for fixed `config.toml` keys; imports leaf config modules, `orbit-common`, and `orbit-types`.
- `regression_layers`: Ordered path classifier (`workflow.regression_layers`) for regression analytics; imports `orbit-common` and `serde` only.
- `resolved`: Consumer-facing `ResolvedConfig` view over admitted settings and policies; imports `alias`, `crew`, `crew_defaults`, `document`, `operation`, `persistence`, `pilot_note`, `plugin_enablement`, `raw`, `registry`, `review_skip_tags`, `tag_instructions`, `unknown`, `orbit-common`, `orbit-types` and `serde_json`, and never `layering`.
- `review_skip_tags`: Workspace `[workflow.review_skip_tags.<tag>]` admission; imports `document`, `tag_instructions`, `orbit-common`, and `orbit-types`.
- `roots`: Explicit global and workspace configuration directory roots (`ConfigRoots`); imports `std` only.
- `seed`: Rendering and writing a fresh default `config.toml`; imports `crew_defaults`, `layering`, `plugin_enablement`, `resolved`, `roots`, `store`, `orbit-common`, and `orbit-types`.
- `run_binding`: Validates global run bindings and loads protected role snapshots.
- `seeding`: `seeding.routines` and `seeding.auto_tasks` workspace default policy; imports `roots`, `document`, `orbit-common` and `serde_json`.
- `store`: Surgical, comment-preserving `config.toml` reads and atomic writes (`ConfigStore`); imports `crew`, `document`, `layering`, `operation`, `persistence`, `plugin_enablement`, `plugins`, `registry`, `resolved`, `roots`, `unknown`, `orbit-common`, `orbit-types` and `serde_json`.
- `tag_instructions`: `[workflow.tag_instructions.<tag>]` extra-instruction file mapping; imports `document`, `orbit-common`, and `orbit-types`.
- `unknown`: Forward-compatible diagnostics for unrecognized `config.toml` keys; imports `document`, `operation`, `registry`, `run_binding`, `tag_instructions`, `orbit-common` and `orbit-types`.

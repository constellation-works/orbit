---
type: context
summary: "Layered crate graph, dependency rules, stability tiers and scoping; per-crate detail lives in docs/architecture/"
last_validated: 2026-12-28
created_date: 2026-05-10
---

# Architecture

This page holds the layering rules and the crate edge table. What each crate owns, its modules
and entry points live in [`docs/architecture/`](docs/architecture/README.md), one page per
crate; design intent lives in `docs/design/`. Add crate detail there, not here.

Orbit is a Rust workspace of layered crates. **Lower layers never depend on higher ones.**
[`scripts/architecture/check-dependency-direction.sh`](scripts/architecture/check-dependency-direction.sh) reads Cargo
metadata and enforces manifest-declared `orbit-*` dependency rows from workspace crates. A new
Cargo dependency means updating that script and the table below in the same PR. The guard does
not inspect Rust compile-time asset reads: `orbit-runtime` embeds Core-owned tag instructions,
activity definitions and job workflows from `crates/orbit-core/assets/` in
[`crates/orbit-runtime/src/host/exec/assets.rs`](crates/orbit-runtime/src/host/exec/assets.rs)
(the catalog's canonical location is documented in
[`crates/orbit-runtime/AGENTS.md`](crates/orbit-runtime/AGENTS.md)); `orbit-mcp` inlines Web-owned
`marked.umd.js` and `purify.min.js` from `crates/orbit-web/assets/dashboard/vendor/` in
[`crates/orbit-mcp/src/adapter/presentation.rs`](crates/orbit-mcp/src/adapter/presentation.rs),
which Web also embeds in [`crates/orbit-web/src/assets.rs`](crates/orbit-web/src/assets.rs).
[`scripts/architecture/check-architecture-map.py`](scripts/architecture/check-architecture-map.py) enforces STD-02 §R43:
every workspace crate appears in the table below, every top-level module appears in its crate
page's `## Ownership by module` section, every code-formatted repository path exists, and every
crate root and top-level module opens on line 1 with a `//!` doc comment.

```text
Surfaces      orbit-cli (command/mcp) · orbit-web
Composition   orbit-cmd
Transport     orbit-mcp
Application   orbit-core
Runtime       orbit-runtime
Domain        orbit-engine · orbit-automation · orbit-agent · orbit-tools · orbit-store
              orbit-search · orbit-registry · orbit-config · orbit-clock
Kernel        orbit-exec · orbit-policy
Foundation    orbit-common · orbit-types
```

Domain crates own their data and transport. Application layers compose them. Kernel crates
expose reusable mechanisms and never depend back on a feature. `orbit-types` does no I/O;
its serde shapes are persisted contracts.

## Crates

| Crate | Tier | Owns | Depends on (internal) |
|---|---|---|---|
| [`orbit-types`](docs/architecture/orbit-types.md) | stable | I/O-free shared serde contracts, pure constructors, and narrow domain errors. | — |
| [`orbit-common`](docs/architecture/orbit-common.md) | stable | `OrbitError` and shared workspace mechanisms (fs, process, security, storage, protocol, governance, observability, text, migration, model defaults). | types |
| [`orbit-config`](docs/architecture/orbit-config.md) | internal | `config.toml` schema admission, workspace-over-global layering (ordinary keys override per key; replace-only security keys do not inherit from global once a workspace policy layer exists; `[machine]` is global-only), provenance, resolved views, atomic edits, and seeding over explicit roots. | common, types |
| [`orbit-policy`](docs/architecture/orbit-policy.md) | internal | Filesystem-profile policy resolution and deny-read/deny-modify path evaluation. | common, types |
| [`orbit-exec`](docs/architecture/orbit-exec.md) | internal | Sandboxed and supervised subprocess execution, capture, timeouts, and build/browser-kit environments. | common, types (dev: exec) |
| [`orbit-search`](docs/architecture/orbit-search.md) | internal | SQLite FTS5 lexical indexing and BM25 retrieval over task chunks refreshed post-lock with pending-repair deferral. | common, types |
| [`orbit-store`](docs/architecture/orbit-store.md) | stable | Record contracts, private file and SQLite drivers, concrete repositories, one-shot migrations, and store composition. | common, types (dev: store) |
| [`orbit-registry`](docs/architecture/orbit-registry.md) | internal | Machine identity, logical workspace catalog, local checkout/publication bindings, and registered remote hosts. | common, config, types |
| [`orbit-tools`](docs/architecture/orbit-tools.md) | internal | Built-in and external tool registry, plugin tool loading/execution, MCP tool rules, and the `gh` CLI contract. | common, exec, policy, types (dev: tools) |
| [`orbit-agent`](docs/architecture/orbit-agent.md) | internal | Provider CLI runtimes, request/response projections, and redacted audit blob sinks. | common, types |
| [`orbit-clock`](docs/architecture/orbit-clock.md) | internal | Host sweep clock (`clock.toml`, launchd/systemd templates, install, pause/resume, cadence, convergence, and health). | common |
| [`orbit-automation`](docs/architecture/orbit-automation.md) | internal | Deterministic scheduling domain for routines, auto-tasks, CEL condition triggers, delivery/review rules, and state checkpoints. | common, store, types |
| [`orbit-engine`](docs/architecture/orbit-engine.md) | internal | Activity/job execution engine, template/condition evaluation, sandboxed provider dispatch, and deterministic VCS/PR automation actions. | agent, common, exec, store, tools, types (dev: engine) |
| [`orbit-runtime`](docs/architecture/orbit-runtime.md) | internal | Runtime layers (`Base`, `Stored`, `Host`, `Run`), stores, event bus, audit, reservations, plugin host, host probes, and tool execution below application use cases. | common, config, engine, exec, policy, search, store, tools, types |
| [`orbit-mcp`](docs/architecture/orbit-mcp.md) | internal | Model Context Protocol transport over rmcp (stdio, TCP listener, SSH proxy, federated mux, toolsets, and presentation). | common, registry, tools, types (dev: mcp) |
| [`orbit-core`](docs/architecture/orbit-core.md) | internal | Apps, shared units, protocol adapters, workspace bootstrap, and composition over `orbit-runtime`. | automation, clock, common, config, engine, exec, registry, runtime, search, store, tools, types (dev: core, policy) |
| [`orbit-cmd`](docs/architecture/orbit-cmd.md) | internal | Shared command composition layer joining Core runtimes to machine-local Registry state for CLI and dashboard surfaces. | common, config, core, mcp, registry, runtime, store, tools, types |
| [`orbit-web`](docs/architecture/orbit-web.md) | internal | Axum HTTP API, embedded dashboard assets, and SSH tunnel connect/forwarding. | cmd, common, config, core, registry, types (dev: web) |
| [`orbit-cli`](docs/architecture/orbit-cli.md) | internal | Clap binary entry point (`orbit`), command dispatch, plugin CLI groups, audit middleware, and output formatting. | cmd, common, config, core, mcp, registry, types, web (dev: exec, tools) |

`desktop/` is the Tauri shell, a separate Cargo workspace outside this graph that depends on
no workspace crate.

Two crates depend on the external crate `cw-sandbox`, which holds the parts of a sandbox that know
nothing of Orbit: `orbit-exec` for confinement, which other crates reach through it, and
`orbit-runtime` for the plugin broker's socket, server and client transport. Both pin the same exact
version. Review holds this. A guard refuses the crate's `test-support` feature outside dev-dependencies.

Edge rules the guard enforces beyond the table:

- **Self dev-edges** (`dev: <self>`) only switch on the crate's own `test-support` feature for
  its tests. Test seams (scoped clocks, host fixtures, substitute workers, fixture `gh`) exist only
  behind `test-support` and are absent from shipped builds.
- **Core → Policy is dev-only.** Shipped code reaches policy through `orbit-runtime` and
  `orbit-tools`; a normal, build or target-normal `orbit-core` → `orbit-policy` edge fails the
  guard.
- **Surfaces reach a workspace only through `orbit-core`'s apps.** `orbit-core` exports
  `app`, `Core` and `Error` and nothing else, and `orbit-cli` and `orbit-web` have no edge,
  normal or dev, to `orbit-runtime`, `orbit-store` or `orbit-engine`, so a surface that names
  the runtime, the store or the engine does not compile. Their fixtures reach those crates
  through `orbit-core`'s `test-support` feature.
- **Composition names the kernel.** `orbit-cmd` → `orbit-runtime` exists because `orbit-cmd`
  implements the kernel's workspace-catalog trait and resolves roots before a workspace opens.
- **Other dev-edges** (CLI → Exec/Tools) exist for the sandbox broker integration test.
- **`rusqlite` in production** (`[dependencies]`) is confined to `orbit-store`, `orbit-search`
  and `orbit-common`; other crates may list it in `[dev-dependencies]` only.
- **Internal layer and app chains.** `orbit-runtime` enforces `base < stored < host < run` with no
  other top-level module in `crates/orbit-runtime/src`; `orbit-core` enforces the declared total
  order and declared app-to-app names in [`docs/architecture/orbit-core.md`](docs/architecture/orbit-core.md#app-order)
  via `scripts/architecture/app_order.py`.
- **Single environment capture and composition-only store opens.** `clippy.toml` disallows
  `std::env` readers outside `Env::capture` and `Store::open` outside composition;
  [`scripts/architecture/check-architecture-ratchet.py`](scripts/architecture/check-architecture-ratchet.py)
  unconditionally bans global environment accessors. The `Role` worker field and the
  underlying `OwnerRoute` stay private to `orbit-runtime` by Rust visibility; the engine host
  sees only the resolved `WorkerClaim` projection (bound run and task), while the full
  binding stays available through the public claimed-owner routing API
  (`Run::claim_owner()` / `ClaimOwner::binding()`).
- Dependencies declared in `[workspace.dependencies]` are inherited in member manifests with
  `workspace = true`.

Inside `orbit-store`, `crates/orbit-store/src/driver/file` and `crates/orbit-store/src/driver/sqlite` are private, implement one technology
each and never import each other; SQLite writer connections stay private to their driver. Record shapes live in `contract`, concrete per-record repositories live in `repository`, `boundary` holds only the task commit protocol across canonical files, the registry index and host reservations, `claim` owns `TaskCoordination` execution-claim rules, and `task` exposes `TaskV2Store` and its handles.
The `migrate` layer runs import, export, repair and layout upgrades, and each store type provides its constructors. The same
guard enforces the tiered order `contract < driver < {store, file_store, repository} < boundary < claim < task < migrate`, where the facades and the repositories they hand out form one tier and may import each other; see [orbit-store](docs/architecture/orbit-store.md).

## Stability tiers

Each crate declares `stability` under `[package.metadata.orbit]` in its `Cargo.toml`.
[`scripts/architecture/check-stability.sh`](scripts/architecture/check-stability.sh) fails if the marker is missing or
invalid. There is no automated API diff; the tier signals refactor scope to reviewers.

- **stable**: breaking changes need owner sign-off.
- **experimental**: free to refactor, and downstream depends at its own risk.
- **internal**: refactor freely.

## Scoping rules

Orbit has two roots: global `~/.orbit/` and the workspace `.orbit/`. When registered
repositories share one data root, the selected workspace binding scopes runtime identity and
every workspace-only artifact below.

| Artifact | Strategy | Notes |
|---|---|---|
| Tasks, job runs, run traces | Workspace only | Per-repo backlog and execution artifacts |
| Search index | Workspace only | Lexical task index |
| Activities, jobs, skills | Merge by key | Global defaults, workspace overrides by name |
| Policies | Merge by key | Workspace overrides profiles; global deny rules accumulate |
| Command audit | Global only | One authoritative SQLite trail |
| Global defaults stamp | Global only | Lets a warm open skip re-hashing managed catalogs |

## Product identity

Orbit is the only supported application profile. A `.orbit-product` marker, checked in
[`app::workspace::product_profile`](crates/orbit-core/src/app/workspace/product_profile.rs),
stops another product from initializing or reconciling an Orbit root. A second profile would
have to be fixed before state opens and carried through every entry point, not filtered in
tool discovery.

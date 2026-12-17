---
title: Architecture Restructure — Design
owner: claude
created_date: 2026-11-25
updated_date: 2026-12-14
last_validated: 2026-12-14
status: Accepted
feature: architecture-restructure
doc_role: design
type: design
summary: How Orbit is structured after the architecture restructure — surfaces hold an opaque Core, apps by subject behind one exec chokepoint, a four-layer runtime built on demand, split engine host traits, concrete repositories behind Snapshot and Tx, one environment capture, and the gates that hold it.
tags: [architecture-restructure, orbit-core, orbit-store, orbit-runtime, architecture]
paths: ["crates/orbit-core/**", "crates/orbit-runtime/**", "crates/orbit-store/**", "crates/orbit-engine/src/context/hosts/**", "crates/orbit-cmd/**", "crates/orbit-common/src/env_vars.rs"]
related_features: [orbit-core, operations-as-data]
related_artifacts: [ORB-28318, ORB-28362, ORB-28364, ORB-28455, ORB-28456, ORB-28457, ORB-27886, ORB-17906, ORB-15932, ORB-10358]
---

# Architecture Restructure — Design

This doc describes Orbit's built architecture after phases 0–7 of the restructure ([ORB-28362] through [ORB-28457]). Follow-ups [ORB-36485], [ORB-36486] and [ORB-36487] are done; §10 records the execution boundary. The decisions are in [4_decisions.md](./4_decisions.md), the proposal-time alternatives in [3_vision.md](./3_vision.md), and the pre-restructure baseline measurements in [1_overview.md](./1_overview.md).

## 1. The architecture in one picture

```text
orbit-cli · orbit-web        surfaces: parse, call one exec, render
  holds: Core (opaque)         cannot name the runtime, the store or the engine

orbit-cmd                    composition: opens a Core for a selected workspace and supplies host/doctor ports

orbit-core                   the apps and shared units
  app/<subject>/               Command, Outcome, private App impl, public exec -> orbit_core::Error, flows, rules, ports
  app/exec/                    the one chokepoint: caller, operation, admit, audit
  app/port.rs                  binds each port between apps to its implementation
  unit/<subsystem>/            shared subsystems below composing apps (admission, distributed, pull_drain, landing, …)
  migrate/                     one-shot data migrations (tool_name, task_bundle)
  adapter/                     implements the engine's and the tool registry's host traits by calling apps
  bootstrap/                   workspace initialization, managed asset seeding, startup migrations
  composition/                 builds the runtime layers on demand and the Core

orbit-runtime                the runtime: four layers, each adding a capability; used only by orbit-core and orbit-cmd
  base/                        Base: env, config, paths, actor, clock, events, the process's role
  stored/                      Stored: Base + the opened workspace and the stores
  host/                        Host: Stored + this machine as a place work runs
  run/                         Run: Host + the run this process carries

orbit-engine · orbit-tools   call up through host traits they own

orbit-store                  persistence
  contract/                    record shapes and query parameters; no trait, no rule
  repository/                  one concrete repository per record, reached through snapshot.<record>() and tx.<record>()
  driver/                      one private module per storage mechanism: file, sqlite/{host,task_index,authority}
    sqlite/<database>/schema/  one module per table, and mod.rs as the one ordered step list
  boundary/                    the task commit protocol (sections, commit, apply, recovery)
  claim/                       execution-claim rules (TaskCoordination)
  task/                        the task record store (TaskV2Store and its handles)
  migrate/                     import, export, restore, reindex, repair, layout upgrade
  store.rs · file_store.rs     read() and write() facades
```

The call path of every operation, from every entry:

```text
CLI command ─┐
HTTP handler ─┼─> app::<subject>::exec(&core, Command) ─> audit guard ─> authorize ─> flow(rt, …)   rt is the lowest layer the flow needs
tool / MCP  ─┘                                                                        │
engine callback ─> adapter::engine_host ─> app::<subject>::<flow>(rt, …) ────────────┤
                                                                                      v
                                                       rt.store().read() / .write(|tx| tx.<record>()…)
```

## 2. Surfaces hold a `Core` and call `exec`

`orbit-core`'s public face is three items (`crates/orbit-core/src/lib.rs`, closed in [ORB-28417]):

```rust
pub mod app;                 // one module per subject
pub use composition::Core;   // opaque: no public field, no public method
pub use error::Error;
```

A surface handler parses input, calls one app's `exec`, and renders the outcome:

```rust
let command = task::Command::Add(new_task_from(args));   // parse
let outcome = app::task::exec(&core, command)?;           // one operation
render(outcome)                                           // render
```

- `Core` (`crates/orbit-core/src/composition/core/mod.rs`) is what composition returns for one opened workspace [ORB-28396]. The CLI receives it through `ExecuteCore`, the dashboard caches `Arc<Core>` per workspace (`WsCore`) [ORB-28415], and the MCP server caches `Arc<Core>` (`ServerMcpHost`). A surface cannot call a method on `Core`, because it exposes none.
- `orbit-cli` and `orbit-web` have no Cargo edge (normal or dev) to `orbit-runtime`, `orbit-store` or `orbit-engine`, so a surface that names the runtime, store or engine does not compile [ORB-28417]. That crate edge replaces the former CLI import-guard script and the surface counts of the architecture ratchet.
- A type or function a surface names is re-exported from the app that owns its subject ("Surface re-exports" in `app/<subject>/mod.rs`). Dashboard read models (`query_task_rows`, `delivery_attention_map`, `list_job_runs`, decision listings, metrics) are read commands of the app that owns the data, returning the model as `Outcome`.
- The CLI entry (`crates/orbit-cli/src/entry/run.rs`) parses argv, opens `Core` through composition, dispatches and renders; it does not authorize or audit, and the former `audit_middleware.rs` is deleted [ORB-28407]. `InvocationAuditScope` (`crates/orbit-core/src/app/exec/audit/scope.rs`, publicly exported through `app/invocation.rs`) settles each invocation's row after rendering and writes the row of one that never reached an `exec`.
- Every app's public `exec` returns shared `orbit_core::Error`; a private `App::Error` may be app-specific and is converted by `app/exec/`.
- The tool path keeps its JSON entry: the operation registry's handler match in `adapter/tool_host/dispatch.rs` calls `app::<noun>::exec` [ORB-28406], so typed surfaces and JSON tool calls end in the same function.
- `orbit-cmd` implements `orbit-runtime`'s workspace-catalog trait and resolves roots before opening a workspace, so it keeps a direct `orbit-runtime` edge.
- Under the dev-only `test-support` feature, internal `orbit-core` modules stay public (hidden from docs) for integration fixtures, and `test_support` re-exports `orbit-store` and `orbit-engine` for CLI and dashboard fixtures.

## 3. Apps: one unit per subject

`crates/orbit-core/src/app/<subject>/` holds one unit per subject a user can name (STD-02 §R45):

```text
app/task/
  mod.rs     Command, Outcome, private App impl, public exec; re-exports what sibling apps may call
  add.rs     one flow per command
  list.rs
  rule.rs    pure decisions the flows share
  port.rs    traits this app owns for what it needs from above or outside
```

```rust
/// What the task app can be asked to do.
pub enum Command { Add(NewTask), List(Filter), Show(TaskId), /* … */ }

/// What a command produced.
pub enum Outcome { Added(Task), Listed(TaskList), Shown(TaskDetail), /* … */ }

/// Run one command: audit it, authorize it, and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, Error> {
    app::exec::run::<TaskApp>(core, command)
}
```

- **The chokepoint** (`app/exec/`, split in [ORB-28970]) builds the operation and selects the caller-appropriate audit before admission so refusals are recorded. It authorizes the command against the operation's governance row, runs the flow, converts `App::Error` into shared `orbit_core::Error`, and finishes the audit. Command-line `audit` commands opt out of the invocation row so reading or pruning the audit log does not add a row, while governed commands such as `audit prune --confirm` still authorize and record refusals.
- **Flows are functions** in private child modules, taking the lowest runtime layer they need (`&Base`, `&Stored`, `&Host`, or `&Run`, §4). Module privacy enforces the boundary between subjects: a sibling app can call only what `mod.rs` exports.
- **`Command` and the operation registry.** For nouns in the operation registry, the spec in `orbit-common` stays the cross-surface contract, and `Command` carries the typed form or registry verb invocation. Nouns not yet in the registry keep their hand-written CLI surfaces and call their app's `exec`; moving a noun into the registry stays with operations-as-data [ORB-15932].
- **Apps, subsystem units and migrations.** Subjects a user names are apps under `crates/orbit-core/src/app/` (`agent`, `attention`, `audit`, `auto_task`, `automation`, `codebase`, `config`, `consensus_policy`, `doctor`, `drain`, `experiment`, `friction`, `gc`, `host`, `inventory`, `lease`, `notice`, `plugin`, `remote_command`, `resident`, `review`, `routine`, `run`, `search`, `skill`, `task`, `tool`, `update`, `workspace`). Shared machinery with its own identity sits beside them under `crates/orbit-core/src/unit/` (`admission`, `backlog_forecast`, `change_watch`, `crew_pool`, `distributed`, `executor`, `friction`, `host_label`, `landing`, `managed_asset`, `pull_drain`, `routine_sweep_lock`, `seeding_policy`, `statistics`, `store_opener`, `sweep_filing`, `tag_instruction`, `workspace_auto`). One-shot data migrations live under `crates/orbit-core/src/migrate/` (`task_bundle`, `tool_name`). The former `application/` and `application/contracts/` trees are deleted [ORB-28450]. Every app and unit is mapped in [`docs/architecture/orbit-core.md`](../../architecture/orbit-core.md#app-order) and checked by `scripts/architecture/check-architecture-map.py`.

### The chokepoint's structure

Built in [ORB-28970] (and completed by [ORB-28415] removing `orbit-web`'s duplicate dashboard audit writer), `app/exec/` is one chokepoint with three stages, each in its own file:

```text
app/exec/
  mod.rs            App and run(): admit, with the audit around it
  caller.rs         Caller: who is asking, and how that resolves to CallerCapabilities
  operation.rs      Operation: a command's identity, what it requires, how its row is attributed
  admit.rs          the one place a command is authorized
  audit/
    mod.rs          which row a caller is owed, and the fields every row shares
    invocation.rs   the command-line row and its drop guard
    dashboard.rs    the dashboard.operations row
app/task/audit.rs   the task.mutation row, in the app that owns it
```

```rust
pub(crate) fn run<A: App>(core: &Core, command: A::Command) -> Result<A::Outcome, Error> {
    let operation = A::operation(&command);
    let audit = audit::start::<A>(core, &operation, &command); // first, so a refusal is recorded
    let result =
        admit::decide(core, &operation).and_then(|()| A::run(core, command).map_err(Into::into));
    audit.finish(core, &result);
    result
}
```

- **The caller rides on `Core`.** `Caller` represents a command line, a dashboard session with its grants, or a tool call. For HTTP requests, `WsCore::over` in `orbit-web` calls `RegisteredRuntimeFactory::core_for_request` (`composition::core_for_request`) to derive a `Core` sharing the cached workspace with the request's session flag. `Core::within_tool_entry` derives one for a tool call. A server `Core` with no session carries no grant.
- **Declarative requirements and record-dependent checks.** `Operation::requires`, `requires_if`, and `require_native_operator` declare authorization requirements checked in order by `admit::decide`. When a requirement depends on a stored record (for example resuming a run that requested completion authority), the flow declares that requirement on a nested run command with no additional command or audit row. The executor admits it through the same decision function.
- **Typed refusal.** For dashboard sessions, `admit` returns `OrbitError::AuthorizationDenied(AuthorizationDenial)`, which `orbit-web` maps to its HTTP 403 body. Command-line callers keep `OrbitError::CapabilityDenied(message)` and the runtime authorization event.
- **Early admission before opening a workspace.** `app::lease::admit(session, &command)` and `app::run::admit_dashboard_replay(session)` (and `dashboard_access` where a handler refuses before reading a body or opening a workspace) run the same session decision without a `Core` and record nothing; the chokepoint still authorizes the command when it reaches `exec`.
- **Caller-chosen audit.** `audit::start` selects the command-line invocation row, the command's declared dashboard row (`Operation::dashboard_row` or `App::dashboard_row` when the row records the admitted outcome), the task app's `session_audit` (`task.mutation`), or none for an already-audited tool call. `unattributed_row` fills the shared fields.
- **Outside the chokepoint.** `host`, `inventory`, `update` and `drain` have no `exec` (the first three open no workspace; `drain` builds commands executed through `app::run::exec`). `host::admit_dashboard_edit` and `host::dashboard_edit` declare `host.edit` operations to the global execution boundary, which admits them and records `dashboard.operations` rows through its private guard. Replica registration also declares its global row there; its pre-body authorization remains an unaudited preview. Council and child lifecycle evidence use closed recorded-operation variants; [the boundary decision](4_decisions.md#authorization-and-audit-stay-behind-the-execution-boundary) explains the retained subsystem and fixture entry points.

### The remote command app

`crates/orbit-core/src/app/remote_command/` ([ORB-28971]) owns the `command` noun (`orbit.command.exec`, `Operation::command("command", "exec")`), called by `adapter/tool_host/command_tools.rs`. `mod.rs` holds `Command::Exec`, `Outcome`, the private `RemoteCommandApp` implementation and public `exec(&Core, Command) -> Result<Outcome, crate::Error>`; `flow.rs` holds the flow and `argv` check. It is named `remote_command` (matching the runtime mechanism) to avoid colliding with every app's `Command` type and `adapter/command/`.

### Leases and lock contention

- **`app/lease/` ([ORB-28986])** owns the path-lease subject (`request`, `renew`, `expand`, `release`, `show`, `list`, `check`, `notices`, Unix-socket `Intake`, and `LeaseNoticeFeed`), called by `crates/orbit-web/src/api/leases.rs` and `api/lease_notices.rs`. `mod.rs` holds one `Command` variant per verb, `Outcome`, the private `App` impl, `admit` for pre-open `DASHBOARD_LEASE_WRITE` admission, and public `exec`; `flow.rs` delegates to `orbit-runtime`'s `stored/locks/lease`. Although path leases are parked on the CLI and MCP surfaces, keeping them in their own app keeps `app::run` focused on run, job, script and pipeline commands.
- **`app::task` lock contention ([ORB-28987])** owns `orbit task locks contention` (`Operation::command("task", "locks-contention")`) as `Command::Contention` beside `Command::Flow`, keeping CLI-only reads out of the dashboard's `Command::Read`. `app::run`'s `lock_holders.rs` stays in `app::run` because it renders lock holders for `orbit run show`.

### Run metrics in the run app

Run reliability, cost and knowledge metrics live in `app::run` ([ORB-28962], [ORB-28963], [ORB-28415]):

- `app/run/reliability/` holds the reliability read flows and their pure `rule` aggregation module (`Command::fleet_reliability`).
- `app/run/summary.rs` holds the historical knowledge aggregation (`Command::knowledge_metrics` for `GET /api/metrics/knowledge`).
- `app::run` re-exports the cost, spend, reliability and knowledge summary types backed by `orbit-runtime`'s `run::cost` mechanism (`Command::cost`).
- `app/run/dashboard.rs` serves the six invocation-store dashboard routes (activity, tool, task and orchestrator metrics, invocation list, and `POST /metrics/invocations` via `Command::ingest_invocation`, which keeps its ordinary-write origin check with no operator requirement or audit row).

## 4. The runtime: layers that each add a capability

`orbit-runtime` holds mechanisms only, has no dependency on `orbit-core`, and is structured as four concrete layer structs, each holding the layer below it ([ORB-28387]–[ORB-28395], [ORB-28455]):

| Layer | Adds | An operation that needs it |
|---|---|---|
| `Base` | captured `Env`, resolved configuration, paths, actor, clock, event log, process `Role` | every operation (for example a workspace-scoped config file read) |
| `Stored` | opened workspace, stores (`Store`, `TaskV2Store`, `FileStore`), task access chosen by role | one that reads or writes a record (`orbit task show`) |
| `Host` | this machine as a place work runs: PR forge, load and resource probes, admission policy, command and sandbox execution, plugins | one that starts, validates or lands work (`orbit run ship`) |
| `Run` | the run this process carries: drain owner transport, `ClaimOwner`, execution helpers, step recovery, cost accounting | code inside a drain or a worker |

- **Flows name the lowest layer they need.** `fn show(rt: &Stored, id: TaskId)`, `fn ship(rt: &Host, …)`. Lower layers are reached explicitly via `rt.base()`, `rt.stored()`, `rt.host()`; there is no `Deref` between layers, so a flow taking `&Stored` cannot reach the forge or engine host. Pass B ([ORB-28451]–[ORB-28454]) narrowed every flow and port binding in `orbit-core` to its lowest layer.
- **Layers are built on demand ([ORB-28455]).** `Core` holds `Base` and constructs `Stored`, `Host` or `Run` on first request, sharing successful opens across clones. A file-only scoped configuration read uses `Base` alone and opens no database; effective `orbit config show` requests persisted review switches and health on demand; command-line invocation auditing opens `Stored` independently; `orbit task show` starts no resource monitor; nested tool calls and workers retain a ready `Run`. The [optional-field inventory](../../architecture/orbit-runtime.md#optional-values) explains which data can be absent.
- **Process role resolved once in `Base` ([ORB-28390]–[ORB-28393]).** `Base` resolves `Role` (operator, drain owner, worker, or replica checkout) once from `Env` and the workspace binding. `Stored` builds `Stored::task()` for that role (local store, owner projection for a claimed worker, or write-refusing replica). Routed tool calls from a claimed worker use `Run::claim_owner()` (`run/transport.rs`, [4_decisions.md](./4_decisions.md#a-workers-routed-tool-calls-get-their-own-path-in-run)).
- **Side capabilities open on first use.** `OrbitStores::lexical_index` (`semantic.db`), `Stored::recovery_authority` (`authority.db`), `Host::plugin_broker`, the forge, signal probe and resource monitor initialize lazily on first access.
- **No runtime wrapper or kernel callback.** `OrbitRuntime`, `RuntimeKernel`, `ApplicationPort`, its static and `from_kernel_ref` are all deleted ([ORB-28395], [ORB-28455]).

### The crate's structure

The top level of `crates/orbit-runtime/src/` consists solely of `lib.rs` and the four layer directories:

```text
orbit-runtime/src/
  lib.rs                   exports Base, Stored, Host and Run
  base/                    what every operation has (config, path, actor, role, event, policy, binding, open)
  stored/                  Base + opened workspace, stores, task_access, job_runs, workspace, audit, recovery_authority, locks, friction
  host/                    Stored + forge, signal, service_environment, resource, admission, probes, exec, plugin, open
  run/                     Host + worker_coordination, transport (ClaimOwner), engine, recovery_decision, run_input, upgrade_handover, cost, task_coupling
```

`scripts/architecture/check-dependency-direction.sh` enforces the one-way chain (`base` names none of the higher layers, `stored` names only `base`, `host` names only `base` and `stored`, `run` names any lower layer) and refuses any top-level module outside `base`, `stored`, `host`, `run`, `lib.rs` and test code [ORB-28456].

## 5. Calls between apps

- **One declared order over every app and subsystem unit.** [`docs/architecture/orbit-core.md`](../../architecture/orbit-core.md#app-order) lists every frame module, binder, unit and app in one total order (STD-02 §R39). `scripts/architecture/check-dependency-direction.sh` enforces it as a plain import check (`app_order.py check-order` and `check-names`), with no method-name derivation.
- **Downward**, an app calls items re-exported from a lower app's `mod.rs` (never the lower app's `exec` from inside a flow, which would authorize and audit twice).
- **Upward**, a lower app or unit defines a caller-owned port trait (STD-02 §R42), implemented by a higher app or unit and bound in `crates/orbit-core/src/app/port.rs`, the sole file exempt from the order so it can name both sides.

### App tiers

Approved in [ORB-31016], declared and gated in [ORB-31022], cleaned of all wrong-direction edges through [ORB-31738] (including moving run-to-drain composition into `app::drain` in [ORB-31032]), and promoted from ratchet to hard gate in [ORB-28456]:

| Tier | What it is | May name |
|---|---|---|
| Frame | `exec`, `invocation`, `tool_call`, `tool_fields`: what every app runs against (STD-02 §R43). Not apps | no app |
| Leaf app | An app that stands alone (`remote_command`, `skill`, `tool`, `update`, `inventory`) | no app |
| Core app | `task < run < automation < review`, the chain the others are built on | leaf apps, and core apps before it |
| Composing app | Every other app, ordered among themselves | leaf and core apps, and composing apps before it |

- **Enforcement.** `check-dependency-direction.sh` runs `app_order.py check-order` (forbidding any app, frame module or unit from naming an app or unit on a later row, or a leaf/frame from naming any app) and `app_order.py check-names` (requiring every production app-to-app import to match the source app's declared `Names` cell). `check-architecture-map.py` keeps the table in `docs/architecture/orbit-core.md#app-order` and each app's `//! Tier: <tier>. Names: <apps>.` doc line in sync, and requires every non-exempt app's `mod.rs` to expose `Command`, `Outcome` and a public `exec` (exempt with reasons: `drain`, `host`, `inventory`, `update`).
- **Flat directory layout.** Tiers are checked metadata rather than subdirectories under `app/`, keeping surface paths (`orbit_core::app::<subject>`) stable when an app's tier changes ([4_decisions.md](./4_decisions.md#apps-sit-in-three-tiers-above-a-frame)).
- **Scope.** Path checks cover production code, not `tests/`.

## 6. Host traits

Lower crates call up into `orbit-core` through narrow host traits they own ([ORB-28408]–[ORB-28414]):

- **`orbit-engine`'s `RuntimeHost`** is split along its five capability groups (`RunLifecycle`, `ReviewGate`, `HostEnvironment`, `Dispatch`, `Recovery`, under `crates/orbit-engine/src/context/hosts/runtime_host/`) with run settings supplied through `HostEnvironment`, and `RuntimeHost` as their supertrait for whole-job dispatchers (`execute_action`, `execute_engine_action`, job/activity dispatch) [ORB-28408].
- **Values instead of getters.** `adapter::engine_host::EngineHost` resolves `RunSettings` once when constructed and exposes it through `RuntimeHostRunSettings`; `HostEnvironment` holds no settings getters [ORB-28409].
- **Narrower bounds and adapter implementation.** Engine helpers bound only the capability traits they use ([ORB-28411]–[ORB-28413]), and `adapter::engine_host::EngineHost<'_>` holds `&Run` as the sole production implementor [ORB-28410]. Test doubles compose per-trait test-support defaults (`impl_test_host!`); the former duplicate `NullRuntimeHost` trait and its method-count ratchet are deleted [ORB-28414].
- **`orbit-tools`' `OrbitToolHost`** is implemented by `CoreOrbitToolHost` holding a tool-entry `Core`. **`orbit-mcp`'s `McpHost`** is implemented in `orbit-cli` (`ServerMcpHost`) and dispatches through app `exec` entries.

## 7. Store

`orbit-store` is organized around concrete per-record repositories behind one read and one write facade ([ORB-28372]–[ORB-28386], plus the six-slice task-boundary split in [ORB-32779]–[ORB-32784] and [Store boundary spec](./specs/store-boundary.md)):

```text
orbit-store/src/
  contract/                 record shapes and query parameters; no backend trait, no rule
  repository/<record>.rs    concrete per-record SQL/file repositories, plus task_bundle, task_index, task_reservation, journal/coordination/census rows
  driver/
    sqlite/
      host/                 orbit.db: file name, open, pragmas, read pool, ledger, schema/
      task_index/           tasks/index.sqlite: open, pragmas, ledger, schema/
      authority/            authority.db: open, pragmas, ledger, schema/
    file/                   task bundle layout, locks, atomic writes, file-backed directories
  boundary/                 task commit protocol: sections, commit, apply, recovery (interprets no coordination payload)
  claim/                    execution-claim rules (TaskCoordination)
  task/                     TaskV2Store and its document, history, artifact and reservation handles
  migrate/                  import, export, restore, reindex, repair, layout upgrade
  store.rs                  Store::read() -> Snapshot and Store::write(|tx| …)
  file_store.rs             FileStore::read() -> FileSnapshot and FileStore::write(|tx| …), plus AutoTaskStore
```

- **One read path and one write path.** `Store::read()` opens a pooled `BEGIN DEFERRED` read view (`query_only=ON`); `Store::write(|tx| …)` runs one `IMMEDIATE` transaction over a writer connection private to `driver/sqlite/host/connection.rs` [ORB-28372], [ORB-28386]. Repository write methods exist only on `Tx`, so a production SQLite write outside `Store::write` does not compile. Two documented second paths remain for specific invariants (`Store::append_audit_event_at_path` and `visit_blob_reference_text`). File-backed records (`executor_def`, `policy_def`, `session_log`, `skill`) and `AutoTaskStore` follow the same `FileStore::read`/`FileStore::write` facade.
- **Concrete repositories, no `*Backend` traits.** All 32 `*Backend` traits are deleted [ORB-28386]; callers hold `Store`, `FileStore`, `TaskV2Store` and `TaskCoordination`. Domain rules for review, automation, incidents and job runs execute inside `Store::write` in `orbit-core`, `orbit-automation` and `orbit-runtime`.
- **Single migration ledger, store schema directories.** All five SQLite databases (`orbit.db`, `tasks/index.sqlite`, `authority.db`, `semantic.db` in `orbit-search`, and `lease-tokens.db` in `orbit-auth`) use the shared SQLite migration ledger in `orbit-common` [ORB-28373]. Only the three `orbit-store` databases (`orbit.db` in `crates/orbit-store/src/driver/sqlite/host/`, `tasks/index.sqlite` in `crates/orbit-store/src/driver/sqlite/task_index/`, and `authority.db` in `crates/orbit-store/src/driver/sqlite/authority/`) organize ordered migrations in `schema/` directories. Each `schema/mod.rs` is an ordered step list and defines no `fn`, `struct` or `enum`; `scripts/architecture/check-dependency-direction.sh` enforces that rule for `orbit-store`'s SQLite drivers [ORB-28381], [ORB-28384], [ORB-28385]. The other two ordered migration modules remain single files: `semantic.db` uses `crates/orbit-search/src/lexical/migration.rs`, and `lease-tokens.db` uses `crates/orbit-auth/src/store/schema.rs`.
- **Composition-only `Store::open` and confined `rusqlite`.** `clippy.toml` bans `Store::open` outside composition [ORB-28383], [ORB-28670]. Production `[dependencies]` confine `rusqlite` to `orbit-store`, `orbit-search`, `orbit-auth` and `orbit-common`, enforced by `check-dependency-direction.sh` [ORB-28386] (`orbit-core`, `orbit-cli`, `orbit-mcp` and `orbit-web` list `rusqlite` in `[dev-dependencies]` only for test fixtures).
- **Acyclic internal store graph.** `check-dependency-direction.sh` enforces `contract < fs < driver < store, file_store < repository < boundary < claim < task < migrate` [ORB-32779]–[ORB-32784]. Store construction lives directly on store types (former `compose/` deleted). Execution-claim rules remain in `claim/` (`TaskCoordination`) pending the open operator choice in [Store boundary spec](./specs/store-boundary.md#choices-for-the-operator) (restated as an `STD-02@5 §R40` deviation in [orbit-core/4_decisions.md](../orbit-core/4_decisions.md#post-restructure-standing-against-std-02)).

## 8. Environment

Built in [ORB-28365]–[ORB-28371], [ORB-28646], [ORB-28647], [ORB-36432] and [ORB-36485]:

- **`crates/orbit-common/src/env_vars.rs`** is the single declaration of fixed process environment variables and generates the [environment reference](../../config/01-environment.md). Local `*_ENV` constants are folded into it [ORB-28366]. Test hooks (`ORBIT_TEST_*`) are gated behind tests / `test-support` (plus debug CLI durability/fixture hooks).
- **Single capture at startup.** Each binary's `main` calls `Env::capture()` (`crates/orbit-common/src/env.rs`) once before logging starts and passes the immutable snapshot into composition [ORB-28365], [ORB-28647], [ORB-36432]. `Base` and composition carry resolved settings down to runtime, engine and tool code.
- **Resolved values flow down.** `Base` holds environment-derived settings and shares the inputs for delivery, provider launch and command supervision through `RunSettings`. Configuration and script grants resolve names against the same snapshot, and agent launches use their admitted child policy [ORB-36485].
- **Gates.** `clippy.toml` disallows `std::env::{var, var_os, vars, vars_os, set_var, remove_var}` outside `Env::capture` [ORB-28371]. The static snapshot and its free global accessors are deleted and unconditionally banned by `scripts/architecture/check-architecture-ratchet.py` [ORB-36432].

## 9. Composition and `orbit-cmd`

`orbit-cmd` is the composition tier joining `orbit-core` to the machine-local host/workspace registry:

- **Workspace opening.** `RegisteredRuntimeFactory` (`crates/orbit-cmd/src/registry/`) opens a selected registered checkout via `orbit_core::app::workspace::Opening` and returns only an opaque `Core` [ORB-28416].
- **Pre-open routing.** `PreOpenWorkerBinding` (`crates/orbit-cmd/src/registry/runtime/selection.rs`) lazily restores the protected worker binding per root (global root for claimed-owner calls, bootstrap and host routing; generation root for MCP) and routes a claimed worker's call to its bound checkout before a workspace opens [ORB-28407], [4_decisions.md](./4_decisions.md#composition-routes-the-workspace-before-it-opens).
- **Apps moved out, ports and residuals kept.** `doctor`, `host`, and `browser_kit` core flows moved into `orbit-core` apps ([ORB-28404], [ORB-28405]); `orbit-cmd` implements their host-level ports (`doctor_host`, `hosts`, `worker_coordination`, `workspace_catalog`). Non-construction command modules (`agent_rules`, `linux_host`, `log_format`, `mcp_client`, `migrate`, `task`, `update`, `workspace_rebind`, `workspace_removal`) remain in `orbit-cmd`, restated as a standing `STD-02@5 §R2` deviation in [orbit-core/4_decisions.md](../orbit-core/4_decisions.md#post-restructure-standing-against-std-02).

## 10. Gates

Each architectural rule is held by the strongest mechanism available (STD-02 §R6):

| Rule | Gate | Mechanism |
|---|---|---|
| A surface cannot name the runtime, the store or the engine | `orbit-core` exports `app`, `Core`, `Error` only; `orbit-cli` and `orbit-web` have no edge to `orbit-runtime`, `orbit-store` or `orbit-engine` | crate edge and visibility ([ORB-28417]) |
| An app exposes `Command`, `Outcome` and public `exec` returning shared `orbit_core::Error`; flows are private | public entry signatures and private child modules; `check-architecture-map.py` enforces `Command`, `Outcome`, `exec` (exempt: `drain`, `host`, `inventory`, `update`) | Rust visibility and `check-architecture-map.py` ([ORB-31022]) |
| Apps and subsystem units follow one declared acyclic order | every production import respects `docs/architecture/orbit-core.md#app-order` and each app's `mod.rs` `Tier`/`Names` doc line; no method-name derivation | `check-dependency-direction.sh` (`app_order.py check-order`, `check-names`) and `check-architecture-map.py` ([ORB-31022], [ORB-28456]) |
| Every operation is authorized and audited once through `app/exec/` | raw admission and row writers and the global audit guard are private to `app/exec/`; flows declare operations, invocation settlement lives inside the boundary; retained preflight, subsystem and fixture entry points have explicit contracts ([decision](4_decisions.md#authorization-and-audit-stay-behind-the-execution-boundary)) | Rust visibility; scratch compilation refuses calls from another app ([ORB-36487]) |
| A SQLite write happens in one transaction | writer connection private to `driver/sqlite/host/connection.rs`; write methods take `&Tx` | Rust visibility ([ORB-28386]) |
| Store units import in one acyclic order and `schema/mod.rs` holds only steps | `contract < fs < driver < store, file_store < repository < boundary < claim < task < migrate`; no `fn`/`struct`/`enum` in `schema/mod.rs` | `check-dependency-direction.sh` ([ORB-28373], [ORB-32779]–[ORB-32784]) |
| Only SQLite-owning crates depend on `rusqlite` in production | `rusqlite` in `[dependencies]` restricted to `orbit-store`, `orbit-search`, `orbit-auth`, `orbit-common` | `check-dependency-direction.sh` ([ORB-28386]) |
| A flow reaches only its runtime layer and below | each layer struct holds only the layer below with no `Deref`; `OrbitRuntime`/`RuntimeKernel`/`ApplicationPort` deleted | Rust types and visibility ([ORB-28395], [ORB-28455]) |
| Runtime layers follow one order with no extra top-level modules | `base < stored < host < run` chain and no other top-level module in `orbit-runtime/src` | `check-dependency-direction.sh` ([ORB-28388], [ORB-28389], [ORB-28456]) |
| The process role is resolved once and the role field and owner route stay private | `Role` in `base/role.rs` keeps the worker invocation in a private field and answers facts (`is_worker`, `claimed_run`, `claimed_task`); the underlying `OwnerRoute` stays crate-private with routing through `Run::claim_owner()`; the engine host exposes only the resolved `WorkerClaim` (bound run and task), while the full binding stays available through the public `ClaimOwner::binding()` routing API for the claimed-owner bridge and claimed-leaf admission | Rust visibility ([ORB-36486]) |
| The store is opened in composition only | `Store::open` disallowed outside composition | `clippy.toml` ([ORB-28383]) |
| The environment is captured once at startup and resolved values flow down | `std::env` readers disallowed outside `Env::capture`; global static accessors banned; the engine host exposes resolved settings | `clippy.toml` ([ORB-28371]), `check-architecture-ratchet.py` ([ORB-36432]), and Rust types ([ORB-36485]) |

**Retired ratchets.** [ORB-28456] retired all six counts that reached zero (`impl_orbit_runtime_files`, `orbit_runtime_ref_param_fns`, `application_port_methods`, `from_kernel_ref_uses`, `runtime_top_level_modules_outside_layers`, `app_wrong_direction_places`), adding the top-level runtime module rule to `check-dependency-direction.sh` so every retired count is held by a hard gate or the compiler. Earlier phases retired the store and surface counts ([ORB-28386], [ORB-28417]). [ORB-36485] retired the process-environment method count at zero. [ORB-36486] retired `worker_or_owner_reads` at zero: the engine reads a resolved `WorkerClaim` instead of the worker invocation, the core forwarder is gone, and Rust visibility keeps the `Role` worker field and the underlying `OwnerRoute` crate-private. The public `Run::claim_owner()` / `ClaimOwner::binding()` routing API still exposes the full binding to its routing consumers. No count is left, so the baseline file is deleted; `scripts/architecture/check-architecture-ratchet.py` remains only as the unconditional ban on global environment accessor calls ([ORB-36432]).

## 11. Delivery history

All eight planned phases are complete, each landing independently without changing behaviour or persisted formats:

| Phase | What | Tasks | State |
|---|---|---|---|
| 0 | Ratchets and the app/unit table | [ORB-28362], [ORB-28364] | done |
| 1 | Environment capture and Clippy ban | [ORB-28365]–[ORB-28371], [ORB-28646], [ORB-28647], [ORB-36432] | done |
| 2 | Store repositories, schemas, shared ledger, boundary split | [ORB-28372]–[ORB-28386], [ORB-28488], [ORB-28518], [ORB-28542], [ORB-28670], [ORB-32779]–[ORB-32784] | done |
| 3 | Runtime layers, single role resolution, delete `ApplicationPort` | [ORB-28387]–[ORB-28395] | done |
| 4 | Surface boundary (`Core`, `app/exec/`, CLI, dashboard, close exports) | [ORB-28396]–[ORB-28407], [ORB-28415]–[ORB-28417], [ORB-28616], [ORB-28962], [ORB-28970], [ORB-28971], [ORB-28986], [ORB-28987] | done |
| 5 | Inside core: Pass A moves (delete `application/`), Pass B layer narrowing, app tiers | [ORB-28418]–[ORB-28454], [ORB-28963], [ORB-31016], [ORB-31022]–[ORB-31738] | done |
| 6 | Engine host split (`RuntimeHost` five traits, `RunSettings`, `EngineHost`, delete `NullRuntimeHost`) | [ORB-28408]–[ORB-28414] | done |
| 7 | Delete `OrbitRuntime`/`RuntimeKernel`, build layers on demand, retire ratchets to gates, mark docs shipped | [ORB-28455], [ORB-28456], [ORB-28457] | done |

[ORB-36487] closes the execution-boundary follow-up filed from [ORB-28456]: raw authorization and audit functions are private to `app/exec/`, with the preserved special entry points documented in the boundary decision. [ORB-36485] and [ORB-36486] are done.

## 12. Concerns & Honest Limitations

- **A layer bounds mechanisms, not records.** A flow holding `&Stored` cannot start a process or reach the forge, but it can read any record in the store. Narrower per-app handles were not chosen (decision 3) and can be introduced selectively later.
- **Nothing mechanically stops a flow from taking a higher layer than it needs.** Taking `&Run` on a read compiles. `scripts/architecture/report-runtime-layers.py --narrowable` reports functions whose calls only reach a lower layer; keeping flows on their lowest layer remains a review rule.
- **Worker write routing keeps per-site branches.** Routed worker tool calls use `Run::claim_owner()` rather than `Stored::task()`, so write paths still branch between worker owner-calls and local flows ([4_decisions.md](./4_decisions.md#a-workers-routed-tool-calls-get-their-own-path-in-run)). `orbit-core`'s claimed-owner bridge and claimed-leaf admission still read the bound claim through `ClaimOwner::binding()`, because they compare every field of it; the engine sees only the resolved `WorkerClaim` [ORB-36486].
- **Pure decisions are not enforced (STD-02 §R41).** Phase 5 moved operations without decomposing mixed I/O-and-decision functions into load/decide/effect/commit. Bringing individual subjects to pure decision functions is ongoing follow-up work (restated in [orbit-core/4_decisions.md](../orbit-core/4_decisions.md#post-restructure-standing-against-std-02)).
- **Inter-app ports remain a coupling symptom.** Rebinding the ~30 port traits in `app/port.rs` enforces acyclic imports without untangling the underlying coupling between `task`, `run`, `automation` and `review`.
- **Execution-claim rules remain in `orbit-store::claim` (STD-02 §R40).** `TaskCoordination` still owns ten execution-claim rule families inside `orbit-store` pending the operator choice in [Store boundary spec](./specs/store-boundary.md#choices-for-the-operator).
- **The task store keeps three stores and a commit boundary protocol.** One SQLite transaction still holds per database file, not across bundle files, `index.sqlite` and `orbit.db`.
- **Existing SQLite tables keep plural names.** Recorded as a standing deviation from STD-12 §R1 (decision 7); new tables are singular.
- **`orbit-core` stays one large crate.** Acyclic apps make a future split by subject possible; the restructure kept the 20-crate graph unchanged.
- **`orbit-cmd` still holds non-construction modules (STD-02 §R2).** Beyond opening `Core` and implementing host/doctor ports, modules such as `linux_host`, `mcp_client`, `update`, `workspace_rebind` and `workspace_removal` remain in `orbit-cmd`.
- **Captured `Env` is fixed at process start.** Values changed after startup do not affect any decision already bound to that process snapshot.
- **Command admission and default audit writers are private; subsystem contracts remain distinct.** Pre-body session previews, fixture seeding, tool invocation audit and owner-side task mutation evidence retain their existing contracts, as [the boundary decision](4_decisions.md#authorization-and-audit-stay-behind-the-execution-boundary) records. They do not export the raw command admission or default row writer ([ORB-36487]).

## Task References

- [ORB-15932] — set the planned noun-by-noun migration to the operation registry.
- [ORB-28362] — added the architecture ratchet check and baseline.
- [ORB-28364] — wrote the initial app and unit table.
- [ORB-28365] — added the single `Env::capture()` in `main`.
- [ORB-28366] — folded local `*_ENV` constants into `env_vars.rs`.
- [ORB-28371] — banned `std::env` reads outside `Env::capture` with Clippy.
- [ORB-28372] — added `Store::read` and `Store::write`.
- [ORB-28373] — moved `orbit.db` schema steps to one module per table.
- [ORB-28381] — gave the task index its own SQLite driver.
- [ORB-28383] — disallowed `Store::open` outside composition with Clippy.
- [ORB-28384] — moved `authority.db` under `orbit-store`.
- [ORB-28385] — shared one SQLite migration ledger across databases.
- [ORB-28386] — deleted `*Backend` traits, closed writer visibility, and confined production `rusqlite`.
- [ORB-28387] — carved the runtime kernel into the four layer structs.
- [ORB-28388] — laid out `orbit-runtime`'s `base` and `stored` layers.
- [ORB-28389] — laid out `orbit-runtime`'s `host` and `run` layers.
- [ORB-28390] — resolved the process role once in `Base`.
- [ORB-28393] — folded the remaining worker-role checks and gave routed tool calls `Run::claim_owner()`.
- [ORB-28395] — emptied and deleted `ApplicationPort` and `from_kernel_ref`.
- [ORB-28396] — added `Core`, `app/exec` and the friction app.
- [ORB-28404] — moved `doctor` out of `orbit-cmd` into `app::doctor`.
- [ORB-28405] — moved `host` and `browser_kit` out of `orbit-cmd` into `app::host`.
- [ORB-28406] — routed generic tool, MCP, operation and migrate entries through `exec`.
- [ORB-28407] — removed authorization and audit from CLI entry and moved pre-open routing into composition.
- [ORB-28408] — split `RuntimeHost` into five capability traits.
- [ORB-28409] — passed resolved `RunSettings` to the engine as one value.
- [ORB-28410] — implemented the engine host traits on `adapter::engine_host::EngineHost`.
- [ORB-28411] — narrowed host bounds in `orbit-engine`'s `activity_job`.
- [ORB-28413] — narrowed host bounds in the remaining `orbit-engine` modules.
- [ORB-28414] — deleted `NullRuntimeHost` and the supertrait ratchet.
- [ORB-28415] — moved the dashboard onto `Core`.
- [ORB-28416] — reduced `orbit-cmd` workspace opening to returning `Core`.
- [ORB-28417] — closed `orbit-core`'s exports to `app`, `Core` and `Error`.
- [ORB-28418] — moved agent operations into `app::agent` (first Pass A move).
- [ORB-28450] — dissolved `application/contracts/`, deleted `application/`, and turned the last `impl OrbitRuntime` methods into functions.
- [ORB-28451] — added the runtime-layer report and narrowed `Base`-only flows to `&Base`.
- [ORB-28454] — narrowed the remaining flows to `&Run`, ending Pass B.
- [ORB-28455] — deleted `OrbitRuntime`/`RuntimeKernel` and opened runtime layers on demand.
- [ORB-28456] — retired zeroed ratchet counts to hard gates and filed the three remaining follow-ups.
- [ORB-28457] — marked the architecture restructure shipped and reconciled the design, architecture and STD-02 decision docs.
- [ORB-28488] — restored the writer-lock ratchet after the schema split.
- [ORB-28518] — settled ownership of the task-index coordination methods.
- [ORB-28542] — routed task coordination through the task commit boundary.
- [ORB-28616] — routed claim handoff and consent commands through `app::review`.
- [ORB-28646] — ratcheted whole-environment fetches.
- [ORB-28647] — resolved root, worker invocation and actor once in CLI entry.
- [ORB-28670] — routed the routine scheduler's store open through composition.
- [ORB-28962] — exposed run metrics through `app::run`.
- [ORB-28963] — moved core metrics into `app::run/reliability/` and `app::run/summary.rs`.
- [ORB-28970] — split `app/exec/` into caller, operation, admission and audit stages.
- [ORB-28971] — moved `command.exec` into `app::remote_command`.
- [ORB-28986] — moved path leases into `app::lease`.
- [ORB-28987] — moved lock contention into `app::task`.
- [ORB-31016] — designed `orbit-core`'s app tiers and carried them to approval.
- [ORB-31022] — built the declared app order, tier lines and gates.
- [ORB-31032] — moved run-to-drain composition into `app::drain`.
- [ORB-31738] — eliminated the last wrong-direction app edges.
- [ORB-32779] — started the six-slice split of `orbit-store`'s task boundary (`migrate/task/`).
- [ORB-32784] — completed the `orbit-store` boundary split (`TaskCoordination` in `claim/`).
- [ORB-36432] — passed entry `Env` through composition and deleted static snapshot accessors.
- [ORB-36485] — supplied resolved environment inputs to engine and runtime consumers and retired the method-call count.
- [ORB-36486] — gave the engine a resolved `WorkerClaim`, made the `Role` worker field and the underlying owner route crate-private to `orbit-runtime` while keeping the full binding on the public claimed-owner routing API, and retired the last ratchet count.
- [ORB-36487] — confines raw authorization and audit calls to `app/exec/` with Rust visibility and records the retained operation contracts.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

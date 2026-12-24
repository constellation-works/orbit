---
title: Architecture Restructure — Overview
id: DS-67
owner: claude
created_date: 2026-11-25
updated_date: 2026-12-23
last_validated: 2026-12-19
status: Accepted
stage: shipped
next: "—"
feature: architecture-restructure
doc_role: overview
type: design
summary: Put the runtime behind orbit-core in four capability layers built on demand, slice the application layer into one unit per subject with one exec chokepoint, give orbit-store concrete repositories behind one write path, and capture the process environment once.
tags: [architecture-restructure, orbit-core, orbit-store, orbit-runtime, architecture]
paths: ["crates/orbit-core/**", "crates/orbit-runtime/**", "crates/orbit-store/**", "crates/orbit-engine/src/context/hosts/**", "crates/orbit-cmd/**", "crates/orbit-common/src/env_vars.rs"]
related_features: [orbit-core, operations-as-data]
related_artifacts: [ORB-28318, ORB-28362, ORB-28364, ORB-28455, ORB-28456, ORB-28457, ORB-27886, ORB-17906, ORB-15932, ORB-10358, ORB-10016]
---

# Architecture Restructure — Overview

Daniel approved this design on 2026-11-25, and all eight phases are shipped ([ORB-28362] through [ORB-28457]): the ratchet check and app table (phase 0), single environment capture and Clippy ban (phase 1, plus static-accessor removal in [ORB-36432]), concrete store repositories behind one read/write path and shared SQLite migration ledger (phase 2, plus the task-boundary split in [ORB-32779]–[ORB-32784]), the four-layer runtime with `ApplicationPort` deleted (phase 3), the opaque `Core` surface boundary and `app/exec/` chokepoint (phase 4), converting every operation to a function inside `app/` or `unit/` and narrowing each to its lowest runtime layer (phase 5, plus declared app tiers and acyclic order in [ORB-31022]–[ORB-31738]), splitting `RuntimeHost` into five capability traits over `EngineHost` (phase 6), and deleting `OrbitRuntime`/`RuntimeKernel`, building runtime layers on demand, retiring zeroed ratchets to hard gates and reconciling the architecture docs (phase 7: [ORB-28455], [ORB-28456], [ORB-28457]). Five invariants now hold in code: a surface (the CLI, the dashboard, the MCP server) never holds the runtime; every subject a user can name is one unit in `orbit-core` with one entry point; the runtime is four layers built on demand, and each operation names the lowest one it needs; `orbit-store` has concrete per-record repositories behind one write path; and the process environment is captured once at startup. Follow-ups [ORB-36485], [ORB-36486] and [ORB-36487] are done. The restructure changed no behaviour, no persisted format and no crate list; it resolves or restates [the recorded STD-02 deviations](../orbit-core/4_decisions.md#post-restructure-standing-against-std-02) and gives the handlers of [operations as data](../operations-as-data/1_overview.md) a home.

Daniel set the direction on 2026-11-25: "I want to slowly start fixing up orbit", naming the runtime god trait, `orbit-store` on the store design the Rust CLI template now uses, and one place for environment variables; and "runtime can stay in orbit-runtime crate. and runtime is used in orbit-core, not orbit-cli". On the first draft he added: "I think we need layers of runtime. the lowest level runtime will encompass all operations. […] each layer can be thought of as bestowing certain capabilities to operations", and asked for a crate structure "clear enough to suggest this layers of runtime" [ORB-28318].

## Decisions

Daniel approved all eleven as proposed: "let's take it easy and go with your current design. design approved" [ORB-28318]. They are recorded in [4_decisions.md](./4_decisions.md); the alternatives are in [3_vision.md §1](./3_vision.md#1-open-questions).

| # | Decision | Decided |
|---|---|---|
| 1 | What a surface holds | An opaque `Core` handle. It calls `app::<subject>::exec` and nothing else; the runtime and stores are private. |
| 2 | Where operations live | Functions in `orbit-core/src/app/<subject>/` take a layer from `orbit-runtime`. |
| 3 | What an operation runs against | A runtime in four layers, each a struct holding the one below: `Base` (every operation), `Stored` (the workspace and the store), `Host` (this machine as a place work runs), `Run` (the run this process carries). An operation takes the lowest layer it needs. `orbit-runtime/src` is laid out as those four. |
| 4 | The engine's `RuntimeHost` | Split along its five existing groups into five traits; configuration getters become one value passed in at run start. |
| 5 | Store API | Concrete repositories, one per record, reached through `Snapshot` and `Tx`. The 32 `*Backend` traits go; rules move out of the store into the calling operation. |
| 6 | The five SQLite databases | Keep the five files (decided 2026-11-25). Give each the same layout, one ordered schema list and one migration mechanism. **Superseded in part 2026-12-19:** PR #15364 [ORB-38956] removed path leases and `lease-tokens.db`; the four current ledgers are `orbit.db`, `tasks/index.sqlite`, `authority.db` and `semantic.db`. |
| 7 | Existing table names | Keep the plural names and record the deviation from STD-12 §R1; new tables are singular. |
| 8 | Environment | Keep `env_vars.rs` as the one declaration; add one capture at process start and ban every other read with Clippy. |
| 9 | `orbit-cmd` | It only opens a `Core`. Its command groups become apps in `orbit-core`. |
| 10 | Unit of work | Differs by phase: a family of records in the store, a surface family at the boundary, a module inside core. A subject's repositories, entry and functions are converted in separate tasks; moving a noun into the registry stays with operations-as-data [ORB-15932]. |
| 11 | Order | Ratchets, environment, store, the surface boundary, the inside of core, the engine host: the order the gates close. Once the ratchet check lands, environment, store, the surface boundary and the engine host proceed side by side, with the runtime layers carved before the inside of core moves ([2_design.md §11](./2_design.md#11-delivery-history)). |

## 1. Motivation

Orbit's crate graph was already sound: twenty crates in declared layers, enforced by `scripts/architecture/check-dependency-direction.sh`, with a machine-checked map. The problems lived inside and across three crates. All baseline counts below were measured on `agent-main` at `b81eca83` (2026-11-25), before the restructure began, outside test files unless noted.

| What | Measured before restructure | What it cost |
|---|---|---|
| Every operation was a method on the runtime | `impl OrbitRuntime` or `impl RuntimeKernel` blocks in 366 files (325 in `orbit-core`, 41 in `orbit-runtime`); about 1,000 methods in `orbit-core`'s blocks, 884 of them under `application/`; an `&OrbitRuntime` parameter 1,075 times in 330 files | Any function could call any operation of any subject. The module system could not see the calls, so order inside `application/` relied on a script deriving method names from `impl` blocks. |
| Surfaces held the runtime | `OrbitRuntime` was named in 132 files of `orbit-cli`, 56 of `orbit-web` and 31 of `orbit-cmd`; `orbit-core` re-exported all of `orbit_runtime` and items of `orbit_store` | "A surface parses, calls one operation and renders" (STD-02 §R2) could not be enforced: surfaces held the whole object and reached the same operation three different ways. |
| The engine's host trait | `RuntimeHost` had 153 required methods, one production implementation (17 files, about 3,500 lines) and 81 test doubles; engine functions took it at 430 sites | Every engine function could call all 153 methods, and tests needed a duplicate fixture trait with default answers for all of them. |
| The runtime was one struct for every kind of process | 34 fields, 14 of them `Option`; the worker invocation was asked for at 109 places and the coordination owner at 85; `orbit-runtime/src` had 32 top-level modules | An operation's signature said nothing about what it needed, and every operation could reach what only a drain had. |
| The kernel called back into core | `ApplicationPort` had 20 methods; `from_kernel_ref`, an `unsafe` cast, was used at 21 sites | Kernel mechanisms finished through use cases, so the crate that must not know core reached it through a static and a pointer cast. |
| The store decided and had no single write path | 32 `*Backend` traits behind `Arc<dyn …>`; operation-named methods such as `admit_owner_wave` and `verify_worker_claim`; about 35 driver files locked the writer directly; `Store::open` was called from 29 places outside the crate | Rules that belonged to operations sat in persistence (STD-02 §R40), and transactional writes were a convention rather than a compiler-enforced property. |
| Five databases, four migration mechanisms | `orbit.db` (95 steps, about 88 tables), `tasks/index.sqlite`, `semantic.db`, `authority.db`, `lease-tokens.db`; one ledger, a second ledger, an unnumbered lexical schema bootstrap, and a `user_version` array | A schema change was written four different ways depending on the file. |
| The environment was declared once but read everywhere | `env_vars.rs` declared 136 names and generated the [environment reference](../../config/01-environment.md); there were 232 `env::var` calls in 12 crates, 88 of them through a local constant or computed name | The declaration was not the only way in, so it could not be trusted to be complete, and code below composition read the environment directly (STD-02 §R3). |
| A command was declared in five places | the Clap enum, the `operation()` match, the help tables, 13 noun registries, and plugin manifests | Adding a command meant five edits only partly linked by the compiler. |

Two earlier designs pointed here. [Orbit core](../orbit-core/1_overview.md) set the direction `runtime ← application ← adapter` and moved the kernel into its own crate [ORB-17906]; [ORB-10016] had already split the CLI-facing command layer into `orbit-cmd`. [Operations as data](../operations-as-data/1_overview.md) made each operation's surface contract one spec [ORB-10358], and decided the remaining nouns migrate on a plan [ORB-15932]. The STD-02 standing entry [ORB-27886] recorded the deviations deferred until restructure, now resolved or restated in [orbit-core/4_decisions.md](../orbit-core/4_decisions.md#post-restructure-standing-against-std-02).

## 2. Core Concepts

- **Surface.** Code that parses input, calls one operation and renders the result: `orbit-cli`, `orbit-web`, and the MCP transport with its host in the CLI.
- **Core handle (`Core`).** The opaque value a surface holds for one opened workspace. It has no public method and no public field. It is built by composition and passed to `exec`.
- **App.** One unit of `orbit-core` for one subject a user can name (`task`, `run`, `plugin`, `notice`). It defines that subject's `Command`, `Outcome` and public `exec`, along with its flows and rules. The public entry returns shared `orbit_core::Error`; its private `App::Error` may be app-specific and is converted by the `app/exec` chokepoint. This is STD-02 §R45, and the template's `app/<subject>/`.
- **`exec`.** The one entry point of an app. It authorizes the command, wraps a mutating command in the audit guard, runs it, and returns the outcome. Every surface and every adapter ends here.
- **Runtime.** The `orbit-runtime` crate: four layers, `Base`, `Stored`, `Host` and `Run`, each adding a capability to the one below. It holds mechanisms and no subject's operation, and only `orbit-core` and `orbit-cmd` use it.
- **Layer.** One struct of the runtime. A flow takes the lowest layer it needs and cannot reach above it.
- **Role.** What kind of process this is: an operator's command, a drain owner, a worker or a replica checkout. Resolved once at start and held in `Base`.
- **Side capability.** Something a few operations need that does not stack on the others (the search index, the recovery authority, plugins). A layer hands it out on first use.
- **Flow.** One function for one command: load, decide, effect, commit (STD-02 §R41).
- **Port.** A trait an app owns for something it needs from an app above it or from an external system (STD-02 §R42).
- **Host trait.** A trait a lower crate owns and `orbit-core` implements, so the lower crate can call up: the engine's `RuntimeHost`, the tool registry's `OrbitToolHost`.
- **Repository.** The code for one stored record: its SQL or file format and its row mapping. Reached only as `snapshot.<record>()` or `tx.<record>()`.
- **Snapshot and Tx.** What a read and a write hand to the caller: one consistent read view, and one write transaction.
- **Driver.** The code that sets one storage mechanism up once and hands back a handle: the file name, the open call, the pragmas, the schema.
- **Schema step.** One numbered, frozen change to a database's schema, in one ordered list per database.
- **Env.** The value holding the process environment, captured once in `main`.
- **Ratchet.** A CI check that holds a count at or below its checked-in baseline, so the old shape cannot grow while remaining cleanups land.

## 3. At a Glance

Where each concern lives in the codebase and the tasks that built it. The app-and-unit table and declared order live in [`docs/architecture/orbit-core.md`](../../architecture/orbit-core.md#app-order) ([ORB-28364], [ORB-31022]).

| Concern | File | Task |
|---|---|---|
| What a surface may name | `crates/orbit-core/src/lib.rs` (exports `app`, `Core`, `Error` only) | [ORB-28417] closed exports; [ORB-28407] and [ORB-28415] moved CLI and dashboard onto `Core` |
| Opaque `Core` and on-demand layers | `crates/orbit-core/src/composition/core/mod.rs` | [ORB-28396] added `Core`; [ORB-28455] deleted `OrbitRuntime`/`RuntimeKernel` and built layers on demand |
| One unit per subject and declared app order | `crates/orbit-core/src/app/`, `crates/orbit-core/src/unit/` | [ORB-28396]–[ORB-28406], [ORB-28418]–[ORB-28450] moved apps and units; [ORB-28451]–[ORB-28454] narrowed flows to `&Base`/`&Stored`/`&Host`/`&Run`; [ORB-31022]–[ORB-31738] enforced acyclic app tiers |
| The entry point, authorization and audit | `crates/orbit-core/src/app/exec/` | [ORB-28396] added `exec`; [ORB-28970] split caller, admission and audit ([ORB-36487] made raw authorization and audit private to it) |
| What every operation has (`Base`) | `crates/orbit-runtime/src/base/` | [ORB-28387], [ORB-28388], [ORB-28390] |
| Opened workspace and stores (`Stored`) | `crates/orbit-runtime/src/stored/` | [ORB-28387], [ORB-28388], [ORB-28391], [ORB-28392] |
| This machine as a place work runs (`Host`) | `crates/orbit-runtime/src/host/` | [ORB-28387], [ORB-28389] |
| The run a process carries (`Run`) | `crates/orbit-runtime/src/run/` | [ORB-28387], [ORB-28389], [ORB-28393]; worker/owner privacy by visibility [ORB-36486] |
| Port bindings between apps (no kernel callback) | `crates/orbit-core/src/app/port.rs` | [ORB-28395] deleted `ApplicationPort` and `from_kernel_ref`; [ORB-28418]–[ORB-28450] bound ports |
| Engine host, as five capability traits | `crates/orbit-engine/src/context/hosts/`, `crates/orbit-core/src/adapter/engine_host/` | [ORB-28408]–[ORB-28414] split `RuntimeHost`, added `RunSettings` and `EngineHost`, retired `NullRuntimeHost` |
| Opening a `Core` for a registered workspace | `crates/orbit-cmd/src/registry/` | [ORB-28407] moved pre-open routing; [ORB-28416] reduced opening to `Core` |
| Record shapes and concrete repositories | `crates/orbit-store/src/contract/`, `crates/orbit-store/src/repository/` | [ORB-28374]–[ORB-28380] converted records; [ORB-28386] deleted `*Backend` traits and confined production `rusqlite` |
| Store boundary, claims, task store and migrations | `crates/orbit-store/src/boundary/`, `crates/orbit-store/src/claim/`, `crates/orbit-store/src/task/`, `crates/orbit-store/src/migrate/` | [ORB-28382], [ORB-28542], [ORB-32779]–[ORB-32784] split the task boundary into acyclic units |
| SQLite drivers, ordered schemas and shared ledger | `crates/orbit-store/src/driver/sqlite/host/schema/`, `crates/orbit-store/src/driver/sqlite/task_index/schema/`, `crates/orbit-store/src/driver/sqlite/authority/schema/` | [ORB-28373], [ORB-28381], [ORB-28384], [ORB-28385] |
| Read and write facades | `crates/orbit-store/src/store.rs`, `crates/orbit-store/src/file_store.rs` | [ORB-28372], [ORB-28383], [ORB-28386] |
| Environment declaration and single capture | `crates/orbit-common/src/env_vars.rs`, `crates/orbit-common/src/env.rs` | [ORB-28365]–[ORB-28371] captured `Env` and banned `std::env`; [ORB-36432] removed static accessors and [ORB-36485] resolved host and runtime settings |
| End-state architecture gates | `scripts/architecture/check-dependency-direction.sh`, `scripts/architecture/check-architecture-map.py`, `scripts/architecture/check-architecture-ratchet.py` | [ORB-28362] added ratchets; [ORB-28456] retired zeroed counts to hard gates; [ORB-36485] and [ORB-36486] retired the last counts (follow-up: [ORB-36487]) |

## What does not change

- The crate list and the layer order in `ARCHITECTURE.md`. Crates follow build boundaries, not taxonomy (STD-02 §R7, bearing 5).
- Behaviour, command names, output, and every persisted format. Hosts on different versions keep working together as [state compatibility](../state-compatibility/1_overview.md) requires.
- The operation registry: one spec per operation still drives the CLI, MCP and runtime adapters.
- The YAML and SQLite task store and its commit boundary.
- The engine stays its own crate, and Orbit keeps its own code: it does not adopt the template's kit crates.

## Task References

- [ORB-10016] — extracted the CLI-facing command layer into `orbit-cmd`.
- [ORB-10358] — piloted operations as data on the friction noun.
- [ORB-15932] — started the planned noun-by-noun migration to the operation registry.
- [ORB-17906] — moved the runtime kernel into `orbit-runtime`.
- [ORB-27886] — recorded Orbit's standing against STD-02@5 and the deviations deferred until restructure.
- [ORB-28318] — carried this proposal to Daniel's approval.
- [ORB-28362] — added the architecture ratchet check and baseline.
- [ORB-28364] — wrote the initial app and unit table.
- [ORB-28365] — captured the process environment once in `main`.
- [ORB-28371] — banned direct `std::env` reads outside `Env::capture` with Clippy.
- [ORB-28372] — added `Store::read` and `Store::write`.
- [ORB-28373] — moved `orbit.db` schema steps to one module per table.
- [ORB-28374] — converted six small records to concrete repositories (first of seven conversions).
- [ORB-28380] — converted the job run record (last of the seven record conversions).
- [ORB-28381] — gave the task index its own SQLite driver.
- [ORB-28382] — named the task commit boundary as one module.
- [ORB-28383] — confined `Store::open` to composition with Clippy.
- [ORB-28384] — moved `authority.db` under `orbit-store`.
- [ORB-28385] — shared one migration ledger across the SQLite files.
- [ORB-28386] — deleted the store's `*Backend` traits, closed writer visibility, and confined production `rusqlite`.
- [ORB-28387] — carved the runtime kernel into the four layer structs.
- [ORB-28388] — laid out the `base` and `stored` layers of `orbit-runtime`.
- [ORB-28389] — laid out the `host` and `run` layers of `orbit-runtime`.
- [ORB-28390] — resolved the process role once in `Base`.
- [ORB-28391] — chose a worker's task reads when `Stored` is built.
- [ORB-28392] — chose coordination writes from the process role.
- [ORB-28393] — folded the remaining worker-role checks and gave routed tool calls `Run::claim_owner()`.
- [ORB-28395] — emptied and deleted the kernel's `ApplicationPort` and `from_kernel_ref`.
- [ORB-28396] — added `Core`, `app/exec` and the friction app.
- [ORB-28406] — routed the generic tool, MCP, operation and migrate entries through `exec`.
- [ORB-28407] — removed authorization and audit from the CLI entry and moved pre-open routing into composition.
- [ORB-28408] — split `RuntimeHost` into five capability traits.
- [ORB-28414] — deleted `NullRuntimeHost` and retired the engine-host supertrait ratchet.
- [ORB-28415] — moved the dashboard onto `Core`.
- [ORB-28416] — reduced `orbit-cmd` workspace opening to returning `Core`.
- [ORB-28417] — closed `orbit-core`'s exports to `app`, `Core` and `Error`.
- [ORB-28418] — moved agent operations into `app::agent` (first of the Pass A moves).
- [ORB-28450] — dissolved `application/contracts/` and deleted `application/`, ending Pass A.
- [ORB-28451] — narrowed flows reaching only `Base` to `&Base` (start of Pass B).
- [ORB-28454] — narrowed the remaining flows to `&Run`, ending Pass B.
- [ORB-28455] — deleted `OrbitRuntime`/`RuntimeKernel` and built runtime layers on demand.
- [ORB-28456] — retired zeroed ratchets to hard gates and filed the three remaining follow-ups.
- [ORB-28457] — marked the architecture restructure shipped and reconciled the design, architecture and STD-02 decision docs.
- [ORB-28542] — routed task coordination through the task commit boundary.
- [ORB-28970] — split `app/exec/` into caller, operation, admission and audit stages.
- [ORB-31022] — declared `orbit-core`'s app order, tiers and tier-line gate.
- [ORB-31738] — eliminated the last wrong-direction app edges.
- [ORB-32779] — started splitting `orbit-store`'s task boundary (bulk maintenance to `migrate/task/`).
- [ORB-32784] — completed the `orbit-store` boundary split (`TaskCoordination` in `claim/`).
- [ORB-36432] — passed the entry `Env` through composition and deleted the static snapshot accessors.
- [ORB-36485] — passed resolved environment inputs through the engine and runtime and retired the method-call count.
- [ORB-36486] — gave the engine a resolved `WorkerClaim`, made the `Role` worker field and the underlying owner route crate-private to `orbit-runtime` while keeping the full binding on the public claimed-owner routing API, and retired the last ratchet count.
- [ORB-36487] — made `app/exec/` the sole caller of authorization and audit functions.
- [ORB-38956] — removed path leases (PR #15364, 2026-12-19), retiring `lease-tokens.db`, the fifth store of decision 6.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

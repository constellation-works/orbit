---
title: Architecture Restructure — Decisions
owner: claude
created_date: 2026-11-25
updated_date: 2026-12-23
last_validated: 2026-12-23
status: Accepted
feature: architecture-restructure
doc_role: decisions
type: design
summary: Decision log for the architecture restructure — the opaque Core, apps by subject, the four-layer runtime, the split engine host, concrete repositories, the kept SQLite files and table names, the single environment capture, and the order of work.
tags: [architecture-restructure, orbit-core, orbit-store, orbit-runtime, architecture]
paths: ["crates/orbit-core/**", "crates/orbit-runtime/**", "crates/orbit-store/**", "crates/orbit-engine/src/context/hosts/**", "crates/orbit-cmd/**", "crates/orbit-common/src/env_vars.rs"]
related_features: [orbit-core, operations-as-data]
related_artifacts: [ORB-28318, ORB-27886, ORB-15932, ORB-28427]
---

# Architecture Restructure — Decisions

The owner approved the design as proposed on 2026-11-25, choosing to take it easy and go with the current design [ORB-28318]. Each entry below is one or more of the eleven decisions in [1_overview.md](1_overview.md); the options that were not chosen are in [3_vision.md §1](3_vision.md#1-open-questions). An entry recorded by a later task was decided while building, from the code.

- **[Surfaces hold an opaque `Core` and call one `exec`](#surfaces-hold-an-opaque-core-and-call-one-exec)** — Accepted.
- **[Operations are functions in one app per subject](#operations-are-functions-in-one-app-per-subject)** — Accepted.
- **[The runtime is four layers, and the role is resolved once](#the-runtime-is-four-layers-and-the-role-is-resolved-once)** — Accepted.
- **[The engine's host trait splits along its five groups](#the-engines-host-trait-splits-along-its-five-groups)** — Accepted.
- **[Concrete repositories behind one read and one write path](#concrete-repositories-behind-one-read-and-one-write-path)** — Accepted.
- **[Five SQLite files, one layout and one migration mechanism](#five-sqlite-files-one-layout-and-one-migration-mechanism)** — Accepted 2026-11-25; fifth store retired 2026-12-19 (see the entry).
- **[Existing tables keep their plural names](#existing-tables-keep-their-plural-names)** — Accepted.
- **[One environment declaration and one capture](#one-environment-declaration-and-one-capture)** — Accepted.
- **[Ratchets first, and the surface boundary before the inside of core](#ratchets-first-and-the-surface-boundary-before-the-inside-of-core)** — Accepted.
- **[A worker's routed tool calls get their own path in `Run`](#a-workers-routed-tool-calls-get-their-own-path-in-run)** — Accepted.
- **[Composition routes the workspace before it opens](#composition-routes-the-workspace-before-it-opens)** — Accepted.
- **[Apps sit in three tiers above a frame](#apps-sit-in-three-tiers-above-a-frame)** — Accepted.

## Surfaces hold an opaque `Core` and call one `exec`

**Recorded:** 2026-11 · [ORB-28318]
**Code anchors:** `crates/orbit-core/src/lib.rs`, `crates/orbit-cmd/src/registry/`

### Context

`OrbitRuntime` is named in 132 files of `orbit-cli`, 56 of `orbit-web` and 31 of `orbit-cmd`, and the same operation is reached by three paths. The owner's direction: the runtime is used in `orbit-core`, not `orbit-cli`.

### Decision

A surface holds `Core`, which has no public field or method, and calls `app::<subject>::exec`. `orbit-core` exports `app`, `Core` and `Error` only. `orbit-cmd` only opens a `Core`; its command groups become apps (decisions 1 and 9).

### Consequences

- A surface that names the runtime, the store or the engine does not compile, because it has no crate edge to them.
- Cost: every read model the dashboard takes straight from the runtime today has to become a command of an app before `orbit-core` can close its exports.

## Operations are functions in one app per subject

**Recorded:** 2026-11 · [ORB-28318]
**Code anchors:** `crates/orbit-core/src/app/`

### Context

About 1,000 operations are inherent methods on one type, so any function can call any subject's operation and the order between modules is held by a script that derives method names.

### Decision

An operation is a function in `orbit-core/src/app/<subject>/`, reached through that app's one `exec`, which authorizes, audits and runs it. The `OrbitRuntime` wrapper and its `unsafe` cast are deleted when no method is left. A subject's repositories, its entry and its functions are converted in separate tasks, with the store, the surface boundary and the inside of core; moving a noun into the registry stays with operations-as-data [ORB-15932] (decisions 2 and 10; amended at filing, 2_design.md §11).

### Consequences

- Module privacy holds the boundary between subjects.
- Cost: until the last subject is converted a reader meets two idioms, `runtime.add_task(…)` and `app::task::add(rt, …)`.
- The managed asset reconciliation unit moves to `unit::managed_asset` to comply with `STD-12@4 §R1`. The names in persisted manifests and on command and tool surfaces stay the same.

## The runtime is four layers, and the role is resolved once

**Recorded:** 2026-11 · [ORB-28318]
**Code anchors:** `crates/orbit-runtime/src/`

### Context

The kernel is one struct for every kind of process: 14 of its 34 fields are optional, and code asks whether it is a worker at 109 places. The owner's direction: the runtime needs layers, with the lowest level encompassing all operations and each layer bestowing certain capabilities on operations, in a crate structure clear enough to suggest those layers.

### Decision

The runtime is `Base`, `Stored`, `Host` and `Run`, each a concrete struct that holds the one below, in one crate laid out as those four directories. A flow takes the lowest layer it needs. The process's role is resolved once in `Base`, and `Stored` is built for it. Search, the recovery authority and plugins are side capabilities a layer hands out, not layers. A group inside a layer (the forge, the resource monitor) is its own module and struct, opened on first use behind an accessor; it is not a parameter of each flow. Asked whether that finer form was worth its complexity, the owner chose the current design (decision 3).

### Consequences

- A flow's first parameter says what it can reach. A flow that needs only `Base` opens no store.
- **Clarified 2026-12-13 by the chief under the owner's delegation [ORB-28455].** The file read for a scoped configuration view is the database-free example. Effective `orbit config show` must retain the persisted automation state, task records and review health shown by `review_switches_view`. It may request those capabilities on demand. Invocation auditing is a separate operation and retains its store access for both views.
- A group can later become a parameter for one case without changing the others.
- Cost: nothing stops a flow from taking a higher layer than it needs, and folding the role checks changes code paths that drains depend on, so that step is not a pure move.

## The engine's host trait splits along its five groups

**Recorded:** 2026-11 · [ORB-28318]
**Code anchors:** `crates/orbit-engine/src/context/hosts/runtime_host/`, `crates/orbit-core/src/adapter/engine_host/`

### Context

`RuntimeHost` has 153 required methods behind every engine function, one production implementation and 81 test doubles.

### Decision

It becomes five traits along its existing groups, with `RuntimeHost` as their supertrait while bounds are narrowed one engine module at a time. Methods that only return resolved configuration become one `RunSettings` value. The implementor is an adapter that holds `&Run` (decision 4).

### Consequences

- A test double implements only what the function under test uses.
- Cost: the supertrait and the narrow bounds live side by side until the last engine module is converted.

## Concrete repositories behind one read and one write path

**Recorded:** 2026-11 · [ORB-28318]
**Code anchors:** `crates/orbit-store/src/`

### Context

The store has 32 `*Backend` traits, methods named for operations, and about 35 driver files that lock the writer outside `with_transaction` [ORB-27886].

### Decision

One repository per record, a concrete type reached only as `snapshot.<record>()` or `tx.<record>()`. `Store::write` is the only place a write transaction begins. A rule moves out of the store into the operation that owns it and runs inside the transaction (decision 5).

### Consequences

- A write outside a transaction does not compile.
- Cost: each operation-named store method has to be split by hand into a rule and record methods, one record at a time.

## Five SQLite files, one layout and one migration mechanism

**Recorded:** 2026-11 · [ORB-28318]
**Code anchors:** `crates/orbit-store/src/driver/sqlite/`

### Context

Orbit has five SQLite files and four ways to migrate one.

### Decision

The five files stay. Each gets the same layout, one ordered schema list and the same migration ledger. Existing schema steps are moved, not rewritten (decision 6).

### Consequences

- `rusqlite` is a dependency of `orbit-store`, `orbit-search` and `orbit-common` only.
- Cost: one write transaction still holds per file, not across files.
- **Superseded in part 2026-12-19.** PR #15364 [ORB-38956] removed path leases, `crates/orbit-auth` and `lease-tokens.db`. Four ledgers remain — `orbit.db`, `tasks/index.sqlite`, `authority.db` and `semantic.db` — each still separate for the reasons recorded in [3_vision.md](3_vision.md#1-open-questions) question 6; the lease tokens' belonging to the listener user was the isolation reason for the former fifth store. "The five files stay" above stands as the 2026-11 decision; today it reads "keep the four".

## Existing tables keep their plural names

**Recorded:** 2026-11 · [ORB-28318]

### Context

Most of about 88 tables are plural, and a rename is a schema step per table across hosts that run different versions.

### Decision

Existing tables keep their names. New tables are singular (decision 7). The
STD-12@7 R1 waiver covers these existing plural database tables; the separate
STD-12@4 R1 waiver covers pre-existing plural source names under the
differential source-style gate.

### Consequences

- When Orbit adopts STD-12, this is recorded as its deviation from the singular-name rule.
- Cost: the schema carries two naming conventions for as long as the old tables live.

## One environment declaration and one capture

**Recorded:** 2026-11 · [ORB-28318]
**Code anchors:** `crates/orbit-common/src/env_vars.rs`

### Context

`env_vars.rs` declares 136 names, but there are 232 `env::var` calls in 12 crates and nothing forbids a new one.

### Decision

`env_vars.rs` stays the one declaration. Each binary's `main` captures the environment once as `Env`, and Clippy bans every other read (decision 8).

### Consequences

- Code below composition receives resolved values and does not read the environment.
- Cost: a variable changed after start is not seen, which is a change for any code that relied on a late read.

## Ratchets first, and the surface boundary before the inside of core

**Recorded:** 2026-11 · [ORB-28318]
**Code anchors:** `scripts/architecture/check-architecture-ratchet.py`. The baseline it read, `scripts/architecture/architecture-ratchet-baseline.json`, was deleted by [ORB-36486] (`e97ce64964`) once no count was left.

### Context

Orbit lands many unrelated changes a day and cannot stop for a rewrite, so the old shape can regrow while the new one is built.

### Decision

The order is: ratchets, environment, store, the surface boundary, the inside of core, the engine host. A ratchet holds each old-shape count at or below its checked-in baseline. Each step lands on its own and changes no behaviour (decision 11). That is the order in which the gates close: the filed tasks let the environment, the store, the surface boundary and the engine host proceed side by side once the ratchet check lands, and carve the runtime's layers before the inside of core moves (2_design.md §11).

### Consequences

- After the surface boundary closes, anything inside `orbit-core` can move without touching a surface.
- Cost: the runtime, the largest pain, is treated second to last.

## Roll out STD-12 declaration and literal order

**Recorded:** 2026-11-26 · [ORB-28969]

The root and desktop workspaces use the template groups for
[STD-12@4 §R20 and §R23](../../standards/STD-12-source-style/rust/rules.md#rust-profile).
Clippy checks declarations, tests-last placement and local struct literals.
The root production and folded test builds reject compiler warnings through
[the Cargo diagnostic checker](../../../scripts/rust-style/check-rust-source-order.py).
Desktop uses the same Clippy configuration with its native Linux and macOS
`-D warnings` gate.

### Temporary deviation

The Linux root inventory at `85d04297c` plus the dashboard declaration fix
contains 2,074 declaration and 441 literal findings across 1,420 files.
It combines distinct diagnostic occurrences from production and all-targets
Clippy, including two declaration pairs specific to production. The desktop
inventory found 11 declaration and four literal occurrences on Linux.
Those were corrected along with the out-of-line desktop test module placement
and the macOS installer declarations.

The [root baseline](../../../scripts/rust-style/rust-source-order-baseline.tsv) admits
only the recorded occurrences. The checker keys them by file, lint and a
fingerprint of the reported declaration pair or literal fields. Counts permit
line shifts and reject additional occurrences with the same fingerprint.
The PR guard rejects baseline growth against the merge base. Module and import
findings, test-module findings and unrelated warnings remain strict. A child
module that relies on an earlier lexical macro can use the reasoned, scoped
`expect` in §R20.

| Cleanup scope | Declarations | Literals | Task |
| --- | ---: | ---: | --- |
| Types | 196 | 12 | [ORB-29006] |
| Common | 129 | 37 | [ORB-29018] |
| Agent, auth, automation, clock, config, exec, policy, registry and search | 182 | 17 | [ORB-29019] |
| Command facade, MCP and tools | 169 | 55 | [ORB-29021] |
| Store and runtime | 216 | 62 | [ORB-29024] |
| Engine source | 183 | 41 | [ORB-29026] |
| Engine test and example targets | 113 | 8 | [ORB-29027] |
| Core application task operations | 114 | 50 | [ORB-29029] |
| Core application job operations | 97 | 24 | [ORB-29031] |
| Core application admission through experiment | 177 | 39 | [ORB-29033] |
| Remaining core application domains | 132 | 43 | [ORB-29035] |
| Core adapters, app, bootstrap, runtime and tests | 54 | 23 | [ORB-29036] |
| CLI | 174 | 22 | [ORB-29037] |
| Web | 138 | 8 | [ORB-29038] |

Remove a row when its occurrence is fixed. Preserve the evaluation order
of initializer expressions before reordering named fields. Retire the
baseline once these batches leave it empty.

### Source order and review coverage

**Recorded:** 2026-11-26 · [ORB-29039]

[The source guard](../../../scripts/rust-style/check-rust-module-order.py) supplements
Clippy for STD-12@4 §R20. It reads file and inline-module scopes in `crates/`
and `desktop/`, including underscore-prefixed items and written declarations
in inactive platform and feature branches. Put test-only modules last whether
their bodies are inline or in another file. The guard recognizes direct
`cfg(test)` and positive `all`/`any` combinations that require `test`.
Treat alternative cfg branches as part of the same written sequence. For
example, group platform-specific types before the free functions.

The repository guard job compares the working tree against the PR merge base
(`CI_TEST_BASE`, with the `agent-main` merge-base fallback). It rejects new
findings, including in added files. It tracks existing occurrences by module
scope and declaration pair, so line shifts and detected renames preserve the
temporary debt allowance. Checked-in source labeled `@generated` in the
leading comments is exempt. Clippy retains the existing strict module/import
and tests-last gates, as well as the root compiler baseline.

A module-scope `#![expect(clippy::arbitrary_source_item_ordering, reason = "...")]`
permits a lexical `macro_rules!` definition before a child module or its
matching public macro re-export. Ordinary imports still follow the child
declarations. The guard checks other inversions in that scope and checks
tests-last placement. During review, confirm the named
child actually uses the macro in lexical scope or the re-export names the
local macro, and keep the expectation in the smallest affected module.

[The shared checker candidate](https://github.com/constellation-works/orbit/pull/11375)
parses source for §R21 impl adjacency and §R22 member ordering. §R20 group
and test-module ordering and §R23 type resolution are outside its rule set.
The complementary guard uses the repository's Rust tokenizer and leaves the
shared checker and its pins independent.

The [seeded tests](../../../scripts/rust-style/test-rust-source-order.py) reproduced
these results under Clippy 1.98.1.

| Seed | Clippy | Source guard |
| --- | --- | --- |
| Function after out-of-line test module | Silent | Reports |
| Module after inline test module | Silent | Reports |
| Function after inline test module | Reports | Reports |
| Misplaced underscore-prefixed constant or function | Silent | Reports |
| Type after function in macOS/Windows/feature-gated branch | Silent on default Linux, reports with the feature | Reports in either build |
| Constant emitted by an external macro after a type | Silent | Review generated item placement |
| Reversed cross-crate literal or local literal emitted by a macro | Silent | Review literal order |
| Reversed written literal of a local struct | Reports | Covered by Clippy |

Apply these review rules for the parts of STD-12@4 §R20 and §R23 where
accurate diagnostics need expansion, type resolution or another build:

- **§R20 macro-generated items.** When a change moves or adds an item-producing
  macro, inspect the invocation and emitted items in their containing module.
  Follow `include!`, cfg-dispatch macros and attribute macros to the source or
  inspect the expansion for the affected configuration. Check generated
  declarations against the surrounding groups and keep test modules last.
- **§R20 indirect test cfg.** When a changed module uses `cfg_attr` or indirect
  predicates to compile only under `test`, verify tests-last placement in its
  enclosing scope. Check the physical position of the declaration, including
  when its body is in a separate file.
- **§R23 literals outside Clippy's coverage.** For added or changed named-field
  literals that build a cross-crate type, come from a macro, or compile outside
  the linted target/feature matrix, resolve the actual type through the imports
  or re-exports. Compare the written or emitted field list, including shorthand
  fields, with the struct declaration in that configuration. When reordering
  effectful initializers, bind the values first to preserve evaluation order.
  Clippy checks compiled local structs in the existing root Linux and desktop
  Linux/macOS lint jobs.

[Clippy module order](https://github.com/rust-lang/rust/blob/1.98.0/src/tools/clippy/clippy_lints/src/arbitrary_source_item_ordering.rs),
[tests-last lint](https://github.com/rust-lang/rust/blob/1.98.0/src/tools/clippy/clippy_lints/src/items_after_test_module.rs),
[struct literal lint](https://github.com/rust-lang/rust/blob/1.98.0/src/tools/clippy/clippy_lints/src/inconsistent_struct_constructor.rs).

## A worker's routed tool calls get their own path in `Run`

**Recorded:** 2026-11 · [ORB-28393]
**Code anchors:** `crates/orbit-runtime/src/run/transport.rs`, `crates/orbit-runtime/src/stored/task_access/`, `crates/orbit-runtime/src/base/role.rs`

### Context

A worker's task reads [ORB-28391] and the refusal of its local coordination writes [ORB-28392] are chosen when `Stored` is built. That left open whether what a worker sends its owner fits the same task access ([3_vision.md](3_vision.md#1-open-questions), question 19). The code says it does not:

- The task access answers a read from one of two paths that return the same type: the local store or the owner's projection. A routed call is a whole tool call. It carries the caller's session, with its capabilities and whether the host itself is calling, and is checked for both before it leaves.
- Routed calls are not only task writes. They reach notices, search, friction, auto-tasks and review artifacts.
- The local half of each routed write is a use case in `orbit-core`, with lifecycle rules and audit. `Stored` could run it only by calling back into the application, which is the port this restructure empties.
- A worker's local coordination write is refused, not redirected.

### Decision

Routed tool calls do not go through the task access. `Run::claim_owner()` returns a claimed worker's `ClaimOwner`, which holds the claim's binding and sends the calls (`call`, `host_call`). Each remaining read of the worker invocation outside the runtime became one of three:

- `Stored::task().held_by_owner()`, where the check chose how a task record is read or whether a local one is written.
- `Run::claim_owner()`, where a worker sends its owner a call or needs its binding.
- `Role::is_worker()`, `claimed_run()` or `claimed_task()`, where a caller needs the fact: a refusal, or work only an owner does.

`RuntimeKernel::worker_invocation` is deleted and `Role::invocation` is private to `orbit-runtime`.

### Consequences

- A flow that sends its owner a call takes `&Run`. One that only reads tasks still takes `&Stored`.
- When this was decided, the engine read the invocation through `RuntimeHost::worker_invocation`: 18 calls in `orbit-engine` and the one implementation in `orbit-core`, and `OrbitRuntime::worker_invocation` stayed for that implementation and the drain tests. That is no longer the code. [ORB-36486] (`e97ce64964`) removed those calls and methods; the engine reads a resolved `WorkerClaim`, and no `worker_invocation` method remains in `orbit-engine`, `orbit-core` or `orbit-runtime` (a test helper in `orbit-runtime` has the name).
- Cost: each site that writes keeps a branch, the owner call for a worker and the local use case otherwise. One write access behind one type would remove the branch, and needs the callback this design deletes.
- Cost: `held_by_owner()` and `is_worker()` are true in the same processes, so which of the two a site asks is a judgement made per site.

## Composition routes the workspace before it opens

**Recorded:** 2026-11-26 · [ORB-28407]
**Code anchors:** `crates/orbit-cmd/src/registry/runtime/selection.rs`, `crates/orbit-cli/src/entry/resolved.rs`, `crates/orbit-cli/src/entry/run.rs`

### Context

The CLI entry read the worker binding itself (`OrbitRuntime::current_worker_invocation`) to choose which workspace to open: a claimed worker's owner call opens the worker's bound checkout, not the selected one. [ORB-28647] kept that read lazy under two roots, global for claimed-owner calls, bootstrap and host routing, generation for MCP. [ORB-28390] gives the role to `Base` after a workspace opens, so requiring an opened `Core` first would be circular, and a new public runtime accessor or crate edge would choose architecture. Asked "should orbit-cmd composition own the worker-binding read before a workspace opens?", the owner chose option A in the chief's chat on 2026-11-26 at about 00:36Z, relayed on [ORB-28675].

### Decision

`orbit-cmd` composition owns pre-open routing. Given the captured `Env`, flags and an optional workspace selection, it reads the protected worker binding and returns the route (`PreOpenWorkerBinding::route`): the claimed-owner route, or the selection. The binding read and the routing decision stay together in composition. The CLI passes its inputs and consumes the result; it names no runtime type.

### Consequences

- Both root choices, lazy first use per root, the existing refusals and the commands that open no workspace are unchanged.
- The MCP server and host routing read the binding through the same composition type, so the read has one home outside the runtime.
- The read called the runtime's forwarder until `orbit-core` closed its exports in [ORB-28417] (`9e01a28836`).

## Apps sit in three tiers above a frame

**Recorded:** 2026-11-30 · [ORB-31016] · approved by the operator on 2026-11-30; built in [ORB-31022]–[ORB-31738] and gated in [ORB-28456]
**Code anchors:** `crates/orbit-core/src/app/`, `scripts/architecture/check-dependency-direction.sh`, `scripts/architecture/check-architecture-ratchet.py`

### Context

The operator asked how to tell an app that stands alone from one that relies on other apps. The declared order covers four apps of 28. Of the rest, four name no other app and 20 sit in one import cycle ([2_design.md §5](2_design.md#app-tiers), measured at `2c351f203d`).

### Decision

Three tiers of apps above a frame that names none: leaf apps, the core chain and composing apps, in one declared order. An app names only apps below it. The tier and the names are declared in one table and on one line of each app's `mod.rs`, both checked against the imports. A ratchet count holds the wrong edges until there are none. The alternatives:

- **Two kinds, pure and dependent.** It is what was asked for. Only four apps are pure today, so it puts 24 in one group and says nothing about the cycle among them.
- **One order and no tiers.** §5 already asks for it and the gate needs nothing more. A list of 28 does not show a reader which apps stand alone.
- **A folder per tier** (`app/leaf/`, `app/core/`). The tier shows in every path. Surfaces name those paths, so moving an app between tiers would change `orbit-cli` and `orbit-web`.
- **Split each core app into a machinery unit and an entry app.** It removes the largest cause of the cycle at once: units would name no app, and every app would sit above every unit. It divides one subject across two units, against STD-02 §R47, and it reverses the move of `job` into `app::run` [ORB-28440].

### Consequences

- A reader sees at the app, and in one table, what the app relies on.
- Cost: a new edge between apps changes the table and a `mod.rs` line as well as the code.
- Cost: about 60 places name an app above them and about 31 name a unit above them. Each is a move, an argument or a port, and the work is one task per pair.
- The split of a core app stays open. If the count stops falling because command files of `run` and `task` keep needing what sits above them, that is the evidence for it.

## Shared source-style checker gates new findings

**Recorded:** 2026-11-26 · [ORB-28985]
**Code anchors:** `scripts/rust-style/check-source-style.py`, `scripts/rust-style/check-source-style-diff.py`, `rustfmt.toml`
**Principles:** CP-8, CP-4: a gate fails each new finding, so old debt blocks no change; the debt is a CP-3 gap, which the retirements below close one rule at a time.

### Context

[STD-12@4](../../standards/STD-12-source-style/rust/rules.md#rust-profile) names what the stable formatter cannot check: blank lines, line width, `use` groups, `rustfmt::skip` reasons, impl adjacency, member order and `super::super`. The shared checker in `constellation-works/rust-cli-template` checks those rules, but it reads every tracked Rust file and has no diff mode. Orbit already has findings for every one of them, so a whole-repository failure would block every change.

### Decision

- The original checker snapshot imported from `constellation-works/rust-cli-template` at
  `7539c089` had SHA-256 `edf6a6e8…` and was 34,783 bytes. That is a historical digest,
  not the digest of Orbit's checker at the time of the later path move. The checker was
  subsequently extended for STD-12@6 R12 and R27. Immediately before relocation, it was
  already 60,736 bytes with SHA-256
  `f3345970f23a40f83690325b87295d7d37998ed9220ecfe14bcfa5cbd1284b10`. At
  [ORB-34369] (`ff1c667b1e`) it was 60,749 bytes with SHA-256
  `626e3dd521d9d68c9dd5e6c8b702cc7b14b89f1251c8b205219b9c51c1c1f487`. Until
  [ORB-39956] (`fa6ecc964c`) split the checker into rule modules under
  `scripts/rust-style/source_style/`, it was 71,717 bytes with SHA-256
  `68604f24a524d6feb9208667f0859c93d7a442087dbe84407c9657c2a51cf3c8`. The live pins
  are listed in the `PINNED` table in `scripts/rust-style/check-source-style-diff.py`;
  the wrapper fails if any listed file changes. The table covers
  `scripts/rust-style/check-source-style.py`, seven Python modules in
  `source_style/` (`__init__.py`, `fix.py`, `lex.py`, `order.py`, `units.py`,
  `use_order.py` and `syntax.py`), `parse-rust.cjs`, and the vendored parser package
  manifests, lockfile, licenses and tree-sitter runtime assets. It also pins
  `rustfmt.toml` and `desktop/rustfmt.toml`.
- `scripts/rust-style/check-source-style-diff.py` runs the checker's `names` (R1) and `style` (R12, R13, R16, R19, R21, R22, R26) modes on this checkout and on the merge base of HEAD and `origin/agent-main`, or of `CI_TEST_BASE`. It fails on each finding this checkout adds. A finding's identity is its file (followed across a rename), its rule, its message and its line text, except that the R12 module-documentation boundary finding (`no blank line after the module documentation`) omits line text. That finding names the line after the module documentation, so reordering the imports below it would change the text without changing the finding. The merge base's findings with the same identity are recorded debt.
- The checker's rules are per file and per path, and a run over this repository lexes all 4,985 Rust files. So the wrapper runs the checker on a snapshot that keeps every path and `Cargo.toml` but carries text only for the files that differ from the merge base and for untouched files whose text contains `@generated`. Recorded debt in other untouched files cancels out. The whole-tree rules in `WHOLE_TREE_RULES` read every file, so the full gate took 43 s on this checkout on 2026-12-09 (see [R16 is retired on the whole tree](#r16-is-retired-on-the-whole-tree)).
- A file whose leading comment says `@generated` is exempt, as STD-12 allows. The checker enforces it, and the wrapper inherits it on both sides. An empty placeholder would drop that exemption: the base would report `R1` for a generated-only directory, and the head's `R1` for its first handwritten source would cancel against that base finding as recorded debt. The wrapper carries generated text so that case stays a new finding.
- The Rust format gate is `cargo fmt --all -- --check` at the root and `cargo fmt --check` in `desktop/`. Both read the same stable profile, `edition = "2024"` and `max_width = 100`, the rustfmt default that STD-12 R11 fixes.
- `scripts/rust-style/test-check-source-style-diff.py` seeds R1, R12, R22 and R26 violations in scratch repositories and expects the gate to fail, then expects the corrected fixtures to pass. It also covers a change inside recorded debt, a rename, a new file in a recorded directory, `@generated`, a pin mismatch and an unresolved base.
- `ci-guardrails.sh` runs the gate beside the Clippy source-order checker. `desktop.yml` also runs when `rustfmt.toml` changes.

### Scoped deviation: recorded debt

This change adds the gates for `STD-12@4 §R1, §R12, §R13, §R16, §R21, §R22 and §R26` and fixes none of the debt they find. At the merge base `d06374ced`, the checker reports these breaches across the 4,985 tracked Rust files:

| Rule | Breaches |
| --- | ---: |
| R1 | 1,809 |
| R12 | 8,181 |
| R13 | 3,706 |
| R16 | 251 |
| R21 | 605 |
| R22 | 1,886 |
| R26 | 2,585 |

No R19 breach exists. A change that adds one of these findings fails the gate, including on a recorded line that it rewrites. A finding leaves the inventory when its file is changed for another reason and the finding is fixed there.

### Remaining gates

| STD-12 rule | Gate now | Outstanding |
| --- | --- | --- |
| R1 | the wrapper's `names` mode | 1,809 plural names |
| R2, R14 | Clippy `min_ident_chars`, desktop only | the root does not enable it, and `allowed-idents-below-min-chars` stays empty |
| R3, R11 | `cargo fmt --check` in both workspaces | none |
| R4 | the wrapper, with the fixer `--fix --mod-block` | none |
| R5, R13 | the wrapper | 3,706 breaches |
| R15 | none | `clippy::wildcard_imports` and `clippy::enum_glob_use` are enabled in neither workspace |
| R16 | the wrapper, whole tree | none |
| R18 | `missing_docs` at warn in both workspaces | presence only, and 142 files in 15 crates carry `allow(missing_docs)`; the content is review |
| R19 | the wrapper | none |
| R20, R23 | Clippy `arbitrary_source_item_ordering` and `inconsistent_struct_constructor`, plus the baseline in `check-rust-source-order.py` ([ORB-28969]) | coverage gaps tracked by [ORB-29039] |
| R21 | the wrapper, whole tree | none |
| R22 | the wrapper | 1,886 breaches |
| R26 | the wrapper, whole tree | none |
| R27 | the wrapper, whole tree | none |
| R6–R10, R17, R24, R25 | review only | none |

## Source-style checker gates STD-12@6 R12's mod block and R27 ahead of the re-pin

**Recorded:** 2026-11-29 · [ORB-30229]
**Code anchors:** `scripts/rust-style/check-source-style.py`, `scripts/rust-style/check-source-style-diff.py`

### Context

STD-12@6 changes R12 (v5: consecutive `mod x;` declarations form one block) and adds R27 (v6: four `use` groups, each its own blank-line-separated run). Its adoption note says the check script and its fixes land in or before the re-pin change, so the gate lands first. The vendored standard still reads `STD-12@4` until the re-pin.

### Decision

- The checker no longer comes unchanged from the template: Orbit's copy adds R12's mod block, R27 and a `--fix [--mod-block]` mode, and the wrapper pins the new digest. The rest of the decision above stands.
- R12 neither requires nor reports a blank line between consecutive `mod x;` declarations. It still reports a missing one around the module documentation, the mod block, the use block, top-level items and `impl` methods.
- R27 reads each file-scope run of `use` items and reports a group out of order, two groups run together and a group a blank line splits. A path that starts at `crate`, `super`, `self` or a module or type the file declares is inside the crate.
- `--fix` regroups each use block and sorts each comment-free stretch as rustfmt does; `--mod-block` closes and sorts each run of `mod x;` lines. It changes nothing else and is idempotent. Over the whole tree at `8954e268e` it rewrote 3,033 files, after which `cargo fmt --check` passed in both workspaces, the checker reported no R27 finding and every other rule's count was unchanged. That run was reverted: this change edits no Rust source.
- The wrapper gates R27 like the other rules: a changed file may not add a finding.

### Recorded R27 debt, now retired

At `8954e268e` the checker reports 3,838 R27 findings in 2,942 Rust files. The task's `r27-violations.json` artifact lists them by crate; the cleanup was filed as crate-sized tasks from that list. The debt is retired on the whole tree and its `STD-12@6 §R27` deviation is removed, per [R27 is retired on the whole tree](#r27-is-retired-on-the-whole-tree) below.

## R12 is retired on the whole tree at STD-12@10

**Recorded:** 2026-12-09 · [ORB-34246]
**Code anchors:** `scripts/rust-style/check-source-style.py`, `scripts/rust-style/check-source-style-diff.py`, `canon.toml`

### Context

STD-12@10 (v10) forbids a blank line between consecutive `mod x;` declarations, where v5 neither required nor reported one (the R12 bullet in the section above is superseded). Orbit's debt was retired rule by rule with mechanical fixer runs; R12 comes first.

### Decision

- The checker reports `blank line between `mod x;` declarations`; an inline `mod x { … }` is an item and ends the run. `--fix` now inserts every missing R12 blank line (above the item's doc comments and attributes), and `--fix --mod-block` still closes and sorts each file-scope run. The wrapper pins the new digest.
- The fixer ran on every tracked Rust file but 41 that open PRs or in-progress tasks touch. It rewrote 351 files by blank lines and the `mod x;` sort alone: the non-blank lines of each file are unchanged as a multiset, and `cargo fmt --check` passes in both workspaces. That is a few over the 300-file guide, kept in one change so no commit leaves the gate red.
- The initial whole-tree R12 count was 667 at `95e85f928`; the follow-up measured 52 on the latest `origin/agent-main` (`9b9edd8ca998`) after the in-flight changes landed: the prior 48 findings in six `orbit-core` files plus one each in `orbit-cli/src/output/common/mod.rs`, `orbit-common/src/storage/mod.rs`, `orbit-core/src/bootstrap/mod.rs` and `orbit-core/src/unit/mod.rs`. `python3 scripts/rust-style/check-source-style.py --fix --mod-block` rewrote 10 files, and the after count was 0.
- `check-source-style-diff.py` lists R12 in its per-rule whole-tree set, so any R12 finding fails even when present at the merge base. Other listed rules remain diff-gated. The `STD-12@10 §R12` deviation and the R12 entry in “Remaining gates” are removed.

## R12 lets R20's test module follow the mod block at STD-12@11

**Recorded:** 2026-12-10 · [ORB-34460]
**Code anchors:** `scripts/rust-style/check-source-style.py`, `scripts/rust-style/check-source-style-diff.py`

### Context

In a file whose only items are `mod x;` declarations, a test module that rustfmt sorts before a later module cannot be tight: rustfmt sorts it first and R20 puts it last. The retirement above left four such files (`orbit-cli/src/output/common/mod.rs`, `orbit-common/src/storage/mod.rs`, `orbit-core/src/bootstrap/mod.rs`, `orbit-core/src/unit/mod.rs`) held by a `#[rustfmt::skip]` workaround. STD-12@11 allows R20's test module to follow the block after one blank line.

### Decision

- `scan_units` reads a `#[cfg(test)] mod x;` that follows a non-test `mod x;` after a blank line as outside the block when it and every `mod x;` after it are test-only. A blank line between two test-only modules, or between a test-only module and a module after it, is still an R12 finding.
- `--fix --mod-block` keeps its rules and, where it puts a test module after modules in a run that ends the file, parts it from them with one blank line. The four files drop the workaround for that layout, and the wrapper pins the new digest.

## R16 is retired on the whole tree

**Recorded:** 2026-12-09 · [ORB-34247]
**Code anchors:** `scripts/rust-style/check-source-style-diff.py::WHOLE_TREE_RULES`, `scripts/rust-style/check-source-style-diff.py::whole_tree_findings`, `canon.toml`
**Principles:** CP-3 over CP-4: a diff gate would miss R16 drift in files no change touches, and the whole-tree read is already paid for R12; CP-8 for the gate itself.

At `fdf610bf1` the whole-tree count (`python3 scripts/rust-style/check-source-style.py style`, R16 only) was 171 findings in 140 files; after the change it is 0. No nightly toolchain was installed, so the fixer was a one-off script (not committed) that parsed each flagged `use` tree and rewrote it as one `use` per module, followed by stable `cargo fmt` and `check-source-style.py --fix crates`, which rewrote no file. Splitting four `use super::super::{…}` groups turned one R26 line into several, so those lines now name `crate::` paths. Requalifying one `use super::super::pr_answers::{…}` group and two standalone deep-relative imports changed their paths and kept their line count. No file was left out for in-flight work. The wrapper lists R16 in its whole-tree set, and the `STD-12@4 §R16` deviation is removed from `canon.toml`.

### Decision

R16 joins R12 in the whole-tree set (`WHOLE_TREE_RULES`), so a finding in any tracked Rust file fails the gate, not only one in a file the change touches.

### Consequences

- Cost: a finding in any file now fails every change until it is fixed, including one in a file no change touches. The whole-tree pass reads every tracked Rust file on each run (5,301 here); the full gate took 43 s on this checkout on 2026-12-09. R12 already imposes that read, so R16 adds no second pass.
- Alternative not taken: keep R16 diff-gated, as before. Dropping R16 from `WHOLE_TREE_RULES` would not remove the read, because R12 still needs it; it would only let an R16 finding in an untouched file pass.

## R27 is retired on the whole tree

**Recorded:** 2026-12-09 · [ORB-34248]
**Code anchors:** `scripts/rust-style/check-source-style-diff.py`, `canon.toml`, `scripts/rust-style/test-check-source-style-diff.py`

At `06e83cf6e` the whole-tree count (`python3 scripts/rust-style/check-source-style.py style`, R27 lines) is 0. At `b229dc4daf` it was 1 finding in 1 file, `crates/orbit-tools/src/github_quota/store/mod.rs` (a blank line split its re-exports). The `--fix` regroup in [ORB-34246] (`bf0ac823e`) removed that finding, so this change edits no Rust source. The wrapper lists R27 in its whole-tree set, a whole-tree regression test covers it, and the `STD-12@6 §R27` deviation is removed from `canon.toml`.

## R26 is retired on the whole tree

**Recorded:** 2026-12-10 · [ORB-34584] (after [ORB-34249])
**Code anchors:** `scripts/rust-style/fix-super-super.py`, `scripts/rust-style/check-source-style-diff.py`, `canon.toml`, `scripts/rust-style/test-check-source-style-diff.py`

[ORB-34249] introduced `scripts/rust-style/fix-super-super.py` and retired R26 across 13 crates (289 files, reducing whole-tree findings from 1,687 in 548 files at `1179d31c2` to 745 in 259 files). At `e534f7e0a2cb`, the remaining whole-tree count (`python3 scripts/rust-style/check-source-style.py style`, R26 lines) was 731 findings in 256 files (`orbit-core` 529, `orbit-store` 86, `orbit-runtime` 59, `orbit-web` 57). Running `fix-super-super.py` across those four crates rewrote 728 paths in 256 files (leaving 0), followed by `check-source-style.py --fix` (149 files) and `cargo fmt --all`; two lines pushed past 100 characters (`dispatch.rs` and `apply_task.rs`) were shortened by importing the module, and two `impl TaskCoordination` blocks in `orbit-store` (`inspect.rs`, `releases.rs`) whose `pub(in super::super)` signatures changed to `pub(in crate::claim)` were reordered to satisfy R22 without changing behaviour. No file was left out for in-flight work. The after count is 0. The wrapper lists R26 in `WHOLE_TREE_RULES`, a whole-tree regression test covers it, and the `STD-12@4 §R26` deviation is removed from `canon.toml`.

## R21 is retired on the whole tree

**Recorded:** 2026-12-10 · [ORB-34250]
**Code anchors:** `scripts/rust-style/fix-impl-order.py`, `scripts/rust-style/check-source-style.py`, `scripts/rust-style/check-source-style-diff.py`, `canon.toml`

At `2e8a29870` the whole-tree count (`python3 scripts/rust-style/check-source-style.py style`, R21 only) was 396 findings in 246 files; after the change it is 0. The fixer is `scripts/rust-style/fix-impl-order.py`, kept in the repository with a self-test: in each scope (a file or an inline `mod`) it moves each impl, with its doc comments and attributes and changing nothing inside it, to follow its type in the checker's order (inherent, then standard-library traits, then the rest), and it refuses to write a file whose non-blank lines would change. `cargo fmt --all` then changed nothing. The module-order guard (R20) names a finding by the item and the nearest earlier function, so an impl that moved away from its old neighbour would read as a new finding; the fixer therefore also moves a type group (the type and its impls) above the run of functions and types that stood before it, and a `const` that stood right after a moved impl above the scope's first type or function. Both moves are whole items within one scope, and the guard reports no new finding. `cargo check --workspace --all-targets` and `cargo check --all-targets` in `desktop/` pass, so no name resolved differently.

No file was left out for in-flight work, and no impl was left for macro scope: the fixer pins an impl that uses a `macro_rules!` macro defined above it, and none did.

Five of the 396 findings were unsatisfiable: a type written twice under opposite `cfg`s (`OrphanWatchdog`, `OwnedWorkers`) always had one definition's impls "not directly following" the other. The checker now gives each definition of a name its own run and asks only that an impl follow one of them, so the count at the base is 391 in 245 files. The checker's sha256 pin in the wrapper moved with that edit, and the wrapper's tests cover the case. The wrapper lists R21 in its whole-tree set, and the `STD-12@4 §R21` deviation is removed from `canon.toml`.

## Added lines may not name an item through an inline crate path

**Recorded:** 2026-12-20 · [ORB-39476]
**Code anchors:** `scripts/rust-style/check-source-style-diff.py`, `scripts/rust-style/test-check-source-style-diff.py`
**Principles:** CP-8: a rule a machine can see becomes a gate.

### Context

Implementers name an item with a fully qualified path at the use site (`crate::executor::automation::vcs::operations::prerequisite::encoded`) instead of importing it. On 2026-12-20 about 3,576 such paths were already in `crates/*/src`, apart from `pub(in crate::…)` and doc links. The canon has not adopted a rule for them.

### Decision

`check-source-style-diff.py` refuses an added line that names an item with `crate::` followed by three or more segments, outside a `use` item. The finding tells the author to import the item with `use`, or to reach a sibling module through `super::`. It cites this repository's style guard, not an STD-12 number, until the canon adopts the rule.

A `use` or `pub use` item, a `pub(in crate::…)` restriction, a doc comment, an intra-doc link, any other comment, a string literal, a path inside `macro_rules!`, a macro invocation (`path!(…)`), and a same-line comment `style-guard: inline-crate-path:` with a reason of at least two words are exempt. A line already at the merge base is not reported, including across a rename that leaves the line unchanged. Two segments after `crate` (`crate::module::Item`) are not this rule.

**Superseded in part 2026-12-23.** [ORB-40622] The canon adopted the rule as STD-12@13 R28 on 2026-12-22, and this repository vendors it, so the finding and its comment now name STD-12 R28. What the guard accepts and refuses is unchanged. R28 is a SHOULD that a reviewer checks, and the guard still refuses added lines. R28 asks for a comment with the reason where an inline path stays; the guard keeps its fixed form, `style-guard: inline-crate-path:`, so existing comments stay valid.

## Pass A moves raise the baseline's `&OrbitRuntime` count until Pass B

**Recorded:** 2026-11-27 · [ORB-29440] for [ORB-28427], landed at `4022037bf`
**Code anchors:** `scripts/architecture/check-architecture-ratchet.py`. The baseline, `scripts/architecture/architecture-ratchet-baseline.json`, was deleted by [ORB-36486] (`e97ce64964`).

### Context

The baseline for `orbit_runtime_ref_param_fns` is 1524, up from 1171 before [ORB-28427], while `impl_orbit_runtime_files` fell in the same landings. A reader who takes the ratchet to only shrink the old shape will read that rise as a regression. [ORB-28427] moved the notice, search, evolution and crew memory operations from `application/` into `app/`. Pass A (2_design.md §11, step 5) turns each `impl OrbitRuntime` block into functions that still take `rt: &OrbitRuntime`, so one count falls and the other rises. The landing edited the baseline by hand: `--write-baseline` refuses to raise any count, and no CI guard rejects growth in this file.

### Decision

[ORB-28427] changed two entries of `scripts/architecture/architecture-ratchet-baseline.json` (a file [ORB-36486] later deleted):

| Count | Before (`a19679759`) | Landed (`4022037bf`) | At `f1df352b3` |
| --- | ---: | ---: | ---: |
| `impl_orbit_runtime_files` | 324 | 308 (-16) | 258 |
| `orbit_runtime_ref_param_fns` | 1171 | 1240 (+69) | 1524 |

Other phase 5 landings also raised the count by hand; `git log -p -- scripts/architecture/architecture-ratchet-baseline.json` lists each step. The +69 is the landing's share, not the current rise.

**Approved source.** The owner approved the design as proposed on 2026-11-25 [ORB-28318]. The design does not name a count rise. The rise follows from decision 2 above, "Operations are functions in one app per subject", and Pass A as approved. The formation chief's audit receipt 104 judged that the temporary increase fits that approval.

**Retirement.** Phase 5, Pass B: [ORB-28451] to [ORB-28454] changed each `&OrbitRuntime` parameter to the lowest layer it reaches (`&Base`, `&Stored`, `&Host` or `&Run`). Phase 7, [ORB-28455] (`b8fa69bd54`), deleted the wrapper, and [ORB-28456] (`bad6e4e869`) removed both zeroed counts from the ratchet.

### Consequences

- Cost: until Pass B, the baseline admits 353 more functions with an `&OrbitRuntime` parameter than the 1171 at `a19679759` (1524 now), and the ratchet does not catch regrowth up to that number.
- Alternative not taken: leave each moved method in its `impl` block until Pass B could narrow it in the same change. That keeps the baseline flat, but §11 orders the passes so the move comes first.

## Lint exemptions for test-support-only items keep the dead-code allow until a caller exists

**Recorded:** 2026-11-27 · [ORB-29440] for [ORB-28427], landed at `4022037bf`
**Status (2026-12-23): removed.** No exemption is left. [ORB-32886] (`b5be46094e`) retired crew memory, and [ORB-33314] (`1d9013850d`) removed `orbit evolution`. `crates/orbit-core/src/app/crew_memory/` and `app/evolution/` no longer exist, so the 13 attributes and the table below went with them. The reasoning and table are kept as the 2026-11 record.
**Code anchors (2026-11 locations, deleted):** `crates/orbit-core/src/app/crew_memory/proposal.rs::crew_memory_proposal_board`, `crates/orbit-core/src/app/crew_memory/space.rs::crew_memory_write`, `crates/orbit-core/src/app/crew_memory/record.rs::decide_proposal`, `crates/orbit-core/src/app/evolution/ledger.rs::reconcile_evolution_checkpoint`

### Context

The landing added 13 `#[cfg_attr(not(feature = "test-support"), allow(dead_code))]` attributes in five files, and its message gives no reason. The cause is where the code moved. Before the landing, the crew-memory and evolution code sat under `application/`, and `lib.rs` exempts that tree from dead code module-wide in a non-test build (`#[allow(dead_code, unused_imports)] pub(crate) mod application`). None of the 13 had a caller in a non-test build then either; that exemption hid it. The landing moved them to `app/`, which has no such exemption, so each now needs its own. Each reaches a caller outside its module only through a `test-support` re-export (`crew_memory/mod.rs:51`, `:54` and `:57`; `evolution/mod.rs:28`). A build without that feature, such as the `orbit` binary's, has no route to them.

### Decision

The 13 exemptions stayed until their code was deleted. Each was to be removed in the change that gave its item a non-test caller or deleted it; the table gives the condition per row. At `f1df352b3` all 13 are present at moved line numbers, none has been removed, and none has a non-test caller.

Verification: at `f1df352b3` each item name was searched with `rg -w` across `crates/`, and the table lists every caller found. Apart from the re-exports and the `match` arms that name `MemoryWriter::Operator`, the only callers outside each item's own file are integration tests under `crates/orbit-core/tests/`. The compiler was not run without the attributes, so this rests on the call graph and the cfg gates.

| Site | Item | Callers | Removal condition |
| --- | --- | --- | --- |
| `app/crew_memory/proposal.rs:41` | `crew_memory_proposal_board` | Re-exported under `test-support` (`mod.rs:51`); test `tests/runtime/crew_memory.rs:215` | A surface reads the board outside tests, or the board is deleted |
| `proposal.rs:17` | `RECENTLY_CLOSED_LIMIT` | Only inside the board (`:77`, `:90`) | Same as the board |
| `proposal.rs:24` | `ClosedBoardEntry` | Built and sorted only in the board (`:67`, `:83`, `:119`) | Same as the board |
| `proposal.rs:118` | `recently_closed_order` | Only the board (`:89`) | Same as the board |
| `proposal.rs:131` | `proposal_view` | The board (`:62`, `:79`) and `open_proposal_views` (`:169`) | Same as the board |
| `proposal.rs:150` | `open_proposal_views` | The board (`:94`) | Same as the board |
| `proposal.rs:176` | `proposal_tokens` | `open_proposal_views` (`:154`) | Same as the board |
| `proposal.rs:184` | `similar_proposal_tokens` | `open_proposal_views` (`:165`) | Same as the board |
| `app/crew_memory/record.rs:51` | `decide_proposal` | Re-exported under `test-support` (`mod.rs:54`); test `tests/runtime/crew_memory.rs:159`. The `memory.decide_proposal` call at `record.rs:59` is the store's method | A surface decides a proposal |
| `app/crew_memory/space.rs:295` | `crew_memory_write` | Re-exported under `test-support` (`mod.rs:57`); tests `tests/runtime/crew_memory.rs:283` and `tests/runtime/distributed_drain/experiment_admission.rs:323` | An operator write path calls it outside tests |
| `space.rs:55` | `operator_memory_writer` | Only `crew_memory_write` (`:303`) | Same as `crew_memory_write` |
| `app/crew_memory/mod.rs:87` | `MemoryWriter::Operator` | Constructed only in `operator_memory_writer` (`space.rs:58`); other sites match it | Same as `crew_memory_write` |
| `app/evolution/ledger.rs:123` | `reconcile_evolution_checkpoint` | Re-exported under `test-support` (`evolution/mod.rs:28`); test `tests/runtime/resident_authority.rs:739` | A production path calls it, or it is deleted |

### Consequences

- Cost: the `allow` also hides dead code added to these items later, because the lint stays off for them until the attribute is removed.
- Alternative not taken: gate each item with `#[cfg(feature = "test-support")]`, or delete it, so it is absent from a build without the feature instead of silenced. That is a code change and is not made here.
- Crew memory is dormant (`proposal.rs` header), so the proposal and operator-write rows stay test-only until a surface uses them.
- `reconcile_evolution_checkpoint` repairs a projection after an interrupted post-commit ingestion, and no production path runs it. Whether one should is a separate decision.

## Authorization and audit stay behind the execution boundary

**Recorded:** 2026-12-14 · [ORB-36487]
**Code anchors:** `crates/orbit-core/src/app/exec/`, `crates/orbit-core/src/app/invocation.rs`

### Decision

The raw `require`, `authorize_session` and `record_audit_event` functions are no longer exported from `app/exec/`. Admission and row writing are private children of that boundary. The global dashboard audit guard is also visible only inside it. Another app cannot reach those functions even through their implementation modules.

- A run's replay or resume flow reads its source, then declares the completion requirement on a nested run command. That operation has no command governance row, tool row or invocation audit row: its enclosing command retains the original row and error mapping. This preserves the former record-dependent check's timing and grants. Drain readiness projects each start control through the same kind of row-free run command, preserving its short-circuit order and boolean result.
- Host edits declare their requirement and row to `run_global`, which admits the session before the edit and settles its one global row afterward. Pre-body host admission records only a denied attempt and only with a validated audit root. Replica registration admits twice against the same requirement through the same row executor: `register_workspace` calls `admit_register_replica` before reading the body, which passes the unvalidated global root to `exec::admit_global_request` with an operation requiring `DASHBOARD_WORKSPACE_REGISTER` and returns an `AdmittedRegistration` capability token; it does not first validate the root with `validated_host_root` as host edits do. `register_replica` then declares `.requires(&DASHBOARD_WORKSPACE_REGISTER)` on its own operation before calling `exec::run_global`, which admits the session again before settling its one global row.
- Invocation settlement lives in `exec/audit/scope.rs`; `app/invocation.rs` only exports its types. CLI dispatch, rendering, unwind, streaming and the already-recorded marker retain their existing order.
- Council delegation and child lifecycle evidence use the closed `RecordedOperation` variants. They are records of already-admitted internal work, not new user commands: re-admitting them or running a normal command audit would change authority or add a row. Their row constructors and raw writer now live in `exec`; callers can supply only the variant's event fields, not arbitrary command names or row attribution. Council persistence remains required before delegation proceeds. Child dispatch keeps its existing fatal versus best-effort error handling.

### Retained boundaries

These are explicit compatibility exceptions to a literal reading of “once,” not exports of the raw functions:

- `dashboard_access` is an operation preview for capability projections and HTTP refusal before opening a workspace or reading a body. It declares a governed requirement and executes the same session admission inside `exec`; it records nothing. The actual command still admits and audits according to its existing contract. Removing these previews would change HTTP error precedence and denied-row behavior. The old `dashboard_authorize` name exists only under `test-support` as an alias of this operation preview, keeping existing authorization fixtures unchanged.
- Under `test-support`, `app::audit::record_audit_event` aliases `exec::seed_audit_event`. Existing audit fixtures can still seed arbitrary historical rows. The production row writer stays private, including when that feature is enabled; the fixture wrapper is absent from a normal build.
- Desktop task projections and record validation retain the pure kernel decisions in `app/task/desktop/authorization.rs`, `snapshot.rs` and `write.rs`. These consume an explicit `ToolSessionContext` through `CallerEnvelope::mcp_session`, interleaved with coordination permission, task state, receipt and execution-evidence checks. They project available actions and enforce the same record checks at write time. Replacing them with dashboard admission would change session provenance and refusal order; wrapping every projection in ordinary command audit would add rows. The authorization helpers are private to the desktop module, its writes require the explicit typed session and receipt-bound request, and the existing desktop authorization/write scenarios hold the outcomes. These are record-policy checks, not access to the private command helpers.
- Strict proposed-task capture on `POST /api/tasks/create` uses dashboard session admission. `create_proposal` calls `task::admit_dashboard(state.session(), DashboardOperation::Propose)` at the start of its handler, and Core evaluates `Session::capabilities()` for that check. The handler sends `DashboardAction::Propose` through the audited web task mutation; `TaskApp` calls `create_proposed_task` with `ProposalCaptureCaller::Dashboard(session)`, whose shared `admit_proposal_capture` authorizes the caller and enforces the owner-host rule before writing. The former private `authorize_creation` preflight and handler-built MCP session are no longer part of this route ([ORB-37910] moved the admission into the task app; [ORB-37943] updated this entry to match).
- The generic tool entry owns tool policy, invocation attribution and its tool audit row before an app runs under `Caller::Tool`; its private no-workspace plugin authorizer (`adapter/command/dispatch/execute/global.rs`) keeps the kernel decision because it resolves CLI versus MCP provenance and per-operation capabilities without a `Core`; the task mutation writer owns owner-side `task.mutation` evidence and its existing lock-busy retry. They continue using the runtime's specialized audit API rather than the now-private default row writer. Their separate existing contracts and unchanged authorization/audit tests hold the behavior: moving them into normal command audit would duplicate rows or lose tool/session fields. Task `session_audit` remains a callback selected and invoked by `exec`, with dashboard authorization denials suppressing the task row as before. Lower-layer subsystem event logs are not command admission entry points.

No command, tool or HTTP output, grant, audit row shape or audit-row count is intentionally changed. No cross-crate dependency is added. The compile-fail evidence attached to the task records attempts from the audit app against both the former facade names and the private implementation modules.

## Task References

- [ORB-28318] — carried the proposal to the owner's approval.
- [ORB-31016] — designed the app tiers and carried them to the operator's approval.
- [ORB-27886] — recorded the STD-02 deviations this restructure answers.
- [ORB-28969] — adopted the STD-12 declaration and literal order gate with a shrinking root baseline.
- [ORB-29039] — added the written module-order guard and review rules for remaining lint gaps.
- [ORB-28985] — adopted the shared source-style checker as a differential gate and recorded its debt and remaining gates.
- [ORB-30229] — gated STD-12@6 R12's mod block and R27, with a fixer, ahead of the re-pin.
- [ORB-15932] — set the noun-by-noun order the conversions follow.
- [ORB-28391] — chose a worker's task reads when `Stored` is built.
- [ORB-28392] — chose coordination writes from the role.
- [ORB-28393] — folded the remaining worker-role checks and decided where routed tool calls belong.
- [ORB-28407] — moved pre-open routing into composition.
- [ORB-28675] — carried the pre-open routing question to the owner.
- [ORB-28647] — resolved the root, worker invocation and actor once in the CLI entry.
- [ORB-28390] — resolved the process role once in `Base`.
- [ORB-28417] — closed `orbit-core`'s exports to `app`, `Core` and `Error`.
- [ORB-28427] — moved the notice, search, evolution and crew memory operations into `app/` at `4022037bf`; the ratchet change and the 13 exemptions above are its record. A commit with the same subject, `6425e2200`, is not an ancestor of `f1df352b3`.
- [ORB-28451] — narrowed flows reaching only `Base` to `&Base`.
- [ORB-28454] — narrowed the remaining flows to `&Run`, ending Pass B.
- [ORB-28455] — deleted `OrbitRuntime` and `RuntimeKernel` and built runtime layers on demand.
- [ORB-28456] — retired zeroed ratchet counts to hard gates.
- [ORB-29440] — recorded the count changes, the approved source, the retirement condition and the 13 exemptions.
- [ORB-31022] — declared `orbit-core`'s app order, tiers and tier-line gate.
- [ORB-31738] — eliminated the last wrong-direction app edges.
- [ORB-34246] — retired STD-12@10 R12 on the whole tree but for six files in flight; ORB-34452 finishes it.
- [ORB-34460] — made R12 accept R20's trailing test module after one blank line (STD-12@11).
- [ORB-34248] — gated STD-12@6 R27 on the whole tree and removed its deviation; the regroup that fixed its last finding was ORB-34246's.
- [ORB-34247] — retired the STD-12@4 R16 debt and gated R16 on the whole tree, removing its deviation.
- [ORB-34249] — added `fix-super-super.py` and retired STD-12@4 R26 in 13 crates (289 files).
- [ORB-34584] — finished retiring STD-12@4 R26 in `orbit-core`, `orbit-runtime`, `orbit-store` and `orbit-web`, gated R26 on the whole tree and removed its deviation.
- [ORB-30772] — recorded the temporary STD-12@6 R27 group 1 ordering deviation before the v7 re-pin.
- [ORB-37910] — moved dashboard proposal-capture admission into the task app.
- [ORB-37943] — updated the Retained boundaries entry after the proposal-capture move.
- [ORB-38956] — removed path leases (PR #15364, 2026-12-19), retiring `lease-tokens.db` from decision 6.
- [ORB-40622] — vendored STD-12@13 and made the inline crate path finding cite R28.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

## Adopt the portable Rust layout checks

The approved transition to STD-12 v12 records existing R13 line width, R22 member
order and R27 import findings at d8f37633bc in `canon.baseline`. The portable
checker identified 2,966, 1,037 and 65 findings respectively. Keep the local
checks. The vendored checker also rejects a new path or a higher count for any
rule and path. Lower counts as files are fixed and remove each deviation at zero.
This decision covers only these layout findings. All security checks remain in force.

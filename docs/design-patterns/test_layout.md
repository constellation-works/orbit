---
type: pattern
summary: "Per-Module Sibling tests/ Directory"
last_validated: 2026-11-11
created_date: 2026-05-20
---
# Per-Module Sibling tests/ Directory

This pattern governs *where* unit tests live; whether a unit test should exist at all is decided by [Boundary-First Testing](test_strategy.md) — integration, golden and e2e tests are the default, and a unit test must meet its admission criteria.

Unit tests for the source files in a module live in a *sibling* `tests/` directory under that same module. Each test file mirrors its source file by name. Because the test file is a sibling of the source it covers (not a child of it), it can only reach `pub`, `pub(crate)`, and `pub(super)` items — never raw private ones. That *structurally* enforces "test through the module's exposed surface" without relying on author discipline.

```text
src/command/
  mod.rs                          # declares: mod skill; mod render; #[cfg(test)] mod tests;
  skill.rs                        # source
  render.rs                       # source
  tests/
    mod.rs                        # declares: mod skill; mod render;
    skill.rs                      # tests for sibling skill.rs
    render.rs                     # tests for sibling render.rs
```

```rust
// src/command/mod.rs        (or src/command.rs — both module-rooting styles work)
mod skill;
mod render;

#[cfg(test)]
mod tests;
```

```rust
// src/command/skill.rs
pub(crate) fn install_skill(...) -> Result<...> { ... }
fn internal_helper() { ... }                       // private — invisible to siblings
```

```rust
// src/command/tests/mod.rs
mod skill;
mod render;   // a stem that a leaf binds as a test double needs `pub(super) mod`; see Layout shapes
```

```rust
// src/command/tests/skill.rs
use crate::command::skill::install_skill;

#[test]
fn installs_skill_into_workspace() { ... }
```

The principle: keep production directory listings free of `#[cfg(test)]` artefacts, and let the file structure itself enforce that tests only exercise public seams. A private item is a signal to reassess the test's admission and boundary. Use an existing exported helper or runtime entry point when it proves the same guarantee economically. A qualifying private seam stays in the sibling tests file. It calls `pub`, `pub(crate)` or `pub(super)` items, or a `#[cfg(test)]` probe that production builds do not compile. `pub(super)` is the visibility a sibling test may require on a production seam such as a trait the fixture implements. Widening that seam to `pub` or `pub(crate)` only for the test is debt. Mounting the harness as a child of the leaf with `#[path]` is a violation.

## When to reach for it

- **You're adding a new module whose logic meets the unit-test admission criteria in [test_strategy.md](test_strategy.md).** Use this layout from the first file. If the module is a single source file with no nested directory yet, still put tests in a sibling `tests/<name>.rs`.
- **A module's inline test block has grown beyond a smoke test.** Move it to `<module>/tests/<source_filename>.rs` and let untestability surface as design pressure for cleaner public seams.
- **A test wants to verify behaviour at a `pub`/`pub(crate)` boundary.** That's exactly what this layout targets.

## When NOT to

- **You're tempted to "fix" a test failure by widening a private to `pub(crate)` purely for test access.** That's the smell the structural enforcement is meant to catch. Either restructure so the seam is at a deliberate public boundary, or accept that the helper is covered transitively through its caller. Visibility widening that exists *only* for tests is debt. A `#[cfg(test)]` probe ([Layout shapes](#layout-shapes)) is not that widening: production builds do not compile it.
- **You're writing an integration test that exercises the crate's public API end-to-end.** Add a module to the crate's integration binary for that area, `tests/<area>/main.rs` ([Integration-test cost](test_strategy.md#integration-test-cost)). It compiles against the crate's public surface, which is exactly what integration tests want. `orbit-core`'s `runtime` registration guard reports ordinary top-level files and `<name>/mod.rs` directories not reached by direct root declarations or explicit `#[path]` mounts. It follows mounts transitively through reached top-level Rust files, including explicitly mounted dot-prefixed files; unmounted dot-prefixed leftovers such as the legacy generated module list are not reported. A build script would rebuild the library and its dependents on every test edit, so none is used.
- Persistence and index lifecycle behavior that can use exported store and query helpers belongs in that area binary too; `crates/orbit-search/tests/lexical/main.rs` covers its SQLite migration and synchronous FTS updates through `LexicalIndex`.
- **The module has zero non-trivial logic worth a unit test.** Don't scaffold an empty `tests/` for the sake of uniformity.

After relocating a suite to a crate-root integration binary, remove its empty
source test module and unused private test support. In `orbit-exec`, sandbox
compiler/spawn fixtures are modules of `tests/sandbox/main.rs`; only admitted
private injection and security seams retain sibling source tests. The
[applied audit](../agents/records/reviews/unit-test-audit-orbit-exec-applied-2026-10-12.md)
records the per-identity coverage and the qualifying seams.

Where a crate had grown one integration binary per file, those files now share
one area binary. A file stays its own binary only when its header says why:
it installs signal handlers, or it mutates the process environment outside
`orbit_common::test_env`. Former roots are included at the area crate root, so
in-binary test paths do not change; only the Cargo binary name does.

- `orbit-common` cases are `tests/common/main.rs`, with one
  `isolate_test_process!()` for that binary.
- `orbit-store` cases are `tests/store/main.rs`. `support` and
  `git_test_support` are declared once, and the unit-test path includes
  `tests/store/support/git.rs`.
- `orbit-config` cases are `tests/config/main.rs`.
- `orbit-types` plugin, task, tool, workflow, workspace publication, digest
  and deferred-sandbox cases share `tests/contracts/main.rs`.
- `orbit-exec` streaming-stdout and validation-env cases are included in
  `tests/sandbox/main.rs`. `tests/signal_fanout.rs` stays separate because it
  installs `sigaction` handlers and raises SIGINT and SIGTERM.
  `tests/sandbox_profile_goldens.rs` stays separate so the golden gate selects
  that binary without linking the enforcement suite.

## Edge case: standalone top-level files

For source files directly under `src/` with no enclosing module directory, tests go in a top-level `src/tests/` directory mirroring them:

```text
src/
  lib.rs                          # declares: mod foo; #[cfg(test)] mod tests;
  foo.rs
  tests/
    mod.rs                        # declares: mod foo;
    foo.rs                        # tests for sibling foo.rs
```

## Anti-pattern: nested per-source `tests/` (do not use)

```text
src/command/
  skill.rs                        # WRONG: declares mod tests; here
  skill/
    tests/                        # WRONG: child of skill, not sibling
      mod.rs
      <topic>.rs
```

This nests the test module as a *child* of the source module. Children can read parent privates, so the structural "test only public" enforcement is lost — the convention then depends entirely on author discipline. Use the sibling layout shown above instead.

A leaf `#[path]` declaration is the same child module with the file moved. It is a violation even when the body sits in the parent's `tests/` directory. See [Layout shapes](#layout-shapes).

## Layout shapes

The test-layout sweep reads this list. One shape is admitted.

- **Sibling `tests/` (admitted).** The parent module declares `#[cfg(test)] mod tests;`. Rust resolves that to `<parent>/tests.rs` or `<parent>/tests/mod.rs`; having both is error E0761, so keep one. Each `<parent>/tests/<stem>.rs` covers the sibling source `<stem>.rs` and is not a child of that source. An explicit `#[path]` in a module root that names that same `tests/mod.rs` is this same shape, not the leaf form below. A module root is a `mod.rs`, a `lib.rs` or `main.rs` directly under `src/`, or a `<name>.rs` that owns a `<name>/` directory. `#[path]` resolves from the declaring file's directory, so write `"tests/mod.rs"` in a `mod.rs`, `lib.rs` or `main.rs`, and `"<name>/tests/mod.rs"` in `<name>.rs`. Prefer the bare `mod tests;` spelling.
- **Inline `mod tests { ... }` (violation).** A test module written inside a source file is a child of that file. Migrate it with the recipe below.
- **`*_tests.rs` beside the source (violation).** A sibling file whose name carries a `_tests` suffix. Move it under `<parent>/tests/` and drop the suffix.
- **Nested `<file>/tests/` (violation).** The directory anti-pattern above. The test module is a child of the leaf.
- **Leaf `#[path]` test module (violation).** A fault, security or platform harness keeps its body in the sibling file. Wiring that file from a leaf source file (any source file that is not a module root, as defined above) makes `tests` a child of the leaf:

```rust
#[cfg(test)]
#[path = "tests/<stem>.rs"]
mod tests;
```

`use super::*` then reaches that leaf's private items, private fields and private traits. The same violation is any other `#[path]` on a `#[cfg(test)] mod tests` in a leaf file, whatever path it names. Putting the body at `<parent>/tests/<stem>.rs` does not make the module a sibling: the parent's `tests/mod.rs` does not own it, and adding `mod <stem>;` there while the leaf declaration remains compiles the file twice.

### Admission does not change the layout

[test_strategy.md](test_strategy.md) admits a unit test only when a boundary test cannot prove the same guarantee economically: combinatorial pure logic, deterministic interleaving or fault injection, a security or safety invariant, or platform-kernel behaviour. That admission decides whether the test may exist. It does not admit a child of the leaf.

Keep an admitted harness in the sibling file.

- Call items that are already `pub`, `pub(crate)` or `pub(super)`.
- When the harness must drive an item that stays private in production builds, add a `#[cfg(test)]` probe with `pub(super)` or `pub(crate)` and call the probe. The production item stays private.
- `pub(super)` on the production item itself fits when that item is already the parent module's seam, such as a trait the sibling fixture implements. Do not widen it to `pub` or `pub(crate)` only so a test can call it.
- A leaf that binds a test double (`use tests as ...` under `cfg(test)`) binds the sibling module instead (`use super::tests::<stem> as ...`). That import needs the sibling declared `pub(super) mod <stem>;` in `<parent>/tests/mod.rs`: a plain `mod <stem>;` there is private to `<parent>::tests`, and the leaf `<parent>::<stem>` sits outside it, so the import fails with E0603 even when the double's functions are `pub(crate)`. The double's functions are `pub(crate)` inside that `#[cfg(test)]` module, so the production build does not see them.

### `#[path]` that is not this shape

`#[path]` that shares a fixture between the library and a crate-root integration binary is not a unit-test layout. The admission helpers included from `lib.rs` and `tests/runtime/main.rs` are that case, and they stay. A path attribute on the module root's own `mod tests`, as above, is the sibling layout.

## Reference: `orbit-mcp::adapter`

The MCP `adapter` module declares `dispatch`, `presentation`, `schema`, and `structured`, plus `#[cfg(test)] mod test_support;` and `#[cfg(test)] mod tests;`. Its unit test `adapter/tests/name_map.rs` covers the crate-root `name_map` module (`crate::name_map`, declared in `lib.rs`); `adapter/` has no `name_map.rs` source file for it to mirror. The private SSH proxy argv case stays in `orbit-mcp/src/remote/tests/proxy.rs`. Destination-session fault injection stays in `orbit-mcp/src/federated/probe/tests/session.rs`, beside `probe/session/`, because that reader is not a public seam. Listener bind policy, capability classes, server identity, and federated routing run through the crate-root `tests/boundary/` binary. Registry's public identity, publication and persistence cases share the crate-root `orbit-registry/tests/registry/main.rs` binary. Only the two admitted migration writer-fault and read/lock-interleaving harnesses remain in `orbit-registry/src/tests/workspace_registry.rs`, with their private callbacks and exact child entry point intact. Each test file accesses its sibling source through the narrowest deliberate visibility.

## Public contract tests in orbit-types

The audit's plugin, task, tool and workflow cases use the crate's exported API
from `crates/orbit-types/tests/contracts/main.rs`, grouped into surface modules
under that one binary. Workspace publication, digest and deferred-sandbox cases
are included in the same binary. These public helper checks need no sibling unit
module; the emptied source test declarations and their scaffolding are removed.
The later review gate-note unit admission retains its existing sibling layout.

## Migration recipe

For each source file with an inline `#[cfg(test)] mod tests { ... }`:

1. Identify the *parent* module — the directory the source file lives in.
2. If `<parent>/tests/` doesn't exist yet, create it with a `mod.rs`. Add `#[cfg(test)] mod tests;` to the parent's declaring file (`<parent>/mod.rs` or `<parent>.rs`) — once, not per source file.
3. Move the test body into `<parent>/tests/<source_filename>.rs`. Replace `use super::*;` with an explicit crate-root path, `use crate::<path_to_parent>::<source_module_name>::<item>;` — these must go through `pub` / `pub(crate)` / `pub(super)`.
4. Append `mod <source_filename_stem>;` to `<parent>/tests/mod.rs`.
5. Delete the inline block from the source file.
6. If a test requires a truly private item, check its admission and use an existing public boundary when possible. Preserve a qualifying private fault, security or platform harness in the sibling file. Reach an item that must stay private in production through a `#[cfg(test)]` probe (`pub(super)` or `pub(crate)`) that production builds do not compile. Give `pub(super)` only to a seam the parent module already shares, such as a trait the fixture implements. Do not fall back to the nested directory above or to a leaf `#[path]` module.
7. `cargo test -p <crate>` must pass.

For each sibling `*_tests.rs` file:

1. Move it to `<parent>/tests/<source_filename>.rs` (drop the `_tests` suffix; the directory says "tests" already).
2. Append `mod <source_filename_stem>;` to `<parent>/tests/mod.rs` (create the dir and the parent's `#[cfg(test)] mod tests;` declaration if absent).
3. Update imports: `use super::*;` becomes an explicit crate-root path, `use crate::<path_to_parent>::<source_module_name>::<item>;`.
4. `cargo test -p <crate>` must pass.

For modules already migrated to the *nested* anti-pattern (`<file>/tests/<topic>.rs`):

1. For each `<file>/tests/<topic>.rs`, fold the contents into a single `<parent>/tests/<file>.rs` (one file per source, not one per concern).
2. Delete the `<file>/tests/` directory entirely and remove `#[cfg(test)] mod tests;` from `<file>.rs`.
3. Ensure `<parent>/mod.rs` declares `#[cfg(test)] mod tests;` once for the whole parent module.
4. Update imports through the sibling path with an explicit crate-root path (`use crate::<path_to_parent>::<file>::<item>;`).
5. `cargo test -p <crate>` must pass.

For each leaf `#[cfg(test)] #[path = "tests/<stem>.rs"] mod tests;` (see [Layout shapes](#layout-shapes)):

1. Keep the test body at `<parent>/tests/<stem>.rs` when it already lives there. Otherwise move it to that path.
2. Declare it from the parent, once: `#[cfg(test)] mod tests;` on the parent module root, and `mod <stem>;` in `<parent>/tests/mod.rs`, written `pub(super) mod <stem>;` when a leaf binds the sibling as a test double (step 4). Remove the leaf `#[path]` declaration in the same change. Declaring both compiles the file twice.
3. Replace `use super::*;` and `use super::<item>` with an explicit crate-root path, `use crate::<path_to_parent>::<stem>::<item>;`. Those items must be `pub`, `pub(crate)` or `pub(super)`.
4. When the harness calls, constructs or assigns a private item, add a `#[cfg(test)]` probe with `pub(super)` or `pub(crate)` and call that probe. Leave the production item private. A leaf that imported its own test module (`use tests as ...` under `cfg(test)`) imports `super::tests::<stem>` instead; its sibling declaration must be `pub(super) mod <stem>;` (step 2), or the import is E0603. The double's functions are `pub(crate)` inside the `#[cfg(test)]` sibling module.
5. Carry the leaf declaration's `cfg` (platform gates included) onto the sibling `mod <stem>;`.
6. `cargo test -p <crate>` must pass.

A module-root `#[path]` that names the sibling `tests/mod.rs` is already the sibling layout. Leave it, or spell it `#[cfg(test)] mod tests;`, which resolves to the same file while no `tests.rs` sits beside `tests/mod.rs` (E0761).

## What tests assert (invariants vs. policy)

Tests assert what the code guarantees (parses, required fields present, ships disabled, structural safeguards, tool reachability). Crew, model, schedule, complexity and prompt wording are policy owned by config and prompts; a test may not pin them unless it cites the incident it guards.

## Admission fixture construction

The runtime distributed-admission fixtures use a test-only
`admission_test_support` module shared with orbit-core unit tests. Its
`admission_request`, `admission_ship_contract` and `admission_review_contract`
constructors live in `crates/orbit-core/tests/support/admission.rs`; `lib.rs`
and `tests/runtime/main.rs` include that file with `#[path]`, because an
integration test cannot import a `cfg(test)` library helper. The request
fixture deserializes required wire fields and lets serde default unrelated
optional capability and evidence metadata. Distributed-drain review fixtures
set `before_pr`, `before_landing`, `review`, `crew` and captured checks with
struct update syntax. A minimal `TaskCreateParams` comes from
`tests/support/task_params.rs` the same way (`task_create_params(title,
description, status)`), with the scenario's context files, complexity and crew set
by struct update.
The request helper uses the fixture caller version and current protocol schema.
Call sites may override caller metadata and provide `caller_before_pr` and
`review_gate` as needed. Keep request/run identity, the ship contract, claim
identity and phase, task, lineage and local admission transitions at the
scenario call site.

An additive optional wire field with a neutral serde default should require no
edits to these call sites or helpers. A scenario exercising that field must set
it explicitly. Do not add production `Default` implementations, change wire
defaults, or hide scenario-specific authority and cancellation setup to simplify
fixtures. Existing behavioral scenarios cover the helpers; source-text checks
and speculative fixture-only tests add no behavioral guarantee.

## Audit migrations

Orbit-core's existing behavioral cases now share the runtime integration binary's
`admission_audit/` modules. They use exported helper APIs, public runtime dispatch
and public store constructors for hostile fixture state. Each mutable case runs
in an exact child with inherited authority cleared and a disposable home. A moved
case carries its platform `cfg` from both the original function and declaring
module; native macOS cases remain macOS coverage.

The [per-identity reconciliation](../agents/records/reviews/unit-test-admission-orbit-core-2026-10-13.json)
records relocations, retirements and corrected admissions. Private broker scope,
worker scope/counters, keyed admission, injected stop/clock/probe behavior and raw
confined writers retain their required child fixtures and seams. Copying a private
implementation into an integration fixture or widening its visibility is not a
public-boundary migration.

The engine reconciliation uses the existing `tests/engine/main.rs` binary's
`admission_audit/` modules for exported provider/job helpers, deterministic commit
and shell actions, host push/PR operations, and public worktree collection. Empty
source modules and unused resume/commit/collector fixture support are removed.
Private inspection leases, CI query/clock injection, raw process observers and
final-removal safety seams keep their sibling layout, as recorded in the
[engine per-identity reconciliation](../agents/records/reviews/unit-test-admission-orbit-engine-2026-10-13.json).

## Public API integration suites

Tests of an exported crate API belong in the crate-root integration suite even
when they use only an in-memory definition or a temporary directory. For
example, `orbit-policy`'s validation, precedence and symlink checks exercise
`PolicyEngine` and `PolicyDef` through `tests/policy/admission.rs`; putting
those cases under `src/tests/` would not expose a private seam that the public
boundary needs. Keep `src/<module>/tests/` for admitted private logic,
deterministic interleavings, fault injection and platform behavior that the
crate-root boundary cannot reach economically.


Orbit-store's public persistence cases share `tests/store/main.rs`. The included
roots group the boundaries: `file_store.rs`, `task_mutations.rs`,
`migration_freeze.rs`, `task_registry_ledger.rs` and `publication.rs`. Those
roots keep their tests and helpers; `main.rs` declares their supporting
modules under matching directories. `tests/store/support/mod.rs`
supplies isolated child execution and the shared task-creation fixture. Disk
snapshots used as fixture
evidence deserialize exported persisted types; they do not copy the private
bundle reader. Private builders, ledger prefixes, counters and publication stage
hooks remain beside their source as documented in the
[per-identity reconciliation](../agents/records/reviews/unit-test-admission-orbit-store-2026-10-13.json).

Orbit-web's HTTP, log-rendering and dashboard Node cases share the existing
`tests/http_api.rs` binary, with fixtures under `tests/http_api/`. Empty API
`auto_tasks`, `distributed`, `origin`, `tasks` and `runs` source test modules are
removed, together with unused request/seeding support and the gate's test-only
permit getter. The [per-identity reconciliation](../agents/records/reviews/unit-test-admission-orbit-web-2026-10-13.json)
records 32 relocations and the two corrected private SSH budget/probe admissions.
The original 24 admitted cases and their child fixtures retain their sibling layout.

# Machine checks — STD-02 Architecture and errors

The gate that enforces each common rule in [STD-02](STD-02.md), or `review-only`. Ship a change with the gate its rule names, or say it is review-only. Rust-specific gates live in [`rust/checks.md`](rust/checks.md).

| Rule | Gate |
|---|---|
| R24 | A regression test that drives the rule through the shared function rather than through one surface (Orbit: the ship guard's test calls `submit_ship_run` directly); otherwise review-only |
| R25 | review-only |
| R39 | Dependency-direction check: the unit import graph is acyclic and follows the declared in-layer order. Between crates Cargo already refuses a cycle. Between modules the copyable scripts in [Dependency-direction check](rust/checks.md#dependency-direction-check-r1r7-r17) do not yet have the step; review-only until they do. |
| R40 | Dependency-direction check: the persistence unit imports no application unit, port or feature-rule unit (a crate edge once persistence is its own crate, R7). The naming of its API is review-only. |
| R41 | review-only |
| R42 | Dependency-direction check: the unit that defines a port does not import its implementation. Where the shapes live is review-only. |
| R43 | Architecture-map check in the structure gate, a copyable script ([below](#architecture-map-check-r43)): fails when a workspace crate is absent from the architecture doc, when a top-level module (`src/<name>.rs` or `src/<name>/`, `tests` excluded) is absent from its crate's section, when a path the doc writes in code formatting does not exist, or when a crate root or top-level module lacks a first-line `//!` doc. The crate list is read from `cargo metadata`. Whether a unit's sentence matches its `//!` sentence, where new code is placed, and the naming clauses are review-only. |
| R44 | Dependency-direction check: only the open and upgrade entry points import the legacy unit. Otherwise review-only. |
| R45 | review-only; the unit map R43 requires lists one application unit per subject, and the dependency-direction check (R6) holds their order |
| R46 | review-only; a project MAY add provider program and SDK crate names to its dependency-direction check |
| R47 | review-only |
| R54 | Chokepoint step in the dependency-direction check (R6), copyable from the Rust CLI template's `scripts/check-dependency-direction.sh` (constellation-works/rust-cli-template at e6bbd80, lines 333–340): fails when an `app/<subject>/mod.rs` does not forward to the chokepoint, when anything but the chokepoint calls `App::run`, when an `exec` or `execute` module sits under `app/` or under composition, or when the runtime unit imports composition or an application unit. For a project on the kit the runtime unit is the `cw-app` crate, so the last clause holds by the crate edge. The template's script has the first two clauses today; the other two are added to it before an adopter copies them. |
| R55 | review-only; verify `tier` (`core` or `tertiary`) in `about.md`, and for `core` repositories reject imports, paths, schemas or environment variables belonging to another custom system |
| R10 | review-only; an optional grep for `.contains(` on `stderr`, error `to_string()` or message values in classification code is a useful review aid; review state, identity and authority decisions for record ownership and exact scope, including quoted markers, prefix collisions and rendered labels |
| R36 | Adoptable lint `clippy::fn_params_excessive_bools` with `max-fn-params-bools = 1` catches two or more `bool`s on one function; a single mode `bool` is review-only (at `0` the lint also fires on setters and other data `bool`s) |
| R26 | review-only; a unit test per error constructor can assert that the resolved inputs appear in the message |
| R27 | Adoptable lints `clippy::wildcard_enum_match_arm` and `clippy::match_wildcard_for_single_variants` (see [Adoptable additions](rust/checks.md#adoptable-additions-beyond-orbits-baseline)); not in Orbit's baseline |
| R28 | A load-time test per bounded key (an out-of-range value is refused at load, naming the key); adoptable lints `clippy::cast_possible_truncation`, `clippy::cast_sign_loss`, `clippy::cast_possible_wrap` for the `as` ban; not in Orbit's baseline |
| R29 | Tests that make the source unavailable or failing and assert the explicit unknown state (not 0, empty, healthy or exit 0); a health check's test runs against a stopped or broken target; otherwise review-only |
| R30 | review-only (R27's exhaustive matches keep the outcome enum honest) |
| R31 | A negative test per fail-closed check (unverifiable input → refusal) and per fail-open channel (side-channel failure → primary operation succeeds and the failure is recorded); the class declaration is review-only |
| R32 | A test with one poisoned item among good ones: the good items complete, the bad one is reported by identity, and the summary counts it as a failure |
| R33 | A test per documented partial state that seeds it and asserts the recovery path completes or undoes it |
| R34 | A test per rejected input asserting the fixture root is unchanged afterwards; dry-run/real-run code sharing is review-only |
| R57 | review-only: a figure over grouped, filtered or joined records is checked for its stated population, its excluded count (including unmatched join keys) and that the groups plus the excluded count equal the population; a change to a grouping, pooling or join key ships a test with an overlapping key and a key with no join partner that asserts the parts still sum to the total. |
| R16 | Round-trip tests on persisted fixtures (old document deserializes; removed key warns; write → read → write is byte-stable); grep ban on `serde(default = "…now")` |
| R56 | review-only: a change that shortens a message must keep the full diagnostic in a field, and a change that drops a logged or audited field needs a stated reason. |

## Architecture-map check (R43)

The gate is one script, run in the structure gate beside the dependency-direction check. Copy `scripts/check-architecture-map.sh` from the constellation Rust CLI template (`constellation-works/rust-cli-template`, checked out at `codebases/rust-cli-template`; landed in constellation-works/rust-cli-template#37, `7a018d7`). It names no crate and reads the crate list from `cargo metadata`, so the copy needs no edit and a new crate or module fails the gate until the doc names it. It needs `cargo` and `python3`.

It fails, naming the file and the unit, when:

| Failure | What the script reads |
|---|---|
| A workspace crate has no section | A `##` heading in `ARCHITECTURE.md` whose first code span is the crate's name |
| A top-level module is not in its crate's section | `src/<name>.rs` or `src/<name>/` (`tests`, `bin` and the crate roots excluded) must appear as a top-level entry of the section's file tree, or as a code span `<name>.rs` or `<name>/` |
| A documented path does not exist | Every code span that looks like a path (it has a `/` or a file extension) and every entry of a crate section's fenced file tree. A span resolves from the repository root, from the section's crate, or as a path suffix inside it |
| A unit has no doc comment | Each crate root (lib or bin target) and each top-level module file (`<name>.rs`, else `<name>/mod.rs`) begins with a `//!` line |

Write the architecture doc for it:

- A path in code formatting is read as a claim that the path exists. Write a path that does not exist (a module the project chose not to have, a planned file) in plain prose, not in backticks. Placeholders (`<..>`, `$`, `*`, `…`) are skipped.
- A crate section's fenced block is its file tree under `src/`; indentation gives the nesting.

Exit status: 0 when the map matches, 1 with one line per problem, 2 when `cargo` or `python3` is missing or `cargo metadata` fails. A repository with no `crates/*/Cargo.toml` passes with nothing checked, so a single-crate project (*Scaling* in [STD-02](STD-02.md)) adapts the crate discovery before it relies on the gate. The template's tests for the script (`crates/tmpl-cli/tests/script.rs`) cover the four failures.

# Exemplars — STD-02 Architecture and errors, Rust

Worked examples of the rules in the [`rust`](rules.md) subgroup of [STD-02](../STD-02.md), as pointers into the Orbit codebase. Orbit is the example, not the audience: this file is optional reading, and useful only with an Orbit checkout.

Paths are relative to `codebases/orbit/`.

- R1 — `ARCHITECTURE.md#architecture` (tier diagram and rule); `ARCHITECTURE.md#crates` (per-crate table)
- R2 — `docs/architecture/orbit-core.md#layering`; `docs/design/orbit-core/4_decisions.md#extract-the-cli-facing-command-layer-into-orbit-cmd`
- R3 — `docs/architecture/orbit-config.md` ("Callers pass explicit roots"); `scripts/architecture/check-dependency-direction.sh` (the `ResolvedConfig::load|ConfigRoots::` scan of `orbit-runtime`)
- R4 — `ARCHITECTURE.md#architecture` ("Kernel crates ... never depend back on a feature"); `scripts/architecture/check-dependency-direction.sh#allowed_internal_deps` (`orbit-policy | orbit-exec` → common, types only)
- R5 — `docs/architecture/orbit-types.md` ("does no I/O of any kind"); `crates/orbit-types/Cargo.toml` `[dependencies]`
- R6 — `scripts/architecture/check-dependency-direction.sh` (crate allowlist `allowed_internal_deps`; the single-crate module rules after it); `clippy.toml` (`disallowed-methods`: process waits, fs writes and directory creation, syncs, channels); `AGENTS.md#rules` ("don't add cross-crate dependencies without updating ARCHITECTURE.md"); `crates/orbit-mcp/tests/boundary/dep_boundary.rs#mcp_depends_only_on_its_leaf_domains`
- R7 — `docs/design/orbit-core/4_decisions.md#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry` (bearing 5); `docs/architecture/orbit-store.md`
- R8 — `AGENTS.md#code` ("Default to `pub(crate)`"); `crates/orbit-store/src/lib.rs` module declarations (`pub mod contracts`, private `mod driver`, `mod repository`)
- R9 — `Cargo.toml#workspace.dependencies` and `#workspace.package`; `crates/orbit-types/Cargo.toml` (`serde.workspace = true`, `version.workspace = true`)
- R11 — `crates/orbit-common/src/error/orbit_error.rs#OrbitError` (`#[non_exhaustive]`, 128-byte size budget)
- R12 — `docs/design-patterns/error_translation.md#crate-boundary-error-translation`; `crates/orbit-automation/src/error.rs#automation_error_to_orbit`; `crates/orbit-engine/src/activity_job/dispatcher.rs#dispatch_error_to_orbit`; `scripts/architecture/check-error-translation.sh`
- R13 — `Cargo.toml#workspace.lints.clippy` (`unwrap_used`, `expect_used`); `crates/orbit-common/src/lib.rs` line 3 (`cfg_attr(test, allow(...))`)
- R14 — `docs/design-patterns/newtype.md#newtype-wrapper`; `crates/orbit-types/src/plugin/version.rs#Version` (`FromStr` + `#[serde(try_from = "String")]`); `crates/orbit-core/src/app/automation/preparation.rs#InstructionSnapshot` (private inner)
- R15 — `crates/orbit-common/src/lib.rs` line 1 (`#![deny(clippy::print_stderr, clippy::print_stdout)]`); `crates/orbit-cli/src/main.rs` lines 3–4 (the binary's print allow, with its reason); `crates/orbit-common/src/observability/logging.rs#init_default_subscriber`
- R17 — `AGENTS.md#code` ("Prefer the fewest moving parts"); `docs/design/orbit-core/4_decisions.md#remove-operation-mode-rather-than-keep-an-unused-authorization-layer`; `scripts/architecture/check-dependency-direction.sh` (the `retired_path` loop over retired orbit-store ownership paths)
- R18 — `AGENTS.md#code` ("~800 lines per file is a split signal")
- R19 — `docs/design-patterns/test_layout.md#per-module-sibling-tests-directory`; `crates/orbit-mcp/src/adapter/tests/`; `scripts/rust-style/check-orphan-modules.sh`
- R20 — `docs/design-patterns/test_layout.md#when-not-to`; `crates/orbit-cli/tests/`
- R21 — `AGENTS.md#rules` (text-matching ban); `docs/design-patterns/test_layout.md#what-tests-assert-invariants-vs-policy`
- R22 — `Cargo.toml#workspace.lints.clippy`; `Makefile#ci-lint`; `scripts/ci/ci-guardrails.sh` (`cargo clippy --workspace --all-targets -- -D warnings`)
- R23 — `deny.toml`; `scripts/release/cargo-deny.sh`; `Makefile#audit`
- R35, R37–R38 — none yet: Orbit predates them and is listed under *Deviations* in [`STD-02.md`](../STD-02.md#deviations).
- R58 — `docs/design-patterns/module_hierarchy.md#a-parent-controls-the-path`
- R59 — `crates/orbit-engine/src/executor/automation/vcs/review/mod.rs#Gate`
- R60 — `crates/orbit-engine/src/executor/automation/vcs/delivery/complete/observation.rs#Observation`; `docs/design-patterns/dependency_injection.md` for the pattern
- R61 — `docs/design/vcs-domain/2_design.md#allowed-dependencies` declares the edges; `scripts/architecture/check-dependency-direction.sh#check_vcs_siblings` is the check

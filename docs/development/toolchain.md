---
type: context
summary: "Rust toolchain rules (workspace-local toolchains, MSRV, pinned channel, Windows), supply-chain audits with cargo-deny, vendored dashboard JavaScript, and leaf step diagnostics."
reader: "a contributor changing Rust toolchains, dependencies, Windows code, vendored dashboard JS or pipeline diagnostics"
question: "which toolchain, Windows, supply-chain and step-diagnostic rules apply when changing Orbit?"
created_date: 2026-11-27
---

# Rust toolchain, supply chain and step diagnostics

Orbit pins its Rust channel in `rust-toolchain.toml`, enforces an MSRV in `Cargo.toml`, audits both Cargo workspaces with `cargo-deny`, gates Unix-only code for Windows, and records lock-wait and rebase-conflict diagnostics on leaf steps.

**On this page**

- [Use workspace-local Rust toolchains](#use-workspace-local-rust-toolchains)
- [Keep MSRV and the pinned toolchain in sync](#keep-msrv-and-the-pinned-toolchain-in-sync)
- [Gate Unix-only code for Windows](#gate-unix-only-code-for-windows)
- [Audit dependencies with cargo-deny](#audit-dependencies-with-cargo-deny)
- [Refresh vendored dashboard JavaScript](#refresh-vendored-dashboard-javascript)
- [Read leaf step diagnostics](#read-leaf-step-diagnostics)

<a id="workspace-local-rust-toolchains"></a>

## Use workspace-local Rust toolchains

When the active policy denies `share/doc/rust/html/core/macro.env.html`, `proc.spawn` refuses a workspace-local `rustup` install that would write `rust-docs` and names the rule that matched. The `default` and `complete` rustup profiles include those docs. Under the [shipped policy](../config/09-sandbox.md#default-environment-file-denials), the rustdoc page is outside the stock `**/*.env.*` deny for write-capable profiles.

The effective root is the child's `RUSTUP_HOME` when set, otherwise the child's `HOME` (or `USERPROFILE`) `/.rustup` fallback. A relative `RUSTUP_HOME` or relative home resolves against the workspace root. The guard sees the child's environment, not the worker's ambient one.

A validation command that needs a workspace-local toolchain uses an absolute preprovisioned minimal one, or installs it as `scripts/codeql-rust-local.sh` does:

```bash
rustup toolchain install <version> --profile minimal --component rust-src --no-self-update
```

For policies that deny the page, the guard also checks whether `cargo` or a rustup proxy would auto-install `rust-docs` into a workspace effective root. It resolves the rustup profile as follows:

| Selection path | How the guard resolves the profile |
|---|---|
| Toolchain file | The file's `profile` wins when set; else the effective root's `settings.toml` profile, then `default`. A `rust-docs` component still refuses. |
| Explicit `+toolchain` or `RUSTUP_TOOLCHAIN` | Ignores the nearby toolchain file; checks only `settings.toml`'s profile, falling back to `default`. |
| `settings.toml` has `[overrides]` and no explicit selector | Cannot resolve the selected toolchain; conservatively checks `settings.toml`'s profile or `default` and refuses if it includes `rust-docs`. |

A configured `profile = "minimal"` without a `rust-docs` component is allowed. Existing toolchains and roots outside the workspace (`~/.rustup`) are untouched.

A managed Linux run that creates a denied file, such as `.env`, `.env.local` or `secrets.env`, on a committable path fails the post-run guard. Under `.orbit/tmp/` scratch (which commit never includes), the guard removes the match, logs a warning and records a denied modify in the run audit. A test fixture there must not depend on the file surviving the step.

<a id="toolchain-msrv"></a>

## Keep MSRV and the pinned toolchain in sync

- **MSRV (minimum supported Rust version):** `rust-version` in `[workspace.package]` of the root `Cargo.toml`. It is checked with `cargo check --workspace --locked` by the `msrv` job in `.github/workflows/msrv.yml` (push to `agent-main` only; no longer on pull requests) and by `make ci-fast`. Keep the `MSRV` variables in `msrv.yml` and the `Makefile` equal to it.
- **Rust 1.89 import limit:** pull-request guardrails reject `use super as <name>;` and `use super::{self as <name>, ...};`, which Rust 1.89 cannot resolve. Use the module's full path instead.
- **Pinned toolchain:** [`rust-toolchain.toml`](../../rust-toolchain.toml). Every non-MSRV CI step that installs Rust repeats its version, including the shard jobs' "Start the pinned toolchain install" step (a `rustup` command, not the toolchain action).

Bump the pinned toolchain in one PR. Update `rust-toolchain.toml` and those CI steps together, fix any new compiler or Clippy diagnostics, and confirm `make ci-fast` and `make ci-lint` pass on the new version. Leave the `msrv` job on the declared minimum. If a change needs a newer compiler or a dependency raises MSRV, update `rust-version` and both `MSRV` variables in that same PR.

<a id="windows"></a>

## Gate Unix-only code for Windows

Orbit supports macOS and Linux. On Windows, the supported route is the Linux build inside [WSL2](../runbooks/RB-23-windows-wsl2.md). Native Windows is not supported. A [workflow started by hand](hosted-ci.md#compile-for-windows-by-hand) compiles for it and lists the errors; no required check does.

- Put code using Unix-only APIs (`libc`, `std::os::fd`, `std::os::unix`) behind `#[cfg(unix)]`. Its `#[cfg(not(unix))]` counterpart must return an explicit unsupported error or `Unknown` and never invent Windows semantics.
- Gate tests that need those APIs or drive a `#!/bin/sh` fake with `#[cfg(unix)]` at the narrowest level (test, module, or `#![cfg(unix)]` for a POSIX-only file). Gate them; never delete them.

<a id="supply-chain-cargo-deny"></a>

## Audit dependencies with cargo-deny

[`cargo-deny`](https://embarkstudios.github.io/cargo-deny/) checks two independent Cargo workspaces using the shared [`deny.toml`](../../deny.toml). Both CI lanes pin `cargo-deny` `0.19.9`.

The main PR job runs all checks on the root graph through `scripts/ci/ci-guardrails.sh` (advisories, yanked versions, licenses and sources). That command does **not** cover `desktop/Cargo.lock`.

The **Desktop advisories** job in [`desktop.yml`](../../.github/workflows/desktop.yml) separately runs the advisory check against `desktop/Cargo.toml` with `--locked`, including native default dependencies and all target platforms. It fails if `cargo-deny` is missing, and never adds a native build to the main Check job's 400-second budget.

Run these commands from the repository root before landing a dependency change:

```bash
cargo install cargo-deny --version 0.19.9 --locked   # once
make audit                                         # root graph, all checks
scripts/release/cargo-deny.sh --manifest-path desktop/Cargo.toml --locked check advisories
python3 scripts/release/test-desktop-advisories.py           # requires PyYAML
```

### Licenses, exceptions and offline checks

- **New license:** add its SPDX identifier to `[licenses].allow` only if it is permissive or public-domain-equivalent, with a comment naming the crate(s) and, for weak copyleft such as MPL-2.0, a justification. Never add copyleft that would bind Orbit's own sources; replace the dependency.
- **Advisory exception:** add one only when no patched release exists (otherwise bump the dependency). Use an individually reviewed `[advisories].ignore` object with `id` (`RUSTSEC-YYYY-NNNN`) and a `reason` naming Orbit's exposure, exact dependency chain, upstream constraint, re-review owner and a `Re-review YYYY-MM-DD` date about six months out.
- **Re-review and workspace scope:** re-review by that date and remove the entry when a fix lands. Ignores apply by ID across both graphs, not by version or workspace, so review any new occurrence outside the documented chain.
- **Retiring an ignore:** for `advisory-not-detected`, confirm the ID no longer matches **either** workspace before removing it, then rerun both commands. Desktop-only exceptions naturally warn on the root graph. Review reintroduced advisories afresh; never allow all unmaintained crates or future unknown IDs.
- **Read-only advisory database:** set `CARGO_DENY_DB_PATH` (or `ORBIT_CARGO_DENY_DB_PATH`) to a writable directory so `scripts/release/cargo-deny.sh` points `[advisories].db-path` there; the invoking runner cleans it up. Sandboxed agent dispatches with scratch writes get a per-run directory injected automatically; read-only profiles get none and fail closed.
- **Offline:** set `CARGO_DENY_DISABLE_FETCH=1` (or `ORBIT_CARGO_DENY_DISABLE_FETCH`, `CARGO_DENY_OFFLINE`, `ORBIT_CARGO_DENY_OFFLINE`) to check against a local clone of [`rustsec/advisory-db`](https://github.com/rustsec/advisory-db) (default directory `advisory-db-3157b0e258782691`) or the environment's fixture. Missing or stale data fails; it never passes by skipping.

### YAML parser choice

The `serde_yaml` dependency key aliases [`yaml_serde`](https://github.com/yaml/yaml-serde) 0.10.7, the YAML organization's continuation of the archived `serde-yaml`. It keeps the same codecs, `Value`/`Mapping` API and error types, so persisted formats stay unchanged (`serde_yaml_ng` and `serde_norway` were staler; `serde-saphyr` lacks the compatible `Value` API).

Its backend, [`libyaml-rs`](https://github.com/yaml/libyaml-rs) 0.3.0, is a C-to-unsafe-Rust translation of libyaml; review upstream activity on upgrades. After changing the parser, run `cargo test --locked -p orbit-types --lib` and `cargo test --locked -p orbit-tools --tests`.

### Current desktop advisory exceptions

Assessed on 2026-12-31. **Orbit desktop maintainers (dependency/CI PR reviewers)** own re-review by **2027-04-19**, checking published parent manifests and removing each exception as soon as its chain can migrate. These advisories report unmaintained packages, not demonstrated exploitation.

| Advisory | Committed desktop chain | Migration constraint |
|---|---|---|
| [RUSTSEC-2024-0370](https://rustsec.org/advisories/RUSTSEC-2024-0370.html) | `orbit-desktop -> tauri 2.12.4 -> gtk 0.18.2` via `gtk3-macros 0.18.2` and `glib 0.18.5 -> glib-macros 0.18.5` to `proc-macro-error 1.0.4` | Build-time macro diagnostics; [Tauri 2.12.4](https://docs.rs/crate/tauri/2.12.4/source/Cargo.toml) requires `gtk ^0.18`, while published [Tauri 2.13.1](https://docs.rs/crate/tauri/2.13.1/source/Cargo.toml) (and [2.13.0](https://docs.rs/crate/tauri/2.13.0/source/Cargo.toml)) already accepts `gtk ^0.19` and drops `proc-macro-error`; desktop stays on `tauri 2.12.4` / `gtk 0.18.2` pending a coordinated Tauri 2.13 upgrade across the GTK/WebKit stack, `TAURI_CLI_VERSION`, MSRV (`1.92`/`1.94` vs declared `1.89`), and Linux/macOS build validation |
| [RUSTSEC-2026-0371](https://rustsec.org/advisories/RUSTSEC-2026-0371.html) | `orbit-desktop -> notify-rust 4.18.2 / tauri-plugin-opener 2.7.2 -> zbus 5.19.2 -> zbus_names 4.3.5` (also via `zbus_macros 5.19.2`) | Names moved into zbus 6; remaining constraint: published `tauri-plugin-opener 2.7.3` still requires `zbus ^5.9` (published `notify-rust 4.19.1` already requires `^6`) |
| [RUSTSEC-2026-0370](https://rustsec.org/advisories/RUSTSEC-2026-0370.html) | Same parents and `zbus 5.19.2 -> zvariant 5.15.2` (also via `zbus_macros` and `zbus_names`) | Wire format moved into zbus 6; remaining constraint: published `tauri-plugin-opener 2.7.3` still requires `zbus ^5.9` (published `notify-rust 4.19.1` already requires `^6`) |
| [RUSTSEC-2026-0372](https://rustsec.org/advisories/RUSTSEC-2026-0372.html) | Same parents and `zbus 5.19.2 -> zvariant 5.15.2 -> zvariant_derive 5.15.1` | Derives moved into zbus 6; remaining constraint: published `tauri-plugin-opener 2.7.3` still requires `zbus ^5.9` (published `notify-rust 4.19.1` already requires `^6`) |

Published [Tauri 2.13.0](https://docs.rs/crate/tauri/2.13.0/source/Cargo.toml) (2026-11-28) and [2.13.1](https://docs.rs/crate/tauri/2.13.1/source/Cargo.toml) (2026-12-12) already require `gtk ^0.19`, and `gtk3-macros 0.19.0` and `glib-macros 0.22.11` no longer depend on `proc-macro-error`. The committed desktop graph stays on `tauri 2.12.4` / `gtk 0.18.2` because moving requires a coordinated upgrade across `tauri`, `tauri-build`, `tauri-plugin-dialog`, `tauri-plugin-fs`, `gtk 0.19`, `glib 0.22`, `webkit2gtk 3.1`, `wry 0.58`, and `tray-icon 0.27`, updating `TAURI_CLI_VERSION` from `2.12.3` in step with `desktop/Cargo.toml`'s `tauri = "2.12"` line across `desktop.yml`, `desktop-macos.yml`, `release.yml`, and `desktop/README.md`, raising the effective MSRV from `1.90` (already declared by locked `tauri 2.12.4`, `tauri-build 2.7.3`, and `tauri-plugin-opener 2.7.2` against `desktop/Cargo.toml`'s declared `rust-version = "1.89"`) to `1.92` (`tauri 2.13.1`, `gtk 0.19.0`, `webkit2gtk 3.1.0`, `wry 0.58.3`, `tray-icon 0.27.0`) and `1.94` (`tauri-plugin-dialog 2.9.0`, `tauri-plugin-fs 2.8.0`), and validating native Linux and macOS desktop builds.

The three `zbus` findings describe one upstream consolidation into `zbus 6`, while each ID keeps its own disposition in `deny.toml`. The committed desktop graph resolves [notify-rust 4.18.2](https://docs.rs/crate/notify-rust/4.18.2/source/Cargo.toml), which requires `zbus ^5`, and [tauri-plugin-opener 2.7.2](https://docs.rs/crate/tauri-plugin-opener/2.7.2/source/Cargo.toml), which requires `zbus ^5.9`. Upstream migration is uneven: published [notify-rust 4.19.1](https://docs.rs/crate/notify-rust/4.19.1/source/Cargo.toml) already requires `zbus ^6` for Unix targets, but published [tauri-plugin-opener 2.7.3](https://docs.rs/crate/tauri-plugin-opener/2.7.3/source/Cargo.toml) still requires `zbus ^5.9` on Linux, so that parent is the remaining constraint on retiring the `zbus` 5 chain. Substituting `zbus 6` needs upstream API migrations. No patched standalone version is listed for these four advisories.

Until tauri-plugin-opener migrates, accept the documented maintenance risk with exact-ID exceptions. `test-desktop-advisories.py` runs the workflow's real audit command with real Cargo and `cargo-deny` against tiny independent workspaces and an offline fixture advisory database.

That regression checks both workspaces and stale lockfiles. The root-only command misses a desktop-only finding, the desktop command fails, an exact-ID exception passes, another unknown ID still fails, and a stale desktop lockfile fails without being rewritten. Only the local fixture dependency's metadata source is adapted to registry form, so no crate download or native build is needed.

### Current workspace chrono exceptions

Assessed on 2026-11-18. **Orbit dependency maintainers** own re-review by **2027-02-17** and removal once workspace migration completes. Both advisories report unmaintained crates, and `cargo-deny` finds no safe upgrade.

| Advisory | Root dependency chain | Constraint |
|---|---|---|
| [RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543.html) | Orbit crates use `chrono 0.4.43` directly; `rmcp`, `schemars` and `orbit-automation -> cel 0.16.1` also depend on it | All `chrono` versions are affected; no patched release exists |
| [RUSTSEC-2026-0555](https://rustsec.org/advisories/RUSTSEC-2026-0555.html) | `orbit-automation -> cel 0.16.1 -> chrono-tz 0.10.4` (the `cel` `chrono` feature behind CEL temporal values) | No safe upgrade exists; removal requires migrating CEL temporal evaluation |

`rusqlite` keeps its `chrono` feature off, and `croner` builds without its `chrono` feature, so neither adds a `chrono` edge. Scheduling test fixtures evaluate DST in host-local time instead of `chrono-tz`.

<a id="vendored-dashboard-javascript"></a>

## Refresh vendored dashboard JavaScript

DOMPurify and marked are vendored under [`crates/orbit-web/assets/dashboard/vendor/`](../../crates/orbit-web/assets/dashboard/vendor/). [`VENDOR.md`](../../crates/orbit-web/assets/dashboard/vendor/VENDOR.md) holds the refresh procedure.

After changing the pins in `package.json`, refresh with `./scripts/dashboard/refresh-dashboard-vendor.sh`; never edit the blobs by hand. `make ci-guards` and `make ci-fast` run [`check-dashboard-vendor.py`](../../scripts/dashboard/check-dashboard-vendor.py), which fails on a digest mismatch or drift between the manifest, `package.json` and `package-lock.json`.

Dependabot and GitHub security alerts watch these packages, and the `dependabot-alert-sweep` routine (`dependabot_alert_sweep_pipeline`) files remediation tasks. `cargo-deny` does not see them.

<a id="leaf-step-diagnostics"></a>

## Read leaf step diagnostics

A leaf step is one synchronous step executed inside a delivery pipeline or workflow run. Orbit records three diagnostics on leaf steps.

### Lock wait timing (`lock_wait_ms`)

`orbit run show` exposes `lock_wait_ms` on step records and displays positive values in its table and step detail.

Timing sums advisory file-lock acquisition (including turnstile waits and failed acquisition) and store writer mutex waits inside the synchronous leaf, across retries and recovery. Each leaf owns its own scope: parallel workers and nested steps do not borrow another step's waits. Child processes and SQLite's internal busy-handler waits are excluded.

Historical records have unknown (`null`) timing; zero means the scope observed less than one millisecond of acquisition wait. The completion audit event retains timing even when the leaf fails, and terminal worker summaries copy it into stored step rows.

### Worktree Git administrative directory check

Worktree setup checks that the native delivery process can create and remove a private directory in the linked worktree's Git administrative directory before starting the implementer. A refusal names the directory and requires restoring native pipeline access.

A claimed worker (a follower host running a claimed task) reports this as an environment failure. The owner retains the claim evidence for operator inspection instead of treating it as a failed candidate.

The implementer sandbox intentionally denies writes to Git metadata, so its denial is not evidence that native `sync_base` lacks access. The check does not change sandbox permissions or modify candidate and claim data.

### Stopped rebase conflict diagnostics

A stopped `git_rebase` (the delivery pipeline's `sync_base`) records `conflicting_paths` and `conflicting_files` in its checkpoint output before recovery, and supplies both to the recovery leaf.

Each entry in `conflicting_files` carries `deterministically_resolvable`. It is `true` only when unmerged index object IDs and modes prove identical sides or a side unchanged from the base, with both ours and theirs present:

- A missing ours or theirs stage is always `false`, including rename/delete conflicts.
- A missing base stage is `true` only for identical add/add sides.
- Distinct edits and malformed evidence are conservatively `false`.

This flag is diagnostic: recovery still validates and resolves the stopped rebase under existing rules. On resume, an incomplete step retains only these two diagnostic fields outside the usable pipeline until it runs successfully.

A new conflict supersedes them, including an explicit empty list, and that supersession survives final-recovery invalidation of the step's pipeline entry. Diagnostics neither skip execution nor expose failed outputs to templates.

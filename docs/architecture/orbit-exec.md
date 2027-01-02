---
type: context
summary: "Architecture map for orbit-exec: what it owns, main modules, dependencies and entry points."
last_validated: 2026-12-20
tags: [architecture, orbit-exec]
created_date: 2026-11-08
---

# orbit-exec

## What it owns

Sandboxes and runner entry points for commands run under an `FsProfile`; process supervision, capture, timeouts.

## Main modules and types

`runner` (`run_process`, `ExecRequest`), `result` (re-exports `ExecutionResult` from `orbit-types`), `sandbox` (`Sandbox`), `browser_kit`, `linux_sandbox`, `macos_sandbox`, `build_sandbox`, `supervision`. See ``crates/orbit-exec/src/lib.rs``.

## Dependencies

- Depends on (internal, production): `orbit-common`, `orbit-types` (dev: `orbit-exec` for `test-support`).
- Depends on (shared crate): `cw-sandbox`, which holds the parts of a sandbox that know nothing of Orbit: rule expansion, inherited descriptors, and Landlock grants and rulesets. Orbit keeps the lists of host paths, the child environment and its error text.
- Depended on by: `orbit-core`, `orbit-engine`, `orbit-runtime`, `orbit-tools`.

Enforced by `scripts/architecture/check-dependency-direction.sh`; table in `ARCHITECTURE.md`.

## Entry points

Start reading at `crates/orbit-exec/src/lib.rs`.

Design intent: [docs/design/policy-sandbox/](../../docs/design/policy-sandbox/) — this page describes the code as it is; the design folder holds intent.

Every sandbox needs Unix. On Windows the crate still compiles, and each entry point that would confine a program returns `PolicyDenied` before it starts anything. Asking for an inherited descriptor there is refused too.

## Ownership by module

- `browser_kit`: Host headless browser kit layout, state probes, and worker environment variables; imports `orbit-common` and `serde` only.
- `build_sandbox`: Install-time plugin build sandbox profile (`spec.build`), the script profile's supervised run, and `run_host_line`, the one run with no profile, which supervises an approved operator act's command line (`/bin/sh -c` or a matched entry's words run directly, own session, no stdin, capped log, timeout); imports `credential_paths`, `linux_landlock`, `macos_sandbox`, `sandbox_error`, `supervision`, `orbit-common`, `orbit-types`, and `cw-sandbox`.
- `credential_paths`: Canonical list of host credential locations denied to confined worker children across platforms; imports `std`, `orbit-common`, and `orbit-types` only.
- `git` — Supervised host Git processes. `Command` applies the Git environment and argument policy. `Outcome` preserves text or raw bytes and reports timeout and exit failures. Callers supply the operation and remaining time budget. `IndexChange` encodes literal paths and the supplied author and committer. `Rewrite` preserves Git exits and deadlines for branch recovery. This module uses `runner`, `sandbox`, `supervision` and `orbit-common`.
- `linux_landlock`: The Landlock boundary of a plugin backend: its host paths, child environment and ABI refusal. `cw-sandbox` compiles the grants and applies the ruleset; imports `process`, `runner`, `sandbox_error`, `orbit-common`, and `cw-sandbox`.
- `linux_sandbox`: Linux Bubblewrap write-confinement compiler and spawn helper for CLI-backed agents; expands rules through `cw-sandbox`; imports `credential_paths`, `sandbox_error`, `orbit-common`, `orbit-types`, and `cw-sandbox`.
- `macos_sandbox`: macOS `sandbox-exec` SBPL profile compilation and sandboxed spawn; imports `credential_paths`, `process`, `orbit-common`, and `orbit-types`.
- `process`: Low-level child-process spawn. Hands `InheritedFd` to `cw-sandbox`, which maps the descriptors before `exec`; imports `runner`, `orbit-common`, and `cw-sandbox`.
- `result`: Re-export of `ExecutionResult` from `orbit-types`; imports `orbit-types` only.
- `runner`: Subprocess execution request (`ExecRequest`), environment/stdin modes, and `run_process` entry points; imports `process`, `sandbox`, `supervision`, `orbit-common`, and `orbit-types`.
- `sandbox`: `Sandbox` strategy trait and `NoSandbox` default implementation; imports `process`, `runner`, and `orbit-common`.
- `sandbox_error`: Reports a `cw-sandbox` refusal as an `OrbitError`; imports `orbit-common` and `cw-sandbox`.
- `supervision`: Exec stream-capture and stop-cause policy over `orbit_common::process::supervisor`; imports `orbit-common` only.
- `validation_env`: Environment assembly for owner-side repository validation and `local_shell` tooling; imports `runner` and `orbit-common`.

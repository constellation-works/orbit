---
type: context
summary: "Architecture map for orbit-common: what it owns, main modules, dependencies and entry points."
last_validated: 2027-01-02
tags: [architecture, orbit-common]
created_date: 2026-11-08
---

# orbit-common

## What it owns

`OrbitError` and shared mechanisms: fs/path, process supervision, storage, protocol/YAML codecs, observability, security (release signing, redaction, `security::child_env`).

## Main modules and types

`error` (`OrbitError`), `fs`, `process` (`process::OwnedChild`, `process::supervisor`), `security`, `storage`, `protocol`, `observability`, `env` (`Env`, the one capture of the process environment), `env_vars` (fixed process environment names and their reference entries), `text`, `governance`, `migration`, `model`, `model_defaults`. See ``crates/orbit-common/src/lib.rs``.

## Dependencies

- Depends on (internal, production): `orbit-types`.
- Depended on by: all other workspace crates except `orbit-types`.

Enforced by `scripts/architecture/check-dependency-direction.sh`; table in `ARCHITECTURE.md`. The same script keeps two module edges out: `error` never names `fs`, and `security` never names `test_env`.

## Entry points

Start reading at `crates/orbit-common/src/lib.rs`.

Design intent: [docs/design/orbit-core/](../../docs/design/orbit-core/) — this page describes the code as it is; the design folder holds intent.

## Ownership by module

- `env`: `Env`, the immutable snapshot each binary's `main` takes once with `Env::capture()` and passes to composition. The snapshot supplies run-time names and the full list for child environments. Common path, authorization, logging and child-process helpers receive it from their callers. `env` also counts the live scoped test environments: `test_env` guards update the count and `security` redaction reads it.
- `env_vars`: Names and reference entries for the fixed environment variables Orbit reads, with typed accessors on `Env`. Test hooks are available in tests and `test-support` builds. Debug CLI builds also expose the durability, image digest and JSONL fixture hooks.
- `error`: Workspace surface error type (`OrbitError`), structured refusal payloads, and error classification helpers, including the lock-timeout evidence and read-only/access I/O classifiers that `fs` re-exports; imports `governance` and `orbit-types`.
- `fs`: Shared filesystem, locking, path-safety, atomic I/O, Git, glob, and selector primitives; `fs::io::dir_at` is the Unix descriptor-relative directory module (`openat`, no-follow `fstatat`, `fstat`, `unlinkat`, and directory entry reads) that checkout scratch GC, worktree GC, and artifact-repair source walks call; `fs::path` also owns global-root path identities shared by runtime storage and sandbox boundaries; `fs::descriptor` tells a failure caused by running out of file descriptors from any other, for surfaces that word it plainly; `fs::lock_wait` times lock waits and holder record writes per thread and tells a wait when its requester has left (`while_wanted`); `fs::file_lock` and `fs::io` re-export the lock-timeout evidence and access classifiers that `error` owns; imports `env`, `env_vars`, `error`, `process`, and `orbit-types`.
- `governance`: Shared operation registries, capability authorization, tool schemas, and governance specs; imports `env`, `env_vars`, `error`, `protocol`, and `orbit-types`.
- `migration`: Forward-only schema migrations for YAML artifacts; imports `error`.
- `model`: Shared model pricing tables and cost-lookup helpers; imports `orbit-types` only.
- `model_defaults`: Single source of truth for Orbit's default model names; imports `std` only.
- `observability`: Tracing subscriber setup, log rotation, and audit execution IDs; imports `env`, `fs`, and `security`.
- `process`: Bounded child-process execution, process-group supervision, build-budget admission, signal helpers, and `process::cpu` for the CPU time of this process and its reaped children; imports `env`, `env_vars`, `error`, `fs`, `security`, `text`, and `orbit-types`.
- `protocol`: Canonical JSON ordering, YAML codecs, and shared tool-input parsing; imports `error`, `text`, and `orbit-types`.
- `security`: Secret redaction, child-environment allowlisting, token minting, and release signature verification; imports `env`, `env_vars`, `error`, `fs`, `process`, and `orbit-types`.
- `storage`: Content-addressed blob storage, sweep helpers, timestamps, state compatibility records, and SQLite utilities including the shared migration ledger; imports `error`, `fs`, and `security`.
- `test_env`: Ambient-process isolation and validation helpers for re-executed child tests; its scoped environment guards report to the count in `env`; imports `env`, `env_vars`, `fs`, `process`, `security`, `test_process`, and `orbit-types`.
- `test_fixtures`: Frozen model-name constants for deterministic tests; imports `std` only.
- `test_process`: Bounded `ETXTBSY` retries for launching freshly written executables (`retry_executable_busy`, and `retry_executable_busy_when` for wrapped errors) on every target; imports `std` only.
- `text`: UTF-8-safe byte-index bounding, Unicode-scalar edit-distance helpers, and the shared per-character case fold (`unicode_lower`) used by friction tag matching. It lowercases each character and maps final sigma `ς` to `σ`, so friction tag filters treat `Σ`, `σ` and `ς` as equal; imports `std` only.

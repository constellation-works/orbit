# orbit-common

Mechanisms every layer needs: `OrbitError` plus responsibility-named modules, listed on its [architecture page](../../docs/architecture/orbit-common.md). No feature, runtime, or storage backend. `orbit-types` says what a thing is; this crate says how to do something with it.

## Rules

- Never add a module named after a caller or a vertical feature. If code fits no existing responsibility, it belongs in the crate that needs it. `mod.rs` = declarations + `#[cfg(test)] mod tests;` only.
- Single-owner invariants — never reimplement at a call site:
  - `security::child_env` — the only agent-subprocess env builder; allowlist over a cleared environment.
  - `security::release` — the release keys and manifest verification for the workspace crates. The desktop app, a separate workspace, keeps a copy in `desktop/src/update/trust.rs`; `scripts/release/check-installer-pubkey.sh` guards drift between them and the shell/npm installers.
  - `security::redaction` — the only redaction implementation (guardrail script forbids surface-local `fn redact_*`).
  - `fs::physical` — the resolvers for a path whose tail may not exist yet (canonical existing prefix plus missing names). Pick a variant by its documented contract; add a variant here rather than a local walk.
  - `fs::selector` — owns `SelectorParseError` and its `OrbitError` translator; no caller crate may translate it.
  - `error` — owns the `impl From<orbit_types::…Error> for OrbitError` translators, since `orbit-types` cannot name `OrbitError`; each is listed in `from_registry` in `scripts/architecture/check-error-translation.sh`.
  - `migration` — forward-only, read-time YAML migration; no rollback, no write-back. One-shot importers belong in `orbit-store::migrate`.
  - `storage::timestamp` — `parse_stored_timestamp`, the sole parser for RFC 3339 timestamps read from stored automation records shared by scheduler, sweep, breaker, and doctor; it converts offsets to UTC and reports malformed values as `OrbitError::Store`.
- `governance::operation` is the operations-as-data kernel; specs live here, handlers live in `orbit-core` joined by the verb enum. Keep it transport/runtime-agnostic: no clap, axum, or runtime types. Every registry string is shipped contract.
- Features: `sqlite` gates `storage::sqlite`. `test-support` (no dependencies) gates test hooks such as `fs::io::fail_next_staged_commit` and `fs::generation::on_pending_claim_drop`; the `test_env`, `test_fixtures` and `test_process` modules compile unconditionally. Gate optional production code behind the flag, don't `#[allow]` it.
- Adding, removing or renaming an `OrbitError` variant also changes three exhaustive matches in this crate; declare their companion `file:` selectors per [code rules, OrbitError variant companions](../../docs/agents/code-rules.md#orbiterror-variant-companions).

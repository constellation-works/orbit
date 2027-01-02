---
type: pattern
summary: "Crate-Boundary Error Translation"
last_validated: 2026-11-28
created_date: 2026-05-11
---
# Crate-Boundary Error Translation

When a crate needs to preserve error distinctions for its callers, define a crate-owned typed error (often `thiserror`-derived) and keep it typed internally. Translate that error to the workspace-public `OrbitError` from `orbit-common` at the crate boundary with a single `*_error_to_orbit` function next to the error; callers use `.map_err(...)`. The registered boundary errors follow this pattern; `orbit-types` has the separate `From` exception described below.

```rust
// In crate-foo:
#[derive(thiserror::Error, ...)]
pub struct FooError { pub kind: String, pub reason: String }

pub fn foo_error_to_orbit(error: FooError) -> OrbitError {
    if error.kind == "foo_invalid" {
        OrbitError::InvalidInput(error.reason)
    } else {
        OrbitError::Execution(error.to_string())
    }
}

// At any caller that returns OrbitError:
foo::do_thing(...).map_err(foo_error_to_orbit)?
```

The principle: internal code propagates the rich typed error so callers can match on variants; once the error crosses the crate boundary it's collapsed to `OrbitError` so the workspace's public surface stays uniform.

## When to reach for it

- **You're adding a new crate.** Define a typed error there. Export a `*_error_to_orbit` translator. Don't `pub use OrbitError` as your crate's error type — that couples your internals to the workspace surface.
- **Your crate already has its own error and now needs to be called from a crate that returns `OrbitError`.** The boundary is `.map_err(translator)?`, never an ad-hoc `OrbitError::Execution(other_err.to_string())` at the callsite.
- **The same `OrbitError` variant should be produced from many translation sites.** Centralizing the kind→variant mapping in one function keeps the public error surface coherent.

## When NOT to

- **Within a single crate.** Use the typed error directly. Translating mid-crate discards information you might want at the next layer.
- **You don't have a typed error yet.** A thin wrapper crate producing `OrbitError` directly is fine; introduce a typed error only when you have enough variants that matching on them adds value.
- **The "translation" is `OrbitError::from(other_err.to_string())`.** Stringifying loses the kind. If that's all your translator does, you don't need one — write the one-line `.map_err` at the boundary.

## Classify at translation, never from text

When callers must branch on *why* something failed, decide the class where the
native error is still in hand and carry it in the `OrbitError` variant. A
caller never re-derives it with `error.to_string().contains(...)`: any message
can quote such text (a child's stderr, a remote reply), and rewording a message
would silently change behaviour.

Carry the native class in a dedicated variant. Preserve the original layer for
context, and choose the wire code according to the cause:

- `StorageAccessDenied { layer, message }`: a read-only or access-denied
  failure from `io::Error` kinds (`From<io::Error>`, `OrbitError::storage_io`)
  or SQLite codes (`storage::sqlite::sqlite_error`). It displays as the
  `Io`, `Store` or `Migration` error named by `layer`, but CLI and MCP report
  `storage_access_denied` rather than a generic I/O, store or migration code.
  A denied layout-marker read is therefore never `migration_failed`. Query it with
  `is_readonly_or_access_failure()` and `storage_layer()`. Wrap a
  `rusqlite::Error` with `.map_err(sqlite_store_error)`, or `sqlite_error` to
  add context; `OrbitError::Store(e.to_string())` drops the class.
- `StorageLockBusy { layer, message }`: a SQLite `SQLITE_BUSY` or
  `SQLITE_LOCKED` result, classified by the same `sqlite_error` helpers. CLI
  and MCP report `lock_busy`, the same code as `FileLockTimeout` and
  `SqliteContention`, whatever `layer` names. Its display and serialization keep
  the form of the error named by `layer` (`Io`, `Store` or `Migration`), so a
  Store-layer failure displays as a store error but reports `lock_busy`
  remotely. Query it with `is_lock_busy()`, which also covers `FileLockTimeout`,
  `SqliteContention` and a remote `lock_busy` reply.
- `ClaimRefused { kind, message }`: an owner claim or handoff refusal, or a
  work start whose footprint overlaps a live claim. It reads and codes as
  `InvalidInput`. Query it with `claim_refusal()`.
- `ExecutionTimeout { timeout_ms, message }`: an execution failure caused by a
  deadline. It reads and codes as `Execution`. Query it with `is_timeout()`,
  which also covers `ProcessTimeout`.
- `PrivateVcs(PrivateVcsFailure { operation, class, message })`: a failed
  private automation VCS operation. The engine reads the provider's stderr
  once, where the process failed, into a `PrivateVcsFailureClass`. It reads,
  codes and serializes as `Execution`. Query it with `private_vcs_failure()`.
  An Orbit diagnostic that reports such a failure keeps its class only when
  it is rebuilt from the cause; plain `Execution` text is never transient.
- `ForgeUnavailable(ForgePushHoldFailure { hold, message })`: a delivery push
  the forge refused past its retry budget. The push operation builds the hold
  once, and the dispatcher lifts it to `DispatchError::ForgeUnavailableHold`. It
  reads, codes and serializes as `Execution`. Query it with `forge_push_hold()`.
  Only a persisted message with no structured hold is decoded from text, through
  `ForgeUnavailableHold::from_text`.
- `WorkflowEvidenceUnavailable(WorkflowEvidenceUnavailable { reason })`: Orbit
  could not read or verify the evidence a workflow prerequisite decision needs.
  It reads, codes and serializes as `Execution`, and `reason` is diagnostic only.
  The prerequisite snapshot retries transient causes of this variant and
  handles provider rate limits through a separate reset path; other
  transport/authentication failures retain their provider class and recovery
  policy. The expired completion deadline stays a `DeliveryRefused`. Appending
  a CI retry diagnostic turns this into `Execution` with the same text, because
  the suffix does not belong in `reason`.

Each wildcard match in another crate must name the new variant wherever it
names the twin, because `OrbitError` is `#[non_exhaustive]` and an unnamed
variant falls into the generic arm.

## Reference: `DispatchError` → `OrbitError`

An enum error whose variants act as the discriminator, with a translator that
maps each surfaced family to a specific `OrbitError` variant. From
`crates/orbit-engine/src/context/dispatch_contract.rs` (re-exported from
`activity_job/dispatcher.rs` for existing callers):

```rust
#[derive(Debug, Error, Clone)]
pub enum DispatchError {
    ProtocolSkew(String),
    FootprintUnavailable(String),
    JobValidation(String),
    DeterministicActionUnavailable { activity: String, action: String },
    CliInvocationFailed(String),
    // ...
}
```

The translator lives next to the error. It preserves protocol skew, footprint
refusals, validation failures as `JobValidation`, recoverable VCS conflicts,
live-completion refusals, delivery refusals, and owner-route unavailability as
a typed `RemoteTool` with its wire code; other unmapped dispatch errors collapse
to `InvalidInput`.

```rust
pub fn dispatch_error_to_orbit(error: DispatchError) -> OrbitError {
    match error {
        DispatchError::ProtocolSkew(message) => OrbitError::ProtocolSkew(message),
        DispatchError::FootprintUnavailable(message) => OrbitError::FootprintUnavailable(message),
        DispatchError::JobValidation(message) => OrbitError::JobValidation(message),
        unavailable @ DispatchError::DeterministicActionUnavailable { .. } => {
            OrbitError::JobValidation(unavailable.to_string())
        }
        DispatchError::RecoverableVcsConflict(conflict) => {
            OrbitError::RecoverableVcsConflict(conflict)
        }
        DispatchError::TaskCompletionLiveRun { task_id, run_id } => {
            OrbitError::TaskCompletionLiveRun { task_id, run_id }
        }
        DispatchError::DeliveryRefused {
            action,
            refusal,
            message,
        } => OrbitError::DeliveryRefused {
            refusal,
            message: format!("deterministic action `{action}` refused: {message}"),
        },
        DispatchError::OwnerRouteUnavailable { action, message } => OrbitError::RemoteTool {
            code: orbit_types::workflow::OWNER_ROUTE_UNAVAILABLE_ERROR_CODE.into(),
            payload: serde_json::json!({
                "code": orbit_types::workflow::OWNER_ROUTE_UNAVAILABLE_ERROR_CODE,
                "message": message,
            }),
            message: format!("deterministic action `{action}` failed: {message}"),
        },
        // ... further arms in dispatch_contract.rs: worktree metadata, git object
        // escapes and terminal runs, elided here.
        other => OrbitError::InvalidInput(format!("{other}")),
    }
}
```

For the current set of boundary translators and their owning crates, see the
registry in [`scripts/architecture/check-error-translation.sh`](../../scripts/architecture/check-error-translation.sh).

## Exception: `orbit-types` errors translate in `orbit-common`

`orbit-types` is below `orbit-common` and cannot name `OrbitError`, so a
translator cannot live beside its errors. Each `orbit-types` error that crosses
into `OrbitError` instead has one `impl From<Type> for OrbitError` in
[error/conversions.rs](../../crates/orbit-common/src/error/conversions.rs). The orphan rule allows it there because
`orbit-common` owns the target type. Callers convert with `?` or
`.map_err(OrbitError::from)`.

The variants still drive the mapping. `ReviewHistoryError` maps an unreadable
stored history to `Store` and a refused report revision to `InvalidInput`.
`WorkerBindingError` maps a defective binding to `InvalidInput` and a relation
outside the claimed task to `PolicyDenied`.

A caller that needs another `OrbitError` variant than the translator gives
keeps an explicit `map_err`. So does a caller that prefixes its own context
(a file path, a crew name). Neither may name the error type on the line that
builds the `OrbitError`, nor move the mapping into a helper function that takes
the error type and returns `OrbitError`. The script's `from_registry` lists these types.

Patterns to copy:

- **Translator lives in the source crate, next to the error.** Not in `orbit-common`, not in each caller. The crate that *defined* `FooError` owns the kind→variant mapping. Re-export at the crate root so callers can `use crate_foo::foo_error_to_orbit;`. The one exception is `orbit-types`, whose errors translate through `From` impls beside `OrbitError` (see above).
- **Discriminator field drives the mapping.** A typed `kind: String` (or an enum, equivalently) lets the translator branch without exposing internal `thiserror` variants to consumers.
- **One named match per surfaced variant; everything else passes through.** Preserve the distinctions callers need, then keep unmapped variants in the generic bucket chosen by the public error contract.
- **`.map_err(translator)?`, not `.map_err(|e| translator(e))?`.** The translator's signature is `FnOnce(E) -> OrbitError`, so the bare path works as a closure. The shorter form reads better at boundary sites.

Use this shape for every new crate in the workspace per the architecture diagram in `ARCHITECTURE.md`. A new typed error should land in the same PR as its translator. `scripts/architecture/check-error-translation.sh` (ORB-10013, wired into `make ci-fast` and CI guardrails) enforces the mechanically checkable core: registered boundary errors must export their translator from the owning crate, or for `orbit-types` errors have a `From` impl in `orbit-common`; translators may not live in caller crates; no foreign error type may be mapped to `OrbitError` variants at a call site; and no caller crate may define a function that takes a registered error and returns `OrbitError`.

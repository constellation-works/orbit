# orbit-core

Assemble the lower subsystems into a workspace `Core` and own the coordinated use cases. The layer that says yes or no: domain validation, authorization, auditing, lifecycle decisions. Transports only collect input.

## Rules

- Depends on nothing above it: never `orbit-cmd`, `orbit-cli`, `orbit-web`, or `orbit-agent`.
- Internal graph `runtime ← unit and app ← adapter`, `composition` the only joiner; `bootstrap` names apps and units and never the reverse, enforced by `scripts/architecture/check-dependency-direction.sh`. Apps, units and the adapter reach composition and bootstrap only through ports they own. Apps and units follow the one declared order in [`docs/architecture/orbit-core.md`](../../docs/architecture/orbit-core.md#app-order): none names an app or unit declared after it.
- The runtime kernel is the `orbit-runtime` crate ([its guide](../orbit-runtime/AGENTS.md)). `src/runtime/mod.rs` re-exports it inside the crate (publicly only under `test-support`). The kernel never calls back into this crate: pass it the value it needs, or keep the flow that needs a use case here.
- `Core` (`composition/core/mod.rs`) has no public field or method. An app is `app/<subject>/`: `Command`, `Outcome` and one public `exec` (a typed `Error` only where it carries more than the shared `crate::Error`), with each verb's flow a private child module.
  - Only `app/exec/` admits commands and writes their default audit rows. Declare requirements on `Operation`; record-dependent checks use nested operations without extra rows. Global dashboard edits use `exec::run_global`. Shared settlement (`Settlement`) is in `app/exec/audit/invocation.rs`; `app/exec/audit/scope.rs` coordinates the scope and fallback row; `app/invocation.rs` only re-exports. Flows never call the private admission or row writer.
  - `app` takes only `Core` from `composition`; the `Caller` a `Core` carries is `app/exec/caller.rs`'s.
- Put an operation in a function under its owning `app/<subject>/` or `unit/<name>/`; other modules call its `mod.rs` exports. Its `rt` is the lowest layer it reaches, `&Base`, `&Stored`, `&Host` or `&Run` (per `scripts/architecture/report-runtime-layers.py`). Select the layer in the command arm with `core.base()`, `core.stored()?`, `core.host()?` or `core.run()?`. One-shot data migrations live in `migrate/`. `adapter/` translates and delegates, never decides; `bootstrap/` runs once at open.
- A new child module, or a new `pub`, `pub(crate)` or `test-support` re-export, under `app/<subject>/` or `unit/<name>/` changes that `mod.rs` facade: declare the `mod.rs` too ([triggers and exclusions](../../docs/agents/code-rules.md#orbit-core-module-facades)).
- `lib.rs` exports `app`, `Core` and `Error` and nothing else. A type or function a surface or `orbit-cmd` must name is re-exported from the app that owns its subject (the "Surface re-exports" block in `app/<subject>/mod.rs`), or comes from `orbit-types`; remove the re-export when the consumer goes.
- Operation handlers match exhaustively on the verb enum from `orbit_common::governance` — no default arm.
- Only `composition/store.rs` opens the SQLite store; `clippy.toml` disallows `Store::open` and `Store::open_read_only` elsewhere. Use the runtime's handle; code that must open another database receives a `StoreOpener` from its caller.
- Redaction is shared (`scripts/architecture/check-artifact-redaction-guardrail.sh`); no local `fn redact_*`.
- Two roots, always: global `~/.orbit/` plus nearest workspace `.orbit/`. Scoping per [`ARCHITECTURE.md`](../../ARCHITECTURE.md); never a third root.
- Test a use case through the public runtime API in crate-root `tests/` by default, whichever adapter calls it. A unit test under `src/**/tests/` is admitted only under the [unit-test admission criteria](../../docs/design-patterns/test_strategy.md#unit-test-admission-criteria); [test_layout.md](../../docs/design-patterns/test_layout.md) says where an admitted test lives.

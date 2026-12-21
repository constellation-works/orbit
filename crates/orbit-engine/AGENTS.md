# orbit-engine

Run a v2 activity or job to completion: template resolution, dispatch to a provider CLI or deterministic action, step results and audit rows, retry/resume/fan-out/concurrency. Owns *how* work runs; catalog placement, authorization, and task lifecycle are Core's. Never depends on `orbit-core`, `orbit-cmd`, or a transport crate.

## Rules

- Core implements the required methods of the capability traits in `context/hosts/runtime_host/`. Bound functions by the capabilities their code and callees use. Whole-job execution, activity dispatch and action dispatch use `RuntimeHost` to compose the capabilities. Keep runtime handles and capability-owned store access behind that boundary. Test fixtures implement individual capability traits, using `test_support::impl_test_host!` where they need shared defaults.
- A required `context/hosts/runtime_host/<trait>.rs` method needs `crates/orbit-core/src/adapter/engine_host/runtime_host/host/<trait>.rs` and `test_support/host/<trait>.rs`; defaults and body-only edits do not.
- The port owns its executor, sandbox, outcome, error and declared-failure evidence key (`DECLARED_FAILURE_EVIDENCE_KEY`) contracts in the leaf `context/dispatch_contract.rs`, which names no `crate::` module. `activity_job::dispatcher` explicitly re-exports the public contract types to preserve existing public paths; migrating consumers and retiring that shim is a follow-up.
  - Sandboxed child spawning lives in the crate-root leaf `sandbox_spawn.rs` (naming only `crate::context`), below both `executor/automation` and `activity_job`; `activity_job::cli_runner::spawn` is a narrow compatibility re-export shim whose retirement is a follow-up, and `spawn_diagnostics.rs` stays in `cli_runner`. The in-crate order is `context::dispatch_contract < sandbox_spawn < executor/automation < activity_job`.
  - The dependency guard (`scripts/architecture/check-dependency-direction.sh`) keeps `context` from naming `activity_job` (including test-support code), `sandbox_spawn` from naming any `crate::` module except `context`, `executor/automation` from naming `activity_job` or its crate-root re-exports, and `activity_job` children from reading `DECLARED_FAILURE_EVIDENCE_KEY` from the `activity_job` root.
- [Module layout](../../docs/architecture/orbit-engine.md#module-layout).
- `executor/automation/` holds deterministic step actions; give each new operation a file.
- Among VCS siblings, `pr` imports only `operations`. `worktree` and `validation` import only `git`. Keep `pr < candidate < delivery` and `evidence < command < baseline`. Candidate excludes `base`, `delivery`, `landing` and `review_gate`. Delivery owns policy, polling, repair and settlement.
- Give checkout observers `worktree::Checkout`. Bind `git::Integration` before local landing intent. Fixtures must grant it explicitly.
- Parse PR answers once in `pr/answer/` and `pr/current_gate.rs`. Compare source identity in `pr/identity.rs` and record it in `candidate/source_identity.rs`.
- Give observers a `pr::ReadView` over a `pr::Reader`. Use `pr::Publisher` to publish and `pr::Merger` to merge with the reviewed head and audit attribution. Refuse unavailable grants. Only `Binding::Private` selects the legacy mutation transport.
- `DispatchError`/`CatalogError` translators stay in this crate (`scripts/architecture/check-error-translation.sh`).
- No local `fn redact_*` in `cli_runner` (`scripts/architecture/check-artifact-redaction-guardrail.sh`); child environments are composed via `orbit_common::security::child_env` over a cleared env, never inherited.
- Step results are durable: any `job_executor` accounting change needs resume/recovery test coverage, not just the happy path.
- `tests/engine/` covers runtime, CLI agents, shell, name resolution, worktrees, PR landing and history notes. `examples/` holds runnable smoke programs. The `pr_landing.rs` fixture exercises the private operation adapter against a substitute `gh` backed by a bare Git remote.

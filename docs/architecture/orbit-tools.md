---
type: context
summary: "Architecture map for orbit-tools: what it owns, main modules, dependencies and entry points."
last_validated: 2026-12-19
tags: [architecture, orbit-tools]
created_date: 2026-11-08
---

# orbit-tools

## What it owns

Tool registry and built-in fs/exec/Orbit tool definitions; plugin loading (`plugin.yaml` v2, exec/mcp backends); sole owner of the `gh` CLI contract.

## Main modules and types

`registry` is the crate's sole builder of builtin registries. It calls
`builtin` to register tool definitions, which use `ToolRegistry` to register
themselves. `registry` derives the canonical MCP definitions and caches one
catalog of declared routes for `builtin_mcp_rules` and tool names for
`PluginValidationPolicy::host_default`. The dependency guard prevents
`mcp` and `plugin` from referencing `registry` or `ToolRegistry`. Inside
`plugin`, `mcp_result` never names `mcp`; the item both need, `McpExpectedTool`,
lives in `mcp_result`.

Shared mechanisms live in crate-root leaf modules:

- `program_policy` provides `enforce_program_allowlist` for `builtin/proc/spawn.rs`, `external` and the plugin backend.
- `artifact_materialize` owns `prepare_remote_task_artifact_put` and the bounded, confined `prepare_remote_payload` shared with `builtin/orbit/task/operation.rs`. That helper first checks `source_path` via `source_presence_error`. The artifact-put builtin's `preempt` in `builtin/orbit/task/artifact_put.rs` refuses preloaded `artifacts` that carry `source_path`. It accepts preloaded payloads only from an authenticated SSH MCP spoke connector or a worker invocation.
- `gh_request` provides `gh_exec_request`, the one `gh` request builder (its request starts with a cleared environment), and the throttle reader `read_throttle` for `builtin/github`, `github_quota` and the runtime forge's refusal classification. The GitHub builtins call `github_quota`.
- `github_auth` owns the `gh` child environment: `gh_environment` (the baseline, `GH_ALLOWLIST` and the credential provider's variables) and `bind_gh_environment`, which the `github_quota` chokepoints and `builtin/github` apply at spawn. The engine, runtime and task-source lanes reach `gh` through those chokepoints or compose `gh_environment` themselves. Its `permission` table lists the GitHub permissions Orbit needs for `orbit doctor` and the permission-failure report; `refusal` classifies a `gh` diagnostic as a credential or permission refusal.
- `github_run_log_cache` provides `GITHUB_RUN_LOG_CACHE_DIR` and `remove_legacy_github_run_log_cache` for the crate-root re-exports. The GitHub log cache and the plugin backend's read mask use the cache path.
- `task_guarded_selectors` supplies `GUARDED_SELECTOR_KEYS` for the task guarded-write parser and the MCP workspace-echo rules.
- `timeouts` defines the shared network timeouts used by the GitHub and process builtins, `external` and `plugin`.

The dependency guard limits references to `builtin` to `registry`, the
crate-root exports and the documented `github_cli` re-exports. The
`host` module owns `OrbitToolHost` and `ReservationOwnerContext`.
`tool` defines `Tool` and `context` defines `ToolContext`. `context` sits
below `plugin`: the plugin types a `ToolContext` carries are defined in
`context`, and the dependency guard refuses any `plugin` path from
`context.rs`.

## Dependencies

- Depends on (internal, production): `orbit-common`, `orbit-exec`, `orbit-policy`, `orbit-types`.
- Dev-only: itself and `orbit-common`, both with the `test-support` feature, so its integration tests enable it.
- Depended on by: `orbit-cmd`, `orbit-core`, `orbit-engine`, `orbit-mcp`, `orbit-runtime`.

Enforced by `scripts/architecture/check-dependency-direction.sh`; table in `ARCHITECTURE.md`.

## Entry points

Start reading at `crates/orbit-tools/src/lib.rs`.

Design intent: [docs/design/granted-tools/](../../docs/design/granted-tools/) — this page describes the code as it is; the design folder holds intent.

## Ownership by module

- `artifact_materialize`: Local task-artifact materialization shared by spoke connectors and `orbit.task.artifact.put`; imports `context`, `orbit-common`, and `orbit-types` (never `builtin`).
- `builtin`: Built-in tool implementations (`github`, `orbit`, `proc`) registered into `ToolRegistry`; imports crate-root leaves, `orbit-common`, `orbit-exec`, and `orbit-types`.
- `context`: Per-call `ToolContext`, caller identity, binding, and grant types, including the plugin types the context carries (`PluginProgramGrants`, `BrokeredCaller`, `BrokerCall` and its type-erased `BrokerSessions` pool); imports `fs_audit`, `host`, `orbit-common`, `orbit-policy`, and `orbit-types` (never `plugin` or `builtin`).
- `data_root`: Orbit data root resolution (`ORBIT_ROOT`, else the machine-global `~/.orbit`) shared by the quota store and the GitHub log cache; imports `orbit-common` only (never `builtin`).
- `external`: User-defined external executable tool adapter (`ExternalTool`); imports `program_policy`, `timeouts`, `tool`, `context`, `orbit-common`, `orbit-exec`, and `orbit-types` (never `builtin`).
- `family`: Multi-action `ToolFamily` dispatch wrapper over registered operations; imports `artifact_materialize`, `context`, `tool`, `orbit-common`, and `orbit-types` (never `builtin`).
- `fs_audit`: Filesystem-call audit events retained for harness plumbing; imports `orbit-common` only (never `builtin`).
- `gh_budget`: Request-budget clock for `gh` calls (`gh_request_deadline`, the monotonic instant and the budget-spent check) and its test-support fixture clock, shared by `github_auth` and `github_quota`; imports `orbit-exec` and `std` only (never `builtin`).
- `gh_request`: Shared `gh` CLI execution request and authenticated throttling parser; imports `orbit-common` and `orbit-exec` only (never `builtin`).
- `github_cli`: Direct GitHub CLI surface re-exported without wrapping `ToolRegistry`; imports `builtin` and `orbit-exec`.
- `github_auth`: GitHub credential provider seam, the `gh` child environment, the required-permissions table and refusal classification; imports `gh_budget`, `orbit-common` and `orbit-exec` only (never `builtin`).
- `github_quota`: Host-shared GitHub REST API quota guard and reserve accounting; imports `gh_budget`, `gh_request`, `github_auth`, `orbit-common`, `orbit-exec`, and `orbit-types` (never `builtin`).
- `github_run_log_cache`: GitHub run-log cache directory path and legacy unredacted cache cleanup; imports `std` only (never `builtin`).
- `host`: the `OrbitToolHost`, `OwnerCoordinator` and `DrainOwnerTransport` traits and the `ReservationOwnerContext` they pass: the surface builtins call instead of respawning the CLI; imports `orbit-common`, `orbit-types`, and `serde_json` only (never `builtin`).
- `mcp`: Canonical MCP annotations, workspace-echo rules, and toolset membership for tools; imports `task_guarded_selectors`, `tool`, `orbit-common`, and `orbit-types` (never `registry` or `builtin`).
- `plugin`: Plugin manifest v2 loading, schema resolution, namespace checks, and exec/MCP tool execution; re-exports the plugin types `context` defines under their `plugin::` paths and keeps the `McpBackend` lookup into a `BrokerSessions` pool private; imports `context`, `github_run_log_cache`, `host`, `program_policy`, `timeouts`, `tool`, `orbit-common`, `orbit-exec`, and `orbit-types` (never `registry` or `builtin`).
- `program_policy`: Activity program allowlist enforcement shared by `proc.spawn`, external tools, and plugins; imports `context` and `orbit-common` (never `builtin`).
- `registry`: Central `ToolRegistry`, availability state, and canonical MCP tool definition catalog; imports `builtin`, `family`, `mcp`, `plugin`, `tool_suggestions`, `orbit-common`, and `orbit-types`.
- `task_guarded_selectors`: Guarded-write selector keys shared by task tools and MCP workspace-echo rules; imports no internal modules.
- `timeouts`: Shared network and subprocess timeout constants for builtin, external, and plugin tools; imports no internal modules.
- `tool`: `Tool` trait contract and JSON input-extraction helpers shared by builtins; imports `context`, `orbit-common`, `orbit-types`, and `serde_json` only (never `builtin`).
- `tool_suggestions`: Conservative recovery hints for refused tool names; imports `context`, `orbit-common`, and `orbit-types` (never `builtin`).

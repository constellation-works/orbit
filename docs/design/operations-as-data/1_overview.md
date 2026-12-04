---
title: Operations as Data — Overview
owner: claude
created_date: 2026-07-26
updated_date: 2026-12-03
last_validated: 2026-12-03
status: Accepted
stage: building
next: "Audit friction warnings, then refuse unknown fields: ORB-31428"
feature: operations-as-data
doc_role: overview
type: design
summary: One spec per operation drives the CLI, MCP, and runtime adapters; dashboard routes remain separately wired. Kernel v2 serves friction, auto-task, drain, workspace claim, task, workflow-run, search, codebase operations, agent scorecards, resident checkpoint and evolution.
tags: [operations-as-data, architecture, adr-0209]
paths: ["crates/orbit-common/src/governance/operation/**", "crates/orbit-common/src/governance/drain.rs", "crates/orbit-common/src/governance/workspace_claim.rs", "crates/orbit-common/src/governance/friction/**", "crates/orbit-common/src/governance/auto_task/**", "crates/orbit-common/src/governance/codebase.rs", "crates/orbit-tools/src/builtin/orbit/operation.rs", "crates/orbit-tools/src/builtin/orbit/auto_task.rs", "crates/orbit-tools/src/builtin/orbit/codebase.rs", "crates/orbit-cli/src/command/operation/args.rs", "crates/orbit-cli/src/command/auto_task/**", "crates/orbit-cli/src/command/codebase.rs", "crates/orbit-common/src/governance/task/**", "crates/orbit-cli/src/command/task/operation.rs", "crates/orbit-common/src/governance/workflow.rs", "crates/orbit-tools/src/builtin/orbit/workflow.rs", "crates/orbit-core/src/adapter/tool_host/workflow_tools.rs", "crates/orbit-core/src/adapter/tool_host/codebase_tools.rs", "crates/orbit-core/src/app/codebase/**", "crates/orbit-common/src/governance/search.rs", "crates/orbit-common/src/governance/agents.rs", "crates/orbit-tools/src/builtin/orbit/agents.rs", "crates/orbit-cli/src/command/agents/**", "crates/orbit-core/src/adapter/tool_host/agents_tools.rs"]
related_features: [operations-as-data, orbit-core]
related_artifacts: [ORB-10358, ORB-15932, ORB-15933, ORB-15935, ORB-15936, ORB-15937, ORB-15938, ORB-15940, ORB-15941, ORB-15942, ORB-16787, ORB-16957, ORB-23582, ORB-21243, ORB-21248]
---

# Operations as Data — Overview

Orbit exposes the same underlying operations through four surfaces: the CLI, MCP,
the web dashboard (`orbit-web`), and the in-runtime tool host. Historically each
surface restated every verb by hand — its name, its parameters, its help text, its
field-to-JSON mapping — so a noun with seven verbs was written out four times and
drifted four ways. **Operations as data** replaces that with one declaration per
verb: the CLI, MCP, and runtime adapters derive their wiring from a `const` spec;
dashboard routes remain separately wired, though some handlers use registry
field names. This is bearing 1 of
[North-star architecture bearing: operations as data behind an operation registry](../orbit-core/4_decisions.md#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry).

**Status.** The friction noun was migrated end to end in [ORB-10358], and the
auto-task noun followed in [ORB-15935] (phase 1). Drain and workspace claim
followed in [ORB-15936] (phase 2), migrating nine tool-only verbs. The task
read verbs (`show`, `list`, `eligible`, `lint`) followed in [ORB-15937]
(phase 3a). Builtin ID routes are declared by
`OperationSpec::id_route` or `Tool::declared_id_route` and resolved from
registered builtin definitions. Task `add` and `update` followed in [ORB-15938]
(phase 3b), with the guarded
creation schema as a surface table. Task artifacts and locks followed in
[ORB-15939] (phase 3c), adding registry-derived nested CLI groups, and the
review, reject and delete tools in [ORB-15940] (phase 3d), adding CLI action
subcommands; the task subcommands with no tool stay hand-wired. The five
workflow-run tools followed in [ORB-15941] (phase 4) as a tool-only noun; the
`orbit run` CLI stays hand-wired. Phase 5 migrated search in [ORB-15942]. The
original phase 0–5 migration is complete. The read-only codebase noun was added
separately with `analytics`, `show`, and `related` using the same registry
pattern. Routine control and the four host invocation/execution tools remain
hand-wired with per-tool verdicts in [2_design.md §9](./2_design.md#9-migration-plan). A
2026-10-12 review found that the friction kernel declared a verb's *names* once
but still restated its *behaviour* — read/write class, redaction, accepted
aliases, cross-field rules — on several surfaces, and that it could not yet
express what the task and auto-task commands need. The revised design (kernel
v2) and a planned migration were accepted on 2026-10-12, replacing the
touch-it-move-it ratchet, which migrated no noun in the eleven weeks it
governed. [ORB-15932] built kernel v2's structure and ported friction onto it:
read/write class and redaction are now declared in the spec. [ORB-15933]
declared accepted aliases, retired fields and the "change something" rule, and
validates friction input once at the tool entry, warning about unknown fields
before a later step refuses them. The 30-day window ended on 2026-11-12, but
refusal is not implemented: [ORB-15934] is archived and backlog task [ORB-31428]
tracks the warning audit and refusal follow-up. [ORB-15935] added the switch, enum, object
and CLI-only parameter kinds, flag defaults and aliases, and moved every
`orbit auto-task` verb onto the tool, including the six that were CLI-only. The
work is tracked as
Orbit tasks tagged `operations-as-data`, starting with [ORB-15932]. Each section
of [2_design.md](./2_design.md) is marked **Implemented** or **Planned**.

## 1. Motivation

The cost was per operation and paid up to four times. Adding `orbit.friction.foo`
meant: a `Tool` impl in `orbit-tools` with a hand-written `ToolSchema`, a clap
`Args` struct plus an `ExecuteCore` impl in `orbit-cli` that rebuilt the same JSON by
hand, a route and an input map in `orbit-web`, a variant in
`OrbitBuiltinAction`, a dispatch arm in `orbit-core`, and an arm in the CLI's
audit-metadata match. Six of those seven edits carried no information the other
five did not already have.

The drift that follows is not hypothetical. Before the pilot, `orbit.friction.show`
and `orbit.friction` action `update` described the same `id` field two different ways
because two files owned the wording. After the pilot, the same kind of drift
survived one level down: the tool host classified friction `show`, `stats` and
`tags` as read-only while the CLI opened the full read-write runtime for them,
because the read/write fact was declared in four places until kernel v2 made it
one `effect` field ([2_design.md §5](./2_design.md#5-effect-derived-runtime-wiring)). Unmigrated
nouns pay the full price: `TaskAddParams` is assembled from input once in the CLI
and again in the tool handler.

## 2. Core Concepts

- **Operation** — one verb on one noun (`friction add`). The unit of declaration.
- **`OperationSpec<V>`** — the declaration: names, parameters, effect, MCP
  placement. Pure data; no transport types, no runtime handle.
- **`NounSpec<V>`** — the noun-level declaration: CLI name, tool prefix,
  `--help` summary, audit target type, CLI groups, and the operation table.
- **Verb enum (`V`)** — the noun's typed verb list (`FrictionVerb`). The join
  between the spec table and every per-surface table.
- **Registry** — a noun's `&'static [OperationSpec<V>]`, in declaration order,
  emitted with the verb enum by `operation_registry!`. Order is contract: it is
  `--help` order and MCP schema order.
- **Effect** — whether a verb reads or writes. The shared read/write class used
  by the derived runtime and MCP adapters, so it lives in the spec.
- **Derived adapter** — a surface that reads the registry instead of restating
  it. Generic over `V`, so the next noun reuses it unchanged.
- **Surface table** — a per-surface exhaustive `match` on `V` for facts only that
  surface needs: the `orbit-core` handler table, the CLI renderers, MCP schema
  extensions. The placement rule is
  [The spec holds cross-surface facts; single-surface facts are an exhaustive match in that surface](./4_decisions.md#the-spec-holds-cross-surface-facts-single-surface-facts-are-an-exhaustive-match-in-that-surface).
- **Operation input** — the tool input after the spec has validated it once at
  the tool entry: aliases resolved, retired fields refused, types and required
  fields checked, and unknown fields reported (refused in a later step).

## 3. At a Glance

| Concern | File | Task |
|---------|------|------|
| The kernel: noun, operation, parameter, effect and redaction vocabulary; the `OperationVerb` trait and `operation_registry!` | [crates/orbit-common/src/governance/operation/mod.rs](../../../crates/orbit-common/src/governance/operation/mod.rs) | [ORB-10358], [ORB-15932] |
| The friction registry (single declaration site) | [crates/orbit-common/src/governance/friction/operations.rs](../../../crates/orbit-common/src/governance/friction/operations.rs) | [ORB-10358] |
| The auto-task registry (single declaration site) | [crates/orbit-common/src/governance/auto_task/operations.rs](../../../crates/orbit-common/src/governance/auto_task/operations.rs) | [ORB-15935] |
| The drain registry (six active tool-only verbs, including `orbit.task.pull`) | [crates/orbit-common/src/governance/drain.rs](../../../crates/orbit-common/src/governance/drain.rs) | [ORB-15936] |
| The workspace-claim registry (three inactive tool-only verbs) | [crates/orbit-common/src/governance/workspace_claim.rs](../../../crates/orbit-common/src/governance/workspace_claim.rs) | [ORB-15936] |
| The task registry and task enum value tables | [crates/orbit-common/src/governance/task/operations.rs](../../../crates/orbit-common/src/governance/task/operations.rs) | [ORB-15937] |
| Task nested artifact and lock operations | [crates/orbit-common/src/governance/task/nested_operations.rs](../../../crates/orbit-common/src/governance/task/nested_operations.rs) | [ORB-15939] |
| Task review and lifecycle operations (`reconcile_review` and its CLI actions, `review_reset`, inactive `reject` and `delete`) | [crates/orbit-common/src/governance/task/lifecycle_operations.rs](../../../crates/orbit-common/src/governance/task/lifecycle_operations.rs) | [ORB-15940] |
| The workflow-run registry (five MCP-advertised tool-only verbs, including the multiplexed `orbit.workflow` action `auto`) | [crates/orbit-common/src/governance/workflow.rs](../../../crates/orbit-common/src/governance/workflow.rs) | [ORB-15941] |
| The search registry (root CLI query and tool-only friction listing) | [crates/orbit-common/src/governance/search.rs](../../../crates/orbit-common/src/governance/search.rs) | [ORB-15942] |
| The codebase registry (read-only `analytics`, `show`, and `related`, on the CLI and MCP) | [crates/orbit-common/src/governance/codebase.rs](../../../crates/orbit-common/src/governance/codebase.rs) | [ORB-16787] |
| The agent scorecard registry (`scorecard` and `show`, on the CLI and MCP) | [crates/orbit-common/src/governance/agents.rs](../../../crates/orbit-common/src/governance/agents.rs) | [ORB-16957] |
| The governed resident checkpoint write | [crates/orbit-common/src/governance/resident.rs](../../../crates/orbit-common/src/governance/resident.rs), [resident_tools.rs](../../../crates/orbit-core/src/adapter/tool_host/resident_tools.rs) | [ORB-21243] |
| The evolution ledger operations | [crates/orbit-common/src/governance/evolution.rs](../../../crates/orbit-common/src/governance/evolution.rs), [evolution_tools.rs](../../../crates/orbit-core/src/adapter/tool_host/evolution_tools.rs) | [ORB-21248] |
| MCP adapter: generic `OperationTool<V>`, schema, scope and execution kind | [crates/orbit-tools/src/builtin/orbit/operation.rs](../../../crates/orbit-tools/src/builtin/orbit/operation.rs) | [ORB-10358], [ORB-15932], [ORB-28222] |
| Auto-task guarded modes (bounded list, acknowledged mint, checked toggle), keyed on `AutoTaskVerb` | [crates/orbit-tools/src/builtin/orbit/auto_task.rs](../../../crates/orbit-tools/src/builtin/orbit/auto_task.rs) | [ORB-15935] |
| Task guarded modes (bounded `show`/`list`, versioned `show` snapshot), keyed on `TaskVerb` | [crates/orbit-tools/src/builtin/orbit/task/operation.rs](../../../crates/orbit-tools/src/builtin/orbit/task/operation.rs) | [ORB-15937] |
| Workflow guarded modes (managed-run refusals, bounded run reads, auto `status`), keyed on `WorkflowVerb` | [crates/orbit-tools/src/builtin/orbit/workflow.rs](../../../crates/orbit-tools/src/builtin/orbit/workflow.rs) | [ORB-15941] |
| CLI adapter: generic clap impls for `Invocation<V>`, tool input | [crates/orbit-cli/src/command/operation/args.rs](../../../crates/orbit-cli/src/command/operation/args.rs) | [ORB-10358], [ORB-15932] |
| Friction CLI surface tables (request shaping, renderers) | [crates/orbit-cli/src/command/friction/command.rs](../../../crates/orbit-cli/src/command/friction/command.rs) | [ORB-10358], [ORB-15932] |
| Auto-task CLI surface tables (flag composition, renderers) | [crates/orbit-cli/src/command/auto_task/](../../../crates/orbit-cli/src/command/auto_task/) | [ORB-15935] |
| Task CLI surface tables (request shaping, renderers) | [crates/orbit-cli/src/command/task/operation.rs](../../../crates/orbit-cli/src/command/task/operation.rs) | [ORB-15937] |
| CLI audit metadata and runtime need (`registry_operation`; `task_operation` adds task-owner binding and `lint`'s read-only runtime) | [crates/orbit-cli/src/command/operation/spec.rs](../../../crates/orbit-cli/src/command/operation/spec.rs) | [ORB-15932], [ORB-15937] |
| Generic tool and MCP dispatch through Core and app entry points | [crates/orbit-core/src/adapter/tool_host/dispatch.rs](../../../crates/orbit-core/src/adapter/tool_host/dispatch.rs) | [ORB-28406] |
| Application consent and claim handoff commands through `app::review` | [crates/orbit-core/src/app/review/mod.rs](../../../crates/orbit-core/src/app/review/mod.rs) | [ORB-28616] |
| Web handlers over registry field names | [crates/orbit-web/src/api/frictions.rs](../../../crates/orbit-web/src/api/frictions.rs) | [ORB-10358] |
| Handler table, keyed on `FrictionVerb` (the friction app; `adapter/tool_host/friction_tools.rs` is its tool entry) | [crates/orbit-core/src/app/friction/mod.rs](../../../crates/orbit-core/src/app/friction/mod.rs) | [ORB-10358], [ORB-28396] |
| Handler table, keyed on `AutoTaskVerb` | [crates/orbit-core/src/adapter/tool_host/auto_task_tools.rs](../../../crates/orbit-core/src/adapter/tool_host/auto_task_tools.rs) | [ORB-15935] |
| Handler table, keyed on `DrainVerb` | [crates/orbit-core/src/adapter/tool_host/drain_tools.rs](../../../crates/orbit-core/src/adapter/tool_host/drain_tools.rs) | [ORB-15936] |
| Handler table, keyed on `WorkspaceClaimVerb` | [crates/orbit-core/src/adapter/tool_host/workspace_claim_tools.rs](../../../crates/orbit-core/src/adapter/tool_host/workspace_claim_tools.rs) | [ORB-15936] |
| Handler table, keyed on `TaskVerb` (the task app; `adapter/tool_host/task/mod.rs` is its tool entry) | [crates/orbit-core/src/app/task/operation.rs](../../../crates/orbit-core/src/app/task/operation.rs) | [ORB-15937], [ORB-28397] |
| Handler table, keyed on `WorkflowVerb` | [crates/orbit-core/src/adapter/tool_host/workflow_tools.rs](../../../crates/orbit-core/src/adapter/tool_host/workflow_tools.rs) | [ORB-15941] |
| Builtin ID routing, declared by `OperationSpec::id_route` or `Tool::declared_id_route` and resolved from registered definitions | [crates/orbit-tools/src/mcp/rules.rs](../../../crates/orbit-tools/src/mcp/rules.rs) | [ORB-15937] |
| Redaction policy, derived from each parameter's `redact` class | [crates/orbit-core/src/adapter/tool_host/artifact_redaction/policy.rs](../../../crates/orbit-core/src/adapter/tool_host/artifact_redaction/policy.rs) | [ORB-15932] |
| Claimed-worker routing, keyed on the migrated nouns' verb enums | [crates/orbit-core/src/adapter/tool_host/worker_tools.rs](../../../crates/orbit-core/src/adapter/tool_host/worker_tools.rs) | [ORB-15932], [ORB-15935] |
| Shared tool-input parsing and unknown-field refusal | [crates/orbit-common/src/protocol/tool_input.rs](../../../crates/orbit-common/src/protocol/tool_input.rs) | [ORB-29169] |
| Migration cookbook | [references/cookbook.md](./references/cookbook.md) | [ORB-10358], [ORB-28277] |

## Task References

- [ORB-10358] — piloted bearing 1 of [North-star architecture bearing: operations as data behind an operation registry](../orbit-core/4_decisions.md#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry)
  on the friction noun: built the operations-as-data kernel, the friction
  registry, and the derived CLI, MCP, dashboard, and runtime adapters.
- [ORB-15932] — first task of the accepted kernel v2 migration: built phase 0a's
  structure and ported friction onto it.
- [ORB-15933] — phase 0b: input validation at the tool entry in warn mode, with
  declared aliases, retired fields and `at_least_one_of`.
- [ORB-15935] — phase 1: migrated the auto-task noun, adding the switch, enum,
  object and CLI-only parameter kinds.
- [ORB-15936] — phase 2: migrated the drain and workspace-claim tool-only nouns,
  preserving active/inactive registration, schemas and governance.
- [ORB-15937] — phase 3a: migrated the task read verbs.
- [ORB-15938] — phase 3b: migrated task `add` and `update`, adding the array
  parameter kind, refuse-mode unknown fields and the schema extension table.
- [ORB-15939] — phase 3c: migrated task artifacts and locks, adding
  registry-derived nested CLI groups.
- [ORB-15940] — phase 3d: migrated the task review and lifecycle tools,
  adding CLI action subcommands.
- [ORB-15941] — phase 4: migrated the workflow-run tools as a tool-only noun
  and settled that a multiplexed tool's action is an enum parameter.
- [ORB-15942] — phase 5: migrated search and judged the remaining tools.
- [ORB-28222] — derived MCP enum values from operation declarations rather than separate per-tool tables.
- [ORB-28277] — corrected the cookbook's guidance for enum values in generated MCP schemas.
- [ORB-15934] — phase 0c refusal follow-up, archived after its compatibility
  window; it did not implement refusal.
- [ORB-31428] — backlog follow-up to audit the warn history and refuse
  undeclared friction fields.
- [ORB-16787] — declared the read-only codebase analytics noun in the
  registry, with its CLI and MCP surfaces derived from it.
- [ORB-16957] — declared the agent scorecard registry behind the
  `orbit agents` CLI and MCP tools, with deprecated orchestrator aliases.
- [ORB-28396] — routed friction commands through the shared Core and app entry
  point.
- [ORB-28397] — routed task commands through the shared task app entry point.
- [ORB-28406] — routed generic tool and MCP dispatch through Core and each noun's app entry point.
- [ORB-28616] — routed application consent and owner claim handoff commands through `app::review`.
- [ORB-29169] — made unknown-field refusals list declared fields when no close match exists.
- [ORB-23582] — removed the orchestrator aliases and the orchestrators role.
- [ORB-21243] — added the governed resident checkpoint write through the
  shared operation registry.
- [ORB-21248] — added evolution ledger operations through the shared registry.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
summary: "Activity / Job — Overview"
type: design
title: "Activity / Job — Overview"
id: DS-01
owner: codex
created_date: 2026-04-21
updated_date: 2026-12-23
last_validated: 2026-12-09
status: Draft
stage: shipped
next: "File the instruction-sections build; design approved in [ORB-33786]"
feature: activity-job
doc_role: overview
tags: ["activity-job"]
---

# Activity / Job — Overview

Activity / Job is Orbit's execution substrate. Activities describe runnable units; jobs compose them sequentially, in parallel, across collections, or through bounded loops. Orbit's product story is moving toward goals, graphs, sessions, and locks, but this layer remains the runtime underneath. [2_design.md](./2_design.md) is the current contract; [3_vision.md](./3_vision.md) captures open questions.

**Auto-task extension.** [Auto-task steps and durable waiting](./specs/auto-task-step.md)
now have shipped schema/explain ([ORB-20157], with versioning in [ORB-20237]) and
keyed bind/mint, parked CEL waits, admission rechecks and partial-branch checkpoints
([ORB-20158]), and opt-in completion contracts validate a step's result against owner
records and a granted workspace adapter ([ORB-20165]). Condition facts over accepted-result
history ([ORB-20397]) ship as `self.last_succeeded_at`, and the release-readiness job ships as a
disabled, nonseeded example ([ORB-20166]) that is installed only after its owner prerequisites.
A step's `reuse_when` can settle it on a revalidated
accepted result instead of minting ([ORB-22649]). No separate
auto-sequence lifecycle is introduced; ordinary ordering and `when` skips remain.

**Instruction sections (approved, not built).** [Instruction sections](./specs/instruction-sections.md)
specifies that an agent activity declare named sections of instruction text, each appended only
for a run whose input and tasks match its condition, with the task pilot as the first user
([ORB-33786]). The operator approved it on 2026-12-07; nothing is built.

> **Release scope.** Orbit executes agent activities through the CLI agent path only. The `backend: http | cli | auto` selector and the engine-driven HTTP agent loop were removed in [ORB-10801]; see [specs/backend-resolution.md](./specs/backend-resolution.md) for the migration.

---

## 1. Motivation

Orbit needs a runtime layer that humans can inspect and code can execute. Activity / Job solves four practical problems:

1. **Typed execution.** Agent loops and deterministic actions share one schema family after [T20260418-2010].
2. **Durable local control flow.** Retry, parallelism, fan-out, and loops survive outside one model turn via `JobV2` DAG constructs from [T20260418-2018].
3. **Clean runtime boundaries.** orbit-core coordinates runs without naming `orbit-agent` internals through the unified `RuntimeHost` boundary in [T20260418-2143] and [T20260418-2210].
4. **One canonical schema.** `schemaVersion: 1` assets fail load-time parsing after [T20260419-2156]; a lower-precedence layer skips them instead.

---

## 2. Core Concepts

### 2.1 Activities are the runnable units

An `ActivityV2` carries shared metadata plus one runtime spec:

- `agent_loop`
- `deterministic`

The shared shape shipped in [T20260418-2010]. The `shell` type was removed as a fail-closed security fix in [ORB-00374]; see [The v2 shell activity surface is removed, not sandboxed](./4_decisions.md#the-v2-shell-activity-surface-is-removed-not-sandboxed). The `groundhog` activity kind was later removed as unused in [ORB-10332].

### 2.2 Jobs are the orchestration grammar

A `JobV2` is a step tree with:

- `when`
- `retry`
- flat target steps
- `target: activity:<name>` references
- granted `target: script:<name>` steps ([ORB-19983], [ORB-19985])
- `target: auto-task:<name>` steps with durable waits ([ORB-20158])
- `parallel`
- `fan_out` / `fan_in`
- `loop`

The original grammar landed in [T20260418-2018], with `workflow` / `subroutine` job kinds
added in [T20260419-0339]. Script targets are job steps, not a restored shell activity
variant; their current contract is [Script steps](../script-steps/2_design.md).

### 2.3 Load-time normalization is part of the contract

orbit-core normalizes assets before a run starts:

- loads YAML through a two-pass schema loader
- resolves `target: activity:<name>` references for jobs
- rejects retired backend values (`backend: http | auto`) that cannot execute as written

Name resolution arrived in [T20260418-2019]; `run-v2` entrypoints in [T20260418-2143]; CLI agent support in [T20260419-0104]. Backend selection was retired in [ORB-10801].

### 2.4 Provider is the only agent runtime choice

For `agent_loop`, the asset declares a **provider** — `claude`, `codex`, `gemini`, `grok`, `copilot`, `ollama`, `openai_compat`, `antigravity`, or `muse` (plus the retired `cursor`, `pi` and `opencode` ids, which only deserialise from persisted records). Orbit's CLI entry point uses the registered direct-agent executors for the supported provider lanes; `openai_compat` and providers without a supported executor fail structurally instead of falling back.

### 2.5 Audit, policy, and seeded assets make the runtime inspectable

This layer also owns:

- `fsProfile` attachment on activities and target steps
- the v2 audit envelope with `workspace_path` provenance
- seeded reference assets and pipeline jobs used by `orbit init`

`workspace_path` entered the envelope in [T20260419-0002], runtime/CLI `fsProfile` enforcement landed in [T20260419-0503], and init seeding landed in [T20260419-2347].

### 2.6 Automatic recovery follows the delivery pipeline

Recovery applies within delivery workflows. Configured step-failure recovery can repair a failed
step and resume from it; final recovery can make a deterministic decision after that mechanism is
spent. The owner's blocked-task recovery pipeline can also process eligible blocked tasks. A
workspace auto run still treats a required child workflow failure as a parent failure.

---

## 3. At a Glance

| Concern | Where it lives | Primary task ID |
|---------|----------------|-----------------|
| v2 activity type system | `crates/orbit-types/src/workflow/activity_job/activity_v2.rs` | [T20260418-2010] |
| v2 job step grammar | `crates/orbit-types/src/workflow/activity_job/job_v2.rs` | [T20260418-2018] |
| Job kinds (`workflow`, `subroutine`) | `crates/orbit-types/src/workflow/activity_job/job_v2.rs` | [T20260419-0339] |
| Auto-task schema / parked execution (done) | `crates/orbit-engine/src/activity_job/job_executor/auto_task.rs`, `crates/orbit-core/src/app/auto_task/job/step.rs` | [ORB-20157], [ORB-20237], [ORB-20158] |
| Granted script steps (done) | `crates/orbit-engine/src/activity_job/job_executor/target.rs`, [Script steps](../script-steps/2_design.md) | [ORB-19983], [ORB-19985] |
| Completion contracts / accepted history, historical reuse and condition facts (shipped); release-readiness example (disabled, nonseeded) | [Auto-task step specification](./specs/auto-task-step.md) | [ORB-20165], [ORB-22649], [ORB-20397] (shipped), [ORB-20166] (disabled example) |
| Instruction sections (approved, not built) | [Instruction sections specification](./specs/instruction-sections.md) | [ORB-33786] |
| Target-ref resolution | `crates/orbit-engine/src/activity_job/catalog/resolve.rs` | [T20260418-2019] |
| v2 job run entrypoint and runtime host boundary, with port-owned dispatch contracts and `DECLARED_FAILURE_EVIDENCE_KEY` | `crates/orbit-core/src/app/run/exec/entry.rs`, `crates/orbit-engine/src/context/hosts/runtime_host/mod.rs`, `crates/orbit-engine/src/context/dispatch_contract.rs`, `crates/orbit-core/src/adapter/engine_host/runtime_host/host/mod.rs` | [T20260418-2143], [T20260418-2210], [ORB-25491], [ORB-26097] |
| Sandboxed child spawn leaf (`context::dispatch_contract < sandbox_spawn < executor/automation < activity_job`) | `crates/orbit-engine/src/sandbox_spawn.rs` | [ORB-26097] |
| Retired-backend rejection | `crates/orbit-types/src/workflow/activity_job/activity_v2.rs` | [ORB-10801] |
| v2 DAG executor | `crates/orbit-engine/src/activity_job/job_executor/` | [T20260418-2018], [T20260509-2] |
| V2 audit envelope and disk sink | `crates/orbit-types/src/workflow/activity_job/audit_envelope.rs`, `crates/orbit-engine/src/activity_job/audit_writer.rs`, `crates/orbit-engine/src/activity_job/sqlite_sink.rs` | [T20260419-0002] |
| CLI agent runtime path | `crates/orbit-engine/src/activity_job/cli_runner/mod.rs` | [T20260419-0104] |
| `fsProfile` enforcement | `crates/orbit-policy`, `tool_context_for_activity`, CLI describe/get surfaces | [T20260419-0503] |
| Delivery-leaf job ids and membership predicates (one owner for store, runtime, engine and core) | `crates/orbit-types/src/workflow/job.rs` | [ORB-24042] |
| Shared task projections for delivery conventions, PR rendering, commit and handoff admission (owned by the lower convention module) | `crates/orbit-engine/src/executor/automation/vcs/commit/convention.rs` | [ORB-24097] |
| Shared hosted-check evidence, classification, rerun planning and recovery for landing, PR auto-fix/completion, base refresh and claim | `crates/orbit-engine/src/executor/automation/vcs/checks/` | [ORB-25310] |
| PR read model (provider answers, merge-state classification, delivery pin, bounded diagnostics, source-repair identity comparison). Order: `operations < pr < candidate_resume < delivery` | `crates/orbit-engine/src/executor/automation/vcs/pr/` | [ORB-25311], [ORB-25493] |
| Seeded reference activities and pipeline jobs | `crates/orbit-core/assets/activities/`, `crates/orbit-core/assets/jobs/` | [T20260419-2347], [T20260419-0622-3], [T20260419-0623] |

---

## Task References

- **[ORB-24042]** — Give the delivery-leaf job ids one owner in `orbit-types`.
- **[ORB-24097]** — Cut delivery conventions' dependency on PR rendering: `vcs::commit::convention` owns the shared task projections; PR rendering, commit admission and handoff admission consume that owner.
- **[ORB-25310]** — Lift shared hosted-check handling out of landing into `vcs::checks`: landing, PR, base and claim consume it directly. The remaining `checks → pr` read-model dependency is cut by [ORB-25311].
- **[ORB-25311]** — Move the PR read model to `vcs::pr_answers`. The order is `operations < pr_answers < checks < pr < landing`, `pr_answers < base, push, claim`, and `pr_answers < candidate_resume < pr`. Callers import the read model from `pr_answers` directly; `pr` re-exports none of it.
- **[ORB-25493]** — Move the source-repair identity comparison into `vcs::pr_answers` so candidate resume reads it there and no longer names `pr`. `pr` still calls candidate resume for publication admission. The order is `pr_answers < candidate_resume < pr`.
- **[ORB-25491]** — Put the dispatch contracts below `RuntimeHost` in `context::dispatch_contract`; the dependency guard rejects `context` paths into `activity_job` and any `crate::` path in the leaf. The dispatcher preserves the public paths with explicit re-exports; migrating the remaining consumers and retiring that shim is a follow-up. The remaining activity execution and automation cycle is outside this change.
- **[ORB-26097]** — Cut `orbit-engine`'s production module cycle: move sandboxed child spawning to the crate-root leaf `sandbox_spawn` (naming only `crate::context`), below both `executor/automation` and `activity_job`, keeping `activity_job::cli_runner::spawn` as a narrow compatibility re-export shim whose retirement is a follow-up (`spawn_diagnostics.rs` stays in `cli_runner`); move `DECLARED_FAILURE_EVIDENCE_KEY` into `context::dispatch_contract`; repoint `executor/automation` callers from `activity_job` and its crate-root re-exports to `sandbox_spawn` and `context::dispatch_contract`. The in-crate order is `context::dispatch_contract < sandbox_spawn < executor/automation < activity_job`, enforced by `scripts/architecture/check-dependency-direction.sh`.
- **[T20260418-2010]** — Add the first v2 activity runtime scaffolding.
- **[T20260418-2018]** — Add `JobV2` DAG constructs (`parallel`, `fan_out`, `loop`, `retry`, `when`).
- **[T20260418-2019]** — Add v2 activity name resolution and pipeline skeleton assets.
- **[T20260418-2143]** — Wire `V2RuntimeHost` in orbit-core and add its standalone activity runner.
- **[T20260418-2210]** — Reshape `V2RuntimeHost` to keep `orbit-agent` types out of orbit-core.
- **[T20260419-0002]** — Add `workspace_path` provenance to the v2 audit envelope.
- **[T20260419-0104]** — Add `backend: cli` dispatch for v2 `agent_loop`.
- **[T20260419-0339]** — Add v2 job kinds to the job catalog.
- **[T20260419-0503]** — Enforce `fsProfile` rules across runtime and CLI surfaces.
- **[T20260419-0622-3]** — Add `task_gate_pipeline`.
- **[T20260419-0623]** — Add `task_auto_pipeline`.
- **[T20260419-2156]** — Retire v1 assets and drop the transitional v2 naming.
- **[T20260419-2347]** — Seed activities and workflows on `orbit init`.
- **[ORB-10332]** — Remove the unused Groundhog activity kind and the epic/parallel pipeline layer.
- **[T20260509-2]** — split the v2 job executor into responsibility-focused modules without changing runtime behavior.
- **[ORB-00374]** — Remove the Shell activity variant and run_shell dispatch from the v2 orchestrator.
- [ORB-10801] — Make job runs asynchronous by default and retire agent backend selection.
- [ORB-19983] — Define script manifests, target parsing and the operator grant store.
- [ORB-19985] — Execute granted Linux script steps under linux-bwrap-script-v1.
- [ORB-20157] — Define, validate and explain disabled auto-task job steps (phase 1).
- [ORB-20158] — Execute keyed auto-task bind/mint, parked waits and partial-branch checkpoints (phase 2).
- [ORB-20165] — Validate readiness evidence contracts and provide accepted-result history.
- [ORB-20166] — Compose and validate disabled release-readiness job/routine examples.
- [ORB-20237] — Require schemaVersion 3 for auto-task jobs and fence older clients.
- [ORB-20397] — Expose accepted-result history through condition success facts.
- [ORB-22649] — Add historical result reuse to auto-task job steps.
- [ORB-33786] — Design activity-level instruction sections, approved with the task-pilot instruction core.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

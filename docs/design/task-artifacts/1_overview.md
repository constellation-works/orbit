---
summary: "Task Artifacts — Overview"
type: design
title: "Task Artifacts — Overview"
id: DS-07
owner: codex
created_date: 2026-05-10
updated_date: 2026-12-23
last_validated: 2026-11-29
status: Draft
stage: shipped
next: "—"
feature: task-artifacts
doc_role: overview
tags: ["task-artifacts"]
---

# Task Artifacts — Overview

Tasks are Orbit's durable intent records: they explain what an agent or human is trying to change, how the work should be validated, what context is relevant, who acted on the work, and how the work connects to other Orbit artifacts. The v2 task artifact store keeps prose in Markdown sidecars, narrows `task.yaml` to a metadata envelope, allocates authority-scoped task IDs (such as `ORB-00000`) from `~/.orbit/tasks/index.sqlite` under the machine's configured task prefix, and makes `~/.orbit/tasks/workspaces/<partition-id>/` the canonical local bundle home.

This document is the entry point. [2_design.md](./2_design.md) describes the live v2 store; [3_vision.md](./3_vision.md) names open questions and prior work; [4_decisions.md](./4_decisions.md) captures the design decisions that constrain implementation.

---

## 1. Motivation

Orbit tasks sit between transient agent sessions and durable code history. A good task artifact has to satisfy four different readers:

- Humans need a plain-English record of intent, acceptance criteria, and review context.
- Agents need a stable, machine-readable handoff surface that survives session loss.
- Automation needs structured fields for lifecycle, dependencies, locks, PR generation, search, and audit.
- Git history needs a compact identifier that can be cited in commits and traced later.

The v2 artifact matches the work to its readers:

- `task.yaml` is a small, mergeable envelope of metadata.
- Markdown sidecars (`description.md`, `acceptance.md`, `plan.md`, `execution-summary.md`) hold prose and long-form human/agent reasoning.
- Append-only logs (`events.jsonl`, `comments.jsonl`) carry events and comments without rewriting the envelope.
- The canonical `<prefix>-<digits>` format (with `ORB-00000` as the standard example) uses a five-digit formatting minimum inside the configured allocation authority and explicitly scopes tasks by machine owner prefix; bare task IDs remain local search keys, in line with the graph-attribution removal in [T20260506-11].
- Workspace task bundles live in one canonical local store under `~/.orbit/tasks/workspaces/<partition-id>/`; task tools resolve them through the registry rather than a checkout-local filesystem view.
- Local execution bindings stay in `~/.orbit/tasks/index.sqlite` rather than leaking into synced task identity.

---

## 2. Core Concepts

### 2.1 Task bundle

A task bundle is the complete on-disk representation of one task. The canonical bundle lives under `~/.orbit/tasks/workspaces/<partition-id>/<task-id>/`:

```text
~/.orbit/tasks/
  index.sqlite
  workspaces/
    orbit-a3f9c2/
      ORB-00000/
        task.yaml
        description.md
        acceptance.md
        plan.md
        execution-summary.md
        events.jsonl
        comments.jsonl
        artifacts/
```

The canonical directory name is the task ID. Status lives in `task.yaml`; it is not encoded in the path. The parent `<partition-id>` is the task-store `workspace_bindings.workspace_id` key in `index.sqlite`. It is a separate namespace from the workspace-registry ID, though `orbit workspace init` can pass its `ws_*` ID through as the partition ID; older checkout bindings can use a generated `<slug>-<hash>` ID. `.orbit/config.yaml` stores the checkout's `workspace_id` for resolving its task-store binding after a repo move or checkout recreation.

### 2.2 Envelope

`task.yaml` is the envelope. It owns identity, lifecycle state, priority, type, typed relations, context selectors, external references, actor attribution, timestamps, and schema version. It does not carry long prose or append-heavy conversation history.

### 2.3 Prose sidecars

Long-form fields are Markdown sidecars:

- `description.md` explains the problem, desired behavior, and relevant context.
- `acceptance.md` records validation expectations, preferably as Markdown checkboxes.
- `plan.md` records the execution plan.
- `execution-summary.md` records what changed, validation performed, and residual risk.

The public API exposes these as first-class task documents.

### 2.4 Authority-scoped task ID

The canonical ID format is `<prefix>-<digits>` (using `ORB-00000` as the standard example): `<prefix>` is the machine's configured allocation prefix (2–5 uppercase ASCII letters, excluding reserved artifact namespaces `ADR`, `L`, and `F`), and the suffix is a non-empty sequence of ASCII decimal digits. Minting uses a five-digit minimum width; validation also accepts shorter and wider suffixes. A local installation allocates from `~/.orbit/tasks/index.sqlite` under its configured prefix (e.g. `ORB`, `DANI`, `SHR`). `ORB` remains valid for migrated machines but is reserved for new machine identities. Under the multi-host model, each host mints under its own disjoint prefix, making the host that minted a task its sole writing authority. Tasks and relations referencing foreign host prefixes (such as `DANI-00001`) are valid and portable across registries.

V2 bundles do not carry `legacy_ids` and lookup surfaces do not resolve old `T<YYYYMMDD>-<N>` values.

### 2.5 Task event stream

Lifecycle changes, comments, and automation updates are naturally append-heavy. The store keeps those out of YAML arrays in append-only JSON Lines files (`events.jsonl`, `comments.jsonl`), so concurrent writes can be merged intentionally and audited without rewriting the envelope.

### 2.6 Typed relations

Typed links live in a single directed `relations` array on the envelope. Task-only relation types remain source-implied (`child_of`, `blocked_by`, `spawned_from`, `regression_from`, `supersedes`, and `related_to`). `covered_by` may target another task or a GitHub PR reference. Cross-artifact provenance uses `produces` and `resolves`, whose targets may be task, friction, or ADR IDs. A `regression_from` edge may also carry a typed `regression` classification (nature, escape and severity; see [the bundle spec](specs/task-bundle-v2.md#regression-classification)). The bundle stores one directed edge per relationship. Consumers reason about relation meaning rather than inferring it from legacy field names.

### 2.7 Local task store

The canonical bundle lives in the local task store under `~/.orbit/tasks/workspaces/<partition-id>/<task-id>/`. `~/.orbit/tasks/index.sqlite` holds the machine-local allocator, workspace bindings, local execution overlays, and generated indexes. Task and artifact tools resolve the canonical bundle from that registry; checkouts do not expose task-bundle symlinks.

Before narrowing a listing by parent, the store verifies the generated `child_of` targets against every registered envelope, alongside indexed scalar fields and tags. A relation-only bundle restoration therefore triggers bundle fallback and, for writable readers, index repair even if `updated_at` is unchanged. Persisted envelope proofs include the parent targets in their index fingerprint; older proofs without those targets require a new parse.

---

The core cutover is shipped (legacy-backend removal `e9582ebafee9342ec38d663e4d5aedd8edb189e6`). Later completed slices include atomic bundle creation [ORB-10466], explicit orchestrator attribution [ORB-10580] and its contract repair [ORB-10587], host-prefixed allocation [ORB-10721], bounded list hydration [ORB-11205], consistent concurrent reads [ORB-11349], image retrieval [ORB-11365], and parent-index freshness [ORB-15856]. Publication is a separate feature, not unfinished reset scope.

## 3. At a Glance

| Concern | File | Task |
|---------|------|------|
| V2 envelope, relations, JSONL rows, and manifest types | [crates/orbit-types/src/task/artifacts.rs](../../../crates/orbit-types/src/task/artifacts.rs) | Done: [ORB-10580], [ORB-11365] |
| Public `Task` DTO | [crates/orbit-types/src/task/model/task.rs](../../../crates/orbit-types/src/task/model/task.rs) | Done: [ORB-10580], [ORB-10587] |
| V2 bundle primitives (file layout, atomic writes, JSONL append) | [crates/orbit-store/src/driver/file/task_bundle/](../../../crates/orbit-store/src/driver/file/task_bundle/) | Done: [ORB-10466], [ORB-11349] |
| V2 task backend adapter (create/get/list/search/mutations) | [crates/orbit-store/src/task/](../../../crates/orbit-store/src/task/) | Done: [ORB-11205], [ORB-15856] |
| Home registry: allocator, workspace bindings, generated indexes | [crates/orbit-store/src/repository/task_index/](../../../crates/orbit-store/src/repository/task_index/), schema in [crates/orbit-store/src/driver/sqlite/task_index/](../../../crates/orbit-store/src/driver/sqlite/task_index/) | Done: [ORB-10721], [ORB-11205], [ORB-28381] |
| V2 runtime wiring (`build_v2_task_backends`) | [crates/orbit-runtime/src/stored/open.rs](../../../crates/orbit-runtime/src/stored/open.rs) | — |
| Local task store and canonical lookup | [2_design.md §6](./2_design.md#6-local-task-store-and-canonical-lookup) | — |
| Task ID local-only doctrine after graph attribution removal | [docs/principles/01-positioning.md](../../principles/01-positioning.md) | [T20260506-11] |
| V2 task bundle contract | [specs/task-bundle-v2.md](./specs/task-bundle-v2.md) | — |
| Glossary | [references/glossary.md](./references/glossary.md) | — |
| ADR log | [4_decisions.md](./4_decisions.md) | — |

---

## Task References

- [ORB-10466] — Publish new bundles atomically and isolate unrelated reads from malformed bundles.
- [ORB-10580] — Add explicit orchestration ownership to task metadata and read/write surfaces.
- [ORB-10587] — Complete orchestrator attribution validation and read projections after review.
- [ORB-10721] — Give each machine a distinct task prefix and remove the old host-mode distinction.
- [ORB-11205] — Bound task-list hydration and eliminate repeated dashboard bundle reads.
- [ORB-11349] — Coordinate full-bundle readers with concurrent lifecycle writers through the per-task lock.
- [ORB-11365] — Added the bounded artifact read surface, image presentation classification, and the dashboard image preview.
- [ORB-15856] — Validate child-of index freshness against canonical parent-target sets.
- [ORB-28381] — Gave the task index its own SQLite driver module.
- [T20260506-11] — Removed knowledge-graph task attribution and made task IDs local search keys rather than cross-machine references.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

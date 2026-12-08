---
title: Workspace Rename — Decisions
owner: daniel
created_date: 2026-12-07
updated_date: 2026-12-08
last_validated: 2026-12-07
status: Accepted
feature: workspace-rename
doc_role: decisions
type: design
summary: "Recorded decisions for workspace rename: fixed stable id with retired_names forwarding over key migration, and in-place routine state update over switching routine source_workspace to ids"
tags: [workspace-rename]
paths: ["crates/orbit-types/src/workspace/registry.rs", "crates/orbit-registry/src/workspace_registry/catalog/lookup.rs", "crates/orbit-registry/src/workspace_registry/catalog/mutations.rs", "crates/orbit-core/src/app/workspace/register/replica.rs", "crates/orbit-core/src/app/workspace/registry.rs"]
related_features: [host-registry, federated-mcp, routines, task-publication]
related_artifacts: [ORB-33412]
---

# Workspace Rename — Decisions

## Keep the workspace id fixed and forward retired names instead of migrating the key

**Recorded:** 2026-12-07 · [ORB-33412]

**Principles:** CP-1 and CP-2 decided it. CP-1 over CP-3: no record is rewritten to follow a rename, so an id keeps the spelling of a name the workspace no longer carries.

**Code anchors:**
- `crates/orbit-types/src/workspace/registry.rs::Workspace`
- `crates/orbit-registry/src/workspace_registry/catalog/lookup.rs::resolve_logical_workspace_with_forward`
- `crates/orbit-registry/src/workspace_registry/catalog/mutations.rs::rename_workspace`
- `crates/orbit-core/src/app/workspace/register/replica.rs::plan`

### Context

Two designs were evaluated for `orbit workspace rename`:
- **Option A:** Mint or rewrite `Workspace::id` to `ws_<new>` and migrate every referencing table, partition, publication binding, replica checkout, and saved link.
- **Option B:** Keep `Workspace::id` fixed as the immutable key, treat `Workspace::name` as a mutable display label, store previous names in `Workspace::retired_names`, and forward retired names permanently with a warning.

### Decision

Adopt Option B (approved by the feature owner on 2026-12-07). `Workspace::id` never changes on rename; `replica.rs` drops the `canonical_workspace_id(name) == id` invariant; selectors resolve live `id`/`name` first and fall back to `retired_names` with a forwarding warning. No task record, comment, event, artifact, or history row is rewritten.

### Cost

Cost: the raw `ws_<old>` identifier keeps its original spelling permanently across machine-readable JSON outputs, federated `hm_*/ws_*` selectors, and `?workspace=` dashboard URLs even after the display name changes. Future readers seeing `id != canonicalize_workspace_id(name)` must treat that divergence as valid, not corrupt.

## Update host routine state on rename rather than switching routine source_workspace to workspace id

**Recorded:** 2026-12-07 · [ORB-33412]

**Principles:** CP-1, CP-2 and CP-4 decided it. CP-1 over CP-3: breakers and attention items must match their routine at once, though other machines keep their local name until reconciled.

**Code anchors:**
- `crates/orbit-core/src/app/workspace/registry.rs::rename`
- `crates/orbit-store/src/repository/routine/breaker.rs::RoutineRepository::rename_source_workspace`
- `crates/orbit-core/src/app/attention/routine_source.rs::routine_tripped_items`

### Context

Host routine tables (`routine_breakers` and `routine_fires`), routine list output, dashboard routine groupings, and `routine_tripped` attention matching all use the workspace's display name in `source_workspace`. Two options were considered:
- Switch `source_workspace` everywhere to `workspace.id`, rewriting routine list/API contracts and existing test expectations.
- Keep `source_workspace` carrying the workspace's current display name and have `workspace rename` update `routine_breakers.source_workspace` and `routine_fires.source_workspace` in the host store.

### Decision

Update `routine_breakers` and `routine_fires` in place when renaming a workspace. Both tables hold host-local routine scheduler state rather than task records, and keeping `source_workspace` as the current display name preserves human-readable routine status and dashboard labels while keeping circuit breakers and attention items aligned immediately after rename.

### Cost

Cost: any host-local routine state on another machine that was not renamed locally still carries that machine's local workspace name until its replica record is reconciled; code writing `routine_breakers` or `routine_fires` must continue matching against the workspace's current name.

## Task References

- [ORB-33412] — recorded and implemented both workspace-rename decisions.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

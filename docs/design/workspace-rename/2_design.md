---
title: Workspace Rename — Design
owner: daniel
created_date: 2026-12-07
updated_date: 2026-12-23
last_validated: 2026-12-07
status: Accepted
feature: workspace-rename
doc_role: design
type: design
summary: "Approved Option B design: stable workspace id with mutable display name, permanent retired_names forwarding, routine and replica binding updates, operator-only command, and workspace audit event"
tags: [workspace-rename]
paths: ["crates/orbit-types/src/workspace/registry.rs", "crates/orbit-registry/src/workspace_registry/catalog/lookup.rs", "crates/orbit-registry/src/workspace_registry/catalog/mutations.rs", "crates/orbit-registry/src/workspace_registry/catalog/validation.rs", "crates/orbit-core/src/app/workspace/register/mod.rs", "crates/orbit-core/src/app/workspace/register/replica.rs", "crates/orbit-core/src/app/workspace/registry.rs", "crates/orbit-cli/src/command/workspace/rename.rs"]
related_features: [host-registry, federated-mcp, routines, task-publication]
related_artifacts: [ORB-33412]
---

# Workspace Rename — Design

This document records the approved design for renaming workspaces (Option B, approved by the feature owner on 2026-12-07 under ORB-33412).

## 1. Finding: the id is already a stable key apart from the name

Inspection of the workspace registry and persistence layers established that Orbit already separates workspace identity from workspace display name:

- **Registry:** `~/.orbit/workspaces.json` stores `id` and `name` as separate fields on `Workspace` (`crates/orbit-types/src/workspace/registry.rs`). Each checkout's `.orbit/config.yaml` stores `workspace_id`.
- **One-time derivation:** `canonicalize_workspace_id(name)` (`crates/orbit-types/src/identity/workspace.rs`) produces `ws_<slug>` at initial workspace creation (`crates/orbit-core/src/app/workspace/register/mod.rs`).
- **One runtime coupling:** Dashboard replica registration (`crates/orbit-core/src/app/workspace/register/replica.rs`) previously refused any record where `canonical_workspace_id(name) != id`.
- **Id-keyed state:** SQLite tables with a `workspace_id` column, replica checkouts, task-publication bindings, and dashboard `?workspace=` links all key on `id`.
- **Independently keyed state:** Task-store partitions key on `partition_id`; worktree paths key on the repository directory name.
- **Name-keyed state:** Routine sources and the `source_workspace` column of `routine_breakers` and `routine_fires` use the workspace display name (and `workspace_bindings.slug` in the task index stores the sanitized workspace slug).
- **Selectors:** Logical lookup (`crates/orbit-registry/src/workspace_registry/catalog/lookup.rs`) already matched either `id` or `name` fail-closed.
- **Precedent:** `orbit host rename` (`crates/orbit-core/src/app/host/mutate.rs`) keeps `machine_id` fixed and updates only the display name.

## 2. Design: Option B (fixed id, mutable label, permanent forwarding)

Renaming the key itself (Option A) would rewrite ~60 SQLite tables, task partitions, records on other hosts, and shared links, violating the invariant that no task record may be lost or rewritten. Option B leaves `id` fixed and updates only the display label and name-keyed metadata:

1. **Keep the id fixed.**
   - `orbit workspace rename` never modifies `Workspace::id` or `.orbit/config.yaml`.
   - `orbit workspace init` reuses an existing checkout's registered `workspace_id` (and supports explicit `id` passed from replica registration) instead of re-deriving it from `--name`.
   - Drop the `canonical_workspace_id(name) != id` refusal in `crates/orbit-core/src/app/workspace/register/replica.rs`; validate `id` with `validate_workspace_id` and non-empty `name` instead.
2. **Persist retired names in the registry.**
   - Add `retired_names: Vec<String>` (`#[serde(default, skip_serializing_if = "Vec::is_empty")]`) to `Workspace`. Registries written by older builds load unchanged with `schema_version: 1`.
   - Registry validation refuses any retired name that is empty/untrimmed, duplicated, or collides with any workspace's live `id`, live `name`, or another workspace's `retired_names`.
   - `register_workspace` refuses any new workspace whose `id` or `name` collides with an existing workspace's `retired_names`.
   - Reclaiming a workspace's own retired name (e.g. `A -> B -> A`) moves `A` back to `name` and retires `B`, preserving validation invariants while keeping both names resolvable.
3. **Resolve retired names permanently with a forwarding warning.**
   - `resolve_logical_workspace_with_forward` and `find_workspace_with_forward` check exact live `id` or `name` first, then fall back to `retired_names`.
   - Every forwarding resolution returns `forwarded_from: Some(retired_name)` and formats one shared warning naming the old name, new name, and id.
   - **CLI:** `--workspace <old>`, `ORBIT_WORKSPACE=<old>`, `orbit tool run orbit.task.list --input '{"workspace":"<old>"}'`, `--host <host> --workspace <old>`, and positional workspace selectors resolve the workspace and print the forwarding warning to `stderr` so `stdout` and `--json` stay unpolluted. [ORB-33587] repaired the warning when `tool run` selects the current checkout. Under `--format json|ndjson` the warning is written only when a non-stream command succeeds, so a failure of that command leaves one JSON object on stderr [ORB-40993]. A followed stream (`orbit run logs --follow`, `orbit log tail -f`) is the exception: it writes the warning once the stream has opened, so a failure after that puts the warning ahead of the JSON error.
   - **MCP:** Direct and federated workspace resolution resolve retired names, emit a `tracing::warn!`, and attach the forwarding warning to the response `warnings` envelope key (preserving existing fields and structured content). Federated `host_workspace_selector` matches the host's live discovery list with the same `match_workspace_selector` the local catalog uses, and returns the forwarding warning, prefixed with the host, for `--host` callers to print.
4. **Bindings reached by rename.**
   - **Task records:** Untouched. Zero task ids, descriptions, comments, events, artifacts, or history rows change.
   - **Task-registry metadata:** `workspace_bindings.slug` is updated for the workspace's partition so subsequent `workspace init --force` and publication exports observe the new slug without touching any task data.
   - **Routines:** The host store updates `routine_breakers.source_workspace` and `routine_fires.source_workspace` in one transaction. Publication happens first, so a store failure can leave the old sources behind. After the store recovers, repeat `orbit workspace rename <old> <new>` to reconcile all reserved previous names to the registered name; a subsequent rename also reconciles them. This preserves breaker and fire history and restores `routine_tripped` attention items. [ORB-33594] serialized overlapping owner renames; [ORB-33630] added recovery for partial migration.
   - **Task publication bindings:** Keyed by `workspace_id`, so existing publication bindings keep working unchanged after rename and remain reachable by both the new name and the retired name.
   - **Replicas on other hosts:** Owner discovery (`orbit.workspace.list` / federated discovery) advertises the updated `name` and `retired_names`. Replica registration (`POST /api/workspaces` and `register_replica`) accepts `id != canonicalize_workspace_id(name)`, propagates `retired_names`, and reconciles a renamed workspace on an existing replica checkout instead of failing with `path_registered`. [ORB-33585] also migrates host-local routine sources during replica reconciliation.
   - **Workspace event:** `orbit workspace rename` records an audited workspace event (`command: "workspace"`, `subcommand: "renamed"`, `target_type: "workspace"`, `target_id: <workspace_id>`, `workspace_id: <workspace_id>`) with `event: "workspace.renamed"`, `workspace_id`, `old_name`, `new_name`, and `retired_names` in `arguments_json`.
   - **Dashboard:** `DashboardState` reloads `workspaces.json` on mtime/length change and evicts cached runtimes whose `workspace_name` changed, so `/api/workspaces` and every workspace-scoped endpoint show the new name immediately.
5. **Operator-only command.**
   - `orbit workspace rename <old> <new>` is registered in `GOVERNED_OPERATIONS` as `"workspace rename"` (`OperationSurface::CliCommand`, `allowed: &[McpCapability::Operator]`), matching `workspace remove` and `workspace teardown`. Agent sessions are refused with `AuthorizationDenied`.

## 3. Accepted limit

The stable `id` keeps its original spelling permanently. Renaming `boson` (`ws_boson`) to `limbus` leaves `id` as `ws_boson`; surfaces that print or encode raw ids (`task show`, `--json`, federated `hm_*/ws_*` selectors, and dashboard `?workspace=` URLs) continue to display `ws_boson` while user-facing names show `limbus`.

## Task References

- [ORB-33412] — approve Option B and build workspace rename and its integrations.
- [ORB-33585] — preserve routine sources when an existing replica learns a rename.
- [ORB-33587] — preserve forwarding warnings for tool runs in the current checkout.
- [ORB-33594] — serialize overlapping rename migrations.
- [ORB-33630] — recover routine state after a partial rename.
- [ORB-40993] — keep a failed machine-mode command's stderr to one JSON object.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

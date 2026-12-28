---
title: Workspace Rename — Overview
id: DS-81
owner: daniel
created_date: 2026-12-07
updated_date: 2026-12-23
last_validated: 2026-12-07
status: Accepted
stage: shipped
next: "—"
feature: workspace-rename
doc_role: overview
type: design
summary: "Operator-only workspace rename keeping the stable workspace id fixed, turning the workspace name into a mutable label, and forwarding retired names permanently with a warning"
tags: [workspace-rename]
paths: ["crates/orbit-types/src/workspace/registry.rs", "crates/orbit-registry/src/workspace_registry/**", "crates/orbit-core/src/app/workspace/**", "crates/orbit-cli/src/command/workspace/**", "crates/orbit-cmd/src/registry/runtime/**", "crates/orbit-mcp/src/federated/**"]
related_features: [host-registry, federated-mcp, routines, task-publication]
related_artifacts: [ORB-33412]
---

# Workspace Rename — Overview

`orbit workspace rename <old> <new>` renames a registered workspace in place without rewriting or migrating task records. The workspace's stable `ws_<slug>` identifier stays fixed, its display `name` changes to `<new>`, and its former name is appended to `retired_names` so existing selectors keep resolving permanently with a forwarding warning.

## 1. Problem

Project names often settle after exploration has already created tasks, comments, artifacts, routines, replica checkouts, and publication bindings. Without an in-place rename, renaming a workspace required creating a new workspace, migrating every task bundle while verifying zero record drift, and having the operator tear down the old workspace.

## 2. Scope

- **Stable id, mutable name:** `Workspace::id` stays unchanged; `Workspace::name` becomes a mutable display label.
- **Permanent old-name forwarding:** Old names are persisted in `Workspace::retired_names`. Selectors resolve live `id` and `name` first, then fall back to `retired_names` and warn that the old name forwarded to the new name.
- **Operator-only governance:** `orbit workspace rename` is governed as an Operator-only CLI command (`"workspace rename"` in the authorization catalog) and refused to agent sessions.
- **Zero task mutation:** No task id, description, comment, event, artifact, or history row is rewritten.
- **Bindings reached:** Host registry, CLI/MCP/federated selector resolution, host routine state (`routine_breakers`, `routine_fires`), task-registry workspace slug metadata, replica registration and sync on other hosts, task publication bindings (which key on `workspace_id`), workspace audit events, and the dashboard.
- **Accepted limit:** The underlying `ws_<slug>` id keeps its original spelling permanently wherever raw ids appear (such as `--json`, `task show`, and `?workspace=` dashboard links).

## Task References

- [ORB-33412] — designed and implemented `orbit workspace rename`, retired-name forwarding with warnings, replica/routine/dashboard updates, and workspace rename audit events.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
title: Orbit Hooks — Overview
owner: codex
created_date: 2026-12-03
updated_date: 2026-12-03
status: Draft
stage: designing
next: "Approve ORB-31611 (hook registry) once the blocking task-store migration is promoted."
feature: orbit-hook
doc_role: overview
type: design
summary: "Add workspace-defined guidance to matching Orbit tool results."
tags: [orbit-hook]
related_features: [mid-run-steering, federated-mcp]
---

# Orbit Hooks — Overview

An Orbit hook lets an operator add information to a tool result while the agent is already listening. For example, a workspace can attach its local recovery instructions when a particular tool returns an error. The operator can change the rule while a session is running.

## 1. Motivation

A task comment written during a long implementation step can wait until the next prompt checkpoint. Orbit can deliver it sooner when the agent calls an Orbit tool. The same point in the call can carry workspace-specific guidance without requiring a provider integration or launching Orbit again.

## 2. Core Concepts

A **hook** has a stable name, an event, a tool selector and a handler. A user-defined handler can match call metadata and render a message. A built-in handler can supply dynamic information through a typed interface. Both use the same dispatcher, enablement and result format.

## 3. At a Glance

| Operator goal | Design | Work |
|---|---|---|
| Add an error hint or disable one rule | [Configuration and example](./2_design.md#1-configure-a-hook) | [ORB-31611] (proposed hook registry) |
| Deliver pending comments for an active task | [Comment delivery](../mid-run-steering/specs/implementer-comment-hook.md) | [ORB-31611], [ORB-31612], [ORB-31613], [ORB-31614] (all proposed) |
| Understand which calls can carry guidance | [Delivery semantics](./2_design.md#3-deliver-the-result) | [ORB-31613] (proposed response adapters) |

## Task References

- [ORB-31611] configures tool-result hooks and signals pending operator guidance (proposed).
- [ORB-31612] selects pending guidance and confirms tool-result delivery on the owner (proposed).
- [ORB-31613] attaches pending comments to Orbit MCP and managed CLI tool results (proposed).
- [ORB-31614] verifies and documents configurable task-comment delivery on tool calls (proposed).

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

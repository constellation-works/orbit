---
title: Orbit Hooks — Overview
owner: codex
created_date: 2026-12-03
updated_date: 2026-12-03
status: Draft
stage: designing
next: "Review the hook configuration, result contract and first built-in handler."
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
| Add an error hint or disable one rule | [Configuration and example](./2_design.md#1-configure-a-hook) | Proposed hook registry |
| Deliver pending comments for an active task | [Comment delivery](../mid-run-steering/specs/implementer-comment-hook.md) | ORB-31611 through ORB-31614 |
| Understand which calls can carry guidance | [Delivery semantics](./2_design.md#3-deliver-the-result) | Proposed response adapters |

## Task References

- ORB-31611 through ORB-31614 cover registration, selection, emission and validation for the first built-in hook.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

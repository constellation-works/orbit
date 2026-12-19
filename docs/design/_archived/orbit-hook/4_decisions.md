---
title: Orbit Hooks — Decisions
owner: codex
created_date: 2026-12-03
updated_date: 2026-12-19
status: Deprecated
feature: orbit-hook
doc_role: decisions
type: design
summary: "Why result hooks share the existing Orbit call and preserve completed tool outcomes."
tags: [orbit-hook]
related_features: [mid-run-steering, federated-mcp]
---

# Orbit Hooks — Decisions

This record governs which handlers belong on the result path.

## Preserve the completed operation

**Recorded:** 2026-12 · operator direction on tool-call delivery.

### Context

A hook may discover fresh guidance after a write has already committed. A provider callback that launches Orbit to retrieve that guidance adds process startup even to unrelated tool calls. Returning a hook failure as the tool failure can also cause a caller to repeat the write.

### Decision

Run result hooks within the Orbit invocation that owns the response. Require every handler to finish within the host budget and preserve the original result on failure. Apply the same rule to future built-ins and user-defined handlers.

### Consequences

A workspace can change its guidance across supported providers at one return boundary. Cost: agents that spend a long time outside Orbit receive no immediate notification, and an uncertain response write can cause the guidance to appear again.

## Task References

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

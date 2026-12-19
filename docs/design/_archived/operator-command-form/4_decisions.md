---
title: Operator Command Form — Decisions
owner: gemini
created_date: 2026-12-09
updated_date: 2026-12-19
last_validated: 2026-12-09
status: Deprecated
feature: operator-command-form
doc_role: decisions
type: design
summary: "Standing rules for seat-executable operator acts: expose narrow federated MCP tools rather than CLI authority flags, and derive seat authority from Orbit's attended-seat binding rather than --operator in .mcp.json."
tags: [operator-command-form, federated-mcp, permissions, formation]
paths: ["crates/orbit-common/src/governance/authorization/**", "crates/orbit-core/src/app/resident/**", "crates/orbit-mcp/src/federated/**"]
related_features: [federated-mcp, human-decision-channel, standing-residents]
related_artifacts: [ORB-33886, ORB-33882, ORB-33806]
---

# Operator Command Form — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

The entries below are `Draft` pending the operator's approval of [ORB-33886]. Both are Door 2 standing rules governing future operator-only acts exposed to Formation seats.

## Operator acts for seats go through narrow federated MCP tools, not CLI authority flags

**Recorded:** 2026-12 · [ORB-33886]
**Principles:** CP-1 over CP-4: preserving an unspoofable authority check and per-act permission granularity outweighs the simplicity of adding a CLI `--operator` flag.

### Context

`ORBIT_OPERATOR=1` and `ssh`-wrapped CLI commands cannot be matched narrowly by Formation seat-home `Bash(...)` permits (`formation#326`, [ORB-33882]), and Claude Code evaluates MCP allow rules whole per `(server, tool)` pair (`mcp__<server>__<tool>`). The alternative was adding a CLI `--operator` flag (and extending CLI host routing) or adding operator actions onto broad existing tools such as `orbit.task.update`.

### Decision

When an operator-only act is made callable by an authorized Formation seat, expose it as a dedicated, narrow MCP tool (or narrow family action) on Orbit's federated MCP server (`orbit mcp serve --mode federated`), never as a CLI flag that elevates authority and never folded into an existing general-purpose write tool such as `orbit.task.update`. Every such tool routes by workspace selector (`hm_<id>/ws_*`) or task-id prefix without `ssh` in the caller's command.

### Consequences

- A host permit (`mcp__orbit__<tool>`) names exactly one operator act without widening everyday task comments or edits on `orbit.task.update`, and without requiring `ORBIT_OPERATOR=1` or `ssh` in any shell command.
- One mechanism serves both local and remote owner-host workspaces ([CP-3](../../../standards/principles/principles.md#cp-3-one-way-to-do-a-thing)).
- Cost: each distinct operator act offered to seats requires its own narrow MCP schema (such as `orbit.task.approve`) and role-budget review instead of reusing a single CLI switch or overloaded update tool, and shell-only scripts cannot invoke seat elevation without going through an MCP session.

## Seat MCP sessions run without `--operator` and take authority from Orbit's attended-seat binding

**Recorded:** 2026-12 · [ORB-33886]
**Principles:** CP-3 over CP-2: keeping one Orbit authority model across local and federated seats outweighs launching seat homes with static `--operator` MCP entries first.

### Context

`orbit mcp serve --operator` grants `McpCapability::Operator` to the entire MCP session regardless of whether the seat holds an Orbit mandate or which `ResidentRight`s the operator granted it. The alternatives were launching seat-home `.mcp.json` servers with `--operator` (relying solely on Formation's `.claude/settings.json` to filter tools) or adding a static `--mandate <id>` server launch flag (already rejected in [decision routing §10](../../human-decision-channel/specs/decision-routing.md#10-alternatives-rejected)).

### Decision

Seat-home MCP configurations launch `orbit mcp serve --mode federated` with agent authority (no `--operator`) and mint an in-memory `origin_session_id` at startup. Operator-level acts from a seat require the session to hold a human-approved attended-seat binding ([decision routing §6.2](../../human-decision-channel/specs/decision-routing.md#62-an-attended-shift-if-the-residue-calls-for-it), stored on the mandate's owner host for federated calls) and pass Orbit's per-right, workspace-scope, deadline, and consensus checks before execution. Holding no grant in Orbit refuses the act even when the host's permission file allows the MCP tool.

### Consequences

- Holding no Orbit grant guarantees refusal (`CapabilityDenied` / `resident_right_refused`) regardless of client-side `.claude/settings.json` or `.mcp.json` edits.
- Every seat act carries a `resident:<mandate>:attended:<n>` ledger row and `origin_session_id` audit trail rather than appearing as an undifferentiated `Operator` session.
- Cost: seats cannot run granted operator acts over MCP until [decision routing §6.2](../../human-decision-channel/specs/decision-routing.md#62-an-attended-shift-if-the-residue-calls-for-it) (and its federated owner-host extension) is implemented, and each new session must attend its seat once per shift rather than inheriting standing operator capability from `.mcp.json`.

## Task References

- [ORB-33886] — recorded both standing decisions in this design draft.
- [ORB-33882] — Formation seat-home design (`formation#326`) whose permit boundaries forced these rules.
- [ORB-33806] — decision-routing spec whose attended-seat binding this relies on.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

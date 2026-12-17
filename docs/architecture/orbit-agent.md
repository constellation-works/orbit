---
type: context
summary: "Architecture map for orbit-agent: what it owns, main modules, dependencies and entry points."
last_validated: 2026-12-04
tags: [architecture, orbit-agent]
created_date: 2026-11-08
---

# orbit-agent

## What it owns

One `AgentRuntime` per provider CLI (claude, codex, copilot, gemini, antigravity, grok, muse, ollama); audit types and redacted blob sinks.

## Main modules and types

`providers`, `runtime` (`AgentRuntime`), `agent` (`Agent`), `loop_engine`, `types` (`AgentConfig`, `AgentRequest`). See ``crates/orbit-agent/src/lib.rs``.

## Dependencies

- Depends on (internal, production): `orbit-common`, `orbit-types`.
- Depended on by: `orbit-engine`.

Enforced by `scripts/architecture/check-dependency-direction.sh`; table in `ARCHITECTURE.md`.

## Entry points

Start reading at `crates/orbit-agent/src/lib.rs`.

Design intent: [docs/design/agent-families/](../../docs/design/agent-families/) — this page describes the code as it is; the design folder holds intent.

## Ownership by module

- `agent`: Agent facade and configuration constructors; selects factories through the provider registry and imports providers, runtime and types.
- `loop_engine`: Audit blob sinks for runtime persistence; imports `orbit-common`.
- `providers`: Provider registry, concrete CLI adapters and stdout projection helpers; imports the runtime port and types.
- `runtime`: Provider runtime and factory traits; imports types and `orbit-common`, with no concrete provider selection.
- `types`: Provider configuration, request, response-envelope, usage, and diagnostic contract types; imports `orbit-common` and `orbit-types` only.

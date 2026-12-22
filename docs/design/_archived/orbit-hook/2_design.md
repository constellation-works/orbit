---
title: Orbit Hooks — Design
owner: codex
created_date: 2026-12-03
updated_date: 2026-12-19
status: Deprecated
feature: orbit-hook
doc_role: design
type: design
summary: "Proposed registration, matching, execution and delivery contract for custom Orbit tool hooks."
tags: [orbit-hook]
related_features: [mid-run-steering, federated-mcp]
---

# Orbit Hooks — Design

The first event is `tool.result`. It fires once when Orbit is about to return a completed registered tool call to an agent. A handler can append attributed guidance. The underlying operation, its inputs, its authorization decision and its typed output retain their existing contracts.

## 1. Configure a hook

The following proposed TOML installs a custom hook and enables the built-in comment handler. An operator can edit the text, add another named rule or disable either rule independently. No rebuild or session restart is required.

```toml
[tool_hooks]
enabled = true

[tool_hooks.rules.task_lookup_hint]
enabled = true
event = "tool.result"
tool = "orbit.task.show"
outcome = "error"
handler = "message"
text = "If {tool} cannot find a task, check the workspace selector before retrying."

[tool_hooks.rules.pending_comments]
enabled = true
event = "tool.result"
tool = "*"
handler = "pending_task_comments"
```

The master switch defaults to false. The registry starts empty. Each rule requires explicit enablement. The master switch disables all rules without discarding their definitions. Resolve global and workspace configuration using Orbit's existing precedence. A workspace entry replaces the entire lower-layer rule of the same name. A workspace may mask an inherited rule with only `enabled = false`. Resolve configuration on the caller's trusted workspace binding. Reading another workspace through a tool cannot activate its hooks.

Compile an immutable registry on configuration change; [ORB-31611] builds it. Each result takes one snapshot at finalization. Publishing a replacement affects the next snapshot, including in long-lived MCP sessions. Reject malformed replacements as a unit, report the rule and field, and retain the last good registry. A cold start with invalid rules leaves hooks inactive and ordinary tools available.

## 2. Match and run handlers

Match the canonical registered tool name with an exact name, a component prefix ending in `.*`, or `*`. An optional outcome selects `success`, `error`, or the default `any`. A compatible agent-facing receiver and authenticated call context are prerequisites. Unknown tools, rejected authorization, transport failures, nested internal dispatch and calls to other services produce no event. Match once at the outer agent-facing return boundary, including when an owner handled the call remotely.

A custom `message` rule supports literal text and the substitutions `{tool}` and `{outcome}`. Substitution is single-pass. Unknown tokens are configuration errors. Matchers and templates evaluate in process. This lets a user author a new hook entirely in configuration. Rules have no shell, filesystem, network, raw arguments or result-body access. User messages carry the rule name as their source and cannot impersonate human comments or issue approvals.

The `pending_task_comments` built-in uses the same registration API and the existing mid-run steering policy. It alone reads the owner’s pending marks for the execution binding. Treat duplicate enabled registrations of this singleton handler as a configuration error. Its attribution and receipt rules are specified in the [steering contract](../../mid-run-steering/specs/implementer-comment-hook.md). [ORB-31612] implements its owner read, selection and receipt confirmation. Adding a future executable handler would require its own permissions and lifecycle design.

## 3. Deliver the result

Handlers return zero or more bounded text blocks and, for stateful built-ins, an opaque receipt token. Evaluate built-in comment delivery first so workspace hints cannot crowd out pending guidance. Then evaluate custom rules in lexical rule-name order. Apply host-enforced limits to registered rules, message size, total appended bytes and total elapsed time. On overflow omit entire custom messages in order and record the omitted count. The steering contract governs partial comments and their marks.

[ORB-31613] appends emitted blocks after the original MCP content. Preserve the original content order, structured result and error flag. Managed CLI delivery uses a separately captured agent-visible guidance stream and preserves JSON, bare-field stdout and exit status. Plain scripts and receivers that discard added content receive their normal output. Skip handlers when the receiver cannot carry guidance. Hook evaluation cannot invoke another tool or generate another hook event.

Send each receipt back to its handler only after its block has been emitted on the supported channel. A handler failure, exhausted budget or failed write leaves unconfirmed state replayable. Never rerun the original operation to deliver guidance. Emit diagnostics with rule ID, outcome, latency and skipped reason. Omit arguments, bodies and rendered text.

## 4. Acceptance

[ORB-31620] decided the slice split: agent-facing assertions sit on the emission slice ([ORB-31613]), with harness checks on the earlier slices ([ORB-31611], [ORB-31612]). [ORB-31614] verifies and documents these checks.

- Load the example in a running session. An error from `orbit.task.show` produces the named hint once. A successful call and an error from another tool produce none. Change the text, disable the rule, then disable the registry; verify each change on the next eligible call.
- Exercise exact, prefix and wildcard matches; configuration precedence and masking; invalid reload and cold start; ordering, overflow and isolated handler failure.
- Exercise local MCP, federated MCP, managed CLI and a machine-readable receiver. Compare the original result and error status, including image and projected outputs. Confirm an inner forwarded call cannot attach guidance twice.
- With the registry off or no matching rules, assert zero subprocesses and zero steering-store lookups. Confirm a stateless user rule performs no owner read. Exercise concurrent calls, late comments and failed emission with the built-in enabled.

## 5. Concerns & Honest Limitations

Guidance can reach an agent only through a result channel it consumes. A shell-only step may wait until its ordinary steering checkpoint. A successful write proves emission, while following the guidance remains up to the agent. Version one covers post-call guidance; pre-call authorization and arbitrary executable callbacks require different failure and trust contracts.

## Task References

- [ORB-31611] covers the hook registry, configuration layers and reload rules (backlog).
- [ORB-31612] covers selection and owner confirmation of pending comments (backlog).
- [ORB-31613] covers attachment to agent-facing MCP and managed CLI results (backlog).
- [ORB-31614] covers verification and documentation of comment delivery (backlog).
- [ORB-31620] decided that agent-facing assertions sit on the emission slice.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

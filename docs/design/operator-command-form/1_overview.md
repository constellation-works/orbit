---
title: Operator Command Form — Overview
owner: gemini
created_date: 2026-12-09
updated_date: 2026-12-09
last_validated: 2026-12-09
status: Draft
stage: designing
next: "Operator reviews and approves the design (ORB-33886) before any implementation is filed."
feature: operator-command-form
doc_role: overview
type: design
summary: "Run granted operator-only acts from a Formation seat through narrow MCP tools on the federated server bound to an attended Orbit seat, with no env-prefixed or ssh-wrapped CLI commands."
tags: [operator-command-form, federated-mcp, permissions, formation]
related_features: [federated-mcp, human-decision-channel, standing-residents, granted-tools]
related_artifacts: [ORB-33886, ORB-33882, ORB-33806]
---

# Operator Command Form — Overview

A seat that holds a grant needs a command form that a Formation seat-home permit can name without weakening Orbit's operator boundary. This design routes granted operator-only acts through **narrow MCP tools on Orbit's federated server (`orbit mcp serve --mode federated`)**, authorized by **Orbit's attended-seat session-rights binding** rather than by an `ORBIT_OPERATOR=1` environment prefix, a CLI flag, or an `ssh`-wrapped shell command.

The operator approved Formation's seat-home design (`formation#326`, [ORB-33882]) on 2026-12-08. This folder is a design draft only ([ORB-33886]); nothing is built until the operator approves it.

[Design](./2_design.md) · [Decisions](./4_decisions.md)

## 1. Motivation

Under Formation's seat-home design (`formation#326` in the `formation` repository), each rank in a workspace starts in a dedicated home folder whose generated `.claude/settings.json` and `.codex/rules/formation.rules` permit narrow command prefixes and MCP tools without prompting the operator.

Two of the four refusal kinds recorded during the 2026-12-08 shift cannot be removed by shell prefix permits alone:

1. **Operator-override CLI commands (`ORBIT_OPERATOR=1 orbit ...`).** In a non-TTY provider shell, Orbit's CLI (`CallerEnvelope::from_process_env`) grants no operator capability unless `ORBIT_OPERATOR=1` is set. Per Claude Code's permission documentation (not tested), `Bash(...)` allow rules do not match past unknown leading environment variable assignments, and Formation's `house check` forbids environment assignments and broad prefixes (`permit_too_broad`).
2. **Owner-host commands run over `ssh` (`ssh <host> "orbit ..."`).** Commands whose remote routing is refused today—such as `orbit task update <id> --approve` and `orbit config set` targeting another host—are run through `ssh`, where `ssh` is the command prefix and the Orbit verb sits inside a quoted remote string. A narrow allow rule cannot permit the inner verb without permitting arbitrary remote commands over `ssh`.

Orbit needs a form for granted operator acts that:
- a Formation permit can name directly and narrowly,
- keeps Orbit's operator check at least as strong as `ORBIT_OPERATOR=1` today (a seat must never gain operator power merely by naming a flag, and holding no Orbit grant must still refuse the act), and
- reaches remote owner hosts without `ssh` in the permitted command.

## 2. Core Concepts

| Term | Meaning |
|---|---|
| **Seat home** | Formation's standing launch folder per rank and workspace (`formation#326`), holding generated permission files and `.mcp.json` / `.codex/config.toml` written only by the operator. |
| **Permit** | A Formation catalog entry listing narrow shell command prefixes or `(server, tool)` MCP pairs that a host runs without prompting. |
| **Narrow operator MCP tool** | An MCP tool dedicated to one governed act (such as `orbit.task.approve` or `orbit.config.set`), matching Claude Code's whole-tool MCP allow rule without widening general write tools like `orbit.task.update`. |
| **Attended-seat binding** | Orbit's session-rights binding from [decision routing](../human-decision-channel/specs/decision-routing.md#62-an-attended-shift-if-the-residue-calls-for-it) ([ORB-33806]), which binds an interactive MCP server's minted `origin_session_id` to one mandate's rights after human approval. |
| **Federated mux** | `orbit mcp serve --mode federated`, which routes workspace-scoped and task-ID-routed MCP calls to the local machine or to registered SSH remotes without exposing `ssh` in the caller's command. |

## 3. At a Glance

| Concern | Designed in |
|---|---|
| Today's refusals and `ORBIT_OPERATOR` resolution | [2_design.md §1](./2_design.md#1-todays-refusals-and-why-permits-alone-miss-them) |
| Claude Code permission-matching facts (documentation vs tested) | [2_design.md §2](./2_design.md#2-claude-code-permission-matching-facts) |
| Chosen mechanism (narrow federated MCP + attended seat) and rejected alternatives | [2_design.md §3](./2_design.md#3-chosen-mechanism-and-alternatives-rejected) |
| Operator check parity with `ORBIT_OPERATOR=1` and fail-closed grants | [2_design.md §4](./2_design.md#4-operator-check-strength-and-grant-enforcement) |
| Remote owner-host execution without `ssh` | [2_design.md §5](./2_design.md#5-remote-owner-host-acts-without-ssh) |
| Mapping of the 2026-12-08 acts and `orbit.task.approve` | [2_design.md §6](./2_design.md#6-tool-surface-and-mapping-of-the-2026-12-08-acts) |
| Comparison with `formation#326 §8` widening vectors | [2_design.md §7](./2_design.md#7-security-comparison-against-formation326-8) |
| Standing architectural rules | [4_decisions.md](./4_decisions.md) |

## Task References

- [ORB-33886] — authored this design draft.
- [ORB-33882] — Formation seat-home design (`formation#326`) whose permit limits forced this work.
- [ORB-33806] — human-decision-channel decision-routing spec that defines attended-seat session bindings.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

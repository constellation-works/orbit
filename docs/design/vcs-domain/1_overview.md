---
title: "VCS domains — Overview"
type: design
owner: codex
created_date: 2026-12-19
updated_date: 2026-12-20
status: Draft
stage: building
next: "Finish P3.4 worktree ownership (ORB-39850), then P3.5–P3.10 under ORB-39838."
feature: vcs-domain
doc_role: overview
summary: "Find the owner of a VCS change across eight domains, from repository access to delivery."
tags: [vcs-domain]
---

# VCS domains — Overview

An engineer changing merge eligibility should be able to find three answers from the module map alone. The forge reports what it permits. Review decides what Orbit authorizes. Delivery chooses when to act. Today all three responsibilities appear under [one VCS entry point](../../../crates/orbit-engine/src/executor/automation/vcs/mod.rs) alongside individual failure cases, log handling and worktree cleanup.

The [runtime entry point](../../../crates/orbit-runtime/src/lib.rs) gives readers a useful precedent. Each layer explains what it adds and what it can depend on. For VCS we propose eight subjects, ordered by dependency. Start with the question, then open the owning module.

| Question | Owner |
| --- | --- |
| Which values identify an audited external operation? | `operations` |
| What changed between two revisions? | `git` |
| Which checks passed and which merge methods does the forge permit? | `pr` |
| Which isolated checkout can this run use or reclaim? | `worktree` |
| Did the command pass, and what evidence supports that result? | `validation` |
| Which exact change did the worker validate and publish? | `candidate` |
| Does that change meet the review requirements? | `review` |
| May the owner land it now, and how does the task settle? | `delivery` |

Git and PR own their ports. The [host adapter](../run-execution/2_design.md#host-adapter-layout-and-interfaces) supplies transport. Read the [design](2_design.md) for the proposed module tree, interfaces, dependency rules and construction example. The [decision record](4_decisions.md) is reserved for accepted choices.

The proposal covers `crates/orbit-engine/src/executor/automation/vcs`, its construction and its callers (aligned with the run execution proposal in [ORB-39570]). It preserves deterministic action names, authorization, wire formats, persisted evidence and externally supported APIs. Migration is underway under [ORB-39838]: P1–P3.3 have landed on `agent-main` and P3.4 is in progress. This doc itself authorizes no new CI gate, release, decision acceptance or standards adoption.

## Migration Status

| Phase | Scope | Tasks | Status |
| --- | --- | --- | --- |
| P1 | PR observation baseline, reader injection, parity and go/no-go decision | [ORB-39840], [ORB-39841], [ORB-39842], [ORB-39843] | Done |
| P2 | Caller map, admitted execution port and run-bound host composition | [ORB-39844], [ORB-39845], [ORB-39846] | Done |
| P3.1 | Isolate VCS operation IDs and attribution | [ORB-39847] | Done |
| P3.2 | Split Git reads from Git writes | [ORB-39848] | Done |
| P3.3 | Separate forge reads, publication and merge | [ORB-39849] | Done |
| P3.4 | Own checkout and worktree integration | [ORB-39850] | In progress |
| P3.5–P3.10 | Validation, candidate, review, landing, completion polling and VCS boundary check | [ORB-39851], [ORB-39852], [ORB-39853], [ORB-39854], [ORB-39855], [ORB-39856] | Proposed |
| P7 | Retire broad host access, enforce boundaries and verify end-to-end recovery | [ORB-39873], [ORB-39874], [ORB-39875] | Proposed |

## Task References

- [ORB-39570] — aligned VCS contracts and host wiring with the run execution proposal.
- [ORB-39838] — tracks the epic migrating Orbit run execution and VCS.
- [ORB-39840] — baselined resumed PR observation (P1.1, done).
- [ORB-39841] — injected a reader for one PR status lookup (P1.2, done).
- [ORB-39842] — proved observation parity and read isolation (P1.3, done).
- [ORB-39843] — decided to expand beyond the PR observation slice (P1.4, done).
- [ORB-39844] — mapped supported callers and fallback paths (P2.1, done).
- [ORB-39845] — defined the admitted run execution port (P2.2, done).
- [ORB-39846] — bound one host per target invocation (P2.3, done).
- [ORB-39847] — isolated VCS operation IDs and attribution (P3.1, done).
- [ORB-39848] — split Git reads from Git writes (P3.2, done).
- [ORB-39849] — separated forge reads, publication and merge (P3.3, done).
- [ORB-39850] — moves checkout and worktree integration ownership (P3.4, in progress).
- [ORB-39851] — separates validation commands and evidence (P3.5, proposed).
- [ORB-39852] — unifies candidate identity, claims and repair (P3.6, proposed).
- [ORB-39853] — makes VCS review a pure decision (P3.7, proposed).
- [ORB-39854] — routes owner-only local and PR landing (P3.8, proposed).
- [ORB-39855] — moves completion polling into delivery (P3.9, proposed).
- [ORB-39856] — checks all eight VCS boundaries and routes (P3.10, proposed).
- [ORB-39873] — retires broad host access and old paths (P7.1, proposed).
- [ORB-39874] — enforces dependency and capability boundaries (P7.2, proposed).
- [ORB-39875] — verifies end-to-end recovery and delivery (P7.3, proposed).

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

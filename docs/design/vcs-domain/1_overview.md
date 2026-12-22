---
title: "VCS domains — Overview"
type: design
owner: codex
created_date: 2026-12-19
updated_date: 2026-12-21
status: Accepted
stage: building
next: "Move landing under delivery and remove its direct Git calls (ORB-39854)."
feature: vcs-domain
doc_role: overview
summary: "Find the owner of a VCS change across ten domains, from repository access to delivery."
tags: [vcs-domain]
---

# VCS domains — Overview

An engineer changing merge eligibility should be able to find three answers from the module map alone. The forge reports what it permits. Review decides what Orbit authorizes. Delivery chooses when to act.

There are ten subjects under [one VCS entry point](../../../crates/orbit-engine/src/executor/automation/vcs/mod.rs), ordered by dependency. Start with the question, then open the owning module.

| Question | Owner |
| --- | --- |
| What changed between two revisions? | `git` |
| Which private operation runs, and how does it retry? | `operations` |
| What does the forge say about this PR, and which merge methods does it permit? | `pr` |
| Which isolated checkout can this run use or reclaim? | `worktree` |
| Did the command pass, and what evidence supports that result? | `validation` |
| What goes into the commit, and who wrote it? | `commit` |
| Why did a hosted check fail, and should it be rerun? | `checks` |
| Which exact change did the worker validate and publish? | `candidate` |
| Does that change meet the review requirements? | `review` |
| May the owner land it now, and how does the task settle? | `delivery` |

Git and PR own their ports. The [host adapter](../run-execution/2_design.md#host-adapter-layout-and-interfaces) supplies transport. The [design](2_design.md) gives the module map, the allowed dependencies and the landing routes. Several modules are not in their subject yet. The design says [where each one goes](2_design.md#where-the-remaining-modules-go).

## Migration status

The owner approved the design with a reduced scope on 2026-12-21 ([ORB-39838]). It preserves action names, authorization, wire formats, stored evidence and every public path another crate uses. It does not authorize a release, a deployment or a new shared standard.

| Work | Tasks | Status |
| --- | --- | --- |
| Operation IDs, Git ports and forge ports | [ORB-39847], [ORB-39848], [ORB-39849] | Done |
| Worktree, validation, candidate and review | [ORB-39850], [ORB-39851], [ORB-39852], [ORB-39853] | Done |
| Landing under delivery, without direct Git calls | [ORB-39854] | Approved, next |
| Completion given two readers | [ORB-39855] | Approved |
| Remaining modules placed and two import cycles broken | New task after [ORB-39855] | Approved |
| Dependency table enforced by the guard | [ORB-39856] | Approved |

## Task References

- [ORB-39838] — tracks the migration and records the approved scope.
- [ORB-39847] — isolated VCS operation IDs and attribution.
- [ORB-39848] — split Git reads from Git writes.
- [ORB-39849] — separated forge reads, publication and merge, and moved polling into delivery.
- [ORB-39850] — gave worktree ownership of checkout and integration.
- [ORB-39851] — separated validation commands and evidence.
- [ORB-39852] — unified candidate identity, claims and repair.
- [ORB-39853] — made VCS review a pure decision.
- [ORB-39854] — moves landing under delivery.
- [ORB-39855] — gives completion its two readers.
- [ORB-39856] — guards the dependency table.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

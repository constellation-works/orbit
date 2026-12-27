---
title: "VCS domains — Overview"
id: DS-86
type: design
owner: codex
created_date: 2026-12-19
updated_date: 2026-12-24
status: Accepted
stage: shipped
next: "—"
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

Git and PR own their ports. The [host adapter](../run-execution/2_design.md#host-adapter-layout-and-interfaces) supplies transport. The [design](2_design.md) gives the module map, the allowed dependencies and the landing routes. A few entry points stay beside them at the VCS root. The design lists them and says [where each moved module went](2_design.md#where-the-remaining-modules-went).

## Migration status

The owner approved the design with a reduced scope on 2026-12-21 ([ORB-39838]), and that scope is built. It preserves action names, authorization, wire formats, stored evidence and every public path another crate uses. The [design](2_design.md#acceptance-and-compatibility) lists the behavior that did change. The approval did not authorize a release, a deployment or a new shared standard.

One addition is a draft and not built: a [check of the merged result before landing](specs/merged-result-check.md).

| Work | Tasks | Status |
| --- | --- | --- |
| Operation IDs, Git ports and forge ports | [ORB-39847], [ORB-39848], [ORB-39849] | Done |
| Worktree, validation, candidate and review | [ORB-39850], [ORB-39851], [ORB-39852], [ORB-39853] | Done |
| Landing under delivery, without direct Git calls | [ORB-39854] | Done |
| Completion given two readers | [ORB-39855] | Done; the driver still holds the host for effects |
| Remaining modules placed and two import cycles broken | [ORB-40232] | Done |
| Dependency table enforced by the guard | [ORB-39856] | Done |
| Check of the finished work | [ORB-39875] | Done |
| Parts of the design left unbuilt | [What was dropped](2_design.md#what-was-dropped) | Dropped |

## Task References

- [ORB-39838] — tracked the migration and records the approved scope; done.
- [ORB-39847] — isolated VCS operation IDs and attribution; done.
- [ORB-39848] — split Git reads from Git writes; done.
- [ORB-39849] — separated forge reads, publication and merge, and moved polling into delivery; done.
- [ORB-39850] — gave worktree ownership of checkout and integration; done.
- [ORB-39851] — separated validation commands and evidence; done.
- [ORB-39852] — unified candidate identity, claims and repair; done.
- [ORB-39853] — made VCS review a pure decision; done.
- [ORB-39854] — moved landing under delivery; done.
- [ORB-39855] — gave completion its two readers; done.
- [ORB-39856] — guarded the dependency table; done.
- [ORB-39875] — verified the finished work; done.
- [ORB-40232] — placed the remaining modules and broke the two cycles; done.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

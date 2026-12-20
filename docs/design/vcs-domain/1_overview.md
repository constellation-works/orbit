---
title: "VCS domains — Overview"
type: design
owner: codex
created_date: 2026-12-19
updated_date: 2026-12-20
status: Draft
stage: designing
next: "Review the domain boundaries, composition and proposed Rust rules before authorizing implementation."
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

The proposal covers `crates/orbit-engine/src/executor/automation/vcs`, its construction and its callers. It preserves deterministic action names, authorization, wire formats, persisted evidence and externally supported APIs. It authorizes no code movement, new CI gate, release or standards adoption.

## Task References

- ORB-39570 aligns VCS contracts and host wiring with the run execution proposal.

---
title: Resident Consensus — Decisions
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-19
status: Deprecated
feature: resident-consensus
doc_role: decisions
type: design
summary: "Decisions: none recorded yet; entries land with the code, and the design's standing rules are listed"
tags: [resident-consensus, resident-orchestrator]
related_features: [resident-orchestrator, standing-residents, human-decision-channel]
related_artifacts: [ORB-32037]
---

# Resident Consensus — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

No entry is recorded yet: an entry lands in the change that builds what it describes. The design is approved and its decisions are settled ([1_overview.md §4](./1_overview.md#4-decisions)). These rules in [2_design.md](./2_design.md) are standing rules, and each becomes an entry here when it is built:

- **Consensus only adds a hold.** No list, vote or approval lets a resident do what its rights do not cover ([2_design.md §1](./2_design.md#1-three-layers)).
- **The floor is code, not configuration.** Widening rights, changing the consensus configuration and answering an authority request are the operator's whatever the lists say ([2_design.md §11](./2_design.md#11-the-floor-and-the-operators-view)).
- **An approval is for one exact call, once.** Peers never hand out a class of acts ([2_design.md §4](./2_design.md#4-holds-and-requests)).
- **A peer answer is never a human answer.** Nothing a seat records counts as the operator's resolution ([2_design.md §4](./2_design.md#4-holds-and-requests)).
- **A seat is known by its seat, never by its model.** Any surface a resident reads about another seat carries no crew, model or provider ([2_design.md §10](./2_design.md#10-blind-seats)).

The build also amends three existing records, listed in [2_design.md §13](./2_design.md#13-recorded-decisions-this-changes).

## Task References

- [ORB-32037] — wrote this design

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
title: Standing Residents — Decisions
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-05
status: Accepted
feature: standing-residents
doc_role: decisions
type: design
summary: "Decisions: none recorded yet; entries land with the code, and the design's standing rules are listed"
tags: [standing-residents, resident-orchestrator]
related_features: [resident-orchestrator, standing-drain, operator-attention, resident-consensus]
related_artifacts: [ORB-32037]
---

# Standing Residents — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

No entry is recorded yet: an entry lands in the change that builds what it describes. The design is approved and its decisions are settled ([1_overview.md §4](./1_overview.md#4-decisions)). Two rules in [2_design.md](./2_design.md) are standing rules, and each becomes an entry here when it is built:

- **The wake belongs with the cursor.** A signal Orbit computes wakes a resident through the due check, which compares against the resident's own checkpoint. An outside process may call `wake`, and never keeps the record of what a resident has seen ([2_design.md §9](./2_design.md#9-other-homes-for-the-trigger)).
- **A keeper applies rights and never chooses them.** Anything that opens a mandate without a person takes its rights from a key only the human can widen ([2_design.md §4](./2_design.md#4-default-rights)).

## Task References

- [ORB-32037] — wrote this design

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

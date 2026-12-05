---
title: Process Inventory — Decisions
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-05
last_validated: 2026-12-05
status: Draft
feature: process-inventory
doc_role: decisions
type: design
summary: "Decision log for the process inventory; it holds no entry while the feature is a proposal with open decisions"
tags: [process-inventory]
paths: ["crates/orbit-common/src/fs/generation/registry.rs", "crates/orbit-common/src/process/identity.rs"]
related_features: [process-inventory]
related_artifacts: [ORB-32340]
---

# Process Inventory — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

No decision is recorded yet. The feature is a proposal [ORB-32340], and the choices it
raises are still the operator's: they are listed as open in
[1_overview.md §4](./1_overview.md#4-open-decisions-for-the-operator). One of them is
expected to earn an entry here once it is settled and built: that an inventory row is a
claim that readers verify and that nothing grants, routes or signals from
([2_design.md §8](./2_design.md#8-rules)).

## Task References

- [ORB-32340] — the advisor record in which the operator asked for this proposal

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
title: Standing Residents — Decisions
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-05
status: Accepted
feature: standing-residents
doc_role: decisions
type: design
summary: "Decisions covering keeper wake ownership, default rights and split-read renderer coverage"
tags: [standing-residents, resident-orchestrator]
related_features: [resident-orchestrator, standing-drain, operator-attention, resident-consensus]
related_artifacts: [ORB-32037]
---

# Standing Residents — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

The design is approved and its decisions are settled ([1_overview.md §4](./1_overview.md#4-decisions)). Two rules in [2_design.md](./2_design.md) are standing rules, and each becomes an entry here when it is built:

- **The wake belongs with the cursor.** A signal Orbit computes wakes a resident through the due check, which compares against the resident's own checkpoint. An outside process may call `wake`, and never keeps the record of what a resident has seen ([2_design.md §9](./2_design.md#9-other-homes-for-the-trigger)).
- **A keeper applies rights and never chooses them.** Anything that opens a mandate without a person takes its rights from a key only the human can widen ([2_design.md §4](./2_design.md#4-default-rights)).

## One renderer regression for a split resident-list read

**Recorded:** 2026-12-05 · [ORB-32537]

**Code anchors:** `crates/orbit-cli/src/command/resident/tests/list.rs::filled_seat_without_a_mandate_row_renders_once_with_its_task`; `crates/orbit-cli/tests/task/resident_list_cli.rs::resident_list_text_keeps_a_filled_mandate_row_plain`

**Context:** Resident list reads mandate metadata and seat status separately, so a keeper opening can finish between the reads. The public CLI fixture cannot deterministically produce the resulting payload without adding a production test seam. The workspace test guide generally admits regressions at public boundaries; STD-04@2 §R23 permits a focused unit test for an interleaving that needs a seam.

**Decision:** Keep one private renderer regression for the unmatched filled-seat payload. The existing public CLI test covers the matching-mandate row and its single-row output. This exception covers this split-read case only.

**Consequences:** The regression verifies row composition for the split-read payload while relying on the renderer's private data shape. **Cost:** A renderer refactor may require updating this implementation-level fixture even when the public contract stays the same.

## Task References

- [ORB-32537] — records the one-test exception for the split resident-list read

- [ORB-32037] — wrote this design

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
title: Corpus Issue Recency — Decisions
owner: codex
created_date: 2026-11-29
updated_date: 2026-11-29
last_validated: 2026-11-29
status: Draft
feature: corpus-issue-recency
doc_role: decisions
type: design
summary: Carry recency through schema-1 row order so older dispatch readers can load the same index.
tags: [corpus-issue-recency]
related_features: [workspace-agent-corpus]
---

# Corpus Issue Recency — Decisions

This record explains the compatibility choice proposed in
[2_design.md §2](./2_design.md#2-generated-order-and-mixed-version-dispatch).

## Recency in schema-1 row order

**Recorded:** 2026-11 · [ORB-30470]

**Code anchors:** `scripts/agent-corpus.py::generate_index`,
`crates/orbit-core/src/app/agent/corpus_outbox.rs::read_agent_corpus_at`

### Context

The existing schema marker and strict row decoder make a row-level
`last_seen` field a dispatch compatibility change. Even an optional field
on the updated reader would be unknown to an older reader. A new schema
marker alone also fails the old reader's schema check.

### Decision

Keep schema-1 row JSON intact. Emit machine rows in dispatch priority order
and use a separate index comment to tell the updated reader to preserve
that order. The separate marker lets a reader distinguish a ranked index
from an older path-ordered index at a historical revision. An alternative
would be to publish dated rows in a second, separately marked stream while
retaining the original stream for older readers. That would give new readers
the dates but carry duplicate rows, spend more of the 1 MiB index budget
and require the generator to keep both representations consistent.

### Consequences

- The updated corpus needs no coordinated upgrade to remain readable.
- Cost: The index carries relative priority without the date behind it.
  Explaining a rank requires consulting the issue records at the pinned
  revision. Older readers with numbered sorting can still omit a recent
  recurrence until the dispatch host or claim owner is upgraded.

## Task References

- [ORB-30470] — designs last-occurrence ranking and mixed-version dispatch.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

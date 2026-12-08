---
title: Task Pilot — Decisions
owner: orbit
created_date: 2026-11-28
updated_date: 2026-12-07
status: Draft
feature: task-pilot
doc_role: decisions
type: design
summary: "Decisions: a pilot fix lands in code or a fixture before instruction prose"
tags: [task-pilot]
---

# Task Pilot — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

## A pilot fix lands in code or a fixture before prose

**Recorded:** 2026-12 · [ORB-33786]

### Context

Every pilot misjudgment was fixed by adding its case to the activity instruction. In 141 commits
the instruction grew from 125 lines to 1,567, and a rewrite that cut 108 lines was followed by
943 net new ones in six weeks. The pilot runs on the cheapest crews, and no measurement said
which sentences still changed a verdict
([specs/instruction-core.md](./specs/instruction-core.md#why-this-exists)).

The alternative was to keep fixing in prose and shorten the text from time to time. That is
cheaper per fix and was tried once; the text regrew, because a periodic rewrite cannot show that
a removed sentence was safe to remove.

### Decision

A fix for a pilot misjudgment goes to the first of these that can hold it: a check in apply or a
candidate prepare derives, when a machine can see the case; a lane-table row or a conditional
section, when it is a fact or a rule for one mode; a fixture case, always; a line of core prose
only when the fixture fails without it. The always-loaded instruction has a byte budget that CI
enforces, so prose added is prose removed. This binds people and automation alike, including the
briefs that file pilot fixes.

### Consequences

- A fix that could be one sentence becomes a code change or a fixture, and is reviewed as one.
- The origin-case fixture suite is the only evidence that a rule works; a rule with no fixture
  has no standing to stay.
- Cost: a pilot fix takes longer to land, and a case no machine can see and no fixture reproduces
  has no cheap home; it waits for a budgeted line of prose and may stay unfixed meanwhile.

## Task References

- [ORB-33786] — design: reduce the pilot instruction to its core.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

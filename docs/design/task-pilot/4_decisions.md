---
title: Task Pilot — Decisions
owner: orbit
created_date: 2026-11-28
updated_date: 2026-12-07
status: Draft
feature: task-pilot
doc_role: decisions
type: design
summary: "Decisions: a pilot fix lands in code or a fixture before instruction prose; a pilot rule stays only while a fixture needs it"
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

## A pilot rule stays only while a fixture needs it

**Recorded:** 2026-12 · [ORB-33786]

*Approved by the operator on 2026-12-07 with the
[instruction core spec](./specs/instruction-core.md#the-standing-loop).*

### Context

Rules entered the pilot instruction and none left, because nothing could show that a rule was
no longer needed. The pilot crews' models are replaced often, and a rule written for one
model's mistake stays in the prompt of a model that does not make it. Orbit's
[vision](../0-orbit/3_vision.md#1-the-outcome) says a rule that no longer changes a result is
removed. The alternatives were to remove by judgment at a periodic rewrite, which was tried and
regrew, or never to remove.

### Decision

Every prose rule in the pilot instruction has a fixture that names it. When a pilot crew is
added or its model changes, each rule's case is run on every crew without the rule, and a rule
whose case passes without it in all three runs on every crew is removed. Its fixture
stays. A rule comes back only by the order of a fix. A later instruction that adopts fixtures
takes the same rule.

### Consequences

- The instruction shrinks when models improve, and each line of it has a case and a crew that
  still needs it.
- A removed rule is still guarded: the suite fails if a later model needs it again.
- Cost: suite spend at every model change; and a rule that guards a rare case can pass by
  chance, be removed, and let the case through until the suite next runs on the crew that
  needs it.

## Origin fixtures use a standalone pilot job

**Recorded:** 2026-12

### Context

The instruction-core design needs a repeatable assessment of the same origin cases under each
pilot crew. The eval-harness feature is still designing and focuses on implementation replay.

### Decision

Use a one-step job in `scripts/pilot-fixtures/` that invokes the shipped read-only pilot activity.
Give each case its own Git tree and task store. Compare the raw assessment against field
assertions before apply can change the verdict. Run the live matrix on the operator host and
register the offline fixture and scoring checks with the CI guards.

### Consequences

- Each run records its instruction digest, crew-specific results and prompt measurements on the
  task that prompted the run.
- Cost: a standalone runner owns fixture setup and measurement. The operator host pays for three
  pilots per case and crew for each instruction.

## Task References

- [ORB-33786] — design: reduce the pilot instruction to its core.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

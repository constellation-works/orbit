---
title: Orbit — Decisions
owner: claude
created_date: 2026-12-06
updated_date: 2026-12-06
last_validated: 2026-12-06
status: Draft
feature: 0-orbit
doc_role: decisions
type: design
summary: "Standing rules for the project design itself: it links to the doc that owns a fact instead of restating it, and its vision is a compass that a departing decision must name."
tags: [orbit, project-design]
related_artifacts: [ORB-33383]
---

# Orbit — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule. Decisions about one mechanism belong in that feature's own `4_decisions.md`; this file holds only what governs the project as a whole.

## The project design links to the owner of a fact and does not restate it

**Recorded:** 2026-12 · [ORB-33383]

### Context

A doc about the whole project is tempted to explain every part. Orbit already has a home for each kind of fact: stances in `docs/principles/`, the code map in `docs/architecture/`, mechanisms in the feature designs, status on the generated feature board. A second copy of any of them goes stale without failing a check.

### Decision

When a fact has a home, the project design names it in a line and links there. It holds only what has no other home: how the parts fit, the order they began in, the direction, and the lessons. This applies to every later addition: before a section is added here, ask which doc already owns its content.

### Consequences

- The folder stays short, and a change to a principle or a mechanism is made in one place.
- Rejected: a self-contained architecture document for the project. It would read well on the day it was written and contradict the feature designs within a month.
- Cost: the project design cannot be read alone. A reader must follow links to learn any mechanism, and a moved or renamed target breaks the map.

## The vision is a compass, and a decision that departs from it says so

**Recorded:** 2026-12 · [ORB-33383]

### Context

Many of Orbit's features are built before their final shape is known. A design can change freely while it still serves the same outcome, but without a stated outcome nobody can tell a change of shape from a change of direction. The vision template leads with open questions, which describe the uncertainty and not the direction.

### Decision

`3_vision.md` in this folder states the outcome Orbit is building towards: what it is, who it is for, what it is not, what done looks like and the smallest version that proves it, with open questions after. It is required here, where a feature's vision is optional. A decision in any feature that moves away from that outcome names the departure in its own entry, and either changes the vision in the same pull request or says why the departure is local. The owner approves every change to the vision.

### Consequences

- A reviewer can ask of any design whether it moves towards the outcome, and point at the line it serves.
- Rejected: keeping the vision as a list of open questions and prior work. It records what is unknown and gives no test for a design.
- Cost: a wrong compass is worse than none, so the vision has to be kept true, and each change to it waits on the owner.

## Task References

- [ORB-33383] — wrote the project design.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

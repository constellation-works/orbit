---
type: context
summary: "The parts that shape work on Orbit, each linked to the document that owns it."
reader: "a contributor who wants to know how work on Orbit is organized"
question: "what shapes work on Orbit, and where is each part documented?"
created_date: 2026-11-27
---

# How the repository is worked

Work on Orbit is shaped by five parts — tasks and delivery, standards, designs, agent rules and companion tools — each linked below to the document that owns it. This page holds no procedure.

## Tasks and delivery

Every change starts as a [task](https://orbit-cli.com/concepts/tasks/), and the task ID appears in the commit. What Orbit is for, and what it is not, is in [positioning](../principles/01-positioning.md).

Delivery follows four stances in [`docs/principles/`](../principles/CONVENTIONS.md):

| Stance | Rule |
|---|---|
| [Operator admission](../principles/05-operator-admission.md) | Agents propose work, and the operator admits it. |
| [Pilot before promote](../principles/06-pilot-before-promote.md) | A task is checked against the current code before it enters the backlog. |
| [Declared footprints](../principles/04-declared-footprints.md) | Tasks run in parallel when their declared files do not overlap; an overlap is an ordinary admission wait. |
| [Optimistic merging](../principles/03-optimistic-merging.md) | Changes merge on required checks rather than serial approval. |

A named operator ship (`orbit run ship <task-id>`, which delivers the task you name) can override a local context-lock wait from overlapping declared files. It does not bypass the separate live execution-claim guard.

## Standards

A set of shared engineering standards is vendored read-only under `docs/standards/` and is normative. A deviation is a recorded decision that cites the rule and its version.

Copies are updated by a sync, never by hand. The [standards index](../standards/README.md) lists them and how integrity is checked. The managed block in [`AGENTS.md`](../../AGENTS.md) names the standards and versions this repository adopts.

## Designs

Each feature has one folder under `docs/design/` scaffolded with an overview, a design and a decisions document. Its delivery stage is separate from the document's approval status, and a generated board shows where each feature stands.

[The design conventions](../design/CONVENTIONS.md) set the folder shape and the admission test for a decision entry. [The feature board](../design/FEATURES.md) shows the current stage of each feature.

## Agent rules and records

The rule files in [`docs/agents/`](../agents/code-rules.md) and the decision corpus under [`docs/agents/corpus/`](../agents/corpus/INDEX.md) are guidance that agents follow. [Records](../agents/records/README.md) are dated evidence from past work and describe no current behaviour.

## Companion tools

Orbit is developed with two companion tools, each in its own public repository:

- [`constellation-works/formation`](https://github.com/constellation-works/formation) staffs and coordinates agent sessions.
- [`constellation-works/scribe`](https://github.com/constellation-works/scribe) records preferences and session history so a session can resume.

A private workspace repository holds knowledge that spans repositories and the coordinating sessions' own task records. Each tool documents its own procedures in its own repository, because those procedures change faster than Orbit does.

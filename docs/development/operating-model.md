---
type: context
summary: "The parts that shape work on Orbit, each linked to the document that owns it."
created_date: 2026-11-27
updated_date: 2026-12-09
---

# How the repository is worked

This page names the parts that shape work on Orbit and links each to the document that owns it. It holds no procedure.

## Tasks and delivery

Every change starts as a [task](https://orbit-cli.com/concepts/tasks/), and the task id appears in the commit. Delivery follows the stances in [`docs/principles/`](../principles/CONVENTIONS.md): agents propose and the operator admits ([operator admission](../principles/05-operator-admission.md)), a task is checked against the current code before it enters the backlog ([pilot before promote](../principles/06-pilot-before-promote.md)), tasks run in parallel when their declared files do not overlap; an overlap is an ordinary admission wait that a named operator ship (`orbit run ship <task-id>`) can override for a local context lock without bypassing the separate live execution-claim guard ([declared footprints](../principles/04-declared-footprints.md)), and changes merge on required checks rather than serial approval ([optimistic merging](../principles/03-optimistic-merging.md)). What Orbit is for, and what it is not, is in [positioning](../principles/01-positioning.md).

## Standards

A set of shared engineering standards is vendored read-only under `docs/standards/` and is normative. A deviation is a recorded decision that cites the rule and its version. Copies are updated by a sync, never by hand. The [standards index](../standards/README.md) lists them and how integrity is checked, and the managed block in [`AGENTS.md`](../../AGENTS.md) names the standards and versions this repository adopts.

## Designs

Each feature has one folder under `docs/design/` scaffolded with an overview, a design and a decisions document, a delivery stage that is separate from the document's approval status, and a generated board of where each feature stands. [The design conventions](../design/CONVENTIONS.md) set the folder shape and the admission test for a decision entry, and [the feature board](../design/FEATURES.md) shows the current stage of each feature.

## Agent rules and records

The rule files in [`docs/agents/`](../agents/code-rules.md) and the decision corpus under [`docs/agents/corpus/`](../agents/corpus/INDEX.md) are guidance that agents follow. [Records](../agents/records/README.md) are dated evidence from past work and describe no current behaviour.

## Companion tools

Orbit is developed with two companion tools, each in its own public repository. [`constellation-works/formation`](https://github.com/constellation-works/formation) staffs and coordinates agent sessions. [`constellation-works/scribe`](https://github.com/constellation-works/scribe) records preferences and session history so a session can resume. A private workspace repository holds knowledge that spans repositories and the coordinating sessions' own task records. How each tool is used is documented in its own repository, because those procedures change faster than Orbit does.

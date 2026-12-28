---
title: Crew Memory — Overview
id: DS-60
owner: claude
created_date: 2026-11-08
updated_date: 2026-12-23
last_validated: 2026-11-10
status: Deprecated
feature: crew-memory
doc_role: overview
type: design
summary: "Retired crew-memory runtime, experiment results and historical storage compatibility."
tags: [crew-memory, experiments, agent-scorecards]
paths: ["crates/orbit-core/src/app/crew_memory/**", "crates/orbit-core/src/app/experiment/**", "crates/orbit-engine/src/activity_job/cli_runner/**"]
related_features: [agent-scorecards, experiments, auto-tasks, project-learnings]
related_artifacts: [ORB-23105, ORB-23113, ORB-23114, ORB-23115, ORB-23116, ORB-10736, ORB-26494, ORB-26501]
---

# Crew Memory — Overview

Orbit retired crew memory after the live experiment concluded with no winner. The following sections describe its former design. [Retirement decision](./4_decisions.md#retire-the-crew-memory-runtime)

## 1. Motivation

The [agent scorecards](../../agent-scorecards/2_design.md) measure every role every week, and the weekly crew-rankings note publishes the result. The M2 overlay provides a gated path for memory to reach an agent, but its value is not established and it remains off by default. Outside an enabled live arm, the same kinds of shortfall recur from week to week, and a model starts each task knowing nothing of its last hundred. The existing manual fix is for an orchestrator to notice a pattern and edit a tag instruction, a skill or a repository guide; that applies to every model alike and provides no measurement of whether it helped.

Orbit has tried durable learnings before. The native project-learning subsystem was retired by [ORB-10736] because automatic delivery of scoped learnings "did not justify" its store, lifecycle, surfaces and curation machinery. Crew memory differs in three ways, each recorded in [4_decisions.md](./4_decisions.md):

- It has to prove its value in a randomised experiment before it is adopted.
- It is written from scorecard evidence by the model it serves, not curated by hand.
- It reuses the experiment overlay and admission-receipt seams instead of adding its own search corpus, dashboard or hooks.

## 2. Core Concepts

- **Memory key.** The model a space belongs to, as the scorecards report it (`row model`). Crews of one model share a space: `opus` and `opus@medium` read and write the same memory. This matches how the weekly ranking pools crews by model.
- **Memory space.** A model's memory: up to 8 Markdown files, together at most 6 KiB. The model decides what the files hold and how they are organised. Orbit enforces only the caps, the provenance rule and the content lint.
- **Global memory.** One space shared by every model in the workspace, at most 3 KiB. Before the proposal-review surface was removed, operators could list proposals with evidence and display-only similarity, accept (optionally editing the whole global text) or reject with a reason. The v87 schema retains proposal rows, but current code no longer reads or expires them; retained open rows remain open regardless of age.
- **Revision.** Every write replaces a space's files whole and appends an immutable revision, which records the files' content digest, the evidence task ids the write cited, the run that wrote it and the time.
- **Dreaming run (M3).** A weekly auto-task per memory key, run by a crew of that model. It receives a frozen, score-blind **evidence pack** and writes its own space, plus at most two promotion proposals.
- **Promotion proposal (M4).** A dreaming run's request to add a note to the global memory, with supporting evidence and the proposing model. In the former review implementation, the read-only dashboard displayed proposals past four weeks as expired without changing their stored status; a CLI list, accept or reject operation lazily withdrew those open proposals. The review code was removed, so this age-based expiry no longer runs.
- **Memory overlay (built in M2).** An experiment overlay surface. In arms that enable it, the owner resolves the drawn crew's space plus the global memory at admission. It renders them as a framed data block and captures the block, with its digest, in the admission receipt. A live arm delivers the block; a shadow arm records what it would have delivered.

## 3. At a Glance

The live experiment ended with no winner. The original v87 migration preserves `crew_memory_revisions`, `crew_memory_proposals` and `crew_memory_events`. Historical experiment records remain readable. The [design](./2_design.md) records the former implementation, and the [decisions](./4_decisions.md) record its disposition.

## Task References

- [ORB-23105] — designs crew memory (this folder)
- [ORB-23113] — builds slice M1: store, write rules, operator CLI
- [ORB-23114] — builds slice M2: memory overlay, capture, envelope delivery and readout strata
- [ORB-23115] — builds slice M3: dreaming, evidence packs and scoped agent tools
- [ORB-23116] — builds slice M4: global proposal review and expiry
- [ORB-23117] — starts the M5 memory-on vs memory-off experiment in shadow mode
- [ORB-23110] — the ws_orbit on-call orchestration that carries the M5 live and conclusion handoff
- [ORB-10736] — retired the native project-learning subsystem
- [ORB-25838] — proposes outcome-checked consolidation after the live readout
- [ORB-26494] — analyses the 2026-11-21 live readout and concludes exp-5342a4d6 with no winner
- [ORB-26501] — removes the external surface and keeps the machinery dormant
- [ORB-27813] — retires the `crew_memory_dream` routine from the shipped default routines

M5 ran and concluded the memory-on vs memory-off experiment: shadow started by [ORB-23117]; the live run's 2026-11-21 readout found no difference, and the owner concluded it with no winner. From that readout until runtime retirement on 2026-12-06, the machinery remained dormant but available for variant experiments. Retirement removed that activation path, so the current runtime cannot reactivate variant memory experiments. The recorded no-difference outcome and historical storage compatibility remain unchanged.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

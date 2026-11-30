---
title: Crew Memory — Overview
owner: claude
created_date: 2026-11-08
updated_date: 2026-11-30
last_validated: 2026-11-10
status: Accepted
stage: parked
next: "Parked after exp-5342a4d6's no-difference readout (2026-11-21); on pickup, run a variant experiment on the dormant machinery, such as the consolidation redesign in specs/consolidation.md"
feature: crew-memory
doc_role: overview
type: design
summary: "Parked: the memory-on vs memory-off experiment found no difference (2026-11-21), so the operator surface was removed and the storage, delivery and dreaming machinery kept dormant, switched on only by an experiment with a memory arm."
tags: [crew-memory, experiments, agent-scorecards]
paths: ["crates/orbit-core/src/app/crew_memory/**", "crates/orbit-core/src/app/experiment/**", "crates/orbit-engine/src/activity_job/cli_runner/**"]
related_features: [agent-scorecards, experiments, auto-tasks, project-learnings]
related_artifacts: [ORB-23105, ORB-23113, ORB-23114, ORB-23115, ORB-23116, ORB-10736, ORB-26494, ORB-26501]
---

# Crew Memory — Overview

The retained crew-memory machinery is dormant. It stores per-model **memory spaces** and one shared global memory in the owner store. It has no operator-facing surface or independent switch: writing, delivery, capture and dreaming run only while a running experiment has a `memory` arm. M1 added the store and write rules; M2 added the experiment overlay, which captures memory and delivers it in the agent envelope for live arms while shadow arms capture what they would have delivered for readout. M3 added the weekly, score-blind **dreaming run** and its run-bound tool admission; M4 added global-note proposals and their four-week expiry. The memory-on versus memory-off [experiment](../experiments/1_overview.md) ended on 2026-11-21 with no difference, so the feature is **parked**: its operator CLI, config key, dashboard tab and proposal-review surface were removed, while the run-bound operations remain for dreaming and memory-arm runs ([decision](./4_decisions.md#keep-the-machinery-dormant-after-the-no-difference-readout)).

## 1. Motivation

The [agent scorecards](../agent-scorecards/2_design.md) measure every role every week, and the weekly crew-rankings note publishes the result. The M2 overlay provides a gated path for memory to reach an agent, but its value is not established and it remains off by default. Outside an enabled live arm, the same kinds of shortfall recur from week to week, and a model starts each task knowing nothing of its last hundred. The existing manual fix is for an orchestrator to notice a pattern and edit a tag instruction, a skill or a repository guide; that applies to every model alike and provides no measurement of whether it helped.

Orbit has tried durable learnings before. The native project-learning subsystem was retired by [ORB-10736] because automatic delivery of scoped learnings "did not justify" its store, lifecycle, surfaces and curation machinery. Crew memory differs in three ways, each recorded in [4_decisions.md](./4_decisions.md):

- It has to prove its value in a randomised experiment before it is adopted.
- It is written from scorecard evidence by the model it serves, not curated by hand.
- It reuses the experiment overlay and admission-receipt seams instead of adding its own search corpus, dashboard or hooks.

## 2. Core Concepts

- **Memory key.** The model a space belongs to, as the scorecards report it (`row model`). Crews of one model share a space: `opus` and `opus@medium` read and write the same memory. This matches how the weekly ranking pools crews by model.
- **Memory space.** A model's memory: up to 8 Markdown files, together at most 6 KiB. The model decides what the files hold and how they are organised. Orbit enforces only the caps, the provenance rule and the content lint.
- **Global memory.** One space shared by every model in the workspace, at most 3 KiB. Before the proposal-review surface was removed, operators could list proposals with evidence and display-only similarity, accept (optionally editing the whole global text) or reject with a reason. The retained store keeps proposals, and open ones expire after four weeks.
- **Revision.** Every write replaces a space's files whole and appends an immutable revision, which records the files' content digest, the evidence task ids the write cited, the run that wrote it and the time.
- **Dreaming run (M3).** A weekly auto-task per memory key, run by a crew of that model. It receives a frozen, score-blind **evidence pack** and writes its own space, plus at most two promotion proposals.
- **Promotion proposal (M4).** A dreaming run's request to add a note to the global memory, with supporting evidence and the proposing model. Before the proposal-review surface was removed, operators could accept or reject it; the retained proposal records still expire after four weeks.
- **Memory overlay (built in M2).** An experiment overlay surface. In arms that enable it, the owner resolves the drawn crew's space plus the global memory at admission. It renders them as a framed data block and captures the block, with its digest, in the admission receipt. A live arm delivers the block; a shadow arm records what it would have delivered.

## 3. At a Glance

Slices M1–M4 were built and M5 concluded with no difference. M1 provided the store, write rules and operator CLI; M2 the memory overlay, capture and envelope delivery; M3 dreaming; M4 global proposal review and expiry. Since 2026-11-21 the operator CLI, config key, dashboard view, web routes, proposal review and listed or grantable tools are removed. What remains runs only while a running experiment has a memory arm: only a live memory arm delivers notes to an agent, and shadow arms capture the would-be delivery for readout.

| Concern | Source or design | Task |
|---------|------|------|
| Spaces, revisions, proposals (owner store) | `crates/orbit-store/src/driver/sqlite/host/schema/crew_memory_revisions.rs`, `crates/orbit-store/src/repository/crew_memory.rs` | [ORB-23113] |
| Write validation: caps, provenance, lint | `crates/orbit-core/src/app/crew_memory/validate.rs` | [ORB-23113] |
| Memory key and the one write path | `crates/orbit-core/src/app/crew_memory/key.rs`, `space.rs` | [ORB-23113] |
| Memory overlay, receipt capture and dispatch resolution | `crates/orbit-core/src/app/experiment/definition.rs`, `crates/orbit-core/src/app/experiment/capture.rs`, `crates/orbit-core/src/app/experiment/overlay.rs`, `crates/orbit-core/src/app/crew_memory/delivery.rs`, `crates/orbit-engine/src/activity_job/cli_runner/envelope.rs` | [ORB-23114] |
| Evidence pack from the scorecards | `crates/orbit-core/src/app/agent/memory_evidence.rs` | [ORB-23115] |
| Weekly dreaming routine (no longer a shipped default routine; the job and action remain) | `crates/orbit-core/src/app/crew_memory/dream.rs` | [ORB-23115], [ORB-27813] |
| Run-bound agent tools (`orbit.memory.show`, `write`, `propose`; unlisted and ungrantable) | `crates/orbit-common/src/governance/memory.rs`, `crates/orbit-core/src/app/crew_memory/agent.rs` | [ORB-23115] |
| Proposal read (review surface removed; open proposals lapse after four weeks) | `crates/orbit-core/src/app/crew_memory/proposal.rs` | [ORB-23116] |
| The one switch: a running experiment with a memory arm | `crates/orbit-core/src/app/experiment/memory_arm.rs` | [ORB-26501] |
| Memory-on vs memory-off experiment: shadow from 2026-11-08 (exp-57f1ef67); live from 2026-11-10 (exp-5342a4d6), readout 2026-11-21 "no difference"; concluded with no winner (M5); the on-call [ORB-23110] carried the live and conclusion handoff | `docs/design/crew-memory/2_design.md` §7 | [ORB-23117] |
| Proposed, not built: one consolidator model, trigger-and-action notes and a per-note ledger | [specs/consolidation.md](./specs/consolidation.md) | [ORB-25838] |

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

M5 ran and concluded the memory-on vs memory-off experiment: shadow started by [ORB-23117]; the live run's 2026-11-21 readout found no difference, and Daniel concluded it with no winner. Memory is not adopted; the machinery stays dormant for variant experiments.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

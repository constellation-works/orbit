---
title: Orbit — Overview
id: DS-00
owner: claude
created_date: 2026-12-06
updated_date: 2026-12-18
last_validated: 2026-12-07
status: Draft
stage: building
next: "Owner reviews the vision; ids for the feature designs follow the STD-06 amendment."
feature: 0-orbit
doc_role: overview
type: design
summary: "The design for Orbit as a whole: what it is, the loop every feature serves, a map of every feature design by the question it answers, and where the project is heading."
tags: [orbit, project-design]
related_artifacts: [ORB-33383]
---

# Orbit — Overview

Orbit is a local-first runtime that turns coding-agent sessions into delivered, reviewed and traceable changes. One operator hands work to many agents; Orbit queues it, checks it against the code, runs it in isolated worktrees, reviews it, lands it, and keeps the record of each step. This folder is the design for Orbit as a whole. It says how the parts fit, where the project is heading and what building it has taught. It restates nothing that has a home elsewhere: the stances are in [`docs/principles/`](../../principles/01-positioning.md), the code map is in [`docs/architecture/`](../../architecture/README.md), each mechanism is in its own feature design, and live status is on the [feature board](../FEATURES.md).

## 1. Motivation

**Why Orbit exists.** Coding agents write fast enough that planning before edits, review, and a record of why a change was made become tempting to skip. Orbit makes those disciplines cheap for managed work, so an engineer does not have to trade them for throughput. [Positioning](../../principles/01-positioning.md) is the full statement: who Orbit is for, what it is not, and what it will not give up.

**Why this folder exists.** `docs/design/` holds one folder per feature and, until this one, none for the project. A reader could learn any mechanism in depth and still not know which question it answers, what it depends on, or which way the whole is moving. This folder sorts first so that it is read first.

## 2. Core Concepts

| Concept | Meaning |
|---|---|
| Operator | The person Orbit works for. Agents propose; the operator admits work and holds authority ([operator admission](../../principles/05-operator-admission.md)). |
| Task | The durable record of one piece of work: what was asked, the plan, the execution trace, the review and the outcome. Every workflow commit carries its id. |
| Footprint | The files a task declares it will touch. Parallel work is kept on non-overlapping footprints ([declared footprints](../../principles/04-declared-footprints.md)). |
| Crew | A named provider, model and effort that fills a role: implementer, reviewer or task pilot. |
| Pilot | The check of a proposed task against the current code before it may enter the backlog ([pilot before promote](../../principles/06-pilot-before-promote.md)). |
| Run | One execution of a job for a task: plan, execute and review, in a sandboxed worktree of its own. |
| Drain | Bounded automatic dispatch of ready backlog tasks, on one host or pulled by followers from an owner. |
| Owner and follower | The owner host holds the authoritative store and lands changes. A follower pulls work, builds and validates it, and never merges. |
| Resident | A coordination-only agent session with a mandate, run as bounded, checkpointed cycles. It supervises; it does not implement. |
| Friction | A recorded obstacle met during work, kept so that it is fixed once instead of worked around many times. |

## 3. At a Glance

Every feature design, once, under the question it answers. The grouping is a reading aid, not a boundary in the code: [`2_design.md`](./2_design.md) says how the areas depend on each other and in what order they began.

| Area | The question it answers | Feature designs |
|------|-------------------------|-----------------|
| The record | What was asked, what happened, and can it be found again? | [`auditability`](../auditability/1_overview.md), [`task-artifacts`](../task-artifacts/1_overview.md), [`orbit-search`](../orbit-search/1_overview.md), [`friction`](../friction/1_overview.md), [`task-publication`](../task-publication/1_overview.md), [`task-migration`](../task-migration/1_overview.md), [`task-store-sqlite`](../task-store-sqlite/1_overview.md), [`state-compatibility`](../state-compatibility/1_overview.md) |
| Admission | May this work start, and is the brief true of the code? | [`task-pilot`](../task-pilot/1_overview.md), [`pilot-notes`](../pilot-notes/1_overview.md), [`task-risk`](../_archived/task-risk/1_overview.md), [`symbol-risk-index`](../_archived/symbol-risk-index/1_overview.md), [`context-index`](../_archived/context-index/1_overview.md), [`granted-tools`](../granted-tools/1_overview.md), [`scheduled-tasks`](../scheduled-tasks/1_overview.md), [`human-decision-channel`](../human-decision-channel/1_overview.md) |
| Execution | How does one agent run safely beside the others? | [`activity-job`](../activity-job/1_overview.md), [`policy-sandbox`](../policy-sandbox/1_overview.md), [`agent-families`](../agent-families/1_overview.md), [`executors`](../executors/1_overview.md), [`crew-credentials`](../crew-credentials/1_overview.md), [`process-supervision`](../process-supervision/1_overview.md), [`script-steps`](../script-steps/1_overview.md), [`mid-run-steering`](../mid-run-steering/1_overview.md), [`auto-concurrency`](../auto-concurrency/1_overview.md), [`usage-pressure`](../usage-pressure/1_overview.md), [`conflict-budget`](../_archived/conflict-budget/1_overview.md), [`performance-admission`](../_archived/performance-admission/1_overview.md) |
| Delivery | How does a finished change get reviewed and landed? | [`review-gate`](../review-gate/1_overview.md), [`cloud-dispatch`](../_archived/cloud-dispatch/1_overview.md), [`github-app-auth`](../github-app-auth/1_overview.md) |
| Unattended operation | What keeps work moving when nobody is watching, and what calls the operator back? | [`routines`](../routines/1_overview.md), [`auto-tasks`](../auto-tasks/1_overview.md), [`automation-triggers`](../automation-triggers/1_overview.md), [`condition-triggers`](../condition-triggers/1_overview.md), [`standing-drain`](../standing-drain/1_overview.md), [`resident-orchestrator`](../resident-orchestrator/1_overview.md), [`standing-residents`](../standing-residents/1_overview.md), [`resident-consensus`](../_archived/resident-consensus/1_overview.md), [`operator-attention`](../operator-attention/1_overview.md), [`operator-act`](../operator-act/1_overview.md), [`signal-acknowledgement`](../_archived/signal-acknowledgement/1_overview.md), [`fleet-notices`](../fleet-notices/1_overview.md), [`host-job-identity`](../_archived/host-job-identity/1_overview.md) |
| Many hosts | How do several machines share one store without two of them deciding? | [`host-registry`](../host-registry/1_overview.md), [`remote-access`](../remote-access/1_overview.md), [`mcp-bridge`](../mcp-bridge/1_overview.md), [`federated-mcp`](../federated-mcp/1_overview.md), [`distributed-drain`](../distributed-drain/1_overview.md), [`owner-failover`](../_archived/owner-failover/1_overview.md), [`host-onboarding`](../host-onboarding/1_overview.md), [`process-inventory`](../process-inventory/1_overview.md) |
| Surfaces | How do a person and an agent reach the same operation? | [`user-interface`](../user-interface/1_overview.md), [`terminal-interface`](../terminal-interface/1_overview.md), [`mcp-session-context`](../mcp-session-context/1_overview.md), [`operations-as-data`](../operations-as-data/1_overview.md), [`claude-code-mod`](../claude-code-mod/1_overview.md), [`orbit-hook`](../_archived/orbit-hook/1_overview.md), [`operator-command-form`](../_archived/operator-command-form/1_overview.md) |
| Extension | What can be added without changing the core? | [`plugins`](../plugins/1_overview.md), [`plugin-pages`](../plugin-pages/1_overview.md), [`distributions`](../distributions/1_overview.md), [`eval-harness`](../_archived/eval-harness/1_overview.md) |
| Measurement | Which crew should do this, and did a change to Orbit help? | [`agent-scorecards`](../agent-scorecards/1_overview.md), [`model-ranking`](../model-ranking/1_overview.md), [`experiments`](../experiments/1_overview.md), [`backlog-forecast`](../backlog-forecast/1_overview.md) |
| Structure | Where does code and prose live in this repository? | [`orbit-core`](../orbit-core/1_overview.md), [`architecture-restructure`](../architecture-restructure/1_overview.md), [`doc-layout`](../doc-layout/1_overview.md) |

| Concern | Where it lives |
|---|---|
| The loop and how the areas depend on each other | [`2_design.md`](./2_design.md) |
| The outcome Orbit is building towards | [`3_vision.md`](./3_vision.md) |
| Standing rules for the project design itself | [`4_decisions.md`](./4_decisions.md) |
| What building Orbit taught | [`2_design.md` §5](./2_design.md#5-lessons) |
| Stances held across features | [`docs/principles/`](../../principles/01-positioning.md) |
| The code as it is today | [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/architecture/`](../../architecture/README.md) |

## Task References

- [ORB-33383] — wrote the project design.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

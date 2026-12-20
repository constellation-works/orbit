---
title: "Run execution boundaries — Overview"
type: design
owner: codex
created_date: 2026-12-20
updated_date: 2026-12-20
status: Draft
stage: building
next: "Finish P3.4 worktree ownership (ORB-39850), then P3.5–P7.3 under ORB-39838."
feature: run-execution
doc_role: overview
summary: "Find the owners of run admission, job execution and host effects."
tags: [run-execution]
---

# Run execution boundaries — Overview

A run can outlive the process that started it. When someone asks Orbit to resume, the application must still own the work, the engine must reuse the right steps, and every external effect must reach the right workspace. Today those responsibilities overlap in [the run app](../../../crates/orbit-core/src/app/run/mod.rs), [the engine](../../../crates/orbit-engine/src/lib.rs) and [the host adapter](../../../crates/orbit-core/src/adapter/engine_host/mod.rs).

| If you are changing… | Start here |
| --- | --- |
| Step order, activity dispatch, replay or retry | [Engine](2_design.md#engine-layout-and-interfaces) |
| Submission, authorization, ownership or observation | [Run application](2_design.md#run-application-layout-and-interfaces) |
| A host callback, binding or external effect | [Host adapter](2_design.md#host-adapter-layout-and-interfaces) |
| Where a run gets its dependencies | [Construction hierarchy](2_design.md#construction-hierarchy) and [port wiring](2_design.md#binding-the-target-run) |
| How a resumed step reads its PR | [Completion example](../vcs-domain/2_design.md#assembling-a-resumed-completion) |
| Whether to restart, continue or repair | [Resume routes](2_design.md#selecting-a-resume-route) and [which run changes](2_design.md#which-run-changes) |
| Which calls and effects are allowed | [Consumer capabilities](2_design.md#what-each-consumer-receives) and [direct dependencies](2_design.md#direct-dependencies) |
| How the three collaborate | [Composition](2_design.md#composition-and-dependency-direction) and [two recovery paths](2_design.md#completion-repair-and-final-recovery) |
| Git and forge access | [VCS dependency map](../vcs-domain/2_design.md#allowed-dependencies) |

Review the [proposed interfaces](2_design.md) and the [placement of existing responsibilities](2_design.md#placement-of-existing-responsibilities) (introduced in [ORB-39570]). Migration is underway under [ORB-39838]: P1–P3.3 have landed on `agent-main` and P3.4 is in progress. Compatibility changes, decision acceptance and any new gates still require separate approval.

## Migration Status

| Phase | Scope | Tasks | Status |
| --- | --- | --- | --- |
| P1 | PR observation baseline, reader injection, parity and go/no-go decision | [ORB-39840], [ORB-39841], [ORB-39842], [ORB-39843] | Done |
| P2 | Caller map, admitted execution port and run-bound host composition | [ORB-39844], [ORB-39845], [ORB-39846] | Done |
| P3.1–P3.3 | Operation IDs/attribution, Git read/write split and forge separation | [ORB-39847], [ORB-39848], [ORB-39849] | Done |
| P3.4 | Checkout and worktree integration ownership | [ORB-39850] | In progress |
| P3.5–P3.10 | Validation, candidate, review, landing, completion polling and VCS boundary check | [ORB-39851], [ORB-39852], [ORB-39853], [ORB-39854], [ORB-39855], [ORB-39856] | Proposed |
| P4 | Typed deterministic action dispatch and activity/sandbox isolation | [ORB-39857], [ORB-39858], [ORB-39859] | Proposed |
| P5 | Checkpoint seed/progress/recovery split, resume planner and job executor | [ORB-39862], [ORB-39863], [ORB-39864], [ORB-39865], [ORB-39866] | Proposed |
| P6 | Run catalog, initialization guard, unified launch, recovery and read-only observation | [ORB-39867], [ORB-39868], [ORB-39869], [ORB-39870], [ORB-39871], [ORB-39872] | Proposed |
| P7 | Retire broad host access, enforce boundaries and verify end-to-end recovery | [ORB-39873], [ORB-39874], [ORB-39875] | Proposed |

## Task References

- [ORB-39570] — introduced the run execution design.
- [ORB-39838] — tracks the epic migrating Orbit run execution and VCS.
- [ORB-39840] — baselined resumed PR observation (P1.1, done).
- [ORB-39841] — injected a reader for one PR status lookup (P1.2, done).
- [ORB-39842] — proved observation parity and read isolation (P1.3, done).
- [ORB-39843] — decided to expand beyond the PR observation slice (P1.4, done).
- [ORB-39844] — mapped supported callers and fallback paths (P2.1, done).
- [ORB-39845] — defined the admitted run execution port (P2.2, done).
- [ORB-39846] — bound one host per target invocation (P2.3, done).
- [ORB-39847] — isolated VCS operation IDs and attribution (P3.1, done).
- [ORB-39848] — split Git reads from Git writes (P3.2, done).
- [ORB-39849] — separated forge reads, publication and merge (P3.3, done).
- [ORB-39850] — moves checkout and worktree integration ownership (P3.4, in progress).
- [ORB-39851] — separates validation commands and evidence (P3.5, proposed).
- [ORB-39852] — unifies candidate identity, claims and repair (P3.6, proposed).
- [ORB-39853] — makes VCS review a pure decision (P3.7, proposed).
- [ORB-39854] — routes owner-only local and PR landing (P3.8, proposed).
- [ORB-39855] — moves completion polling into delivery (P3.9, proposed).
- [ORB-39856] — checks all eight VCS boundaries and routes (P3.10, proposed).
- [ORB-39857] — dispatches typed deterministic actions (P4.1, proposed).
- [ORB-39858] — isolates sandbox and activity invocation (P4.2, proposed).
- [ORB-39859] — wires activity dispatch into job steps (P4.3, proposed).
- [ORB-39862] — separates seed, progress and recovery state (P5.1, proposed).
- [ORB-39863] — plans four resume routes from a snapshot (P5.2, proposed).
- [ORB-39864] — separates job lifecycle and pipeline progress (P5.3, proposed).
- [ORB-39865] — settles recovery on the current attempt (P5.4, proposed).
- [ORB-39866] — assembles the job executor and resume entry (P5.5, proposed).
- [ORB-39867] — centralizes run catalog and admission checks (P6.1, proposed).
- [ORB-39868] — guards one-time target initialization (P6.2, proposed).
- [ORB-39869] — unifies launch and replacement worker entry (P6.3, proposed).
- [ORB-39870] — separates submission, replay and resume (P6.4, proposed).
- [ORB-39871] — constrains recovery and delivery handback (P6.5, proposed).
- [ORB-39872] — keeps run observation read-only (P6.6, proposed).
- [ORB-39873] — retires broad host access and old paths (P7.1, proposed).
- [ORB-39874] — enforces dependency and capability boundaries (P7.2, proposed).
- [ORB-39875] — verifies end-to-end recovery and delivery (P7.3, proposed).

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

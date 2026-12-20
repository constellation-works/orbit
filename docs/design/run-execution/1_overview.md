---
title: "Run execution boundaries — Overview"
type: design
owner: codex
created_date: 2026-12-20
updated_date: 2026-12-20
status: Draft
stage: designing
next: "Review resume routes, write ownership, host capabilities and direct dependencies."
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

Review the [proposed interfaces](2_design.md) and the [placement of existing responsibilities](2_design.md#placement-of-existing-responsibilities). This proposal leaves the code and stored records unchanged. Implementation, compatibility changes and any new gates require a separate decision.

## Task References

- ORB-39570 introduced the run execution design.

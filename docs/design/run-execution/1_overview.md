---
title: "Run execution boundaries — Overview"
id: DS-87
type: design
owner: codex
created_date: 2026-12-20
updated_date: 2026-12-23
status: Accepted
stage: shipped
next: "Stop a cancelled run's shell child that ignores SIGTERM (ORB-40292)."
feature: run-execution
doc_role: overview
summary: "Find the owners of run admission, job execution and host effects."
tags: [run-execution]
---

# Run execution boundaries — Overview

A run can outlive the process that started it. When someone asks Orbit to resume, the application must still own the work, the engine must reuse the right steps, and every external effect must reach the right workspace. [The run app](../../../crates/orbit-core/src/app/run/mod.rs), [the engine](../../../crates/orbit-engine/src/lib.rs) and [the host adapter](../../../crates/orbit-core/src/adapter/engine_host/mod.rs) share that work.

| If you are changing… | Start here |
| --- | --- |
| How a run starts, or how a replacement worker continues | [Binding the target run](2_design.md#binding-the-target-run) |
| Anything that writes run state | [How run state is written](2_design.md#how-run-state-is-written) and [which run changes](2_design.md#which-run-changes) |
| Whether to restart, continue or repair | [Resume routes](2_design.md#selecting-a-resume-route) |
| Final recovery | [Applying an in-run recovery](2_design.md#applying-an-in-run-recovery) |
| A host callback or external effect | [Host adapter](2_design.md#host-adapter-layout-and-interfaces) |
| Which calls and effects are allowed | [Consumer capabilities](2_design.md#what-each-consumer-receives) |
| Git, checks, PRs or landing | [VCS dependency table](../vcs-domain/2_design.md#allowed-dependencies) |

## Migration status

The owner approved the design with a reduced scope on 2026-12-21 ([ORB-39838]), and that scope is built. The approval did not authorize a release, a deployment or a new shared standard.

| Work | Tasks | Status |
| --- | --- | --- |
| PR observation baseline, reader injection and the decision to continue | [ORB-39840], [ORB-39841], [ORB-39842], [ORB-39843] | Done |
| Caller map, admitted execution port and run-bound host | [ORB-39844], [ORB-39845], [ORB-39846] | Done |
| Version control subjects | See the [VCS overview](../vcs-domain/1_overview.md#migration-status) | Done |
| Run state writes in one transaction | [ORB-39868] | Done |
| Recovery settled inside one guarded write | [ORB-39865] | Done |
| Read-only probe of what an unauthorized run can still do | [ORB-39858] | Done; its one finding, [ORB-40292], is open |
| Final check of what was built | [ORB-39875] | Done |
| Everything else in the first draft, including its folder layout | [What was dropped](2_design.md#what-was-dropped) | Dropped |

## Task References

- [ORB-39838] — tracked the migration and records the approved scope; done.
- [ORB-39840] — baselined resumed PR observation; done.
- [ORB-39841] — injected a reader for one PR status lookup; done.
- [ORB-39842] — proved observation parity and read isolation; done.
- [ORB-39843] — decided to expand beyond the PR observation slice; done.
- [ORB-39844] — mapped supported callers and fallback paths; done.
- [ORB-39845] — defined the admitted run execution port; done.
- [ORB-39846] — bound one host per target invocation; done.
- [ORB-39858] — probed what an unauthorized run can still do; done.
- [ORB-39865] — settled a recovery inside one guarded write; done.
- [ORB-39868] — wrote seeding, finishing and cleanup in single transactions; done.
- [ORB-39875] — verified what was built; done.
- [ORB-40292] — stops a cancelled run's shell child that ignores SIGTERM; open.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
title: Auto-concurrency — Overview
id: DS-30
owner: claude
created_date: 2026-10-11
updated_date: 2026-12-23
last_validated: 2026-12-03
status: Draft
stage: shipped
next: "Operator decides when admission moves from shadow to forecast mode"
feature: auto-concurrency
doc_role: overview
type: design
summary: Shipped predictive admission — Orbit records per-task CPU and memory samples, builds resource profiles, forecasts host load, and supports shadow or forecast-based admission for local and pull drains; operational accuracy evidence remains limited.
tags: [auto-concurrency, drain, capacity, admission]
paths: ["crates/orbit-core/src/unit/workspace_auto/classify/**", "crates/orbit-core/src/unit/pull_drain/refill/**", "crates/orbit-core/src/unit/admission/**", "crates/orbit-runtime/src/host/resource/**", "crates/orbit-core/src/app/run/pipeline/worker/**", "crates/orbit-config/src/registry/settings/machine.rs", "crates/orbit-types/src/workflow/run/state/drain/mod.rs"]
related_features: [auto-concurrency, distributed-drain]
related_artifacts: [ORB-15757]
---

# Auto-concurrency — Overview

> **Status: Shipped; implementation is delivered, rollout evidence is
> still limited.** Linux and macOS worker sampling, host measurement,
> profiles, forecasting, admission reservations, local and pull-drain
> admission, diagnostics, and the starvation signal are in the current code
> ([2_design.md](./2_design.md) §2–§8). The fleet snapshot verified on
> 2026-10-13 was `shadow` with `admit_cpu_percent = 98`; this is deployment
> configuration, not a product default. The configuration defaults to
> `mode = off`, with CPU and memory thresholds of 90% and 75%.

The implementation supports forecast-based admission, but that does not
establish forecast accuracy or readiness to enforce it. The native Mac
operational report from 2026-10-13 at 22:57:50 UTC recorded one paired
forecast and measured host point;
that confirms the reporting path, not a useful accuracy cohort or a safe
threshold. Historical Mac worker minutes without corrected CPU-unit
provenance remain stored but are excluded from profiles, so the eligible Mac
cohort is newer still. Keep that historical fleet snapshot separate from the
delivered capability; it is not a current fleet-mode claim. See [ORB-15980]
and [ORB-15994] for the native measurement repairs and [ORB-15775] for
forecast recording and accuracy reporting.

The accuracy report now supports operator-selected forecast-time, drain and
recorded-mode cohorts, and separates unfinished target minutes, unrecordable
partial minutes, and mature sampling gaps. This is delivered reporting capability, with no admission or
configuration retune. A selected cohort does not attest source/build-budget
homogeneity, and does not turn sparse per-task profiles or wide spread into
calibrated confidence. See [§8.1](2_design.md#81-the-accuracy-report) and the
[forecast accuracy runbook](../../runbooks/RB-09-forecast-accuracy.md).

A drain's concurrency today is a number the operator picks.
**Auto-concurrency** admits tasks by predicted host load instead, up to that
number:

1. Orbit records each task's CPU and memory from its Linux worker scope or,
   on macOS, its worker process tree. Samples are aggregated into minutes
   from admission to completion.
2. It averages those records into **resource profiles** per workspace,
   **work class** and complexity. Work class distinguishes code changes,
   which build and test, from no-diff reviews, and from
   recurring auto-task templates.
3. Before admitting a task, the drain **forecasts** the host's load over the
   coming minutes. The forecast is the profiles of the tasks already running,
   each advanced to its current age, plus the load that isn't from tasks.
4. A candidate is admitted when its own profile fits under the forecast,
   within the thresholds.

**Example.** An easy task usually spikes five minutes after it starts and
stays busy for five minutes. If the forecast shows headroom from five to ten
minutes out, the task is admitted, even while the host is busy now. If a
running task is about to start its build and the gap closes, the next
candidate waits.

## 1. Motivation

Historical fleet snapshot (2026-10-12): each drain carried a fixed
`max_active_leaf_runs`, set at start and changed with `orbit run concurrency`.
The observed ceilings were 15 on dk-server-2, 5 on dk-server-1 and 4 on the
Mac. Operators had chosen and revised them after incidents. These are
historical host settings, not product defaults or recommendations. Ceilings
that are too low leave capacity idle while backlog waits; ceilings that are
too high slow work and risk exhausting host memory.

Orbit already has a reactive guard: the resource throttle holds admission
once CPU, memory, disk or (on Linux) I/O pressure stays at or above its high
mark.
A local drain may still admit eligible CPU-light auto-tasks while CPU alone
is held and reserved slots remain; memory, disk and I/O pressure hold them
too, and pull drains do not use that budget. That reacts to load that has
already arrived. A task's load arrives late: an agent spends its first
minutes reading and planning, and its builds and validation come later. So a
reactive check admits tasks while they look light and finds out when their
builds collide. Nothing limits load across workspaces either: two workspaces
draining on one host each take their full ceiling.

A task's resource use over time is regular enough to learn: the same kinds of
work in the same repository build at similar points. Knowing it lets
admission look ahead.

## 2. Core Concepts

- **Maximum concurrency** — the drain's existing `max_active_leaf_runs`.
  It stays the operator's hard ceiling.
- **Resource sample** — one task's CPU and memory for one minute of its life,
  read from its Linux worker scope or its macOS worker process tree.
- **Work class** — what kind of work a task does: `change`, `no-diff`
  (tagged `no-diff-expected`), or one recurring `auto-task:` template.
  No-diff tasks run only commands their brief requires; QA sweeps may build
  and run the product. The profile's build-like-work diagnostic exempts the
  declared `qa-sweep` and `qa-full-sweep` templates.
- **Resource profile** — expected CPU and memory at each minute since
  admission, for one workspace, work class and complexity on one host, with
  the chance that a task is still running at that minute.
- **Load forecast** — the host's expected CPU and memory for each minute of
  the horizon: running tasks' profiles plus the load that isn't from tasks.
- **Gap fit** — admitting a candidate because the forecast plus its profile
  stays under the admit thresholds for its whole horizon.
- **Admit thresholds** — the CPU and memory levels a forecast must stay
  under. Configuration orders the memory threshold below the throttle's
  memory high mark. The throttle defaults to Linux load, a different signal
  from forecast CPU utilization; `workflow.resource_throttle.cpu_source = "utilization"` opts
  into busy tick accounting. CPU thresholds remain independently configured.
- **Backstop** — the existing resource throttle. Memory, disk and I/O holds
  stop all admission; a CPU-only hold may leave reserved CPU-light slots open
  in local drains. Pull drains do not use that budget, and their executor's
  throttle holds new claims.

## 3. At a Glance

The rows below map the implemented capabilities to their delivery tasks and
current source. Later native repairs and the starvation repair are listed
alongside the original implementation work; source links follow the current
`app/` and `unit/` layout.

| Concern | Current source | Task |
|---------|---------------|------|
| Linux per-task sampling from the worker scope | [worker/usage/sampler.rs](../../../crates/orbit-core/src/app/run/pipeline/worker/usage/sampler.rs) | ORB-15768 |
| Per-task and host resource-minute storage | [resource_usage/repository.rs](../../../crates/orbit-store/src/repository/resource_usage/repository.rs) | ORB-15768 |
| Resource profiles and `orbit run profiles` | [host/resource/profile/](../../../crates/orbit-runtime/src/host/resource/profile/mod.rs), [run/profiles.rs](../../../crates/orbit-cli/src/command/run/profiles.rs) | ORB-15770 |
| Analytics › Resources: profile charts in the dashboard | [api/resource_profiles.rs](../../../crates/orbit-web/src/api/resource_profiles.rs), [js/resources.js](../../../crates/orbit-web/assets/dashboard/js/resources.js) | ORB-16616 |
| Host-load forecast and admission reservations | [host/resource/forecast/](../../../crates/orbit-runtime/src/host/resource/forecast/mod.rs), [admission_load.rs](../../../crates/orbit-store/src/repository/admission_load.rs) | ORB-15771 |
| Gap-fit admission in local drains | [workspace_auto/classify/](../../../crates/orbit-core/src/unit/workspace_auto/classify/mod.rs), [admission/gap_fit.rs](../../../crates/orbit-core/src/unit/admission/gap_fit.rs) | ORB-15772 |
| Forecast admission for pull drains | [pull_drain/refill/request.rs](../../../crates/orbit-core/src/unit/pull_drain/refill/request.rs), [distributed/work_fit.rs](../../../crates/orbit-core/src/unit/distributed/work_fit.rs) | ORB-15774 |
| Host-only `[machine.auto_concurrency]` settings | [settings/machine.rs](../../../crates/orbit-config/src/registry/settings/machine.rs) | ORB-15769 |
| Admission reasons in drain state, `orbit run show`, and readiness | [run/state/drain/mod.rs](../../../crates/orbit-types/src/workflow/run/state/drain/mod.rs), [run/admission_forecast.rs](../../../crates/orbit-cli/src/command/run/admission_forecast.rs) | ORB-15773 |
| Forecast recording and `orbit run profiles --accuracy` | [host/resource/forecast/record.rs](../../../crates/orbit-runtime/src/host/resource/forecast/record.rs), [host/resource/accuracy/report.rs](../../../crates/orbit-runtime/src/host/resource/accuracy/report.rs) | ORB-15775 |
| macOS worker sampling from the process tree | [worker/usage/tree.rs](../../../crates/orbit-core/src/app/run/pipeline/worker/usage/tree.rs), [process/ancestry.rs](../../../crates/orbit-common/src/process/ancestry.rs) | ORB-15776 |
| Native macOS worker CPU-unit calibration and provenance | [worker/usage/tree.rs](../../../crates/orbit-core/src/app/run/pipeline/worker/usage/tree.rs) | ORB-15994 |
| Native macOS host CPU and memory measurements | [host/resource/usage.rs](../../../crates/orbit-runtime/src/host/resource/usage.rs), [host/resource/platform.rs](../../../crates/orbit-runtime/src/host/resource/platform.rs) | ORB-15980 |
| Protected-head starvation signal and friction | [admission/gap_fit.rs](../../../crates/orbit-core/src/unit/admission/gap_fit.rs), [admission/stuck_head.rs](../../../crates/orbit-core/src/unit/admission/stuck_head.rs) | ORB-15894 |
| Threshold-one retry deduplication repair | [admission/stuck_head.rs](../../../crates/orbit-core/src/unit/admission/stuck_head.rs), [workspace_auto/classify/](../../../crates/orbit-core/src/unit/workspace_auto/classify/mod.rs) | ORB-16014 |
| Per-drain mode in CLI, MCP and HTTP start | [workspace_auto/mode.rs](../../../crates/orbit-core/src/unit/workspace_auto/mode.rs) | ORB-16087 |
| Per-pass limiter counters (`drain_pass_counters`) | [drain/pass_counters.rs](../../../crates/orbit-types/src/workflow/run/state/drain/pass_counters.rs) | ORB-16655 |
| Per-delivery peak quantiles in `orbit run profiles` | [host/resource/profile/](../../../crates/orbit-runtime/src/host/resource/profile/mod.rs) | ORB-16656 |
| Accuracy report separating forecast error from later admissions | [host/resource/accuracy/report.rs](../../../crates/orbit-runtime/src/host/resource/accuracy/report.rs) | ORB-16654 |
| Forecast on the dashboard Drain card | [js/operations-forecast.js](../../../crates/orbit-web/assets/dashboard/js/operations-forecast.js) | ORB-16361 |

## Per-drain control

Local drains inherit the configured host mode on each admission pass, or use an
explicit `orbit run auto --auto-concurrency off|shadow|enforce` override.
Registered MCP and HTTP starts use the same core contract; the dashboard Start
card no longer offers a mode picker and sends no override, so it uses the host mode
([ORB-20509]).
Explicit overrides survive resume and restart without editing configuration.
Local and pull drains reload host thresholds and effective provider-limit
policy on the next pass ([ORB-16659]), caching unchanged configuration by mtime; invalid
configuration warns and retains the previous policies. Pull drains inherit
executor host mode and reject explicit per-drain overrides. See [surfaces and configuration](2_design.md#7-surfaces-and-configuration).

## Task References

- [ORB-15757] — authored the original proposal.
- [ORB-15768] — recorded per-task CPU and memory minutes from the worker
  scope.
- [ORB-15769] — added the host-level `[machine.auto_concurrency]` settings.
- [ORB-15770] — built resource profiles and the `orbit run profiles` report.
- [ORB-15771] — forecast host load and serialized admissions with
  reservations.
- [ORB-15772] — built gap-fit admission in local drains.
- [ORB-15773] — showed forecast admission reasons in `orbit run show` and
  readiness.
- [ORB-15774] — built gap-fit admission for pull drains.
- [ORB-15775] — recorded forecasts and reported their accuracy against
  measured host load.
- [ORB-15776] — sampled macOS workers from their process tree.
- [ORB-15894] — delivered the protected-head starvation signal.
- [ORB-15980] — measured native macOS host load for shadow forecasts.
- [ORB-15994] — calibrated native macOS worker CPU-unit accounting.
- [ORB-16014] — repaired threshold-one retry deduplication for the stuck
  head.
- [ORB-16616] — charted delivery resource profiles in the dashboard's
  Analytics tab.
- [ORB-16087] — exposed the per-drain mode in the CLI, MCP and HTTP starts.
- [ORB-16361] — showed the recorded forecast on the dashboard Drain card.
- [ORB-16654] — separated forecast error from load admitted after the forecast in the accuracy report.
- [ORB-16655] — recorded per-pass limiter counters saying why a pass admitted nothing.
- [ORB-16656] — showed per-delivery peak CPU and memory quantiles in `orbit run profiles`.
- [ORB-16659] — re-resolved provider-limit and auto-concurrency policy on each admission pass.
- [ORB-20509] — removed the admission-mode picker from the dashboard Start card.

The links above point to the source in the current tree. Task records carry
the delivery and native operational evidence; the Mac pair reported on 2026-10-13
does not demonstrate forecast accuracy or enforcement readiness.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

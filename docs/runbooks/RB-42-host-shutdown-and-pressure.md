---
id: RB-42-host-shutdown-and-pressure
type: runbook
summary: Recover admissions held because the host has a shutdown or reboot scheduled, or is under CPU, memory, disk I/O or filesystem pressure.
reader: "an operator whose drains, routines or auto-tasks stopped admitting work on a host about to restart or under load"
question: "why is this host holding new work, and how do I let it admit again?"
tags: [operations, distributed-drain, host-resources]
paths: ["crates/orbit-runtime/src/host/resource/**", "crates/orbit-runtime/src/host/admission.rs", "crates/orbit-runtime/src/host/signal.rs"]
related_features: [distributed-drain, auto-concurrency]
related_artifacts: []
last_validated: 2026-11-29
---

# Admissions Held for a Host Shutdown or Resource Pressure

Use this runbook when a host holds new work because a shutdown or reboot is scheduled or a resource stays under pressure. Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) first.

## Scheduled host shutdown or reboot

When the host has a shutdown or reboot pending (for example
`unattended-upgrades` running `shutdown -r 04:00`), Orbit holds new
unattended work only while that schedule is within
a fixed 180 minutes (see
[configuration reference](../config/03-workflow.md#workflowresource_throttle--host-pressure)). A reboot set
further ahead is still reported, and routines, auto-tasks, and drain waves
admit as usual, so the host is not idle for the whole lead time. Inside the
horizon, routines and auto-tasks do not fire, drain waves admit no leaves, a
pull drain requests no claim and records `admission_refusal` beginning
`host_shutdown_scheduled`. Runs already in flight are not cancelled or
signalled.

```bash
orbit doctor                 # warning while the schedule is inside the horizon; ok, naming the time, when it is further away
orbit run readiness          # inside: "Admissions held: host reboot scheduled for …"
                             # beyond: "Host reboot scheduled for …. Admissions continue until 180 minutes …"
cat /run/systemd/shutdown/scheduled   # USEC= / MODE= written by logind
```

- To resume admissions before the restart, cancel the schedule as root with
  `shutdown -c`, or wait until the schedule is further than the horizon. The
  next tick or drain iteration admits again.
- Otherwise, do nothing. `/run` is cleared on reboot, and admissions resume
  on their own when the host comes back.
- `orbit run ship` and `orbit run auto` still run while a hold is active and
  log a warning. Beyond the horizon they run without that warning. A single
  explicit ship may be killed by the restart. A drain started during the hold
  admits nothing until the hold clears.
- Reboot policy (apt `Automatic-Reboot*` settings) is root territory, and
  Orbit does not change it.

## Host resource pressure

While CPU, memory, Linux disk I/O stall or a checkout/worktree/global-root
filesystem stays at or above its high mark for ten seconds (`[workflow.resource_throttle]` in
[configuration reference](../config/03-workflow.md#workflowresource_throttle--host-pressure)), Orbit
throttles admission until the held resource falls below its resume mark. A
local drain can still admit eligible CPU-light auto-tasks while CPU alone is
held and reserved slots remain; memory, disk and I/O pressure hold them too.
Pull drains do not use that budget and request no new claims while throttled.
`orbit run ship` without task ids is refused with `resource_throttled`.
Running work is never cancelled, paused or killed.

**Whose resources gate a pull claim.** A claimed leaf runs on the follower,
so the follower's own readings decide whether its pull drain requests a
claim. The owner's throttle holds only the owner's own drain waves and
discovery (`orbit run ship` without task ids). The owner never
reads its throttle when it serves `orbit.task.pull` or the probe, so a busy
owner does not idle its followers. The owner's `orbit run readiness`
"Admissions throttled" line and its backlog's `resource_throttled` waits
describe the owner's drain, not the followers' pull drains. To see why a
follower is not claiming, run readiness and `run show` on the follower
(below).

```bash
orbit run readiness          # "Admissions throttled: memory 93% (throttled at ≥ 90% since …"
orbit run show <drain-run>   # Throttled: line from the drain's last pass
```

Disk I/O is read from `/proc/pressure/io` `full avg60`
(throttled at 20%, resuming below 10%; both fixed) and appears as `io full` in readiness and the drain's last pass,
for example `io full 47% (throttled at ≥ 20% since …; resumes below 10%)`. A
host without pressure stall information, such as macOS, has no I/O reading and
admits as before.

On the dashboard, the rail foot's host block shows the serving host's `load`
(or `cpu` utilization, by `cpu_source`), `mem` and `disk` readings, with an `io` row on hosts that report I/O pressure.
A critical or held reading washes the block red, and the detail panel gives
the verdict, reason and sample age. The top bar shows one warning chip only
while a reading is elevated or worse. Settings › Machine lists the I/O row too,
on hosts that report it.

- Sampling monitors share recent pressure history in
  `<global-root>/cache/host-resource-pressure.json`, independently of drain
  records and workspace. A fresh `orbit run ship` evaluates
  its sample against that history using its configured thresholds. Unknown
  readings, observation gaps over fifteen seconds and changed thresholds
  reset the affected resource's history; a first high sample alone does not
  prove sustained pressure. If history is unavailable, evaluation uses local
  observations. Drains sample every five seconds and also record the throttle
  on each pass; readiness and the dashboard Drain card can read that record.
  MCP `orbit.workflow` action `auto` status carries
  `capacity.resource_throttle`; `orbit.run` action `show` carries the drain's
  `drain_last_pass`.
- `orbit run auto`, MCP `orbit.workflow` action `auto` start, the dashboard's drain
  start, and a ship of named tasks (`orbit run ship`, MCP
  `orbit.workflow` action `ship`, the dashboard's ship) proceed and report a warning.
  A resource-throttled drain admits nothing until the pressure clears, except
  that a local drain can still admit eligible CPU-light work while CPU alone is
  held and reserved slots remain; a named ship starts at once.
- CPU-light work keeps moving under CPU pressure. When CPU is the only held
  resource, a local drain still starts `no-diff-expected` auto-task leaves
  (after-landing review, friction curation, full review) until
  two of them are live
  leaves; every other leaf waits. Memory, disk or I/O pressure holds them too, and
  pull drains do not use the budget. Readiness marks these tasks `cpu-light`,
  prints `CPU-light budget: <active> of <reserved> reserved slots in use`,
  reports `cpu_light_budget_full` for a light task waiting on a spent budget,
  and carries the numbers in `capacity.cpu_light_budget`; the drain's pass
  output carries the same object.
- A task minted over a frozen delivery batch within two hours of the batch's
  admission deadline (`retry_until`, or an operator reissue's) sorts ahead of
  same-priority backlog, corrective work included; critical work still leads.
  Local dispatch and pull admission use the same owner-side expiry set and
  ordering. If deadlines cannot be read, both retain the ordinary order.
  Readiness names that deadline as `frozen-batch-deadline` (JSON
  `frozen_batch_deadline`). Raising such a task to critical is no longer
  needed to keep its batch from expiring behind ordinary work.
- Readings that cannot be taken (unavailable, invalid or stale) never
  throttle. They are listed as `resource_telemetry_unknown` and logged once.
- Each throttle and recovery is logged once under `orbit.core.host_resource`.
- To restore the previous behaviour, set
  `workflow.resource_throttle.enabled = false`; no pressure is then sampled
  for admission.

Followers must match the owner's distributed-drain wire schema, independently of `orbit --version`.
The read-only probe reports `protocol_fingerprint`, a SHA-256 fingerprint of the JSON schema
derived from the running build's `AdmissionRequest`, `TaskHandoff`, `HandoffValidationLog`, and all their nested types. The follower
first probes with legacy-compatible fields, checks that fingerprint and `protocol_schema`,
then declares `caller_fingerprint` on a second probe. A different or missing fingerprint,
including a legacy owner, refuses with typed `protocol_skew` before any `orbit.task.pull`.
A protocol identity containing `[REDACTED_ENV]` is a corrupted transport reply,
not evidence of schema skew. The follower reports it as `OwnerNegotiation` and
records the cause as a pass error. A windowless single-pass drain ends failed
if its only admission pass encounters a negotiation or routing error before
admitting work; it keeps the cause and has no later admission pass to retry. An
active timed drain can retry on a later pass while its window remains open. The
owner also checks redacted drain replies, including nested fingerprints,
commit/tree IDs and evidence hashes: read-only calls fail negotiation;
mutating calls report `OutcomeUnknown` so the follower reconciles or replays the
same request.
Credentials remain scrubbed even when they overlap an identity. Known
`XDG_SESSION_*`, `DBUS_SESSION_BUS_ADDRESS`, `SESSION_MANAGER` and
`TERM_SESSION_ID` metadata is excluded from session-name matching; credential
words still take precedence, and other session names retain conservative
handling. Purely numeric environment values shorter than 12 digits are
excluded from substring substitution.
The integer revision remains for persisted requests and lifecycle semantics; request field
changes no longer depend on a manual bump. Deploy matching builds on both hosts and restart
long-lived processes.

`orbit run show <drain-run>` exposes why a pull drain's last pass requested no claim although
its window was open: the `Requests held:` line, from `admission_refusal` under
`pipeline_state.drain_last_pass`. Its values are `circuit_open` (the failure breaker is open),
`circuit_half_open` (it waits for the drain's claims to settle before one probe claim),
`settlement_refused`, `delivery_settlement_refused`, `no_runnable_crew`, `host_suppressed`, `owner_busy_backoff`
(a claimed leaf was released because the owner's store stayed locked; requests resume by
themselves at the time it names),
`host_shutdown_scheduled` (a shutdown or reboot inside the 180-minute
hold), or the owner probe's refusal.

The dashboard run detail shows the same refusal in its **Requests held** panel beside
crew and waiting information. It includes the breaker failure classes, the time until
it half-opens, and each refused settlement's reason, next retry and remedy. Healthy
drains have no panel. The run-detail API returns `pull_breaker` (null while closed)
and `refused_settlements` (an empty array when none are refused) alongside `run`;
`run.drain_last_pass.admission_refusal` supplies the last pass's refusal text.

The value is set afresh each pass. This host's resource throttle has its own `Throttled:` line,
and degradation has its own warning. Follower readiness repeats the refusal as
`Pull drain requests held:` (`capacity.pull_drain_refusal`).

`orbit run show <drain-run>` also exposes a pull drain's latest pass error and consecutive failure
count. JSON carries `last_pass_error_code`, `last_pass_error`, `consecutive_pass_failures`, and `degraded` under
`pipeline_state.drain_last_pass`. Three consecutive failed passes latch a visible degraded
warning and stop new admissions for that drain. A successful pass before the threshold resets
the streak. Protocol skew immediately latches degradation and ends the drain **failed** with `protocol_skew`,
even with an open window. `orbit doctor` reports the latest skewed pull drain, and the dashboard
keeps its pass health and failure code visible after it ends. Its durable admissions and settlement
records remain available to leaf workers, the settle-only pass, and the clock sweep. Other
degraded drains keep retrying settlements and outlive their window until nothing
is unsettled; successful settlement does not clear the warning. Fix the reported cause, run
`orbit run auto --stop` to close the window, and start a new drain once this one ends. An unreadable or unwritable run-state record fails the activity visibly.

A pull drain also records what its owner kept off this host. When a request is answered idle,
the receipt's diagnostics fill `drain_last_pass` as a local drain's classifier does: `queued` is
the receipt's `queue_depth`; `deferred` lists footprint holds (`context_lock_conflict`, the holder
in `blocked_by`), tasks scheduled ahead (`scheduled`, the time in `detail`) and other owner
holds (`owner_hold`); `excluded` lists unmet dependencies
(`dependency_not_done`, the unfinished tasks in `blocked_by`), `os:` waits (`host_os_mismatch`),
browser-kit waits for `ui` tasks (`browser_kit_missing`), unrunnable crews (`crew_unavailable`) and crews over a provider usage limit (`provider_limit`, the reading and reset in `detail`), both lists bounded to 20 with `deferred_total` and `excluded_total` the full counts; and
`waiting_by_reason` counts every kept-off task by code. `waiting_recorded_at` dates the owner's
answer. A pass that sends no request (throttled, settlement held, breaker open, window closed,
owner unreachable), or whose requests all claim, keeps the previous diagnostics and their date
rather than recording an empty backlog. `consecutive_idle_passes` counts the idle answers in a row
that found tasks waiting; from three, `orbit run show` and the dashboard add an `idle:` line
saying how many tasks were kept off this host and why. Both print the same `Still waiting` lines
for a pull drain as for a local one.

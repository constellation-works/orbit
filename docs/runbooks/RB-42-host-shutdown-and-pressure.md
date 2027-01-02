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
last_validated: 2026-12-11
created_date: 2026-12-10
---

# Admissions Held for a Host Shutdown or Resource Pressure

Inspect host admission holds when drains, routines, or auto-tasks stop admitting new work. Orbit holds new work for an imminent host restart, sustained resource pressure, or a pull-drain hold, and admissions resume once that condition clears.

```bash
orbit run readiness
```

**On this page**

- [Scheduled host shutdown or reboot](#scheduled-host-shutdown-or-reboot)
- [Host resource pressure](#host-resource-pressure)
- [Pull-drain protocol skew and redaction](#pull-drain-protocol-skew-and-redaction)
- [Pull-drain requests held](#pull-drain-requests-held)
- [Pull-drain pass failures and degradation](#pull-drain-pass-failures-and-degradation)
- [Pull-drain idle diagnostics](#pull-drain-idle-diagnostics)

Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) first. In Orbit, a *drain* is the admission loop that starts *leaves* (single task runs). *Routines* and *auto-tasks* are scheduled jobs, and *readiness* (`orbit run readiness`) shows why backlog work waits.

In a distributed drain, an *owner* holds the backlog while a *follower* runs a *pull drain*. The follower takes *claims* (assigned tasks) from the owner and returns *settlements* (task outcomes).

## Scheduled host shutdown or reboot

When the host has a shutdown or reboot pending (such as `unattended-upgrades` running `shutdown -r 04:00`), Orbit holds new unattended work within a fixed 180-minute horizon. See `[workflow.resource_throttle]` in the [configuration reference](../config/22-workflow-concurrency.md#hold-work-while-the-host-is-busy).

A reboot set further ahead is still reported. Routines, auto-tasks, and drain waves admit as usual, so the host is not idle for the whole lead time.

Inside the horizon, routines and auto-tasks do not fire, and drain waves admit no leaves. A pull drain requests no claim and records `admission_refusal` beginning `host_shutdown_scheduled`. **Runs already in flight are never cancelled or signalled.**

```bash
orbit doctor --check host-shutdown  # warning inside the horizon; ok, naming the time, when further away (bare doctor omits ok)
orbit run readiness          # inside: "Admissions held: host reboot scheduled for …"
                             # beyond: "Host reboot scheduled for …. Admissions continue until 180 minutes …"
cat /run/systemd/shutdown/scheduled   # USEC= / MODE= written by logind
```

### Resume or wait for the restart

**Warning:** A single explicit ship may be killed by the restart. A drain started during the hold admits nothing until the hold clears.

| Situation | What happens and what to do |
|---|---|
| Resume before the restart | As root, cancel the schedule with `shutdown -c`, or reschedule the restart to a time more than 180 minutes from now with `shutdown -r <time>`, which replaces the pending schedule. The next tick or drain iteration admits again. |
| Let the reboot run | Do nothing. The hold lasts until the restart: `/run` clears on reboot, and admissions resume on their own when the host returns. |
| Run explicitly during a hold | `orbit run ship` and `orbit run auto` still run and log a warning (no warning past the horizon). |
| Change reboot policy | `apt` `Automatic-Reboot*` settings are root territory; Orbit does not change them. |

Waiting does not release the hold. Only a cancel, a reschedule to a time beyond the horizon, or the restart itself ends it. An unchanged schedule never expires: elapsed time does not move it out of the horizon, and a schedule whose time has passed still holds: logind runs it as soon as possible, and the schedule stays until the restart or a cancel. A rescheduled restart holds again from 180 minutes before its new time, so a reschedule releases the hold only until then.

## Host resource pressure

Orbit throttles admission when CPU, memory, Linux disk I/O stall, or a watched filesystem stays at or above its high mark for ten seconds. Watched filesystems cover the checkout, its worktree directory, and the global root (`~/.orbit` or the serving root override).

Admissions stay held until every held resource falls below its resume mark (`[workflow.resource_throttle]` in the [configuration reference](../config/22-workflow-concurrency.md#hold-work-while-the-host-is-busy)). **Running work is never cancelled, paused, or killed.**

```bash
orbit run readiness          # "Admissions throttled: memory 93% (throttled at ≥ 90% since …"
orbit run show <drain-run>   # Throttled: line from the drain's last pass
```

`<drain-run>` is the drain's run ID.

| Surface or command | Behavior under pressure |
|---|---|
| Local drain (`orbit run auto`) | Admits nothing until pressure clears, except eligible CPU-light auto-tasks while CPU alone is held and reserved slots remain. |
| Pull drain (`orbit run auto --pull`) | Does not use the CPU-light budget and requests no new claims while throttled. |
| `orbit run ship` without task IDs | Refused with `resource_throttled`. |
| Named ship or drain start | `orbit run ship`, `orbit run auto`, MCP `orbit.workflow` actions `ship` and `auto` start, and dashboard controls warn and proceed; named ships start at once. |

### Whose resources gate a pull claim

A claimed leaf runs on the follower, so the follower's own readings decide whether its pull drain requests a claim.

The owner's throttle holds only the owner's own drain waves and discovery (`orbit run ship` without task IDs). The owner never reads its throttle when serving `orbit.task.pull` or the probe, so a busy owner never idles its followers.

The owner's `orbit run readiness` `"Admissions throttled"` line and its backlog's `resource_throttled` waits describe only the owner's drain. To see why a follower is not claiming, run `orbit run readiness` and `orbit run show <drain-run>` on the follower.

### Disk I/O pressure

Disk I/O is read from `/proc/pressure/io` `full avg60` (throttled at 20%, resuming below 10%; both fixed). It appears as `io full` in readiness and the drain's last pass, for example `io full 47% (throttled at ≥ 20% since …; resumes below 10%)`.

A host without pressure stall information, such as macOS, has no I/O reading and admits as before.

### Where pressure shows on the dashboard

- The rail foot's host block shows the serving host's `load` (or `cpu` utilization, by `cpu_source`), `mem`, and `disk` readings, plus an `io` row where reported.
- A critical or held reading washes the block red, and the detail panel gives the verdict, reason, and sample age.
- The top bar shows one warning chip only while a reading is elevated or worse.
- **Settings › Machine** lists the I/O row too, on hosts that report it.

### Sampling, shared history, and API fields

Sampling monitors share recent pressure history in `<global-root>/cache/host-resource-pressure.json`, independently of drain records and workspace. A fresh `orbit run ship` evaluates its sample against that history using its configured thresholds.

Unknown readings, observation gaps over fifteen seconds, and changed thresholds reset the affected resource's history; a first high sample alone does not prove sustained pressure. If history is unavailable, evaluation uses local observations.

Drains sample every five seconds and record the throttle on each pass, which readiness and the dashboard Drain card read. MCP `orbit.workflow` action `auto` status carries `capacity.resource_throttle`, and `orbit.run` action `show` carries `drain_last_pass`.

### CPU-light work under CPU pressure

When CPU is the only held resource, a local drain still starts `no-diff-expected` auto-task leaves (after-landing review, friction curation, full review) until two are live leaves. Every other leaf waits.

Memory, disk, or I/O pressure holds these leaves too, and pull drains do not use this budget.

Readiness marks them `cpu-light` and prints `CPU-light budget: <active> of <reserved> reserved slots in use`. It reports `cpu_light_budget_full` for a light task waiting on a spent budget, and both readiness (`capacity.cpu_light_budget`) and the drain's pass output carry the numbers.

### Expiring frozen delivery batches

A *frozen delivery batch* groups deliveries under an admission deadline (`retry_until`, or an operator reissue's). A task minted over one within two hours of that deadline sorts ahead of same-priority backlog, corrective work included; critical work still leads.

Local dispatch and pull admission share this owner-side expiry set and ordering; if deadlines cannot be read, both keep the ordinary order.

Readiness names the deadline `frozen-batch-deadline` (JSON `frozen_batch_deadline`). Raising such a task to critical is no longer needed to keep its batch from expiring behind ordinary work.

### Unknown readings, logs, and disabling the throttle

Readings that cannot be taken (unavailable, invalid, or stale) never throttle. They are listed as `resource_telemetry_unknown` and logged once.

Each throttle and recovery is logged once under `orbit.core.host_resource`. To restore unthrottled admission, set `workflow.resource_throttle.enabled = false`; no pressure is then sampled for admission.

## Pull-drain protocol skew and redaction

Followers must match the owner's distributed-drain wire schema, independently of `orbit --version`. The read-only probe reports `protocol_fingerprint`, a SHA-256 fingerprint of the JSON schema derived from the running build's `AdmissionRequest`, `TaskHandoff`, `HandoffValidationLog`, and their nested types.

The follower first probes with legacy-compatible fields, checks `protocol_fingerprint` and `protocol_schema`, then declares `caller_fingerprint` on a second probe. A different or missing fingerprint, including a legacy owner, refuses with typed `protocol_skew` before any `orbit.task.pull`.

**Do not treat a `[REDACTED_ENV]` identity as schema skew.** A protocol identity containing `[REDACTED_ENV]` is a corrupted transport reply; the follower reports `OwnerNegotiation` and records the cause as a pass error.

- A windowless single-pass drain ends failed if its only pass hits a negotiation or routing error before admitting work, keeping the cause with no retry pass.
- An active timed drain retries on a later pass while its window remains open.
- The owner also checks redacted drain replies, including nested fingerprints, commit/tree IDs, and evidence hashes: read-only calls fail negotiation, while mutating calls report `OutcomeUnknown` so the follower reconciles or replays the same request.

Credentials remain scrubbed even when they overlap an identity. Known `XDG_SESSION_*`, `DBUS_SESSION_BUS_ADDRESS`, `SESSION_MANAGER`, `TERM_SESSION_ID`, `CLAUDE_CODE_SESSION_ID`, `CODEX_SESSION_ID`, and `ORBIT_SESSION_ID` metadata is excluded from session-name matching; credential words still take precedence, and other session names keep conservative handling.

Purely numeric environment values shorter than 12 digits are excluded from substring substitution. The integer revision remains for persisted requests and lifecycle semantics; request field changes no longer need a manual bump.

To fix protocol skew, deploy matching builds on both hosts and restart long-lived processes.

## Pull-drain requests held

`orbit run show <drain-run>` exposes why a pull drain's last pass requested no claim while its window was open: the `Requests held:` line, from `admission_refusal` under `pipeline_state.drain_last_pass`.

| `admission_refusal` value | Meaning |
|---|---|
| `circuit_open` | The *failure breaker* (which pauses claims after consecutive failed claims) is open. |
| `circuit_half_open` | Waits for this drain's claims to settle before admitting one probe claim. |
| `settlement_refused` | The owner refused a settlement while holding its claim. |
| `delivery_settlement_refused` | The owner refused delivery-evidence settlements while holding their claims. |
| `no_runnable_crew` | No crew this drain may run is free on this host. |
| `host_suppressed` | This host stopped claiming for the rest of the drain's window. |
| `owner_busy_backoff` | A claimed leaf was released because the owner's store stayed locked; requests resume at the named time. |
| `host_shutdown_scheduled` | A host shutdown or reboot is inside the 180-minute hold. |
| Owner probe's refusal | The owner's probe refused this follower. |

The dashboard run detail shows the same refusal in its **Requests held** panel beside crew and waiting information. It includes breaker failure classes, time until half-open, and each refused settlement's reason, next retry, and remedy; healthy drains have no panel.

The run-detail API returns `pull_breaker` (null while closed) and `refused_settlements` (empty array when none are refused) alongside `run`; `run.drain_last_pass.admission_refusal` supplies the refusal text.

The value is set afresh each pass. Resource throttling keeps its own `Throttled:` line, degradation keeps its own warning, and follower readiness repeats the refusal as `Pull drain requests held:` (`capacity.pull_drain_refusal`).

## Pull-drain pass failures and degradation

`orbit run show <drain-run>` also exposes a pull drain's latest pass error and consecutive failure count. JSON carries `last_pass_error_code`, `last_pass_error`, `consecutive_pass_failures`, and `degraded` under `pipeline_state.drain_last_pass`.

- Three consecutive failed passes latch a visible degraded warning and stop new admissions for that drain; a successful pass before the threshold resets the streak.
- Protocol skew immediately latches degradation and ends the drain **failed** with `protocol_skew`, even with an open window.
- `orbit doctor` reports the latest skewed pull drain, and the dashboard keeps its pass health and failure code visible after it ends.
- Durable admissions and settlement records remain available to leaf workers, the settle-only pass, and the clock sweep.
- Other degraded drains keep retrying settlements and outlive their window until nothing is unsettled; successful settlement does not clear the warning.

To recover, fix the reported cause, run `orbit run auto --stop` to close the window, and start a new drain once this one ends. **An unreadable or unwritable run-state record fails the activity visibly.**

## Pull-drain idle diagnostics

A pull drain records what its owner kept off this host. When a request is answered idle, the receipt's diagnostics fill `drain_last_pass` as a local drain's classifier does, with `queued` set to the receipt's `queue_depth`.

| Field | Code | What it records |
|---|---|---|
| `deferred` | `context_lock_conflict` | Footprint holds; holder named in `blocked_by`. |
| `deferred` | `scheduled` | Tasks scheduled ahead; time named in `detail`. |
| `deferred` | `owner_hold` | Other owner holds. |
| `excluded` | `dependency_not_done` | Unmet dependencies; unfinished tasks named in `blocked_by`. |
| `excluded` | `host_os_mismatch` | `os:` waits. |
| `excluded` | `browser_kit_missing` | Browser-kit waits for `ui` tasks. |
| `excluded` | `crew_unavailable` | Unrunnable crews. |
| `excluded` | `provider_limit` | Crews over a provider usage limit; reading and reset in `detail`. |

Both `deferred` and `excluded` lists are bounded to 20 entries, with `deferred_total` and `excluded_total` holding the full counts. `waiting_by_reason` counts every kept-off task by code, and `waiting_recorded_at` dates the owner's answer.

A pass that sends no request (throttled, settlement held, breaker open, window closed, owner unreachable), or whose requests all claim, keeps the previous diagnostics and date rather than recording an empty backlog.

`consecutive_idle_passes` counts idle answers in a row that found tasks waiting. From three, `orbit run show` and the dashboard add an `idle:` line saying how many tasks were kept off this host and why, and both print the same `Still waiting` lines as for a local drain.

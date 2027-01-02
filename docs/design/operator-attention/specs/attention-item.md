---
type: design
summary: "Spec: attention item kinds with their source of truth, the item and response schema, severity derivation and the next action"
last_validated: 2026-12-29
title: Spec — Attention item
owner: claude
status: Draft
feature: operator-attention
tags: [operator-attention, spec]
related_features: [operator-attention, human-decision-channel, distributed-drain]
related_artifacts: [ORB-21164, ORB-29657, ORB-34935]
created_date: 2026-11-01
---

# Spec: Attention item

Every entry `orbit.attention` returns is one **item**: a closed `kind`, a derived `severity`,
the ids it concerns, the time it started needing attention, a one-line reason quoted from its
source, the exact action that resolves it, and a fingerprint that changes only when the item
materially changes. An item exists exactly while its source condition holds; the tool has no
store of its own and never reports a condition its source no longer shows.

## Why This Exists

Operator-waiting work lives in a dozen stores with a dozen queries ([1_overview.md §1](../1_overview.md)).
A single list is useful only if each entry says why it is there, how bad it is, how long it has
waited, and what to run. An entry that cannot be acted on, or that changes text on every call,
trains readers to ignore the list.

## Kinds and sources of truth

The kind set is closed in v1: adding a kind is a schema change to this spec and to the tool's
enum. Each kind has exactly one source; the tool reads it and decides nothing the source does
not already record. "Task-level" kinds are about a task and use the workspace
owner's records. "Runtime" kinds report run, claim, provider or host state.

| Kind | Level | Source of truth (reused predicate) | Item exists while | `since` |
|---|---|---|---|---|
| `pilot_warning` | task | `held_pilot_warnings` in `crates/orbit-core/src/app/task/pilot/promotion.rs`, the predicate behind `orbit task list --pilot-warnings` | a `proposed` task not assigned to a configured human crew has a latest pilot receipt that holds promotion on at least one warning finding | the latest pilot receipt comment's time |
| `pilot_hold` | task | `pilot_admission_hold_in` (`crates/orbit-core/src/app/task/pilot/admission/backlog/hold.rs`) over `PilotAdmissionHold` (`crates/orbit-core/src/app/task/pilot/admission/holds.rs`) | the task's latest applied assessment holds admission: breaking change on a stable tier (`stable_tier_breaking`), stale assessment (`pilot_assessment_stale`), duplicate (`pilot_duplicate`), already landed (`pilot_already_landed`), operator validation (`operator_validation`), host operational (`host_operational`), unresolved footprint (`pilot_footprint_unresolved`) or native OS (`native_os`) | the history entry that recorded the hold; the open decision request's `raised_at` when none |
| `blocked` | task | `triage_candidacy` in `task/blocked_recovery/triage.rs`, over `current_block` and the final-recovery escalation | status is `blocked` and the block episode awaits a human: a claimed leaf needs an external prerequisite (`owner_route` or `environment`, surfaced immediately with its leaf error), final recovery escalated, or its backstop is silent. A block that final recovery is still resolving mechanically is not an item, nor is one a person changed since. A task whose last write came after the block with no record of who made it is not an item either, but adds one `degraded` entry, code `source_unavailable`, that names it | the time the task moved to `blocked` (`blocked_at`) |
| `decision_open` | task | `decision_requests_from_history`, effective state `open` (what `orbit.decision` action `list` returns) | an open non-`act_request` request exists that no other item folds (see below): gates `agent_request` and `proposed_approval`, or any gate whose subject has no other item | `raised_at` |
| `act_open` | task | `decision_requests_from_history`, effective state `open` and gate `act_request` | an open `act_request` awaits operator approval on the workspace owner (across every registered host on federated reads); never duplicated as `decision_open`, and dropped once answered, superseded or expired | `raised_at` |
| `act_failed` | task | `decision_requests_from_history`, requests where `allowed_run_failed()` is true | an act request settled by a pre-approved line has an apply row that ended `failed` or `unknown` | `resolution.answered_at` |
| `review_waiting` | task | the newest single-task delivery run and `current_completion_hold`, else `UnmetCriteriaReport::current_hold`, else the review gate record (`crates/orbit-core/src/app/review/`) and the `review_approval` decision gate | status is `review`, and either the newest delivery run ended `held` on a `delivery_*` code and history after that run finished does not record a candidate discard (`candidate_discarded`), a requeue (`operator_requeued`) or a claim hand-off (`claim_handed_off`) (`detail.waiting_on`: `delivery_hold`; a run held after those events still reports its own delivery hold, and an unreadable delivery run is still an error), a completion hold is current (`completion_hold`), an unmet-criteria hold is current (`unmet_criteria_held`, with `partial_only`, `landed` and `excluded` flags; an unreadable report still emits the item with all three false, and the accept-shortfall prompt applies only when `partial_only && landed && !excluded`), or no review run is active and the task waits on an approval or an exhausted review budget (`approval` or `review_budget`). A live newest delivery run (`pending`, `running` or `retrying`) suppresses only `delivery_hold` and `completion_hold` (`current_review_hold` returns no hold), not a current `unmet_criteria_held` item, which is checked separately | the hold's finish or record time, else the time the review settled |
| `review_delivery_stalled` | task | owner task history, active deliveries and the PR's current head, checks and ref activity | status is `review` with an open delivery PR and no active run or repair. The latest landing event stopped or held on the base (a standing completion hold suppresses an owner landing stop when the handoff lacks operator approval and has no unresolved merge intent), the current head conflicts or has failed required checks after 30 minutes, or the PR is not reported as a draft and its newest delivery run ended `cancelled` or `interrupted` 30 minutes ago without a review of that head, an active review/reconciliation run or open review ledger attempt, or a task, completion or unmet-criteria hold (`detail.blocker` `delivery_cancelled`, `detail.run_id`/`refs.run_id`, `detail.run_state`). An owner-landing stop that stood 30 minutes on one head also raises a [landing stop request](../../human-decision-channel/specs/landing-stop.md) on a `landing-stop-decision` holder task; that request is a `decision_open` item on the holder, and this item stays on the delivery task | the recorded stop time, the later of the head ref update and the last completed check on that head, or the finished time of the cancelled or interrupted delivery run (falling back to its recency timestamp) |
| `merge_settlement_refused` | task | `current_merge_settlement_refusal` over automation-written `merge_settlement_refused` history entries in the task's current `review` episode (`crates/orbit-core/src/app/task/external_merge/refusal.rs`) | status is `review` and the scheduled external-merge sweep recorded a refusal for a merged delivery pull request (such as `not_approved`, `approval_insufficient`, `unmet_criteria_held`, `unverified_merged_head`, or `settlement_refused`) during the current `review` episode; clears as soon as the task leaves `review` | the recorded refusal entry's time |
| `run_failed` | runtime | the job-run store (`JobRun`, `orbit.run` action `list`) | the newest submitted run of a job (per task when it has one) is `failed`, `timeout` or `interrupted`, falls inside the 48-hour run window, and nothing newer superseded it. On the workspace owner, its referenced task is not terminal and the run is not already an item that names it. A replica keeps a task-naming run visible because it cannot read the owner's task status (see below) | `finished_at` |
| `run_stuck` | runtime | the job-run store: state `running` or `pending` | the run's owner process is gone (`pid` and `pid_start_time` no longer match a live process on the run's host) before reconcile records the existing `Interrupted` state (an orphaned-run disposition, not a separate state), or it has run past its bound: a run that declares a deadline (a drain's stamped/extended window from its pipeline state, or an explicit `deadline`/`for_seconds`/`timeout_seconds`/`ttl_seconds` in its input) is past that deadline plus the 120-minute grace, or its last progress (pipeline `updated_at` or recorded step activity) has stalled for 120 minutes; a run that declares no bound has run past 120 minutes; or its worker has recorded a sustained stall on its own memory limit (below), whatever its age. For a claimed run on another machine the source is that machine's report beside the claim | `started_at` (or `scheduled_at` when pending); the start of the stall for a memory stall |
| `claim_stale` | runtime | the claim inspection behind `orbit.drain.claims` (`ClaimInspection`, `crates/orbit-store/src/contract/task/coordination/settlement/inspection.rs`) | an unsettled claim has an expired reservation, a host-local bound run that is absent or terminal, an unresolved merge intent or an invalidated landing, except a `handed_off` claim whose task is in `review` under a current review hold (`completion_hold`, `delivery_hold` or `unmet_criteria_held`, already shown by `review_waiting`) when the only diagnostics are `reservation_expired`, `bound_run_terminal` or `bound_run_absent`. These are diagnostics, not proof the worker died, so `reason` says "possibly stale" | the claim's last event time |
| `delivery_stale_base` | runtime | held delivery setup and current local Git refs | an owner-base setup refusal remains unresolved; one workspace item reports the base, ahead/behind counts and owner-only commits with task markers where present | newest hold |
| `ci_red` | runtime | provider read of the workspace's base branch (the data `github.run.list` returns for `git_remote` and `base_branch`) | the workflow's deciding run is `failure` or `timed_out`: its newest completed run on the base branch head, or, while its runs on that head are all pending, its newest completed run on the base branch (by `created_at`), so a newer green completion clears it; a workflow with no run on the current head is not decided | that run's `updated_at`, or its `created_at` when no usable update time is supplied; `detail.since_source` names the field used and `since_is_proxy: true` labels it an onset-time proxy; the provider projection supplies no exact completion timestamp |
| `friction_untriaged` | record | the friction store, filtered to status `open` (`orbit friction list --status open`) | the record's status is still `open` | `created_at` |
| `host_unhealthy` | runtime | `orbit host list` live probe (reachability, version, pull protocol), the default `orbit doctor` workspace checks that are not marked slow, and `orbit.drain.probe` refusals on a follower | a registered host does not answer or reports a skewed binary or protocol, or one of those doctor checks fails or warns | the check's recorded onset when the source has one, else `null` |
| `notice_open` | record | the notice store's effective-open read (`list_notices` with status open), derived only on the home owner | an effective-open fleet notice is homed in the workspace; expired or closed notices are not items | `opened_at` |
| `resident_stalled` | task | the resident mandate view and its checkpoint comments (`app/resident/due.rs`, `resident_stall`), plus an unfilled configured seat (`app/resident/seat`, `unfilled_seat_stall`); both derived only on the home owner | an `active` resident mandate (not paused, taken over, handed off or ended) wrote no checkpoint for twice its heartbeat, or its last three checkpoints are all `incomplete`, or its workspace's cycle routine is disabled — no cycle can fire at all then, however recently it checkpointed ([manager-channel](../../resident-orchestrator/specs/manager-channel.md#what-residents-report-through)). Separately, a configured standing seat the keeper could not fill (`detail.kind` `seat_unfilled`): a recorded fill failure, or a shift attached but not finished opening. A paused seat or a seat held by a human stop is not this item | for a mandate, the last checkpoint (task creation when it never checkpointed), or the first of the three incomplete ones; for an unfilled seat, the fill failure's start, or the unfinished opening's creation |
| `routine_tripped` | runtime | the host's routine circuit breakers (`routine_breakers` in `~/.orbit/orbit.db`, written by the routine sweep), reported by each checkout for the routines its workspace defines | the routine's breaker is open: its last three fires failed with the same error class, and the sweep stops firing it until a trial fire succeeds or an operator resets it ([routines design](../../routines/2_design.md#41-circuit-breaker)) | `tripped_at` |
| `drain_paused` | runtime | the workspace's drain intent (`drain_intents`) and its `backlog`/`proposed` tasks, derived only on the owner and only while `workflow.standing_drain.enabled` is set ([standing-drain](../../standing-drain/2_design.md)) | the intent has been `paused` by hand for over 12 hours while work waits | the pause's `updated_at` |
| `drain_breaker_open` | runtime | the standing-drain keeper's drains (`workspace_auto_pipeline` runs whose trigger routine is `standing-drain-keeper`), derived only on the owner and only while the keeper is enabled | `max_failed_resubmits` keeper drains ended `failed` or `interrupted` (upgrade interruptions excluded) within one hour of each other since the last hand start; the breaker latches and stays open until a hand start | the newest such failure |
| `held_ready` | task | the predicates automatic admission applies, read in observation mode: `no_drain_exclusion`, `task_dependencies_ready_with_index`, `human_crew_exclusion` and `scheduled_exclusion_from_history` (`unit/admission/backlog_exclusion/exclusions.rs`), so the item and `orbit run readiness` agree on why the task waits ([task-hold](./task-hold.md#the-held_ready-kind)) | status is `backlog`, the task carries `no-drain`, every dependency is ready, no human-crew or scheduled exclusion applies, and all of that has held for two hours (a fixed bound). A `proposed` task is never an item. Only the tag is judged: footprint conflicts, crew capacity and host routing are not checked | the latest of the move to `backlog`, the last dependency becoming `done`, `not_before` and the hold's `set_at` (`detail.ready_since`) |
| `provider_limit_wait` | task | owner readiness's provider-limit wait (`ProviderLimitWaits::wait_for`, `app/task/provider_limit/wait.rs`): the live executor census and, with no owner drain, the owner's own readings, so the item and `orbit run readiness` agree | status is `backlog`, no `no-drain` tag, `not_before` passed, every dependency ready; a live executor holds the task's crew back for a live provider limit and none would take it (its crew, or a pool member for a pool-drawn crew); the task has waited an hour and the reset is more than an hour away | the latest of the move to `backlog`, the last dependency becoming `done` and `not_before` (`detail.waiting_since`) |
| `final_recovery_wait` | task | `recovery_wait_in` (`crates/orbit-core/src/app/task/final_recovery/wait.rs`) over `final_recovery_wait` and `final_recovery_requeued` history entries | status is `backlog` and the latest conditional final-recovery requeue's wait condition (`task`, `base_green` or `provider`) still holds | `wait.since`, recorded on the `final_recovery_wait` entry |
| `parked_lock` | task | admission's lock predicates (`active_task_lock_holders`, `task_lock_overlaps`, `FootprintLockModes`) over the open tasks, plus `human_crew_exclusion`, so the item and `orbit run readiness` agree on what blocks what | a holder is `review`, or `in-progress` with the `no-drain` tag, and has held that status for two hours; one item per holder, for a holder whose footprint overlaps (at a point `workflow.lock_modes` does not share) a `backlog` task that is otherwise eligible: dependencies `done`, no `no-drain` tag, not on a human crew, `not_before` passed | the holder's latest move into its current status (`detail.parked_since`) |

Notes that bind implementations:

- **Folding.** One condition yields one item. An open decision request folds into the item of
  the state it decides rather than becoming a second row: gate `pilot_admission` into
  `pilot_hold`, `block_triage` into `blocked`, `review_approval` into `review_waiting`. The
  folded item carries `refs.decision_id` and `expires_at`, and its `next` answers the request.
  A `decision_open` item exists only for requests with no other subject item. When the request
  expires or is superseded, the underlying item stays and `next` falls back to its
  decision-free action. `--kind decision_open` therefore lists only the unfolded requests;
  `--kind pilot_hold` lists every pilot hold, with or without a request.
- **`pilot_warning` and `pilot_hold` are separate.** A warning holds *promotion* of a proposed
  task; a hold gates *admission* on the latest assessment. They resolve differently (re-pilot
  versus an operator verdict), so a task can carry both.
- **Human ownership suppresses active `pilot_warning` attention.** Reassigning a task to a
  configured human crew removes its warning item and repilot action from attention; it leaves
  the original pilot receipt and assessment in task history.
- **A plain `proposed` task is not an item.** Awaiting approval is a normal state of most
  proposed tasks; listing them would drown the rest. See [3_vision.md §1](../3_vision.md#1-open-questions).
- **Pilot warning evidence is observational.** Attention reads pilot receipts and prerequisites
  from settled bundles without recovering pending commits. If a prerequisite needed by the
  warning classifier cannot be read, the source reports `pilot_warning` as `source_unavailable`.
- **Runtime kinds respect the caller's read rights.** `run_*`, `claim_stale` and
  `delivery_stale_base` read sources that require the Operator capability (`orbit.run` action
  `list`, `orbit.drain.claims`, held delivery setup and current local Git refs), with
  one workspace-scoped `degraded` entry per selected unreadable kind otherwise.
  `host_unhealthy` is not workspace-scoped: it reads host health, which also requires Operator,
  and a session without it gets one host-scoped `degraded` entry (`scope` `host:<name>`, code
  `capability`) when the filter selects `host_unhealthy` and any selected workspace is withheld,
  or when no workspace is selected. A live resident cycle (the trusted run binding
  names a `resident_cycle_pipeline` run holding its mandate's live grant) reads the runtime
  kinds and host health, read-only, for the workspaces its mandate covers [ORB-25254]; a
  workspace outside the mandate and any other agent session keep the `capability` entries in
  `degraded` rather than silently missing
  ([4_decisions.md](../4_decisions.md#a-derived-view-never-widens-who-may-read-its-sources)).
  The session gains no write capability.
- **`run_failed` and the owner's task.** On the workspace owner, a failed run whose task is
  terminal is not an item. A replica cannot read that status: the owner's task index is empty
  there, and the replica's own task copy is not authoritative. The run stays listed (it is
  authoritative on the executing host) and the kind adds one `degraded` entry, code
  `source_unavailable`, message "Task records on a replica are not authoritative; read the
  workspace owner". A failed run that names no task is not degraded for that reason.
  A failed PR watcher is marked `detail.superseded` and directs the reader to the current task when the owner task points to a newer verified delivery for that task. The current attempt and unverified run IDs retain ordinary advice.
  `detail.held_claim` is true only while a claim bound to the run on this host is still live
  (`claimed`, `running`, `handed_off` or `repair_pending`), or the follower's local pull for
  that run is not `settled`, `idle` or `refused`. A settled claim (`failed`, `landed`,
  `revoked`) is not a held claim. `detail.claimed_leaf` is true when such a binding exists,
  including after it settled. `detail.error_sentence` says in one sentence what stopped the
  run, written from its typed code. A run that recorded no code of its own, but whose failed
  child names one, takes the sentence its run page shows as the root cause (`failure_root.sentence`),
  from the same walk of its child dispatches; it is null when neither has a code Orbit defines.
  Severity is high when `held_claim` is true. `run_stuck` uses
  the same live-claim meaning for `detail.held_claim` and does not carry `claimed_leaf`.
- **Network sources degrade, they do not fail.** `ci_red` needs provider authentication
  (`github.auth.status`); with none, or on timeout, it yields `degraded` code
  `source_unavailable` with redacted, phase-qualified diagnostics distinguishing
  `phase=auth`, `phase=list`, `phase=history`, `phase=budget`, `phase=worker_cap`,
  and `in_flight=true` (plus `auth_ms`, `list_ms`, `history_ms`, and history counts
  where measured). Each workspace runs at most one active `attention-ci-read` worker
  (capped process-wide at 16), checks the deadline before every phase, and clamps
  its timeout inside the 12-second workspace read deadline with a 500ms return reserve;
  host health runs before live CI so a slow provider degrades only `ci_red` and
  preserves healthy non-CI items. Every `ci_red` item carries `detail.freshness`
  (`live`, `cached`, or `stale_cached`, with `cached_at` and `cache_age_seconds` on
  cached entries and `refresh_incomplete` on `stale_cached`); expired cached runs are
  preserved only for the exact same `(base_branch, head_sha)` alongside explicit
  `source_unavailable` degradation, never substituted for another head. On the
  workspace owner, a workspace with no recognisable remote contributes no `ci_red`
  and no degradation. A sandboxed caller's listing names the workspace's own github.com
  repository; one it cannot identify degrades as `source_unavailable`
  ([agent call broker](../../plugins/specs/agent-call-broker.md) §3). When the 100-run branch
  listing is full and a workflow pending on the current head has no completed result in that listing,
  the source issues one filtered follow-up per such workflow — completed runs for
  that workflow's numeric provider id on the base branch — within the same 10-second
  source deadline, then recomputes candidates over the combined runs. A usable
  recovered completion (matching workflow id and base branch, `completed` with a
  conclusion, run id and timestamp) clears the per-workflow degradation: a newer
  green completion clears the item, a `failure` or `timed_out` reports the recovered
  run. If no usable completion is recovered, the workflow degrades with per-workflow
  `source_unavailable`. Its `subject` uses the same key as workflow grouping:
  `id:<workflow_id>` for any supplied workflow ID, numeric or nonnumeric;
  `name:<workflow>` when the ID is absent but the workflow name is present; or
  `run:<run_id>` when neither is present. A filtered lookup is attempted only when
  the workflow ID is numeric. The degraded entry remains when no numeric ID is
  available, the deadline expires first, or the filtered read fails or returns no
  qualifying run. Complete history passes join the cached listing so a cached read
  reuses them without a provider call; incomplete history passes (`timed_out` or
  `skipped_deadline > 0`) are not cached so the next healthy read recovers
  immediately.
  A direct read on a replica checkout degrades
  with `source_unavailable` before the remote is checked, so it degrades whether or not the
  checkout has a remote. A candidate read (Orbit's own fan-out) on a replica contributes
  nothing and no degradation; the owner's read is the one that reports.
- **`ci_red` and repair tasks.** When Orbit's CI sweep has already filed a repair task for the
  failing run (the filing evidence in `task/port/ci_sweep_filing.rs`), the item sets `refs.task_id`
  to it and `next` points at that task instead of suggesting another filing. The match is the
  run the task recorded, else the branch and workflow its recorded checks failed: later pushes
  fail under new run ids the immutable creation identity never holds.
  When that task is a `backlog` repair tagged `os:<platform>`, filed over an hour ago, and
  no live host of that OS serves the workspace (this host, or a follower with a live
  executor census row), the item adds `detail.os_stranded_repair` (`task_id`, `required_os`,
  `age_seconds`, `waits_for`), appends the wait to `reason`, and makes `next` a drain start
  with the task's `orbit.task.show` under `also`; the fingerprint carries the task id, not
  the age.
- **Progress, not just age.** The pilot found no durable "last activity" heartbeat on job
  runs, but a workflow run's pipeline state is durable progress: its `updated_at` advances
  with step activity, and recorded steps carry their own start/finish times. `run_stuck`
  therefore reads that progress (a raw store read, never a reconciling one) alongside the
  liveness check. A drain inside its declared window whose pipeline is still advancing is
  not stuck, however long it has run; `detail` names `declared_deadline` and
  `last_progress_at` when a declared bound was used. Every `run_stuck` item also names the
  owner liveness as `alive`, `stopped` or `unknown`. `current_step_id` and
  `current_step_status` name the latest step row; without a row they come from the
  run's step-lifecycle audit trail when recorded (with null status while still
  in flight). `current_step_source` identifies `step_row`, `audit` or `none`.
  Unknown liveness is not proof of life or death.

`delivery_stale_base` observes recorded owner-base refusals and local refs without fetching or modifying the checkout. It reports one item per workspace, with `detail.base`, `ahead`, `behind`, `owner_only_commits` (up to 20 entries with SHA, summary and task marker if known), and `tracked_changes`. The `ahead` count preserves the total number of owner-only commits. It clears when the observed base is admissible or a later delivery on the same host and base succeeds; a later delivery that is still running, or that fails or is held after its setup, does not clear it, because only a successful delivery records the admitted setup. When the recorded checkout cannot be read, a diverged base (owner-only commits, behind origin) still reports: `tracked_changes` is `null`, `tracked_status` is `unavailable`, and a `source_unavailable` degraded entry names the checkout. A behind-only base whose checkout cannot be read has no ref-proven alert and stays degraded only. Missing or stale remote-tracking refs limit the observation; setup remains authoritative.

`review_delivery_stalled` and the dashboard's `delivery_attention` share
one owner-side projection. The timed condition requires an exact match between
the PR head, the check rollup and the latest update of the head ref. If that
clock is unavailable the timed source reports `source_unavailable`. The
stored stop reason remains available when timing evidence alone is missing.
A standing completion hold suppresses the owner landing stop when the handoff
lacks operator approval and has no unresolved merge intent. `review_waiting`
shows the hold, and the current PR head can still qualify on a conflict or
failed required checks.
PR observations can be cached for 20 seconds. The dashboard projection
carries the blocker, head and time of the provider observation. For an open
PR without a projected stall, the dashboard preserves the delivery run's
warning until a push of the current head after that run supersedes it. A
later check on the existing head leaves the warning visible.
[GitHub check runs](https://docs.github.com/en/graphql/reference/checks#checkrun)
and [repository activity](https://docs.github.com/en/rest/repos/repos#list-repository-activities)
provide the timestamps.

### Memory stalls

A worker scope above `MemoryHigh` is throttled, not killed, so a run can stay alive for hours
while making no progress. Each worker with a scope reads its own `memory.pressure` every
minute and records a stall in `run_memory_pressure` once `full avg300` has been at 80 or more
for 10 minutes; it clears the record below 50 and when the run ends. The thresholds and their
reasons are constants in `app/run/pipeline/worker/usage/stall.rs`. Memory use is not
consulted. A record nobody has confirmed for 15 minutes is ignored, so a worker that died
leaves no item.

The item is `run_stuck` with `detail.cause` `memory_pressure`. `dead_owner` takes precedence
over it, and it takes precedence over `wall_clock_bound`. For a claimed run on another machine
the owner builds the same item from that machine's report
([distributed drain](../../distributed-drain/2_design.md)), with `host` naming the executing
machine and `detail` carrying `claim_id`, `owner_liveness` and `reported_at`; it has no step
fields, because the owner holds no run row.

### Runtime liveness and locality

`run_stuck` reuses `run_owner_liveness`, without reconciliation or signalling. On Linux the
stable start token comes from `/proc` with PID-namespace fencing; on macOS libproc
`proc_pidinfo(PROC_PIDTBSDINFO)` supplies start identity, with bounded UTC/C-locale `ps`
fallback. Unix uses `kill(pid, 0)` as a presence fallback. Missing or mismatched owners are
stopped; probe unavailability with a present PID is not death; foreign PID namespaces and
non-Unix platforms are unknown. A pending run with no recorded pid waits for the age bound.
The wall-clock bound applies even when identity is unknown, and active rows are not cut by
the 48-hour run window (it bounds failure history). For a run that declares a deadline the
bound is the grace after that deadline and the stall threshold on its last progress; the
deadline in force for a drain is its stamped deadline or the later operator extension. Host-local rows alone are probed;
a remote bound run missing locally is not a stale-claim diagnostic. See the design's
[platform details](../2_design.md#7-concerns--honest-limitations).

## Item schema

Fields are stable names; the tool's JSON schema is the contract and the table is its
description. `required` fields are always present; others are omitted, not `null`, except
`since` (below).

| Field | Type | Meaning |
|---|---|---|
| `id` | string, required | Stable identity: `att_<kind>_<16 hex>`, a hash of `kind`, `host.machine_id`, `workspace.id` and the subject ids. The same condition keeps the same `id` across calls and across material changes. |
| `kind` | enum, required | One of the kinds above. |
| `severity` | enum, required | `critical`, `high`, `medium` or `low`; derivation below. |
| `awaits` | enum | Who the item waits for: `operator`, `agent` or `held` ([below](#who-an-item-waits-for)). A host that predates the field omits it, and readers take that as `operator`. |
| `workspace` | object, required | `{id, name}`; `selector` is added in federated results. Items with no workspace (an unreachable host) use `null` for both and carry `host`. |
| `host` | object, required | `{machine_id, name}` of the host whose state the item describes. |
| `refs` | object | Subject ids that apply: `task_id`, `run_id`, `claim_id`, `decision_id`, `friction_id`, `pr_number`, `notice_id`, `seat`, `routine`. An unfilled-seat `resident_stalled` item carries `seat` and no `task_id`. |
| `task` | object | For items with a `task_id`: `{status, tags, crew, orchestrator, title}`. This is what the task filters match against. |
| `since` | RFC 3339 string or `null`, required | When the condition began. `null` only for `host_unhealthy` checks whose source records no onset; such items skip the age rules and never match `--older-than`. |
| `age_seconds` | integer | `generated_at - since`; omitted when `since` is `null`. Not part of the fingerprint. |
| `expires_at` | RFC 3339 string | Present when a decision request is attached. |
| `reason` | string, required | One line, at most 240 characters, quoted or trimmed from the source (a finding, an escalation line, a run's failing step, a doctor check message), ending in `…` when truncated. The tool does not paraphrase. |
| `reason_full` | string | Full single-line quotation of the source (at most 2000 characters, ending in `…` when truncated) when it exceeds `reason`'s 240-character limit; omitted when `reason` already holds the complete text. Not part of the fingerprint. |
| `detail` | object | Kind-specific, bounded, machine-readable context (`hold`, `findings[]` with their finding kinds, `basis`, `waiting_on`, `workflow`, `phase`, `checks[]`). |
| `cause` | object | What a `blocked` or `pilot_hold` task waits for, where the records say ([below](#cause-and-answers)); omitted when none is recorded. |
| `answers` | array | The answers of the item's open decision request, recommended first: `{option_id, changes}`. Omitted without a request. |
| `next` | object, required | The action that resolves the item; below. |
| `fingerprint` | string, required | `fp_` plus 16 hex; see [attention-cursor](./attention-cursor.md#fingerprint). |

The task-level implementation returns at most 32 warning findings in `detail.findings`, each with a 240-character one-line text. `detail.findings_truncated` reports omitted findings; the fingerprint still covers the complete sorted source material.

### `cause` and `answers`

`cause` is `{blocker_kind?, dependencies?, duplicate_of?, decision_id?}`. Each part comes from a
typed record, never from the words of a reason, and is absent without one:

| Part | Kinds | Record |
|---|---|---|
| `blocker_kind` | `blocked` | the kind of the blocker the implementer declared for the current block |
| `dependencies` | `blocked` | each unfinished dependency as `{task_id, title?, workspace_id?}`, judged as admission judges it |
| `duplicate_of` | `pilot_hold` with `detail.hold` `pilot_duplicate` | the task the pilot's assessment names, as `{task_id, title?, workspace_id?}` |
| `decision_id` | `blocked`, `pilot_hold` | the open request folded into the item |

A named task may belong to another registered workspace of the same host, as a dependency may.
`title` is given for a task that is still open, in whichever workspace; it is also absent where
the task's record cannot be read. `workspace_id` is given only where the task belongs to another
workspace than the item's, and is the id that reads it (`--workspace`). A task id is one task on
a host, so items of different workspaces that name the same `task_id` wait for the same task.
A blocker's kind names no particular thing, so two items of one kind are not known to wait for
the same one.

In `answers`, `changes` says whether choosing the answer changes anything beyond recording it: a
block-triage answer changes something only when it carries an option, and rejecting a resident
authority or script grant changes nothing. `option_id` is the id `orbit.decision.answer` takes.

Neither field is part of the fingerprint.

### `next`

`next` is `{summary, tool, input, command, needs?, also?}`:

- `summary` is a short imperative ("After editing the description, acceptance criteria or context_files, run `task repilot`; automatic re-pilot depends on the routine. A comment alone does not clear the hold.").
- `tool` and `input` are the exact MCP call; `command` is the same call rendered for the CLI.
  `tool` and `input` are omitted when no MCP tool performs the action (such as `orbit routine breaker reset` / `bypass`, reads without a tool like `run logs` and `doctor`, `gh`/`git` commands, and `orbit decision answer`, whose decision card is its own button); `command` is
  always present. Both resolve ids and carry `--workspace` (and `--host` for a non-local host) so the text is
  copyable from where the reader sits.
- `needs` lists arguments only the operator can supply (a `--reason`, a `--request` key, a
  chosen `--phase`). They are left as `<placeholder>` in `command` and absent from `input`;
  Orbit never invents an audit reason.
- `also` is an array of further `next` objects: the answers of a folded decision request, or a
  read action such as `orbit task show`.

| Kind | Primary `next` |
|---|---|
| `pilot_warning` | `orbit.task.recover` action `repilot` after the cited material is fixed; `also`: `orbit.task.show` |
| `pilot_hold` | `orbit decision answer` on the folded request, the recommended answer first when it has one; with no request, `orbit.task.recover` action `repilot` for a stale assessment, otherwise `orbit.task.show` (for `stable_tier_breaking`, `summary` directs recording an operator sign-off `task-pilot-admission: clear` or `approve-anyway` with evidence, or removing the `stable-tier-breaking` tag; otherwise the hold text names the verdict comment) |
| `blocked` | `orbit decision answer` on the folded request; else `orbit.task.recover` action `requeue`; `also`: `orbit.task.show` |
| `decision_open` | `orbit.decision` action `show` (read the options); `also`: one `orbit decision answer` per allowed answer |
| `act_open` | `orbit.decision` action `show` (inspect Orbit's card for the act request); `also`: one `orbit decision answer` per allowed answer |
| `act_failed` | `orbit.decision` action `show` (read what the pre-approved line ran); `also`: `orbit.task.show` |
| `review_waiting` | merge the pull request and `orbit.task.update` (`status: done`, CLI `orbit --workspace '<ws>' task update <id> --approve`) for `completion_hold`; `orbit.task.update` (`status: done`, CLI `orbit --workspace '<ws>' task update <id> --approve`, or `accept_shortfall` for eligible partial holds) for `unmet_criteria_held`; for `delivery_hold`, an operator reader gets `orbit.run` action `resume` with `orbit --workspace '<ws>' job resume <run>` and `input {action: "resume", id: <run>, workspace: <ws>}` only for `delivery_forge_observation_unavailable` or `delivery_merge_quota_unsent` on a run without explicit source-repair admission (`__source_repair`), and `orbit.run` action `show` with `orbit --workspace '<ws>' run show <run>` and `input {action: "show", id: <run>, workspace: <ws>}` for other delivery holds; a `delivery_task_held` item with a current hold offers `orbit.task.update` (`hold: {}`) only on an unclaimed task. Under an execution claim the operator runs `orbit --workspace '<ws>' task update <id> --release-hold` alone on the owner, with no `next.tool` or `next.input` even for operator MCP. Without a current hold, inspect the run and follow the applicable delivery path after restoring any failed task read. An eligible owner pass rechecks an authorized single-task PR or handoff. The held run cannot resume. For run actions, a reader without the operator capability omits `next.tool` and `next.input` (never receiving either action), receives the `"An operator should inspect run <run>. "` prefix in `next.summary` ahead of the hold's refusal/recovery guidance, and keeps the operator `next.command` (an explicit source-repair run held on one of those two codes refuses generic resume because operator source-repair authority covers one attempt only, so its operator `next` is action `show` and `next.summary` gives one-attempt recovery guidance instead; every other hold, on any run, keeps its refusal's own next step); `orbit.task.update` (`status: done`, CLI `orbit --workspace '<ws>' task update <id> --approve`) for `approval`; `orbit.task.recover` action `review_reset` (needs `lineage_key`, `reason`) for `review_budget`. For a `completion_hold` with an open `handed_off` claim, the pull-request item directs the operator to review and merge on GitHub, with `orbit.task.show` in `also`, and the local candidate item directs the operator to `recover_claim` after landing. While an open `handed_off` claim blocks ordinary approval for `unmet_criteria_held` or `approval`, `next` names `orbit --workspace '<ws>' task settle-merged <id>` on the owner (no MCP tool) with `orbit.task.recover` action `recover_claim` (`expected_phase: handed_off`, `status: done`, needs `reason`, `request_key`, CLI `orbit --workspace '<ws>' task recover-claim <claim-id> --phase handed_off --status done --reason '<reason>' --request '<key>'`) in `also`, or names that `recover_claim` action directly when the accepted handoff has no pull request (such as a local candidate). An `unmet_criteria_held` item whose held criteria a merge cannot discharge (an `unmet` criterion, or a `partial` with no `owed_to` or owed to `base_ci`) names that `recover_claim` action directly, with `next.summary` naming the unmet criteria and `orbit.task.show` in `also`, because `settle-merged` refuses that shortfall. A revoked `handed_off` claim observes no post-handoff evidence, so every `unmet_criteria_held` item on it names `recover_claim` directly, `orbit.task.show` in `also`. Otherwise `settle-merged` stays first, with `recover_claim` in `also`, when every held criterion is a `partial` owed to `required_checks`, `bubblewrap_tests` or `merged` (`UnmetCriterion::dischargeable_by`) |
| `review_delivery_stalled` | re-dispatch stopped landing on the owner when the base is green; for `delivery_cancelled`, inspect the PR with `gh pr view <pr_number> --json url,state,headRefOid,mergeStateStatus,statusCheckRollup` to review it by hand (`orbit.task.show` in `also`), advising a merge only once required checks are green (including any that classic protection or a ruleset requires and the head has not reported, and never when GitHub does not say what the rulesets require or a required check concluded skipped or neutral, which landing does not accept), the PR is reported mergeable and it is confirmed non-draft (else `detail.merge_blockers` names what is missing), because no Orbit resume step fits a cancelled delivery before review and `resume_delivery` starts an unnecessary source repair. Inspect and repair the PR for a red or unknown base, a conflict or a failed required check |
| `merge_settlement_refused` | for `not_approved` (a session link written after merge), `orbit --workspace '<ws>' task update <id> --delivery-pr <pr_number> --delivery-head <head_sha>` to approve the merged head by linking it, with `orbit.task.show` under `also`; for `approval_insufficient`: a recorded completion hold offers claim recovery if an open `handed_off` claim is observed, or `orbit.task.update` (`status: done`, CLI `orbit --workspace '<ws>' task update <id> --approve`) with `orbit.task.show` under `also` (or `orbit --workspace '<ws>' task settle-merged <id>` when the hold is no longer active); an open decision suggests `orbit.decision` action `show` (`orbit --workspace '<ws>' decision show <decision_id>`) with allowed `orbit decision answer` commands, `orbit --workspace '<ws>' task settle-merged <id>` and `orbit.task.show` under `also` (or `settle-merged` when the decision is no longer open); a matched `completion.hold` rule uses the observed delivery and claim state described below; a missing review certificate suggests `gh pr view <pr_number> --json url,state,headRefOid,mergeStateStatus,statusCheckRollup` (noting that linking again does not clear it) with direct `orbit.task.update` (`--approve`, certifying no head), `orbit --workspace '<ws>' task settle-merged <id>` and `orbit.task.show` under `also`; any other `approval_insufficient` refusal suggests `orbit.task.show` with `settle-merged` under `also`; for `unmet_criteria_held`, `orbit.task.update` (`status: done`, CLI `orbit --workspace '<ws>' task update <id> --approve`, naming partial shortfall acceptance when eligible) with `orbit --workspace '<ws>' task settle-merged <id>` and `orbit.task.show` under `also` (or `orbit.task.show` when the report is unreadable or a handed-off claim must be recovered); for `unverified_merged_head` on a protected stopped follower handoff, `orbit --workspace '<ws>' task reconcile-review inspect <id>` with `orbit.task.show` under `also` (no `--approve` or `settle-merged`); for an unclaimed `unverified_merged_head` task, `gh pr view <pr_number> --json url,state,headRefOid,mergeStateStatus,statusCheckRollup` to review the merged head, with `orbit.task.update` (`--approve`), `orbit --workspace '<ws>' task settle-merged <id>` and `orbit.task.show` under `also`; for `settlement_refused`, required or hosted checks lacking passing proof suggest `gh pr view <pr_number> --json url,state,headRefOid,mergeStateStatus,statusCheckRollup` with `orbit.task.update` (`--approve`), `orbit --workspace '<ws>' task settle-merged <id>` and `orbit.task.show` under `also`, a missing review certificate uses the same actions as `approval_insufficient` above; a recorded completion hold or open decision uses its corresponding actions above when the refusal reason names that cause. If none of those causes applies and the refusal names `recover-claim` with an observed open `handed_off` claim, `next` offers claim recovery. Otherwise it suggests `orbit --workspace '<ws>' task settle-merged <id>` with `orbit.task.show` under `also` |
| `run_failed` | `orbit.run` action `resume` when the run is resumable, else `orbit.run` action `show`; `also`: run logs. A superseded PR watcher (`detail.superseded`, condition in the `run_failed` and the owner's task note above) instead gets `orbit.task.show` on its task (`input {id, workspace}`); `also`: run logs |
| `run_stuck` | `orbit.run` action `show`; `also`: `orbit.pipeline.cancel` (`confirm: true`, CLI `orbit run cancel`). For a claimed run on another machine, `orbit.run` action `show` with that machine's qualified `workspace`, and no `also` |
| `delivery_stale_base` | inspect owner-only commits and preserve them and tracked changes before reconciling the base with origin, then retry delivery |
| `claim_stale` | `orbit.task.recover` action `recover_claim` (needs exact tool keys `reason`, `request_key`, `expected_phase`, `status`; CLI flags `--reason`, `--request`, `--phase`, `--status`); its `summary` says it needs an operator, or a resident cycle holding `recover` once the reservation has expired and the claiming host reports no live run ([mandate and authority](../../resident-orchestrator/specs/mandate-and-authority.md#claim-recovery)); `also`: the claim inspection, only for a reader who may call `orbit.drain.claims` (the operator, or a live resident cycle holding `recover` in the workspace). When the reservation expired but the bound run is known to be alive (`detail.run_alive`), `orbit.run` action `show` on the run instead, `also` the claim inspection for those readers, and no recovery |
| `ci_red` | the repair task's `orbit.task.show` when one exists, else `github.run.view` on the failing run; for an OS-stranded repair (`detail.os_stranded_repair`), `orbit.workflow` `action: auto`, `mode: start` with `orbit.task.show` under `also` |
| `friction_untriaged` | `orbit.friction` action `update` with `status: triaged` (the operator edits tags or body first when needed) |
| `host_unhealthy` | `orbit.drain.probe` or `orbit host show` for diagnosis, plus the failing doctor check's own fix hint when it names one (`next.summary`: single line, at most 2000 characters, ending in `…` when truncated). For mixed doctor reports, `next.summary` prefixes the first check's name and lists the other failing check names so one hint is not attributed to unrelated failures |
| `notice_open` | `orbit.notice.show`; `also`: `orbit.notice.close` (needs `reason`) |
| `resident_stalled` | for a stalled mandate: `orbit.resident.control` with `action: wake` and `status_request: true` (needs `reason`) when the resident cycle routine is enabled, `also`: `orbit.resident.show`; when the cycle routine is disabled, `orbit.routine.control` with `action: toggle`, `expected_enabled: false`, `enabled: true` and the observed routine `name` and `target` (no `needs`) — routine enablement requires trusted operator authority and an explicit workspace — with `also`: `orbit.resident.control` `action: stop` (needs `reason`) followed by `orbit.resident.show`. For an unfilled seat (`detail.kind` `seat_unfilled`): `orbit.resident.show` with `task_id` set to the seat name (no `needs`); `also`: `orbit.resident.control` `action: pause` on that seat (needs `reason`). Wake is not this variant's action, and the seat pause is not the stalled-mandate action |
| `routine_tripped` | `orbit routine breaker reset <name>` once the cause is fixed; `also`: `orbit routine show <name>` and `orbit routine breaker bypass <name>` (one fire on the next sweep) |
| `drain_paused` | `orbit.workflow` (`action: auto`, `mode: start`, `for_seconds: 86400`, CLI `orbit run auto --for 24h`; a hand start lifts the pause); `also`: `orbit run readiness` |
| `drain_breaker_open` | `orbit.workflow` (`action: auto`, `mode: start`, `for_seconds: 86400`, CLI `orbit run auto --for 24h`) once the cause is found (a hand start closes the breaker); `also`: `orbit run readiness` |
| `held_ready` | `orbit.task.update` with `hold: {}` (release the hold so a drain can admit the task); `also`: `orbit.workflow` (`action: ship`, `task_ids: [<id>]`, CLI `orbit run ship <id>`, which runs the task once and leaves the hold) and `orbit.task.show`, and with no hold recorded an `orbit.task.update` whose `needs` are `reason` and `until` |
| `provider_limit_wait` | for a pool-drawn crew, `orbit.task.update` with `crew: ""` (draw again from the pool); `also`: set another crew and `orbit.task.show`. Otherwise `orbit.task.update` whose `needs` is `crew`, `also` `orbit.task.show`. Each summary names waiting for the reset |
| `final_recovery_wait` | `orbit.task.show` |
| `parked_lock` | `orbit.task.show` on the holder; `also`: `orbit run readiness`. Attention never moves the holder |

When `approval_insufficient` reports a matched `completion.hold` rule, a confirmed manual or
session-linked delivery offers `orbit --workspace '<ws>' task update <id> --delivery-pr <pr_number>
--delivery-head <head_sha>` and puts `orbit.task.show` in `also`. For a managed delivery,
`next` offers recovery when it observes an open `handed_off` claim. With no open claim, it
offers `orbit task update <id> --approve` for a task in `review`, or `orbit.task.show` in
other statuses. The managed recovery and approval actions both include `orbit.task.show` in
`also`. If the delivery state is unknown, `next` inspects the task and offers
`orbit task settle-merged <id>` in `also` once the refusal clears.

The claim recovery action in these merge settlement refusals uses `orbit.task.recover`
with `action: recover_claim`, the observed `claim_id` and `workspace`,
`expected_phase: handed_off` and `status: done`. Its `needs` list contains
`reason` and `request_key`. The rendered command is
`orbit --workspace '<ws>' task recover-claim <claim-id> --phase handed_off --status done --reason '<reason>' --request '<key>'`,
and `also` offers `orbit.task.show`.

For `claim_stale`, `input` carries only `claim_id` and `workspace`; the observed phase is
`detail.phase`. The operator supplies `expected_phase` after inspecting it, a fresh/replayed
`request_key`, a reason and target `status` (`blocked` or `backlog`). Runtime items carry exact
run ids; resume uses `orbit job resume`, inspection `orbit run show`, and logs `orbit run logs`.
Read-only derivation never invokes resume, cancel or claim recovery, including during validation.

For `resident_stalled`, a disabled resident cycle routine changes `next`: `wake` cannot fire a cycle while the routine is off, so the item instead suggests `orbit.routine.control` toggling the observed routine to enabled, with an empty `needs` list, and puts `orbit.resident.control` `action: stop` (needs `reason`) before `orbit.resident.show` in `also`. The stall reason names the disabled routine as the cause, and `detail` carries `cycle_routine_disabled` and `cycle_routine_name` alongside `stall` and `last_checkpoint_at`.

An unfilled seat is the same kind with `detail.kind` `seat_unfilled`. It is not a stalled mandate: the subject is the seat, `refs` is `{seat}`, `task` is omitted, and `detail` carries `seat`, `crew`, `stall` and `last_attempt_at` rather than `last_checkpoint_at` and the routine flags. `next` shows the seat (`orbit resident show <seat>`, `task_id` set to that name). `also` pauses that seat until its configuration is fixed (`orbit resident control <seat> pause`, which needs `reason`). That pause does not replace the mandate wake, and the mandate wake is not offered on this variant.

`run_failed` fingerprints run id and state. `run_stuck` fingerprints run id, cause
(`dead_owner`, `memory_pressure` or `wall_clock_bound`, in that order of precedence), owner liveness
(`alive`, `stopped` or `unknown`), and `current_step_id`, `current_step_status` and
`current_step_source`. `claim_stale` fingerprints claim id, phase, sorted diagnostics
and `run_alive` when set.
Severity is included by the shared fingerprint rule; clock ticks and last-event timestamp
alone do not change a fingerprint.

`next` is a suggestion with the right shape, never an action the tool takes. Choosing among
`also` answers, supplying `needs`, and running the call are the operator's.

## Who an item waits for

An item waits for the **operator** when the act that settles it needs operator authority, when a
decision for the operator is open on it, or when a person must act outside Orbit (a sign-in, a
host no one serves). It is **held** when someone holds it on purpose. Otherwise an **agent**, or
Orbit itself, settles it. What Orbit cannot classify is `operator`: an item too many is seen,
one too few is missed. Every new kind takes its value from this rule.

One exhaustive match over `kind` and typed `detail` (`app/attention/awaited_party.rs` in `orbit-core`)
derives the value, never the words of a reason; a new kind does not compile without one. The
`host_unhealthy` rule is in `orbit-common` (`governance/attention/host.rs`), so the federated
aggregator applies it to the items it builds. An item
with `detail.decision_awaits_operator` is `operator` whatever its kind. Otherwise:

| Kind | `operator` | `agent` | `held` |
|---|---|---|---|
| `decision_open`, `act_open`, `act_failed`, `blocked`, `drain_breaker_open`, `delivery_stale_base` | always | | |
| `run_failed`, `run_stuck`, `parked_lock`, `friction_untriaged`, `provider_limit_wait`, `final_recovery_wait`, `routine_tripped` | | always | |
| `held_ready`, `drain_paused` | | | always |
| `pilot_warning` | | `detail.held` false | `detail.held` true |
| `pilot_hold` | `stable_tier_breaking`, `operator_validation`, `host_operational`, `native_os` | `pilot_duplicate`, `pilot_already_landed`, `pilot_assessment_stale`, `pilot_footprint_unresolved` | |
| `review_waiting` | `approval`, `completion_hold`, `review_budget`, `unmet_criteria_held`; a `delivery_hold` that only a new or resumed delivery settles | a `delivery_hold` that a repair or a later pass settles (below) | |
| `review_delivery_stalled` | landing stopped with a green base (the retry is an operator act), `delivery_cancelled`, or any other unclassified blocker | `landing_stopped` with `base_green` false, `conflict`, or `failed_checks` | |
| `merge_settlement_refused` | `unmet_criteria_held`, `unverified_merged_head`, `not_approved`, `approval_insufficient` (approving, linking and reconciling are operator acts); `settlement_refused` with `detail.operator_act` | `settlement_refused` without `detail.operator_act` | |
| `claim_stale` | no live run | `detail.run_alive` | |
| `ci_red` | its repair waits for an OS no serving host has | otherwise | |
| `host_unhealthy` | a genuine sign-in check (`detail.sign_in_needed`), credential/auth configuration (`detail.credential_config_needed`), or work that stands still (`detail.work_stopped`, [conditions](../2_design.md#which-entries-wait-for-the-operator)); `detail.sign_in_work_stopped` is true only when a sign-in check itself stops work | otherwise | |
| `notice_open` | `warn` | `incident`, `info` | `maintenance` |
| `resident_stalled` | an unfilled seat or a disabled cycle routine | otherwise | |

A `settlement_refused` item carries `detail.operator_act` when an operator step stands against it:
`check_proof` (required or hosted checks lack passing proof), `completion_hold` (the refusal reason
names the active hold by its summary or says `The operator answers the hold:`), `open_decision` (the refusal reason says `an operator decision is still open` or `The operator answers the decision`, and a current open request awaits the operator),
`review_certificate` (no review certificate covers the merged head) or `recover_claim` (the
refusal names `recover-claim` and an open `handed_off` claim is observed). For `settlement_refused`, an
unrelated active hold or open decision does not set `detail.operator_act` by itself. If no other
operator step is named, the item awaits `agent` and keeps `orbit task settle-merged <id>` in `next`,
with `orbit.task.show` in `also`.

A held delivery (`review_waiting` with `detail.waiting_on: "delivery_hold"`) is `agent` for
`delivery_repair_dispatched`, `delivery_landing_conflict`, `delivery_base_checks_pending`,
`base_chase_exhausted`, `delivery_check_evidence_inconclusive`,
`delivery_runner_or_network`, `delivery_origin_unavailable`,
`delivery_dependency_not_delivered`, `delivery_check_runs_absent` and
`delivery_landing_repair_requeue`. Every other code, and one Orbit cannot read, is `operator`.
(`review_hold::delivery_refusal_code` currently selects only `delivery_*` codes on held runs,
so `base_chase_exhausted` is classified as `agent` in `awaited_party.rs` but not emitted as a
`delivery_hold` item.)

### Who a gap could miss

In the full envelope, every `degraded` entry carries `awaits` too: whose items could be missing from the read. The [short view](#short-view)'s `degraded` entries have no `awaits`. It is
`agent` or `held` only when every item of the entry's kind waits for that party, taken from the
same rule per kind as the items (`run_failed` is `agent`, `held_ready` is `held`). A kind whose
value depends on the detail, a kind Orbit does not know, a host scope, a `response_truncated`
cut and an entry from a host that predates the field are `operator`. An `item_cap` entry knows
what it dropped: it is `operator` when an operator item was among them, else `agent`, else
`held`. So a
reader may call a read complete for the operator when no entry says `operator`. Nothing is left
out of `degraded`.

`awaits` is not part of the fingerprint: adding it, or a host learning to say it, marks no item as
changed.

## Severity

Severity is derived, never stored, by one rule applied per kind:

```
severity = min(ceiling(kind), raise(base(kind), age, conditions))
```

`age` raises the base by one level at each age threshold (24 and 72 hours), starting from the `since` time. `conditions` are the explicit raises in the table.
A kind never exceeds its ceiling. `critical` is reserved for conditions that stop other work
and are not waiting on a single task.

| Kind | Base | Ceiling | Explicit raises |
|---|---|---|---|
| `pilot_warning` | medium | high | high when a finding is a contract conflict; pinned to `low` regardless of age or `contract_conflicts` when operator-held (`detail.held == true`, set when the task opts out of auto-approval via tag or carries a `hold` record) |
| `pilot_hold` | medium | high | high when another task lists this one in `blocked_by` |
| `blocked` | high | high | none |
| `decision_open` | medium; low for gate `plugin_request` | high | request `risk_tier` `irreversible`, `authority` or `spend`, except for gate `plugin_request` (see below); and one level when `expires_at` is within 6 hours |
| `act_open` | medium | high | every `act_request` carries `authority` tier, so items surface at `high`; `refs` carries `decision_id` and `task_id`, `detail` carries `gate`, `act_count`, `question` (Orbit's own question string, never `request.summary`), optional `target_task` (`id` and nullable `title`) and optional `filer` |
| `act_failed` | high | high | none; `refs` carries `decision_id` and `task_id`, `detail` carries `gate`, optional `entry`/`words`, `state`, optional `run_id`/`code`, and optional `filer`; `expires_at` is omitted because the request is already answered |
| `review_waiting` | low for `approval`, `completion_hold` and `unmet_criteria_held`; medium for `delivery_hold` and `review_budget` | high | `review_budget` and `delivery_hold` start at medium |
| `review_delivery_stalled` | medium | high | 30 minutes qualifies a PR condition. Severity follows the regular age thresholds |
| `merge_settlement_refused` | medium | high | none; `refs` carries `task_id` and `pr_number`, `detail` carries `code`, `pr_number`, `head_sha` and optional `merge_commit` and `operator_act`, and severity follows the regular age thresholds |
| `run_failed` | medium | high | high when `detail.held_claim` is true (a live claim; a settled claim does not raise severity) |
| `run_stuck` | medium | high | high when the run holds a claim |
| `claim_stale` | high | high | none |
| `delivery_stale_base` | medium | high | none |
| `ci_red` | high | critical | critical after the age thresholds are both passed |
| `friction_untriaged` | low | medium | none |
| `host_unhealthy` | high | critical | critical when the host owns an in-scope workspace and a default `orbit doctor` workspace check on it that is not marked slow errors, or when the federated read cannot read it or it is skewed (the owner's unreachable or version-skew item); a doctor result that only warns stays high, whoever owns the workspace, so warnings never outrank work-stopping conditions. Or when its failure is the reason another item is degraded |
| `resident_stalled` | medium | high | none; a stalled mandate fingerprints the stall reason, `last_checkpoint_at`, and the routine state (`cycle_routine_disabled`, `cycle_routine_name`); an unfilled seat (`detail.kind` `seat_unfilled`) fingerprints the seat and the stall reason, with the same base, ceiling and age ladder |
| `routine_tripped` | high | high | none; fingerprint state is `tripped_at` and `trips`, so a re-opened breaker after a failed trial is a new episode |
| `drain_paused` | medium | medium | none; fingerprint state is the pause's `since` |
| `drain_breaker_open` | high | high | none; fingerprint state is the newest failure's `since` |
| `held_ready` | low with a hold recorded; medium with none | low with a hold recorded; high with none | a recorded hold never rises (no age rule); with none, the age ladder from `since`. `reason` is the hold's `reason` and `until`, or `tagged no-drain with no hold recorded`; `detail` carries `task_hold` (the record or `null`) and `ready_since`; fingerprint state is whether a hold is recorded, its `set_at` and a digest of its `reason` and `until` |
| `provider_limit_wait` | low | high | the age ladder from `since`. `reason` names the crew, provider, reset and host; `detail` carries `crew`, `provider`, `reading`, `resets_at`, `host`, `pool_drawn` and `waiting_since`; fingerprint state is the crew, `resets_at` and host |
| `final_recovery_wait` | low | high | the age ladder from `since`; `detail` carries `after`, `reason` and `expires_at` |
| `parked_lock` | medium | high | the age ladder from `since`. `reason` names the holder's state and the blocked tasks; `detail` carries `parked_as`, `parked_since`, `blocked` (up to 20) and `blocked_count`; fingerprint state is the holder's status, `parked_as` and the blocked ids |
| `notice_open` | `warn` and `incident` high, `maintenance` medium, `info` low (residents' status lines excluded) | critical | one step higher when the linked task is terminal but not `done`, or when the notice expires within 2 hours. This kind's severity is the notice rule in [notice-delivery](../../fleet-notices/specs/notice-delivery.md#attention-kind), not the age-bump ladder; its fingerprint state is `revision`, effective `status` and severity, with `refs` carrying `notice_id` and the linked `task_id`, `reason` the notice title, and `since` its `opened_at` |

**`plugin_request` precedence.** Core fixes every `plugin_request` at `authority` tier by
construction ([human-decision-channel §12.6](../../human-decision-channel/2_design.md#126-auto-answer-policy-human-only-authority-tier)),
so the tier carries no urgency signal and the `authority` raise does not apply to an
unfolded `plugin_request` `decision_open` item. Precedence, in order: base `low`; age raises
one level at 24 and 72 hours; an `expires_at` within 6 hours raises one further level; the
`high` ceiling caps the result. Observable severity: a fresh request with distant expiry is
`low`; at 24 hours `medium`; at 72 hours `high`; a fresh request expiring within 6 hours
`medium`, and `high` once it is also 24 hours old. An ordinary `authority` request of any other gate
(for example `resident_authority` or `script_grant`) keeps the table rule: `high` at age
zero with distant expiry. A `plugin_request` folded into a subject item changes neither that
item's severity nor its kind.

The thresholds, the 48-hour run window, the 120-minute stuck bound, the 60-second CI cache, the
10-second source timeout and the 200-item workspace cap are fixed; the `[attention]` table that
set them was deprecated by [ORB-22808]. Severity is part of the fingerprint, so an item that ages from medium to high re-surfaces
once in a delta feed ([attention-cursor](./attention-cursor.md)).

Ordering of the list: `severity` descending, then `since` ascending (`null` last), then `id`.

## Response envelope

```json
{
  "schema_version": 1,
  "generated_at": "2026-11-01T22:10:03Z",
  "candidate_read": true,
  "filters": { "workspace": ["orbit"], "kind": ["pilot_warning", "blocked"], "severity": "medium" },
  "items": [ ],
  "counts": { "matching": 4, "returned": 4, "truncated": false,
              "by_kind": {"pilot_warning": 3, "blocked": 1},
              "by_severity": {"high": 1, "medium": 3} },
  "cursor": { "next": "atc1.…", "status": "none" },
  "hosts": [ { "machine_id": "hm_…", "name": "dk-server-2", "reachability": "reachable" } ],
  "acknowledged": [ { "machine_id": "hm_…", "name": "dk-server-3", "reason": "…",
                      "set_by": "…", "since": "…", "until": "…" } ],
  "degraded": [ { "scope": "workspace:orbit", "kind": "ci_red", "code": "source_unavailable",
                  "message": "GitHub authentication missing" } ],
  "message": "4 items need attention"
}
```

- `candidate_read` is present with value `true` only on an aggregator candidate read; public
  responses omit it. The counts describe different stages in the two modes:
  - On a candidate read, `counts.matching` is the post-filter count before the per-workspace
    item cap, `counts.returned` is the number of items in `items`, and `counts.truncated` is
    true only when that cap dropped items. The public response limit and cursor do not apply.
  - On a public response, `counts.matching` is the ordered set after per-workspace source caps
    and the cursor but before the public `--limit`, `counts.returned` is the number of items
    in `items`, and `counts.truncated` is true when the public limit dropped items.
  The candidate-read shape, cap, and completeness rules are specified in
  [attention-federation](./attention-federation.md#candidate-read); public limit semantics are
  specified in [attention-filters](./attention-filters.md#public-response-limit).
- A user MCP session that supplies the reserved `candidate_read` input receives the usage
  error `candidate_read_not_permitted`, defined in
  [attention-federation](./attention-federation.md#candidate-read).
- `filters` echoes the resolved filters (workspaces as `{id, name}`), so an empty or surprising
  result is explainable.
- `cursor.status` is `none` (no `since` supplied), `accepted`, `expired`, `invalid` or
  `unsupported`; see [attention-cursor](./attention-cursor.md).
- `hosts` is present when more than the local host was in scope.
- `acknowledged` lists registered peers skipped because an operator marked them offline (`machine_id`, `name`, `reason`, `set_by`, `since`, and optional `until`); omitted when empty. See [attention-federation](./attention-federation.md#unreachable-hosts-are-items).
- `others` is present only on a public response to a read that selects `awaits`: `by_kind`
  counts the items that pass every other filter but wait for another party, and `incidents`
  holds the open incident notices among them as whole items. On such a read, `counts.cut_places`
  names the workspaces (or hosts) of asked-for items the public limit left out.
- `degraded[].awaits` (full envelope only) says whose items could be missing
  ([Who a gap could miss](#who-a-gap-could-miss)).
- `degraded[].code` is one of `capability`, `source_unavailable`, `source_timeout`, `item_cap`
  (per kind and workspace), `response_truncated` (a destination body the aggregator could not
  take as a complete candidate read;
  [attention-federation](./attention-federation.md#completeness)), or
  `unreachable_destination`, `tool_not_on_this_host`, `attention_read_refused` (per host, the federated routing
  identities of [attention-federation](./attention-federation.md)). When a source degrades per
  subject rather than for the whole workspace (such as a `ci_red` workflow with missing branch
  history), `degraded[].subject` carries the stable subject identity: `id:<workflow_id>` for any
  supplied workflow ID, numeric or nonnumeric, otherwise `name:<workflow>` or `run:<run_id>`.
- **Empty is explicit.** With no items, `message` is `Nothing needs attention` followed by the
  hosts and workspaces actually read (`hosts read: …`, `workspaces read: …`). When neither
  was read it says `no host or workspace was read`. When `degraded` is non-empty the message
  is instead `No items found; N sources could not be read` followed by that same scope, so an
  empty list is never read as all clear while a source was blind. An accepted cursor with
  nothing new uses `No new or changed items (N unchanged)` and the same scope.
- Output follows the global `--format` / `--json` modes. For the full envelope, `table` shows each item as a block
  headed by its severity, kind, workspace, reference and age, then `Reason:` and, when the item
  has one, `Next:` lines carrying `next.command`; `plain` (and piped output) emits one
  tab-separated record per item, `SEVERITY KIND [HOST] WORKSPACE REF AGE REASON`, with
  `next.command` as a final field present only when the item has one, and the global `--header`
  adds the labelled header row; `json` and `ndjson` emit the envelope (ndjson emits one
  item per line, then a final `{"summary": …}` line carrying `counts`, `cursor`, `degraded`, and
  optional `acknowledged` and `wait`). The compact `view: "short"` output is in [Short view](#short-view).

### Short view

`view: "short"` returns a compact projection of the same read. The filters, item set, ordering
and cursor are the full envelope's; only the shape changes. `view` is an MCP input, and the CLI
`--short` flag sets it. The `wait` subcommand ignores `--short`. A candidate read between hosts
(`candidate_read`) is never projected.

The short envelope carries `counts` and `cursor` in their full shape, `degraded`, `items`, and
`wait_grant` when `wait_grant: true` was also supplied. It omits `schema_version`,
`generated_at`, `candidate_read`, `filters`, `hosts`, `acknowledged`, `others` and `message`.

Each short `degraded` entry is `{scope, kind, code}` only: no `message`, `awaits` or `subject`.

Each short item is `{severity, kind, awaits, workspace, host, ref, age_s, reason}`:

- `workspace` is the workspace name, or its id when unnamed; `null` for a host-level item.
- `host` is the host name, or its machine id; always present.
- `ref` is the first of `task_id`, `notice_id`, `friction_id`, `run_id`, `claim_id`, `routine` and
  `seat` found in `refs`; `act_open` and `act_failed` check `decision_id` first. `null` when none is found.
- `age_s` is the whole seconds since `since`, and `null` when the onset is unknown.
- `reason` is the full item's `reason` with whitespace runs collapsed to single spaces.
  `reason_full` is not carried.

Not carried: `id`, `fingerprint`, `since`, `refs`, `task`, `detail`, `cause`, `answers`,
`expires_at`, `next` and `reason_full`, and the `{id, name}` and `{machine_id, name}` objects
of the full item.

`orbit attention --short` prints, by output mode:

- `table`: one line per item, `SEVERITY KIND WORKSPACE REF [AGE] — REASON`. Workspace and ref are
  omitted when empty, and `AGE` is whole hours (`5h`), omitted when `age_s` is `null`. Then one
  summary line: `N items (critical: a, high: b, …); degraded: 0`, or `degraded: N (scope kind:code, …)`
  when sources were unreadable. Only non-zero severities are listed. When the public limit cut
  items, the count reads `returned/matching items` and the list ends with `truncated`.
- `plain`: one tab-separated record per item, `SEVERITY KIND WORKSPACE REF AGE REASON`, with no
  host and no `next` field. The global `--header` adds those six labels above the records when
  there is at least one item. The same summary line follows as plain text.
- `json`: the compact envelope object, as `view: "short"` returns it.
- `ndjson`: one compact item per line, then a final `{"summary": …}` line carrying `counts`,
  `cursor` and `degraded`, plus `wait_grant` when minted.

## Agent Signature

Specified by claude in [ORB-21164].

## Task References

- [ORB-21164] — specified the attention item contract
- [ORB-22808] — fixed the attention bounds at their defaults and deprecated the `[attention]` keys
- [ORB-25254] — let a live resident cycle read the runtime kinds and host health for its covered workspaces

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

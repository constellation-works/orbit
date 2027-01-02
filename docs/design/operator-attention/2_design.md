---
title: Operator Attention — Design
owner: claude
created_date: 2026-11-01
updated_date: 2027-01-02
last_validated: 2026-12-05
status: Draft
feature: operator-attention
doc_role: design
type: design
summary: "Design of orbit attention: derived-view architecture, code placement, tool and CLI surface, configuration, relationship to existing reads, and implementation slices"
tags: [operator-attention, operator-ux]
paths: ["crates/orbit-core/src/app/attention/**", "crates/orbit-types/src/tool/attention.rs", "crates/orbit-common/src/governance/**", "crates/orbit-cli/src/command/**", "crates/orbit-mcp/src/federated/**"]
related_features: [operator-attention, human-decision-channel, federated-mcp, host-registry, distributed-drain]
related_artifacts: [ORB-21164, ORB-21171, ORB-29623]
---

# Operator Attention — Design

This document describes how `orbit attention` fits together and where it lands in the code.
The task-level feed, local scopes, filters, cursor and shared configuration are implemented in slice 1; federation and `host_unhealthy` in slice 4. Slice 2 implements the runtime sources; slice 3 implements the provider and record sources (`ci_red`, `friction_untriaged`). The prescriptive contracts live in the specs:
[attention-item](./specs/attention-item.md) (kinds, schema, severity),
[attention-filters](./specs/attention-filters.md),
[attention-cursor](./specs/attention-cursor.md) and
[attention-federation](./specs/attention-federation.md). Later sources added
`review_delivery_stalled`, `merge_settlement_refused`, `delivery_stale_base`,
`notice_open`, `resident_stalled`, `routine_tripped`, `drain_paused`,
`drain_breaker_open`, `held_ready`, `provider_limit_wait`, `final_recovery_wait`,
`parked_lock`, `act_open` and `act_failed`; §3 maps their modules. Acknowledge and snooze now have an
accepted follow-up scope in [signal-acknowledgement](../_archived/signal-acknowledgement/1_overview.md),
but its implementation is parked in `someday`; the dashboard now reads the same
feed (`GET /api/attention`, `GET /api/attention/items/{id}/next`, `POST /api/attention/items/{id}/next/run`,
`crates/orbit-web/assets/dashboard/js/attention.js`; see [user-interface 2_design.md §9d](../user-interface/2_design.md#9d-attention)),
while notifications and plugin-contributed kinds remain in [3_vision.md](./3_vision.md).

## 1. A derived view over existing state

`orbit.attention` is a `read_only` tool. On each call it reads existing records and returns
the list of conditions that currently hold. The implemented attention query has no inbox, item
table, cursor store or background job. Three properties follow and are tested as invariants:

- **Resolution is the source's.** An item disappears the moment its source condition stops
  holding: the task is re-piloted clean, the decision is answered, the run is superseded, the
  claim is settled. Nothing needs to "close" an item, and nothing can leave one stale.
- **One condition, one item.** The same underlying fact never appears twice. An open decision
  request folds into the item it decides ([attention-item](./specs/attention-item.md#kinds-and-sources-of-truth)).
- **Same inputs, same list.** Derivation is deterministic given the stores and `generated_at`;
  time-dependent outputs are `age_seconds`, condition thresholds (including reservation expiry
  and the stuck-run bound) and severity. Fingerprints cover condition state and severity, never
  elapsed time itself.

The kinds were chosen from conditions that already exist in Orbit's records and already have
a resolving action. A condition without a source (a stall detected by heartbeat, a notion of
"important" proposed task) is not a kind in v1; adding one means first giving it a source.

## 2. Derivation pipeline

For one workspace on one host:

```
scope ─▶ select kinds ─▶ read sources ─▶ derive items ─▶ fold ─▶ severity ─▶ fingerprint
```

- **Sources** are small adapters, one per kind, each wrapping the predicate the existing
  surface already uses (`held_pilot_warnings`, `pilot_admission_hold`, `triage_candidacy`,
  `decision_requests_from_history`, the claim inspection, the friction store). The adapters
  call these; they do not re-implement them. For readable pilot evidence both surfaces
  share the same classifier (`task_pilot_warnings` / `classify_warning_audit` over the
  resolved receipt audit, reached as `held_pilot_warnings` by the list residual and as
  `observe_held_pilot_warnings` by `derive_pilot_warning`), so
  `orbit attention --kind pilot_warning` and `orbit task list --pilot-warnings` agree on
  every such task. Two documented exceptions remain. One is a task assigned to a configured
  human crew: `derive_pilot_warning` emits no attention item for it, while
  `held_pilot_warnings` (`orbit task list --pilot-warnings`) still lists it. The other is
  unavailable pilot evidence: when a proposed agent-crew task's latest pilot receipt points
  at an assessment artifact that is missing, unreadable, or does not match the receipt, the
  explicit `--pilot-warnings` listing residual (`app/task/row.rs`, via
  `task_pilot_warning_findings` / `observe_task_pilot_warning_findings` in
  `app/task/pilot/promotion.rs`) keeps the task listed with a per-task
  `pilot_assessment_unavailable` warning finding, degrading only that task's readout; the
  Attention task adapter instead fails to hydrate that subject (`hydrate_task_subject` in
  `app/attention/source/read.rs`, whose `observe_task_pilot_comments` receipt resolution
  errors) and contributes a `pilot_warning` `source_unavailable` degraded entry for the
  task instead of an item for it. Where a source has
  to be made reusable (some are `pub(crate)` or `pub(super)`), the slice widens it minimally
  and adds the shared predicate's regression check at the public boundary.
- **Fold** merges decision requests into subject items (one pass over the derived list).
- **Severity** applies the per-kind rule table; **fingerprint** hashes the per-kind state.
- Task-level adapters share one pass over the task index: a single task-envelope read gives
  status, tags, crew and orchestrator for filtering, and only tasks in a status a kind can
  occupy (`proposed`, `blocked`, `review`, and `backlog`/`proposed` for holds) are hydrated for
  comments or history. The existing `--pilot-warnings` residual in
  `app/task/row.rs` already does the per-proposed-task comment read; the adapter
  reuses it rather than adding a second scan.

Failures are per source: an adapter that errors or times out contributes a `degraded` entry
for its kind and workspace and the rest of the list is returned.

## 3. Placement in the code

Layering follows [ARCHITECTURE.md](../../../ARCHITECTURE.md); no new cross-crate dependency is
needed, which the slice verifies before it merges.

| Concern | Location |
|---|---|
| `AttentionItem`, `AttentionKind`, `AttentionSeverity`, `AttentionNext`, `AttentionEnvelope`, `AttentionCursorStatus` types | `crates/orbit-types/src/tool/attention.rs`, re-exported by the existing `tool` domain |
| The operation spec: tool `orbit.attention`, CLI `orbit attention`, filter params, description | `crates/orbit-common/src/governance/attention/registry.rs` (operations-as-data; no clap or runtime types) |
| Derivation, folding, severity, local multi-workspace aggregation and the candidate read | `crates/orbit-core/src/app/attention/` (`source/` for task and shared item/subject reads, with `source/stalled_review.rs` for `review_delivery_stalled`, `source/merge_settlement.rs` for `merge_settlement_refused`, `source/held_ready.rs` for `held_ready`, `source/provider_limit_wait.rs` for `provider_limit_wait` and `source/parked_lock.rs` for `parked_lock`; `runtime_source/` for runs and claims (`read.rs` reads the run and claim sources); `query.rs` for the candidate read; `stale_base_source.rs` for `delivery_stale_base`; `provider/` for CI; `notice_source.rs` for notices, friction and residents; `routine_source.rs` for breakers; `drain_keeper_source.rs` for standing drain; `host.rs` for host health; `next_run.rs` for dashboard next-step cards and presses) |
| Filters, cursor codec and fingerprint, and the public page (ordering, delta, limit, cursor minting) | `crates/orbit-common/src/governance/attention/` (`filter.rs`, `cursor.rs`, `page.rs`), beside the operation spec, so the local derivation and the federated aggregator apply one implementation |
| `orbit doctor` workspace checks for `host_unhealthy`, the slow ones left out | `WorkspaceCatalog::attention_doctor_checks` in `orbit-cmd` calls Core's `app::doctor::attention_workspace_doctor`. The registry catalog supplies the `DoctorHost` adapter and the environment. |
| Tool registration, MCP read-only annotation, scope | the operation spec's `mcp_scope: WorkspaceRequired` for a bound session; `crates/orbit-tools/src/mcp/annotations.rs` lists `orbit.attention` as `READ_ONLY` |
| Authorization | a catalog entry allowing `Agent` and `Operator`; the runtime kinds check capability themselves and degrade ([attention-item](./specs/attention-item.md#kinds-and-sources-of-truth)) |
| Cross-host fan-out and merge | `crates/orbit-mcp/src/federated/attention_aggregate.rs` (the same federated client the CLI's routed calls use; `orbit attention` reaches it from `host_route/preflight.rs`) |

The core derivation function is a pure function of a runtime handle and a filter. The CLI,
the MCP tool and the dashboard (`GET /api/attention`, `GET /api/attention/items/{id}/next`,
`POST /api/attention/items/{id}/next/run` in `crates/orbit-web/src/api/attention.rs`, rendered by
`crates/orbit-web/assets/dashboard/js/attention.js`) are thin callers of it, so every surface
reads the same feed.

## 4. Surfaces

- **Tool**: `orbit.attention`, `read_only`, with the public item filters in
  [attention-filters](./specs/attention-filters.md) in snake_case and the envelope in
  [attention-item](./specs/attention-item.md#response-envelope). MCP also accepts `wait_grant`
  for the shell-wait flow ([ORB-25277]). Seeing an item never changes it; every `next` is advice. The
  federated aggregator's destination hop adds the reserved `candidate_read` input, which is
  not a filter, has no CLI flag, and is refused for every other caller
  ([attention-federation](./specs/attention-federation.md#candidate-read)). `wait_grant`,
  `candidate_read` and `view` are not public item filters. `view` (`full`, the default, or
  `short`) selects the compact response shape, which the CLI `--short` flag sets
  ([short view](./specs/attention-item.md#short-view)).
- **CLI**: `orbit attention [filters]` in the *Observe* group beside `doctor` and `log`, with
  the global `--format` / `--json` modes, and `--short` prints the compact
  [short view](./specs/attention-item.md#short-view). Help text and errors stand alone: no source paths,
  no task or friction ids in help, and the kind names are the user-visible vocabulary.
- **Shell wait**: `orbit attention wait --since <cursor>` blocks without a model turn and is
  admitted only with a short-lived grant a capability-holding session mints through the MCP-only
  `wait_grant` input ([decision](./4_decisions.md#a-shell-waits-on-attention-only-through-a-grant-its-own-session-mints)).
- **MCP**: one tool, no new transport. Annotated read-only so clients may auto-approve it.
  It belongs to `tasks-read`, so the operator, manager, resident, agent and reader roles
  all serve it, as does the default surface. Roles select tools independently of capability:
  Agent and Operator sessions can both read task-level kinds, and bound sessions still
  refuse scope widening.
- **Goldens**: CLI help and the MCP tool text are golden surfaces; the slice that adds them
  runs `make goldens`.
- **Skill**: the `orbit` skill's reference lists `orbit attention` as the first check for an
  orchestrator or on-call session (skill docs are edited under
  `crates/orbit-core/assets/skills/` and synced, per the workspace guide).

### Which entries wait for the operator

Every item says who it waits for in `awaits`: `operator`, `agent` or `held`. **For you** reads
the `operator` items alone. An item waits for the operator when:

- settling it needs operator authority, or a decision for the operator is open on it;
- a person must act outside Orbit, such as a sign-in or a host no one serves;
- a host condition asks for a genuine sign-in (`detail.sign_in_needed`), needs credential or auth
  configuration (`detail.credential_config_needed`), or leaves work standing
  (`detail.work_stopped`), below;
- Orbit cannot classify it. A gap in a read that cannot be judged counts the same way.

Otherwise an agent or Orbit settles it, or someone holds it on purpose. The rule for each kind is
in [attention-item](./specs/attention-item.md#who-an-item-waits-for).

A host warning that needs nobody stays in the attention list with `awaits: agent` and on
**Health**; **For you** neither lists nor counts it. Doctor items classify each check separately
and list their check names in `detail.sign_in_checks`, `detail.credential_config_checks` and
`detail.work_stopping_checks`:

- `detail.sign_in_needed` is true only for `provider-auth:<account>` rows and `github-auth` rows
  whose diagnostic reports a missing or refused credential (never for `env-pass-dropped`,
  `claude-worker-token`, bare `provider-auth` inspection errors, or `github-auth` warnings with
  unverified writes, permission refusals or transient probe failures).
- `detail.credential_config_needed` is true for those non-sign-in credential and auth configuration
  checks, keeping them operator-visible without prompting to log in.
- `detail.sign_in_work_stopped` is true only when a sign-in check itself stops work, so a mixed
  report with an unrelated error never attributes blocked work to sign-in.

Work stands still when:

| Host condition | Work stands still |
|---|---|
| a doctor check | it errors, or it is `pull-protocol` (the pull drain ended on a protocol skew) or `pull-settlements` (nothing delivers them on a timer) |
| a host that could not be read | it owns a workspace the read covers |
| a host on another build | it and this host are owner and follower of a covered workspace, and they do not report the same pull protocol |

The transport does not type an SSH sign-in failure apart from a host that is down, and the rule
never reads the words of a reason. Such a host that owns nothing is not listed on **For you**,
though the page still names it as not answering.

A read that selects `awaits` also says what it left to the others: `others.by_kind` counts them,
and `others.incidents` carries the open incident notices. The dashboard passes `awaits` through
`GET /api/attention` and reads up to the largest public page, 500. When even that cuts,
`counts.cut_places` names the workspaces or hosts of the items left out. A host that predates
`awaits` refuses the tool input, so the federated aggregator never sends it there and filters the
merged items itself. An older dashboard ignores the query and returns every item, which **For you**
filters.

A `decision_open` item about a proposal carries `detail.listed_start` with the task's `version` when
one answer for several proposals would start it now. The list's own conditions decide that
(`may_start_in_a_list`), and they are read again when the answer is given.

## 5. Configuration

The bounds below were an `[attention]` table of optional keys. [ORB-22808] fixed each at its
default; the keys were deprecated and ignored until 2026-12-08 and are now ordinary unknown settings.

| Former key | Fixed value | Meaning |
|---|---|---|
| `cursor_ttl_hours` | `24` | Cursor validity after `issued_at` |
| `age_bump_hours` | `[24, 72]` | Age thresholds that raise severity |
| `run_window_hours` | `48` | How far back `run_failed` looks |
| `run_stuck_after_minutes` | `120` | Wall-clock bound for `run_stuck` |
| `ci_cache_seconds` | `60` | Provider-read cache per workspace |
| `source_timeout_seconds` | `10` | Per-source read bound |
| `fanout_budget_seconds` | `20` | Outer deadline for a cross-host call |
| `per_workspace_item_cap` | `200` | Items kept per workspace; a candidate read also retains operator items past position 200 up to the workspace's first 200 operator items overall |

The eight former keys are now fixed constants in code (for example `ATTENTION_CURSOR_TTL_HOURS` in `crates/orbit-common/src/governance/attention/cursor.rs` and the `ATTENTION_*` constants in `crates/orbit-core/src/app/attention/query.rs`); [ORB-22808] left each key deprecated and ignored until 2026-12-08; they are now ordinary unknown settings. No setting is changed by querying attention, and there is no supported `attention.<key>` readback of an effective value.

Slice 1 consumed cursor TTL, severity thresholds and item caps from the former settings; slices 2–4 consume the remaining fixed values for runtime, provider and fan-out behaviour.

Configuration no longer changes thresholds; the fixed values govern them. It does not add kinds, change `next`, or change what
counts as a condition; those are code and spec, so two operators' lists mean the same thing.

## 6. Slices

[ORB-21164] designed the feed and filed its slices. Each slice ships a usable feed. The owner dropped the session hook; [ORB-21165] is archived and is not a dependency or deliverable. Dependencies run top to bottom. Task ids are in Task
References below; all four implementation tasks are done.

1. **Done — tool, CLI, filters and cursor over the task-level kinds** ([ORB-21168]). Item types and schema;
   `pilot_warning`, `pilot_hold`, `blocked`, `decision_open` (with folding) and
   `review_waiting`; severity and `next`; every filter in the filter spec; fingerprint and the
   `--since` cursor; single-workspace and local `--all`; goldens, skill reference and docs.
   Owned the shared `[attention]` configuration while the §5 keys were live; after [ORB-22808] the bounds are fixed constants (§5) with no competing schemas.
2. **Done — runtime kinds: `run_failed`, `run_stuck`, `claim_stale`** ([ORB-21169]). Capability-gated sources with
   `degraded` reporting for sessions without the Operator capability; liveness check
   documented per platform (the probe and its limitations are described below). Consumes the shared §5 fixed values. Depends on slice 1.
3. **Done — provider and record kinds: `ci_red`, `friction_untriaged`** ([ORB-21170]). Adds the cached provider
   read and the friction adapter; offline degrade. Consumes the shared §5 fixed values. Depends on slice 1.
   The provider read stays behind `github.run.list` (Orbit stays generic); freshness binds to the
   fetched `origin/<base>` head ([ORB-21680]), pending or unknown observations are not green, and `since` is the
   failing run's `updated_at` (or its `created_at` when no usable update time is supplied), labelled as an
   onset-time proxy by `detail.since_source`, because the provider projection supplies no exact completion timestamp.
4. **Done — federation and `host_unhealthy`** ([ORB-21171]). Authority-per-host derivation, the cross-host
   fan-out and merge, unreachable hosts as items, session-binding refusal, the
   federated-mcp doc amendment, and the local doctor / drain-probe sources for
   `host_unhealthy`. The fan-out hop is the candidate read in
   [attention-federation](./specs/attention-federation.md#candidate-read): the slice calls
   that shape and does not merge a public page, produced by an omitted `limit`, as the
   destination's candidate set. Depends on slice 1; its unreachable-host item is useful
   before slices 2 and 3 land. It consumes the shared §5 fixed fan-out value.

5. **Done — held tasks: the optional hold record, `held_ready` and the dashboard**
   ([ORB-29623]; shipped in [ORB-29656], [ORB-29657] and [ORB-29658]). A task tagged
   `no-drain` may have a hold record with its reason and release condition, and a backlog
   task that only the tag keeps out of a drain becomes a `held_ready` item. The dashboard
   task detail shows the hold's reason and release condition; its tag control asks for both
   when adding `no-drain`. Tag-only writes remain valid: the planned refusal to add
   `no-drain` without a hold was dropped ([ORB-29662]). The contract, phasing and acceptance
   are in [task-hold](./specs/task-hold.md); the reasoning is in
   [the decision that keeps the hold optional](./4_decisions.md#a-hold-can-state-its-reason-and-no-drain-remains-optional).
   The kind first needed a source, as §1 requires of any new kind: the hold record is that
   source. Its two-hour bound is a fixed constant under §5. Depends on slice 1.

No session hook, automation, notification or live configuration change is authorized.

Slice 1 adds debug per-source timing instrumentation. The cost section of
[attention-cursor](./specs/attention-cursor.md#cost) records public read-boundary observations
from the real workspace; full per-source candidate derivation timings on the live owner remain
unmeasured.

## 7. Concerns & Honest Limitations

- **Recompute per call.** There is no incremental maintenance. The cost is bounded by task
  counts and, for `ci_red`, a cached network call. If a workspace grows to where a call takes
  seconds, the first fix is the shared task index, not a store of items.
- **No history, no "resolved" feed.** A derived view cannot say what used to be an item or
  how long it was open. Onset times exist only where a source records them; `host_unhealthy`
  often has none, and says so with `since: null`.
- **Thresholds are judgement.** The severity table and defaults are a first reading of how bad
  each condition is. They will be tuned from use; the fingerprint's inclusion of severity means
  a retune can re-inject items once.
- **Runtime observation never reconciles.** Run adapters read raw job-store rows, not the
  ordinary listing/show or resume planner (which can repair journals or interrupt runs).
  `run_failed` uses the newest submission per job and subject task, so a newer successful,
  pending or running attempt supersedes a failure. `run_window_hours` bounds failure history;
  active rows remain eligible for `run_stuck` beyond that window. Blocked items fold their
  referenced runs before runtime filtering. Run and claim kinds require Operator capability, with
  one workspace-scoped `degraded` entry per selected unreadable kind otherwise; `host_unhealthy`
  gets a single host-scoped entry instead. A live resident cycle (the trusted run binding
  names a `resident_cycle_pipeline` run holding its mandate's live grant) reads them read-only
  for the workspaces its grant covers, and host health likewise; a workspace outside the mandate
  and any other agent session keep the `capability` entries.
  The session gains no write capability [ORB-25254].
- **`run_stuck` has no heartbeat.** `run_owner_liveness` compares the persisted pid/start token
  through the existing job owner classifier. Linux obtains stable process start identity from
  raw ticks in `/proc/<pid>/stat` and `/proc/sys/kernel/random/boot_id`, including the PID
  namespace in v3 tokens. A recorded v1 or v2 token still uses the wall-clock value derived
  from `/proc/stat`'s boot time and the start ticks.
  macOS reads libproc `proc_pidinfo(PROC_PIDTBSDINFO)` first, with a bounded UTC/C-locale
  `ps -o lstart=` fallback; legacy tokens use the existing legacy matcher. Both Unix paths
  use `kill(pid, 0)` as the fallback presence check: an unavailable identity probe with a
  present PID is not proof of death. A missing process or mismatched start token is stopped;
  a foreign PID namespace is unknown. Non-Unix liveness is unknown. Unknown identity still
  permits the wall-clock bound, never a dead-owner assertion. Pending rows without a recorded
  pid wait for the bound; running rows without an owner count as stopped. Only host-local run
  rows are probed. This detects dead owners before reconciliation records `Interrupted`, and
  live owners past `run_stuck_after_minutes`, but misses live wedged processes inside the bound, except a run
  stalled on its own memory limit ([memory stalls](specs/attention-item.md#memory-stalls)).
  These are existing platform paths, not a new heartbeat or process-control implementation.
  A run that declares a deadline (a drain's stamped/extended window, or an explicit input
  deadline/timeout) is instead bounded by that deadline: it reads as stuck only past the
  deadline plus the `run_stuck_after_minutes` grace, or when its pipeline `updated_at` / step
  activity has stalled for that bound; the fixed bound remains the fallback for runs that
  declare none [ORB-24862].
- **Claim inspection is diagnostic.** Only the workspace owner derives `claim_stale`, using
  the non-repairing inspection behind `orbit.drain.claims`. Unsettled claims qualify on expired
  reservation, absent/terminal host-local bound run, unresolved merge intent or invalidated
  landing, except a `handed_off` claim whose task is in `review` under a current review hold
  (`completion_hold`, `delivery_hold` or `unmet_criteria_held`) when the only diagnostics are
  expired reservation, absent or terminal bound run: `review_waiting` already shows that wait.
  A merge intent or invalidated landing still qualifies. A bound remote run's absence from the
  owner's store proves nothing and is not a diagnostic; that machine's recent report that the run is alive replaces recovery advice with
  inspecting the run. `since` is the inspection's last event time (`updated_at`). Advice says
  “possibly stale”; recovery is never called. `needs` uses exact tool keys `reason`,
  `request_key`, `expected_phase`, and `status` (operator chooses a lifecycle-valid status);
  the observed phase is exposed in `detail.phase`, not invented in the proposed input.
- **Resume advice is conservative.** Failed-run advice suggests generic resume only when
  a pinned or catalog definition is readable, no claim bound the run, input does not carry
  one-shot trusted-host/reconciliation/source-repair authority, and an interrupted run's owner
  is not confirmed alive. Other runs suggest inspection. The ordinary resume action retains
  all checkpoint, lineage and admission guards; attention never invokes its planner.
- **`review_waiting` uses settled evidence, or a current review hold.** Status must be `review`. Before the certificate, a newest delivery run that is still live (`pending`, `running`, `retrying`) yields no `delivery_hold` or `completion_hold` item (`current_review_hold` returns no hold), but it does not suppress a current unmet-criteria hold, which is checked separately and can still yield an item. A newest delivery run that ended `held` on a `delivery_*` refusal yields one item (`detail.waiting_on`: `delivery_hold`) naming the code, pull request and run, with that code's documented next step; `since` is the run's finish. That refusal is ignored when the task's history records, after the run finished, that its candidate was discarded (`candidate_discarded`), that the task was requeued (`operator_requeued`), or that a claim was handed off (`claim_handed_off`): a later machine can have delivered the task while this host still stores the old run. The checks below then apply in their present order, so a current completion hold is what the operator sees, including the next step for an open hand-off. A local run held after a hand-off or requeue still yields its own delivery hold. A read of the delivery run that fails is still returned as an error. Otherwise a current `completion.hold` yields one item (`detail.waiting_on`: `completion_hold`) naming the rule, field, pattern and matched value: on an unclaimed task (such as an owner-host delivery) `next` is to merge the pull request and approve the task (`--approve`); on an open `handed_off` claim for a local candidate `next` is to land the local candidate and recover the claim to `done` (`orbit task recover-claim`); and on an open `handed_off` claim for a pull request, the operator uses **Approve and merge** in the dashboard (**Delivery** or **For you**) for that exact version when offered (`review_hold.rs` currently emits no command or tool and still carries `"Review it, then merge it on GitHub."`, which applies when **Approve and merge** is not offered). Otherwise a current unmet-criteria hold with a readable report yields one item (`detail.waiting_on`: `unmet_criteria_held`) naming the reporting run with its `partial_only`, `landed` and `excluded` flags and the held criteria, and `next` is to inspect the hold and approve (or accept the partial shortfall only when `partial_only && landed && !excluded`; an excluded task keeps the inspect-and-approve prompt). When the unmet-criteria report is unreadable, the item still reports `detail.waiting_on` `unmet_criteria_held` with `partial_only`, `landed` and `excluded` all false, omits `detail.run_id` and `detail.criteria`, and `next` is to inspect the task (`orbit.task.show`). A delivery hold that still stands wins over a completion hold, and either wins over an unmet-criteria hold. With none of these holds, the review certificate must name the lineage’s latest attempt under its current reset, that attempt must be `Settled`, and no attempt may be `Open` or have `reviewer_running`. A passing verdict awaits approval; a nonpassing verdict with `remaining_at(now).seconds == 0` awaits a budget reset. `since` is the certificate’s `issued_at`. A `review` task with none of these holds and no review-gate certificate yields no item and no `degraded` entry: its review has not settled yet (not run, still running, or in owner landing), and a status or approval request alone is insufficient evidence of settlement. A stuck run behind it surfaces through the runtime kinds (`run_stuck`, `claim_stale`), not here. Real read failures still report `source_unavailable`: an unreadable delivery run, an unreadable artifact, an undecodable certificate, or a certificate whose lineage ledger is missing.
- **Pilot hold coverage follows the hold enum.** `pilot_hold` reflects the holds the pilot
  admission code knows. A new hold type that is not added to the adapter is invisible; the
  adapter matches the enum exhaustively so the compiler flags a new variant.
- **Fan-out adds a mux behaviour.** `orbit.notice.list` already has a separate workspace-less
  per-owner fan-out. Attention adds its candidate-read aggregation in
  `crates/orbit-mcp/src/federated/attention_aggregate.rs`; it is a distinct path. The notice
  aggregator's module comment calls for a future merge into a shared implementation.
- **Replica blindness.** A follower with its owner unreachable can show only its own runs
  plus a `host_unhealthy` item. That is intended: showing stale replica tasks as current would
  be worse.

## Task References

- [ORB-21164] — designed `orbit attention` and filed its slices
- [ORB-21165] — archived session-hook proposal; not a dependency
- [ORB-21168] — slice 1: tool, CLI, filters and cursor over the task-level kinds
- [ORB-21169] — slice 2: runtime kinds `run_failed`, `run_stuck`, `claim_stale`
- [ORB-21170] — slice 3: `ci_red` and `friction_untriaged`
- [ORB-21171] — slice 4: federation across workspaces and hosts, and `host_unhealthy`
- [ORB-21680] — made CI attention use the fetched base-branch head
- [ORB-25254] — let a live resident cycle read the runtime kinds and host health for its covered workspaces
- [ORB-24862] — bounded a run that declares a deadline by that deadline for `run_stuck`
- [ORB-25277] — added shell wait through a session-minted read grant
- [ORB-22808] — fixed the former `[attention]` bounds at their defaults and deprecated the keys
- [ORB-29623] — designed slice 5: the hold record and the `held_ready` kind
- [ORB-29656] — slice 5, phase 1: the hold record and the optional `hold` input
- [ORB-29657] — slice 5, phase 2: the `held_ready` kind
- [ORB-29658] — slice 5, phase 3: the hold on the dashboard
- [ORB-29662] — slice 5, phase 4: rejected by the owner on 2026-11-28 as unnecessary

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

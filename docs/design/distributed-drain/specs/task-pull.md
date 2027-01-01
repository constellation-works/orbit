---
type: design
summary: Spec for idempotent owner-side task admission, request receipts, execution claims, and lifecycle invariants.
last_validated: 2026-12-29
title: Spec — orbit.task.pull
owner: claude
status: Draft
feature: distributed-drain
tags: [distributed-drain, pull, queue, spec]
related_features: [distributed-drain, federated-mcp, host-registry]
related_artifacts: [ORB-12488, ORB-12616, ORB-12500, ORB-13625, ORB-13941, ORB-13992, ORB-13908, ORB-14149, ORB-14192, ORB-14938, ORB-17304]
created_date: 2026-09-18
---

# Spec: `orbit.task.pull`

`orbit.task.pull` creates at most one claim for an intended admission. The owner selects the first
ready, valid, conflict-free task in its canonical order and atomically records the reservation,
attempt identity, `in-progress` transition, history, and request receipt. Retries replay the same
receipt. The internal store foundation implements admission receipts, claims and replay.
[ORB-15332] and [ORB-17641] removed unused compaction and accounting helpers;
[ORB-19424] restored them behind an operational caller.
Operational admission-receipt compaction and storage accounting are available on the owner
through `orbit doctor admission-receipts [--compact]` ([ORB-19424]). The retention
requirements below remain the contract.
For follower execution, the seven protocol
operations — the
[preflight probe](../2_design.md#41-read-only-admission-probe),
[receipt lookup](#read-only-receipt-reconciliation), `orbit.task.pull`,
`orbit.drain.claim.bind`, `orbit.drain.claim.settle`, the late effort report
`orbit.drain.claim.effort` ([ORB-24115]) and the live-leaf report
`orbit.drain.claim.observe` ([ORB-40378]) — use the deterministic owner/follower
internal runtime route ([ORB-12495], [ORB-13625]). Their handlers remain active in the CLI/runtime
tool registry, while the MCP adapter omits all seven from ordinary discovery and refuses public
calls under both dotted and underscore names, including in operator sessions. The owner-side
probe and receipt diagnostics remain available through `orbit tool run`; operators also use
`orbit tool run orbit.drain.claims` for the separate claim inspection, which is off MCP. Handoff
approval is dashboard-only. Recovery and revocation remain operator-only CLI commands and
matching MCP tools — `orbit.task.recover` action `revoke_handoff` and `orbit.task.recover` action `recover_claim` — which managed
runs cannot call, except that a resident cycle holding `recover` may read the claim inspection and recover an
abandoned claim (expired reservation, no live run on the claiming host) to `blocked` or `backlog`
([mandate and authority](../../resident-orchestrator/specs/mandate-and-authority.md#claim-recovery)).

## Why This Exists

One authoritative admission transaction lets multiple executing hosts share work without
independently scheduling it. Durable request identity handles lost responses; claim identity
separates an execution attempt from later retries of the same task. Neither requires tracking
host capacity, heartbeats, or automatic reassignment.

## The ready queue

The queue is a logical owner-side query, not a required maintained table:

- **Members:** `backlog` tasks whose every dependency is `done` (or archived after it reached
  `done`). After epic retirement, the `epic` tag and parent/child hierarchy introduce no special
  admission path. Sequencing uses dependencies.
- **Order:** the canonical automatic-dispatch comparator: critical, corrective and ordinary
  bands, then priority, frozen-batch expiry, age and task ID. Pull admission uses the owner's
  same expiring frozen-batch set as local dispatch. Within a band, both pull and owner-local
  admission order the requester's candidates against the live
  [executor census](#executor-census-and-affinity) [ORB-17304], which replaced the
  owner-relative OS affinity of [ORB-14938].
- **Validation:** selection, dependency checks, current status, canonicalized own `context_files`,
  and conflicts are checked within the admission transaction. Cached projections cannot authorize
  admission. Ordinary task and reservation mutations must participate in the same serialization.
- **Invalid entries:** dangling/rejected dependencies, dependencies archived before reaching
  `done`, or invalid lock surfaces are excluded with diagnostics. An empty surface is not invalid: it is admitted without a context lock. They do not prevent unrelated valid work from being admitted.
  Missing filesystem targets are valid declarations, not grounds for pruning: retain canonical
  selectors for new files and symbols, and freeze the full footprint on the claim through review.
  All task context read/write and status-lock paths use this non-pruning rule. A truly empty
  declaration is admitted with an empty footprint and no context lock. Selectors guide
  scheduling, while task intent defines scope; undeclared edit conflicts are handled by rebase
  and conflict repair at landing.

Each participant must meet all workspace execution requirements. The owner checks a task's
`os:` tags against the executor's declared OS; mismatches stay in the backlog with an
`os_unavailable` diagnostic. It admits a task tagged `ui` only to an executor that declares a
verified browser kit (`browser_kit`); others stay with a `browser_kit_unavailable` diagnostic. A request also declares the crews its
executor can run (`crews`, below) [ORB-13941], and the owner skips a ready candidate whose crew the executor
cannot run — its own `task.crew`, or the executor's `default_crew` for a task naming none. The
skipped task keeps its place in the owner's order for the owner or another follower. The owner
still orders every admission; the declaration only narrows what this executor is offered.

### Executor census and affinity

The reasoning is
[Admission prefers work only the requesting executor can run](../4_decisions.md#admission-prefers-work-only-the-requesting-executor-can-run).
Admission is first-fit over its order, and executor capability alone is only a pass/fail
filter. Without the census a scarce executor took fungible work while work only it could run
waited. Observed 2026-10-20: the Mac was the only host running the `opus` crew, and it still took
the first fungible task while opus-assigned and `os:macos` tasks queued.

- **Census row.** The owner's store keeps one `executor_census` row per workspace and executor
  machine: its declared capability (`os`, `crews`, `browser_kit`), the drain run that declared
  it, and when (`seen_at`). It leaves out `admissible`, the per-pass load-forecast fit.
  - A follower's row is upserted in the same commit as each admission receipt, admitted or idle,
    from the capability its request already declares.
  - The owner writes its own row when its local drain window opens and on each pass. Its crews
    come from that drain's crew preflight window, less provider-limit exclusions.
  - The census adds no wire field and changes neither the request fingerprint nor the protocol
    schema. An older binary keeps writing the migrated store, and the table forces no
    generation switch.
- **Liveness.** A row is live when its `seen_at` falls within ten minutes
  (`EXECUTOR_CENSUS_LIVENESS_SECONDS`), or while its machine holds a `claimed` or `running` claim,
  so an executor whose slots are full and that stops pulling still counts. The owner's own row
  counts only while the local drain that declared it is running, so an owner with no live local
  drain is not in the census. Receipts are never scanned. A store without the table, or a row this binary cannot decode, reads as an empty
  census.
- **Eligible set.** For a candidate, the eligible set is the live executors that pass the same
  capability predicates the screen applies: the effective OS requirement (`os:` tags intersected
  with the crew executor's `host_os`), the browser kit, and crew runnability. One shared
  predicate serves both eligibility and affinity, so they cannot disagree.
- **Order.** `band → exclusive to the requester → priority → expiry → fewer eligible executors
  → usage pressure → age → task ID`.
  - A task is *exclusive* when the requester is its only eligible live executor. Exclusivity
    crosses priority but never band: critical and corrective work still leads.
  - The eligible-executor count is a within-priority tiebreak. A task the requester cannot run
    sorts last; the screen still decides whether it is offered.
  - *Usage pressure* is the highest weekly usage pressure the requester reported for a member
    of the task's crew pool; higher sorts first. It is the lowest-precedence key above age, it
    applies under the fixed band reach, and a requester that reported no
    pressure (owner-local admission included) leaves every candidate at the shared neutral
    value, so it reorders nothing.
- **Degenerate cases.** If the census holds only the requester, every candidate ties on both
  keys, and the order is the canonical one. If the census cannot be read, admission keeps the
  canonical order with a warning; that is not an error.
- **Owner-local admission** sorts with the same comparator, the owner as the requester and its
  own live row as its capability. Without that row the order is canonical. Owner-local crew
  eligibility is unchanged.
- **Policy.** Exclusivity reaches across the band, the order above. Since [ORB-22808] the
  reach is fixed: the former `workflow.admission_affinity` key (`priority`, `off`) is an
  ordinary unknown setting.
- **Explainability.** An admitted receipt records `affinity`: the task's class (`exclusive`,
  `shared` or `fungible`, every live executor eligible), its eligible-executor count, the reach
  in force and the census machine ids it was ordered against. A same-request replay returns the
  stored receipt, whatever the census has become.
- **Limitation.** The census tracks liveness, not free capacity. A fungible high-priority task
  can wait while the only other executor that could run it is saturated. The former `priority`
  escape hatch was retired by [ORB-22808]; operators cannot narrow the fixed band reach.

## Class and routing

Only the owner serves this `control_plane` tool. A caller must hold the workspace's `agent` or `operator`
capability. `agent_invoke` is not needed because execution starts locally. Workspace selection uses
the host-qualified selector. SSH login establishes owner access; session agent/operator capability
and caller-side managed-run restrictions remain. There is no destination callers file, key-bound
proof, forced-command acceptance requirement, or replacement identity registry. Runtime/session
invocation context supplies attempt ownership. For remote bind/settle the caller-chosen session
label selects the receipt namespace and fences the claim's execution machine, bound run and phase;
an SSH initialize worker binding must name that same execution machine. The label grants no
capability and authenticates no machine. Local account access and SSH login are owner access in
this single-user model: the fence prevents mixed attempts among cooperating executors, not
impersonation by a caller able to start the server with another label, including locally from a
managed agent context. Owner-local drains use trusted local
runtime identity and the same logical admission contract. With the owner's `review.timing` at
`before_pr`, admission refuses, before creating a claim, an executor that does not declare
`review_gate` and a local ship mode, where no gate runs; the executor's own `caller_before_pr`
never refuses [ORB-13908]. The owner resolves its ship contract per executor: with the owner's
`review.timing` `off`, an executor whose trusted session machine id is listed in the owner's
`review.before_landing_hosts` gets `before_landing` on and the owner's `review` contract, every
other executor and the owner's own deliveries get neither [ORB-15192]. The probe resolves it for
the probing session's machine and pull admission for the pulling session's machine, so a
follower that echoes its probed contract matches. The label is caller-chosen, so the list is
policy, not a security boundary. After-landing review (the owner's `delivery-code-review`
auto-task) never affects admission [ORB-13992]. The read-only preflight response is
defined in [design §4.1](../2_design.md#41-read-only-admission-probe).

## Input

| Field | Type | Meaning |
|---|---|---|
| `workspace` | selector | Host-qualified owner/workspace selector |
| `request_id` | string | Durable unique ID for one intended admission; reused unchanged after uncertainty |
| `caller_version` | string | Caller binary version |
| `caller_schema` | integer | Caller distributed-drain wire-protocol schema version |
| `caller_fingerprint` | string, optional for historical requests | Type-derived request fingerprint, checked before request deserialization |
| `caller_before_pr` | bool | Whether the calling drain captured before-PR review (`review.timing = "before_pr"`) at submission; diagnostic only, since a claimed leaf runs the review the `ship` contract captures [ORB-13908] |
| `review_gate` | bool, optional | Whether the executor's claimed PR leaf runs the before-PR gate; an owner with `review.timing` at `before_pr` admits only an executor that declares it. Absent: `false` |
| `run_context` | object | Calling drain's `run_id`, `job_name`, and diagnostic `machine_name` |
| `crews` | object, optional | Executor crew capability: `runnable` (crew names its window preflight found runnable; absent means unrestricted), `default_crew` (what a task naming no crew runs as there; absent admits no crew-less task), `excluded` (`{crew, source, reason}` crews it will not run while the exclusion stands; an authentication exclusion is scoped to the provider account and can lift within the window when a declared `auth_probe` passes) and the weekly usage pressure it reports per crew, which admission uses only as the lowest ordering tiebreak above age. Absent: every crew is admissible |
| `os` | enum, optional | Executor host OS: `linux`, `macos` or `windows`. A task carrying `os:` tags is admitted only to an executor whose OS one of them names. Absent (an OS outside that set): only tasks without an `os:` tag are admissible |
| `browser_kit` | bool, optional | Whether the executor's host has a verified headless browser kit (`orbit config browser-kit verify` passed against the installed version). A task tagged `ui` is admitted only to an executor that declares one. Absent: `false`, so a request without the field is offered no `ui` task |
| `admissible` | object, optional | The work the executor's host load forecast has room for, sent under `machine.auto_concurrency` `enforce` ([auto-concurrency §6](../../auto-concurrency/2_design.md#6-pull-drains)): `keys` (`{work_class, complexity}` pairs, `work_class` `change` or `no-diff`, `complexity` absent for unset), `templates` and `unfit_templates` (`auto-task:` template names), and `unprofiled_template_classes` (base classes with no profile). A template task is admissible when its template is listed, any other task when its work class and complexity are. Absent: every task is admissible. `orbit.task.pull` declares the object, so a follower that sends it is not warned for an unknown field |

The caller persists the request before sending it. One drain run uses many request IDs. There is
no count, slot declaration, or caller scan bound. The crew capability is part of the immutable
request, so a replay is judged by the capability it was first sent with, and so is the
declared OS. Protocol revision 2 adds `crews`, revision 4 adds `os`, and revision 5 replaces
`caller_review_policy` with `caller_before_pr` and the ship contract's `review_policy` with
`before_pr`. An older owner rejects `caller_before_pr` even though it is optional. `caller_review_policy`
is no longer accepted: a revision-4 caller still sending it is refused as `protocol_mismatch` by
`orbit.drain.probe`, which reports the field as unknown in a warning. `orbit.task.pull` declares a
closed schema, so it may refuse that unknown field before its `invalid_input` refusal whose message
begins `protocol_mismatch:`. Upgrade the follower; no caller inside the support window is affected.
Revision 6 adds the
ship contract's `review` (below) and the typed handoff's before-PR evidence [ORB-13895]; revision 7
sends `review_gate`, which a revision-6 owner rejects as an unknown field [ORB-13908]. Revision 8
captures the owner's `required_validation_commands` in the before-PR `review` contract [ORB-14192].
An explicit empty list means no required checks; a missing legacy field is unknown authority,
never an admitted-empty list. Revision 9 adds the typed `NoDiff` claim delivery and clean-base settlement [ORB-14259].
Revision 10 adds the settlement's typed failure class, the `leaf_released` crew exclusion source
and the receipt's `resume_candidate` [ORB-14257].
The current protocol revision is 10. Before persisting a new request,
the follower negotiates the type-derived fingerprint as described below and
reports typed `protocol_skew` before sending any pull. Binary-version equality is insufficient
because wire changes can land between releases. Completion authorization is resolved
from durable owner-side grants; the input does not grant merge rights.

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
`XDG_SESSION_*`, `DBUS_SESSION_BUS_ADDRESS`, `SESSION_MANAGER`,
`TERM_SESSION_ID`, `CLAUDE_CODE_SESSION_ID`, `CODEX_SESSION_ID` and
`ORBIT_SESSION_ID` metadata is excluded from session-name matching; credential
words still take precedence, and other session names retain conservative
handling. Purely numeric environment values shorter than 12 digits are
excluded from substring substitution.
The integer revision remains for persisted requests and lifecycle semantics; request field
changes no longer depend on a manual bump. Deploy matching builds on both hosts and restart
long-lived processes.

`orbit run show <drain-run>` exposes a pull drain's latest pass error and consecutive failure
count. JSON carries `last_pass_error_code`, `last_pass_error`, `consecutive_pass_failures`, and `degraded` under
`pipeline_state.drain_last_pass`. Three consecutive failed passes latch a visible degraded
warning and stop new admissions for that drain. A successful pass before the threshold resets
the streak. Protocol skew on the current probe or a current-build request immediately latches
degradation and ends the drain **failed** with `protocol_skew`,
even with an open window. A refused retry carrying an obsolete persisted fingerprint (including
a request from before fingerprints) is reconciled through receipt lookup first. A found receipt
is carried forward; an absent or expired receipt closes the old record without failing the
drain, so a matching current probe can admit a fresh request in the same pass. Skew on a
current-build request remains fatal. `orbit doctor` reports the latest skewed pull drain, and the dashboard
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
browser-kit waits for `ui` tasks (`browser_kit_missing`), unrunnable crews (`crew_unavailable`), crews over a provider usage limit (`provider_limit`, the reading and reset in `detail`) and work the host has no room for (`capacity_unavailable`), both lists bounded to 20 with `deferred_total` and `excluded_total` the full counts; and
`waiting_by_reason` counts every kept-off task by code. `waiting_recorded_at` dates the owner's
answer. A pass that sends no request (throttled, settlement held, breaker open, window closed,
owner unreachable), or whose requests all claim, keeps the previous diagnostics and their date
rather than recording an empty backlog. `consecutive_idle_passes` counts the idle answers in a row
that found tasks waiting; from three, `orbit run show` and the dashboard add an `idle:` line
saying how many tasks were kept off this host and why. Both print the same `Still waiting` lines
for a pull drain as for a local one.

## Idempotency and admission

1. Apply pre-admission refusals in the table order below: selector, current authorization,
   trusted invocation context, fingerprint, input shape, version/schema, ship mode, then before-PR
   review: an owner whose ship contract captures `before_pr` or `before_landing` admits only a
   PR-mode request whose executor declares `review_gate`. The executor's `caller_before_pr` is not
   checked.
   These checks also apply to pull receipt replay; the separate read-only receipt lookup below
   is for reconciliation across configuration/upgrades.
2. Begin the owner store transaction. Its substrate is the task/reservation commit boundary
   [ORB-12528]; `with_admission` covers the readiness reads and `commit_task_transition`
   publishes the transition, history, reservation, and dependent coordination rows as one
   durable decision ([design pattern](../../../design-patterns/task_commit_boundary.md)).
   Receipts and claims are its dependent rows; their schema and replay rules are defined here,
   not by the boundary. Look up the receipt by workspace, runtime machine namespace, and
   request ID. An existing ID with different input yields `request_mismatch`; identical input
   returns its original outcome without new admission, history, or reservation.
   The exclusive section stalls task writes in the candidate's partition, so it costs one
   decision, not the host [ORB-14724]; only a candidate whose dependency another partition
   holds escalates to the host-wide section, and that decision is taken again host-wide
   [ORB-15106]. Candidates — the `backlog`, `in-progress` and `review` tasks and the
   statuses of the backlog's dependencies — are selected from the generated task index before
   the section, under the ordinary shared boundary, as are pilot operator-validation holds for
   every backlog task. Inside, the section reads the in-flight tasks and computes their
   footprints once, then re-reads a candidate the selection did not rule out, its dependencies
   and its pilot hold, and judges it again on that read. A candidate that changed after
   selection is deferred or skipped, never admitted from the selection. When selection could
   not prove the index fresh, the section lists every bundle for the in-flight tasks instead.
3. For a new request, select from current ready tasks in canonical order. Exclude invalid entries
   and report diagnostics. Skip candidates conflicting with status-derived locks of `in-progress`
   or `review` tasks or active reservations; record `deferred_conflicts`. Also defer a task a live
   owner-local delivery run carries in its `input.task_ids` (any job declaring
   `spec.task_delivery`, such as a local drain's wrapper and its gate). A gate waiting for
   context locks has not yet moved the task out of `backlog` or reserved its footprint, so
   status and reservations alone would hand it out a second time [ORB-13918]. A delivery run
   is only dispatched after the owner's drain selects its wave, so the wave itself passes the
   same exclusive section [ORB-15514]: it refuses a candidate a live claim holds or whose
   footprint overlaps one, and publishes each admitted footprint as a coordination row. A pull
   defers a candidate that overlaps such a row while the task is still `backlog` and the row is
   unexpired (fifteen minutes, ample for its gate to reserve), so no grant lands between the
   wave and its gate's first reservation. Skip a candidate
   whose crew the request's `crews` says the executor cannot run and record it in
   `crew_unavailable` [ORB-13941], or in `provider_limited` when the exclusion that keeps the
   crew off the executor has source `provider_limit`. A malformed capability (a blank crew name) is `invalid_input`.
   After the crew check, skip a candidate outside the request's `admissible`, when it carries
   one, and record it in `capacity_unavailable` [ORB-15774]; a repair claim is filtered the same
   way.
   Also skip, into `crew_unavailable`, a task the requesting machine's same drain run
   (`run_context.run_id`) released for an `environment`, `transient` (unless it carries a forge hold), `owner_route` or `provider`
   failure, or by an operator cancel, and every task when that run released one for an
   `environment` or `owner_route` failure — the host itself is suppressed for the window; another
   drain may take unrelated work. The failed task itself remains blocked until operator recovery. A `transient` release marked `owner_busy` (the leaf's owner call lost to the
   owner's own lock-wait deadline) holds neither the task nor the host, and does not count
   against the task's release budget, for the task's first three such releases within the
   budget window; the owner ignores the mark on any other class and records every later busy
   release as an ordinary `transient` one. A `provider` release for a content refusal excludes no crew; instead the owner
   records a provider failure hold on the task, and admission defers, into `deferred_conflicts`,
   a held task whose crew (or, for a task naming none, the request's `default_crew`) the hold
   excludes [ORB-15573]. An admitted task carries `resume_candidate`, the candidate the owner kept from
   the task's last claim, unless its spec changed or an operator discarded it since. Before the crew check, skip a candidate whose `os:` tags name no OS the request's `os`
   declares, and record it in `os_unavailable` with the wait (`waits for a macos host
   (os:macos); the executor runs linux`). Then skip a candidate tagged `ui` (exactly, ignoring
   case) when the request does not declare `browser_kit`, and record it in
   `browser_kit_unavailable` with the wait, which names `orbit config browser-kit install`. An `os:*` tag outside the reserved namespace, which
   task writes reject but an older stored task may carry, is satisfied by no executor.
   `no-diff-expected` tasks are claimable by a remote executor: its claimed leaf hands off
   `NoDiff`, files findings on the owner through the claimed-owner broker and opens no PR
   [ORB-14474]. Admission defers one to the owner, recording the reason
   in `deferred_conflicts`, only for a caller below revision 9, the first with the NoDiff
   handoff. The schema check refuses such a caller first, so the deferral guards a relaxed check.
   The leaf needs no agent-written report for a clean base: its commit step pins the tag's
   skip to the run and base, and the owner rechecks the tag on its own copy of the task
   [ORB-14791].
   `context_files` are optional: an otherwise eligible backlog task with empty context is
   admitted on this pass with an empty footprint and holds no context lock. Owner pull
   admission does not apply the local multi-slot unknown-footprint rule
   ([design §Footprints](../2_design.md)). A live pilot preparation (its reservation from
   prepare, then its checkpoint) still defers its tasks until that run settles. Undeclared edit
   conflicts are handled by rebase and conflict repair at landing.
4. For the first valid non-conflicting task, allocate an immutable claim ID. Reserve its own
   canonical non-pruned footprint with an explicit default TTL of 14,400 seconds (four hours),
   record its execution machine and drain context, transition `backlog → in-progress`, append a
   `pulled_by { machine_id, run_context, claim_id, request_id }` history record, and persist the
   response receipt atomically. The pulled path passes this TTL explicitly rather than inheriting
   `prepare_reserve_with_index`'s 1,800-second fallback.
   No local leaf run, branch, or worktree is created by this transaction.
5. If none is eligible, persist an `idle` receipt with diagnostics. This changes receipt state but
   creates no task transition, claim, or reservation. End this refill pass on the first idle
   response, sleep for the configured idle interval (`idle_sleep_seconds`, 60 seconds by default),
   and use a new request ID for the next poll.

The receipt stores owner-resolved ship configuration as of admission. Replays do not silently change
the execution contract. Exact request retries may return the same task repeatedly; only one
admission occurred. Full receipts may be compacted to non-reusable tombstones, in which case replay
returns `request_expired`, never a new task. Unsettled claims retain their receipts. Tombstones are
permanent in v1; neither random IDs nor age permit safe deletion. Expose counts and bytes, and
document the storage cost of idle polls. Bounded retention is deferred until a protocol can reject
retired request namespaces without retaining every individual ID.

A receipt is historical evidence, not current execution authority. Replay includes current claim
phase separately. A revoked or settled claim is never reactivated; local launch requires an
idempotent owner-side binding check and execution mutations require the current claim.

## Owner retry of an authorized handoff

A stopped owner landing does not invalidate a healthy native leaf binding. A trusted
operator can retry that exact accepted handoff with `orbit.task.recover` action `retry_handoff`,
`orbit task retry-handoff`, or the dashboard's **Try landing again** action. The operation
requires an explicit owner workspace (logical ID or absolute checkout path), handoff
identity, expected accepted candidate/base commits, expected latest attempt number and
state, a reason, and a durable `request_key`. It accepts no saved job inputs, repair
switches, replacement head, or authority. Managed agents and replica checkouts refuse it.

The CLI's `--owner-workspace` also accepts a registered workspace name. It resolves
that selector from any working directory and requires it to match `--workspace`
when both are supplied. An internal task-partition ID is accepted when it names
the selected runtime; an unknown or conflicting owner selector refuses before
handoff lookup.

The shared text sanitizer applies to the reason before persistence. A sanitized
reason retains the successful dispatch response and records a redaction audit event
attributed to the affected task; replaying the original input resolves the same receipt.

The runtime reads the recorded prior owner job without inferring stoppage from age or
process liveness, and rechecks the current handed-off claim, accepted candidate, native
validation/review evidence and unrevoked completion authorization. A stopped attempt is
eligible. For a latest `dispatched` attempt with an attached job, the atomic store reservation
requires durable terminal evidence from this owner's workspace: its handoff/attempt action key,
attached run, landing job and task/handoff input must match exactly. It archives that attempt
as stopped with terminal-run evidence and retains the original terminal run unchanged before
reserving its successor. An unresolved merge intent stays unresolved for the normal consumer;
a reserved attempt without an attached job can still recover submission under its existing key.
A stale expectation refuses without reserving another attempt. The foreign leaf binding,
claim, immutable handoff, native certificate and original completion authorization remain unchanged.

Pending, running and retrying jobs cannot be displaced. Reservation expiry, missing or foreign
run evidence, worker messages and payload-supplied state never prove stoppage. Revoked,
invalidated or landed claims cannot reserve new work. Replaying an already submitted receipt
is an advisory read of its original run, even after settlement; it grants no new launch authority.

For an already accepted handoff, retry and landing share the provider
base-update proof: exact repository/PR/branches, fresh successful base fetch,
base ancestry, and a first-parent chain of two-parent base merges whose trees
equal the clean merge of each hop's parents [ORB-19393]. The owner
observes the stored acceptance and its original evidence; it never substitutes
a certificate for the provider head. Initial settlement still requires the
exact submitted head. Unknown or edited source, a foreign or rewound base,
unreadable native evidence and unsupported proof refuse before dispatch.
A provider-reported existing merge must also be contained in the fetched
landing branch and have the exact delivery tree. This permits normal settlement
of a clean already-merged provider update without sending another merge.

The existing claim journal atomically records the operator request receipt and reserves
its attempt before pipeline submission. The job uses the normal handoff/attempt action
key. Concurrent independent requests cannot reserve a second attempt from the same
observed state; identical replays and a lost reply resolve the same receipt and run,
including after that run settles. A crash before submission leaves the pending landing
outbox to recover; a crash after submission resolves its recorded action key before
attachment. Previous attempts and their stopped evidence remain inspectable through
`landing_attempt_record` and task history.

The normal owner landing job first reconciles any unresolved external merge intent.
An already-merged exact head completes from provider readback without sending another
merge. Otherwise all repository, remote head/base, review, required-check, native
certificate, lease and merge-certainty checks still apply. After adopting a verified
provider base merge, a fully readable policy with no required contexts is valid.
An app-unbound context can be satisfied by an authentic successful legacy commit
status bound to the exact repository and new head; it cannot satisfy an
app-bound workflow gate. Pending, failed, foreign or unreadable evidence refuses
completion, and owner-owed checks still require explicit success. UNKNOWN/PENDING uses the
existing bounded wait; administrative or review refusal is not widened into a wait.
A candidate that needs repair must produce a fresh validated handoff instead.

Under existing completion/auto-fix authority, an otherwise successful old head
with absent required contexts has one bounded base-refresh path. Adapter-owned
PR-event/integration evidence and complete old/base workflow blobs must prove
non-emission and exact supported emission on the fresh descendant base.
Supported emission is an unconditional job, a job behind the adapter's live-PR
state read (including the fixed fail-soft form whose `unknown` output admits
the job, without an event-state fallback), or one also narrowed by the exact
`Change scope` job of `ci.yml`
(`scripts/ci-change-scope.sh`, `continue-on-error`): every mode it can output
either runs such a job or reports it skipped under its name. A job narrowed by
the full (non-docs) form of that gate may also need one to four distinct
sibling jobs, each in that same form with only the live-state and `Change
scope` needs: its `!cancelled()` condition runs it under its name when a
sibling fails, and the shared condition skips both together. A sibling of any
other shape, a repeated or self reference, a fifth sibling and a sibling that
itself needs siblings refuse. A skipped check
run on the old head that no policy requires does not stop the path. The
workflow scan authenticates path-filtered (`paths` or `paths-ignore`) PR
workflows and label-gated jobs (no `needs` or `uses`, and an exact
`${{ contains(github.event.pull_request.labels.*.name, '<label>') }}`
condition — optionally prefixed with
`github.event_name == 'workflow_dispatch' || ` — where `<label>` is a
non-empty literal up to 100 bytes of ASCII alphanumerics or `-_.:/`), deriving
no guaranteed contexts from them; they cannot justify a base update or prevent
sibling jobs or workflows from proving their own emission. (Label-gated jobs
still pass the job identity, supported hosted runner, and steps checks.) A
prior PR workflow run on the old head may conclude `skipped` (keeping the same
conclusion across observation and re-read, and passing the same head,
repository, app, and check-suite authentication) only when that workflow
produces no guaranteed PR contexts and at least one other completed prior PR
workflow run on the head concluded `success`; skipped-only runs or a `skipped`
prior run for a workflow with guaranteed PR contexts yield no proof
(`evidence: null`). The
inherited-failure and absent-context paths use durable owner-task reservations.
Inherited recovery admits up to three updates per handoff, each onto a distinct
base, while absent-context refresh and auto-fix retain their one-update limits
[ORB-19393]. A later retry that reuses an existing reservation remains bounded
by that reservation's original absolute deadline; if the deadline has expired,
the retry is refused. Reservation precedes the expected-head provider update;
an unknown outcome is observed, never repeated. Current effective policy and
every exact new-head required and owner-owed success gate the ordinary merge.
Other conditional/dynamic or incomplete emission evidence refuses; it grants no
source-repair or policy-bypass authority.
A legacy status cannot stand in for the positive workflow CheckRun proof in
absent-context refresh or prerequisite-rerun recovery.

Save the request key and reuse the exact input after an uncertain reply. The dashboard
retains its key in browser storage before sending; if storage is unavailable it refuses
and points to the owner CLI. This operation does not resume the foreign workflow,
rebind or release its claim, force a merge, or change branch protection.

## Read-only receipt reconciliation

Add an owner-served lookup keyed by workspace, original caller machine, and request ID
(`orbit.drain.receipt.lookup`, live since [ORB-12495]). It returns
`found` (original receipt and current claim state), `expired` (tombstone), or `not_found` from an
owner transaction. It never creates a receipt, binds a run, or grants execution authority. The
original input remains immutable; a client upgraded to the owner's binary can look up an old request
without changing `caller_version` inside it. The lookup uses receipt schema `1`, versioned independently of admission, and
does not reapply original binary parity, ship mode, or review policy admission checks.

Current session capability is mandatory. Trusted worker invocations retain their original receipt
namespace — the machine their session is trusted to speak for, never a machine named in tool input
— and owner operators may inspect across attempts without a retired cross-caller ACL. Naming
another machine's namespace from a worker session is refused; reading one's own namespace returns
`not_found`, so a forwarded label buys nothing.
Claim revocation fences execution independently of SSH access. On an incompatible lookup protocol,
use owner claim inspection and deliberate recovery. `not_found` is not proof that an earlier transport request cannot still arrive: retry only
the original request ID while it remains admissible, or quiesce old sends and reconcile on the owner
before replacement. A found claim cannot launch if its saved ship/policy contract is incompatible
with the current executor; preserve it for explicit recovery rather than rewriting it.

## Output

| Field | Meaning |
|---|---|
| `request_id` | ID of the admission request |
| `task` | Task summary: ID, title, complexity, crew, context selectors; absent for idle |
| `claim` | `claim_id`, `reservation_id`, `reservation_expires_at`, runtime execution machine; absent for idle |
| `claim_state` | Current phase at response time, separate from the stored admission receipt |
| `ship` | Owner-resolved mode, base/landing branches, `before_pr`, `before_landing` (for this executor), completion policy, optional durable authorization reference and, when `before_pr` or `before_landing` is on, the captured `review` contract (`contract_version`, `crew`, `budget`, `required_validation_commands`, `baseline_commands` when the owner lists any; its legacy `selective_before_landing` field is never produced since selective review was removed [ORB-22808]) |
| `deferred_conflicts[]` | Conflict exclusions with blocking tasks/reservations; `blocked_by` names the holder when known |
| `crew_unavailable[]` | Ready candidates skipped because the executor cannot run their crew, with the reason; omitted when empty |
| `provider_limited[]` | Ready candidates skipped because their crew is over a provider usage limit on the executor, with the reading and reset; omitted when empty. An older owner lists them under `crew_unavailable` |
| `os_unavailable[]` | Ready candidates skipped because their `os:` tags name no OS the executor runs, with the wait; omitted when empty |
| `browser_kit_unavailable[]` | Ready candidates tagged `ui` skipped because the request declares no verified browser kit, with the wait; omitted when empty |
| `capacity_unavailable[]` | Ready candidates skipped because the request's `admissible` leaves them out, with the work the forecast had no room for; omitted when empty |
| `invalid_candidates[]` | Invalid dependency or lock-surface exclusions with reasons; `blocked_by` names the unfinished dependencies |
| `idle` | No claim created by this request |
| `queue_depth` | Remaining ready entries at original admission, diagnostic only |

Task contents needed for execution are read from the owner; the summary is not a replica store.
Queue depth and returned claim state are snapshots, not authorization for later writes.

## Refusals

Authorization and compatibility are checked before reading/replaying caller receipts. The remaining
checks run in the following table order; a malformed or absent version field is `invalid_input`, not
a compatibility comparison. Policy is rechecked at binding without rewriting the receipt.

Selector resolution and session capability belong to the calling surface, because only it knows
which workspace was addressed and what the destination served this session; the rest is one ordered
store-side ladder (`orbit_store::admission_refusal`) that admission and the read-only probe both
read, so a preflight cannot report a verdict admission would not reach.

| Error | When |
|---|---|
| `unknown_selector` | Selector cannot resolve to the named owner workspace |
| `capability_refused` | Destination is a replica or caller lacks required authority |
| `protocol_skew` | Caller and owner request fingerprints differ (or the owner predates fingerprints); refused before pull, with both fingerprints in the diagnosis |
| `invalid_input` | Required request, version/policy declaration, or drain context is missing or malformed |
| `protocol_mismatch` | Legacy probe report for differing integer revisions; current followers surface typed `protocol_skew` |
| `version_mismatch` | Caller binary version differs from owner |
| `ship_mode_unsupported` | A remote caller targets a local-only ship workspace |
| `before_pr_unsupported` | The ship contract captures `before_pr` or `before_landing` (owner's `review.timing`, or a `review.before_landing_hosts` match for this executor) and the executor does not declare `review_gate`, or the ship mode is local (stored receipts may spell it `review_policy_unsupported`) |
| `selective_review_unsupported` | Legacy: selective before-landing review was removed [ORB-22808], so no owner returns it; followers still parse it. Executors always declare `selective_review: false`. |
| `request_mismatch` | Existing request ID is reused with different input |
| `request_expired` | An old request is represented only by a non-reusable tombstone |
| `ship_contract_mismatch` | A *new* request carries a ship contract other than the one the owner resolves now for the calling machine; replays keep their stored contract |
| `stale_claim` | Bind or settle names a claim this owner workspace does not hold |

An atomic commit failure returns no successful admission response; the caller retries the same
request because transport uncertainty cannot establish whether the transaction committed.
`idle` is success. Invalid tasks are diagnostics, not a queue-wide refusal.

## Claim lifecycle contract

The companion lifecycle mutations must exist before pull is enabled. Their public tool names and
store schema are implementation choices; their atomic behavior is required:

| Operation | Required owner behavior |
|---|---|
| Bind execution | Validate claim, machine, captured policy and mode; bind one host-qualified leaf run idempotently; move `claimed → running`; generic resume may not replace this run |
| Execution mutation | Check current claim, machine/run, and phase within the write transaction; deduplicate repeated mutation IDs |
| Accept handoff | Persist candidate/base SHAs, validation evidence, the typed review disposition the claim's contract requires (`not_required`, or verified before-PR or before-landing evidence whose certificate the owner records), and any completion-authority reference; promote to review, close execution writes, release only this reservation atomically; authorized acceptance also records the landing-start request |
| Approve handoff | Owner operator only: deduplicate mutation ID, verify current review handoff and exact candidate/base, persist scoped authorization with approver/revocation state, and record landing-start request atomically; agent access cannot approve |
| Revoke completion authorization | Owner operator only: invalidate pending landing permission atomically; reconcile any uncertain merge intent before reassignment |
| Fail | Persist failure evidence and its typed `candidate` or `task_input` class (or an `operator_cancel` whose operator asked to block the task), keep the failure's committed candidate for the next claim, block the task, invalidate execution authority, release only this reservation atomically |
| Release | Executor gives back unfinished work it did not fail: never launched, or a launched leaf whose typed failure class does not block (`operator_cancel`, `provider` including a model at capacity, `environment`, `owner_route`, `baseline_red`, `transient`, `base_conflict`). Revoke the claim, return the task to `backlog`, release only this reservation atomically. An external-prerequisite class (`owner_route` or `environment`, including `validation_route_unavailable`) immediately blocks the task for an operator, preserving its release record for host suppression without spending release budget. The exception is an `environment` release that carries an implementer blocker's typed `requires_os`, which its host does not run. It returns the task to `backlog` under `os_requirement_requeued` with the candidate kept and the task's `os:` tags replaced by that OS's tag. If the existing OS tags admit the required OS and the assigned crew can run there, it suppresses neither host nor crew. If the tags conflict or the assigned crew cannot run on that OS, the owner retains the tags and blocks the task with a placement-conflict diagnostic; the host and crew are suppressed for this drain window. The follower uses the owner settlement phase for that disposition. The leaf error appears immediately in attention and no blocked-task recovery agent runs. A blocking class also blocks the task. Any budgeted failure class after two such releases within 24 hours blocks the task with one comment listing every counted reason |
| Deliberate recovery | Reconcile any uncertain landing intent; revoke old claim, invalidate pending handoff, release reservation, and apply an authorized task transition atomically |

A before-landing review refusal whose diagnostic carries the pending-decision marker adds
`failure.review_decision_pending: true` to its `Fail` evidence. The owner keeps that flag on the
settlement record; `orbit run settlements --json` exposes it beside `failure_class: "candidate"`.
The claim still fails and the task stays blocked for a recorded decision, without a release or
release-budget charge. Scans count it separately from failures through the projection's typed
`accounting` (`outcome: review_decision_hold`, `counts_as_failure: false`), derived from the
record's kind, class and flag, never its reason text. Missing flags read as false,
and older readers ignore the added field, preserving the existing enum values.

`stale_claim` rejects obsolete attempt mutations even when the task has since returned to
`in-progress`. Replay of a previously committed mutation may return its recorded outcome without
performing it again. A settled claim's receipts are pruned 7 days after its last mutation; a later
replay is refused `stale_claim` and still does not run
([claim row retention](../2_design.md#31-attempt-ownership-and-recovery)). All worker write
routes carry claim context; generic task tools cannot bypass these checks. Status/run/footprint edits affecting an active claim must preserve it or use recovery.
Interrupted claimed leaves cannot use generic `orbit job resume`, which creates a different run.
Deliberate recovery revokes the old claim before a new attempt; branch evidence may be reused but
validation/handoff must be fresh. Owner-local mode uses a local-candidate handoff and authorized
local merge evidence; it must not enter the PR pipeline or require an origin. See [design
§3](../2_design.md#3-pull-mode-drain-and-the-pulled-leaf-pipeline) for both dispatch variants.

The reservation TTL is not a claim lease. Expiry does not authorize another worker, revoke a claim,
or remove the frozen non-pruned footprint used by status-derived task locks. Manual
inspection/recovery is required when no worker settles the claim. See [2_design.md
§3.1](../2_design.md#31-attempt-ownership-and-recovery).

## Invariants

- At most one current execution claim exists per task, and a request ID never creates two claims.
- A task executes once at a time: pull admission skips a task a live owner-local delivery run
  carries, and a local gate whose task came under a live claim while it waited skips dispatch as
  a `claimed_elsewhere` no-op.
- Transactional admission never admits an unsatisfied dependency or overlapping protected footprint.
- The owner alone orders work; invalid, conflicting, in-flight, OS-incompatible, crew-incompatible,
  and owner-held candidates are deferred or excluded with diagnostics. Follower capability
  declarations narrow eligibility, and the owner derives affinity from the live executors'
  declarations in its own [census](#executor-census-and-affinity). A follower cannot ask for an
  order.
- A refusal creates no claim. Idle persists only its receipt and diagnostics.
- Trusted invocation context fences execution machine and bound run; host labels confer no rights.
- Reassignment invalidates former attempt writes and landing authority before a new admission.
- Reservation cleanup can affect only the reservation associated with the settling claim.
- Owner and follower drains use the same admission boundary; legacy local admission cannot bypass it.
- Pull and task promotion do not grant merge authority; explicit handoff approval does.
- The handoff's captured `review` contract sets any required before-PR or before-landing
  evidence; task status `review` alone is not review evidence.
- Explicit ship runs and owner-local drains cannot bypass this admission
  contract; queued/bound leaf runs and unrepresented admissions consume capacity exactly once.

## Required failure coverage

Implement the [validation matrix](../2_design.md#8-required-validation-scenarios), including lost
pull responses, concurrent mutations, duplicate local dispatch, reassignment with a returning
worker, settlement during partitions, and merge-intent reconciliation. Contract review is not a
substitute for these tests.

The public owner-retry fixture retains the actual substitute worker until its run has an
owner and cancellation or exit is requested. Cancelled evidence comes from public cancellation;
failed evidence comes from the startup observer after a running worker exits. The fixture waits
for the supervisor to reap each launched child before removing its root. Concurrent same-key
requests, response replay, exact terminal-state assertions and refusal cases remain real calls;
an already-exited substitute cannot race a manual replacement of its terminal outcome.
The concurrent retry regression rendezvouses after reservation and immediately before log
creation, so both callers reach the same successor without relying on scheduler timing.
Every delivered substitute, including duplicate delivery of that pending run, stays owned
until its supervisor reaps it. Worker logs use exclusive creation under the pinned directory
and a no-follow existing-file open only on `EEXIST`; other failures propagate with the raw
errno and held/named directory device, inode and link counts. Concurrent creation never
requires weakening confinement, file modes or the no-follow policy.

## Agent Signature

claude authored the initial contract under [ORB-12488]; codex revised it after design review,
2026-09-18; claude reconciled it with the authorization decision and the shipped read-only surface
under [ORB-12495], 2026-09-19; claude recorded the executable owner-local claimed leaf under
[ORB-12616], 2026-09-20; claude recorded the owner's published-delivery acceptance and the retained
entry points' shared admission decision under [ORB-12500], 2026-09-20. claude reconciled the stale status wording under the live follower drain, 2026-09-29. claude added
executor crew capability and provider-unavailable release under [ORB-13941], 2026-10-04. The feature remains Draft while it is live (the same status as [2_design.md](../2_design.md)).

## Internal storage accounting

An idle receipt is eligible to compact immediately; claimed, running, handed-off and
repair-pending claims retain full receipts, as do failed or revoked claims with a preserved
PR. At the default 60-second idle sleep, one idle drain leaves 1,440 request
identities per day even after compaction. No age-based tombstone deletion is supported.

Run `orbit doctor admission-receipts` on the owner for a read-only snapshot. It reports
`full_receipts`, `tombstones` and, separately, `claim_mutation_receipts`, each with a
`count` and `logical_payload_bytes`. Bytes are the UTF-8 JSON payload lengths; they do
not include row keys, indexes, free pages or WAL and are not filesystem usage.
A pending journal recovery refuses this inspection rather than mutating state.

Add `--compact` for explicit runtime maintenance. Under the exclusive admission boundary,
it recovers pending commits, then replaces idle receipts, landed claim receipts and receipts
of failed or revoked claims without a preserved PR with permanent tombstones. Failed and
revoked claims with a preserved PR retain full receipts to authorize later external-merge
settlement, even if no handoff was accepted. Claimed, running, handed-off and repair-pending
claims retain full receipts, as does a receipt whose current claim is missing.
Reservation expiry and age never establish settlement. The tombstone preserves the original
machine ID, request ID and digest of the original input using the same persisted encoding
as replay. Exact replay returns `request_expired`, changed-input replay returns
`request_mismatch`, and neither can admit again. Repeated maintenance is idempotent.
The command reports `compacted_receipts` and the resulting storage snapshot, including
unchanged claim-mutation receipts; it does not invoke their separate seven-day pruning
on settlement. Operators schedule or run this command periodically: admission itself does
not scan receipt history, so idle full payloads accumulate until maintenance runs.
An already-recorded landing completion on a settled claim replays its retained claim-mutation
receipt before candidate observation; compaction of a NoDiff claim's admission receipt does
not prevent that replay. Changed completion input is still refused, and a settled claim
cannot perform a fresh landing mutation.

Execution provenance is optional on persisted records for backward reading. Run origin is
captured from the trusted runtime backend at insertion and is not updated by run upserts.
The shared run JSON projection exposes `executed_on`, and task show exposes
`job_run_machine` (reading legacy `job_run_host`); both use null when historical identity is unknown.
Artifact origin is supplied separately from artifact bytes and actor attribution. Task run
location must accompany a trusted run binding; changing a legacy/unqualified link does not
infer a location from a matching local run ID.

The internal API is `TaskV2Store::mutate_execution_claim` with non-deserializable
`ClaimInvocation` and typed `ClaimMutation`. Missing context fails closed. Mutation receipts are
scoped to immutable claim and mutation ID, compare the complete input, and replay their original
outcome without changing a newer attempt. `inspect_execution_claims` reports provenance, phase,
age, expiry, last event, unresolved intent and landing invalidation; it does not repair journals.
The internal typed handoff operation validates exact claim/run/repository/delivery/candidate/base
identity against trusted owner observations and digest-pinned owner validation artifacts. Its
journal decision includes review transition, closed execution phase, reservation release and, for
an applicable completion grant, immutable authorization plus a pending landing-start request.
Explicit operator review-state approval creates the same authorization/outbox pair idempotently;
agent capability cannot approve. Revocation cancels pending authority atomically, and unresolved
merge intent must first reconcile. The merge-intent write rechecks current evidence and authority,
including grant revocation within the SQLite transaction. Historical receipt replay does not grant
new execution or landing permission. The summary-only legacy handoff variant refuses new writes.

A published-PR claim whose ship contract captured a before-PR or before-landing `review` must
hand off typed evidence from the corresponding gate:
verdict, reviewed head and base SHAs, the reviewer's fix commit when it made one, reviewer crew and
run, and digest-pinned certificate and reviewer artifacts. A stored claim whose review contract is only
the removed selective policy (both timing flags false, `selective_before_landing` still present)
is not that capture: acceptance treats it as no review requirement, keeps those bytes on the
receipt, and accepts `not_required`. Review evidence on that claim is unexpected. Acceptance re-reads the certificate from
the owner task bundle and refuses, with a typed reason, missing or unexpected evidence
(`review_evidence_missing`, `review_evidence_unexpected`), a verdict that does not pass
(`review_not_passed`), a reviewed head or reviewer commit other than the handed-off candidate
(`reviewed_head_mismatch`), a reviewed base the owner's Git does not find under the candidate base
(`reviewed_base_not_ancestor`), a certificate that disagrees with the evidence, candidate, task or
repository (`review_certificate_mismatch`), and a crew, certificate schema or required-command list
other than the captured contract's (`review_contract_mismatch`). A legacy review contract without
`required_validation_commands` is also refused with fresh-claim guidance. When a before-PR or
before-landing timing was captured, acceptance requires the owner's current required-command list
to equal the captured list: a change since admission refuses the handoff as `review_contract_mismatch`
instead of rewriting the claim. That comparison does not apply to a retained selective-only
contract, whose current commands are still checked against the handoff's validation logs. Approval and landing
recheck the pinned evidence. An
accepted certificate is written to the owner's review store, so after-landing coverage excludes the
reviewed tree instead of reviewing it again. A claim without a captured `review` refuses before-PR
or before-landing evidence.

The claimed PR leaf produces before-PR evidence itself [ORB-13908]. The pull store creates the leaf with
a review admission seeded from the claim's captured `review`, never from the follower's settings,
and the leaf runs `review_gate_admit` → `review` → `review_gate_settle` between base
synchronization and push. The gate reads the claimed task through the worker binding, keeps its
attempt ledger in the follower's review store keyed to the claim, and sends the manifest, the
reviewer's report, the certificate and the verdict comment to the owner task as claim evidence;
the claim footprint does not widen until acceptance. `claim_handoff` carries the settled
evidence. A non-passing verdict fails the leaf before push, and the failure settlement blocks the
task. A follower that cannot run the captured reviewer crew requests no claim
(`before_pr_reviewer_unavailable`).

Failure and release settlements may carry the follower's review ledgers. The owner
rejects the entire carry if its executor differs from the admitted machine or any
ledger belongs to another task or claim. It imports ledgers only after the claim
journal accepts the settlement's machine, bound run and current authority, or
recognizes its exact recorded replay. Refused settlements cannot create ledgers or
replace reset history. Import failures are logged without undoing the settlement;
an exact retry can complete the import, preserving an operator reset already held
by the owner.

When the captured contract is before-landing instead [ORB-14849], the PR leaf publishes first,
then runs `landing_review_gate_admit` → `landing_review` → `landing_review_gate_settle` before
pinning validation. A reviewer fix is validated on its new head and pushed under a lease on the
published head; the final candidate and validation are then pinned. The handoff carries separate
`landing_review_evidence`, which the owner checks against the captured contract and candidate. A
non-approve verdict fails the leaf with the PR open and unmerged; an evidence-only gap after
publication is not held.

Production acceptance of a claimed leaf is reached from
`crates/orbit-core/src/unit/distributed/serve/settlement.rs` through
`app::review::accept_task_handoff_outcome`, re-exported from
`crates/orbit-core/src/app/review/mod.rs` and implemented in
`crates/orbit-core/src/app/review/handoff/accept.rs`. That path validates the trusted observation,
records the acceptance through the task store, then dispatches recorded landing authority through
`ReviewLandingDispatch`. Trusted observations must come from provider/Git state and owner validation
policy. No-diff observations additionally require the existing already-landed Git checks; their
report shape, scope projection, criteria and log requirements are shared with the local verifier.

Owner approval and revocation enter through the dashboard actions in
`crates/orbit-core/src/app/review/dashboard.rs`, which call
`approve_handoff_as_operator` and `revoke_handoff_as_operator` in
`crates/orbit-core/src/app/review/handoff/console.rs`. Those console operations perform the private
`approve_task_handoff` and `revoke_task_handoff` mutations in `handoff/accept.rs`. The durable
landing-start outbox is read in production by
`crates/orbit-core/src/unit/landing/dispatch.rs::dispatch_landing_requests` from
`rt.stores().tasks().landing_start_requests()`; its task-store query is implemented in
`crates/orbit-store/src/claim/handoff/queries.rs`. The owner console also reads that
task-store outbox when building its handoff projection. It survives restart without an active drain
or sweep.

Under `test-support`, `review/mod.rs` publicly re-exports `app::review::accept_task_handoff` and
`landing_start_requests` as test helpers: the former wraps the production outcome function, and the
latter exposes the task-store outbox for tests. Test-support builds also publicly re-export the
owner-console approval and revocation methods for tests. Production dashboard actions reach those
same implementations through the private review module tree; revocation also has an internal
`pub(crate)` re-export in non-test-support builds. These are owner-domain APIs, not registered
distributed tools.
Generic tool/friction omitted-context fencing and transport propagation are enforced on the owner
(a claim-scoped write that omits its claim context is refused), and the one source switch,
`DISTRIBUTED_MUTATION_ENTRY_POINTS_ENABLED`, is now `true`.

Journal intent schema 2 carries replayable evidence. The reader still accepts schema 1 intents;
older executors refuse schema 2 rather than silently applying a transition without its evidence.

### Owner landing consumer

Recording completion authority dispatches the owner-local `task_landing_pipeline` from the outbox in
the same call, so authorized work lands with no drain, routine or schedule running.
Handoff identity keys one durable landing attempt and the dispatch key: a merged handoff refuses
re-dispatch, a live owner job is not dispatched twice, and a pending request whose job was never submitted
or whose exact owner job is durably terminal is recovered as the next attempt by an explicit dispatch pass.
A pending request whose dispatch fails stays pending and does not stop the other pending requests of that pass.
`unit::landing::dispatch_landing_requests`, `land_handoff` and `landing_attempts` are internal
owner-domain seams alongside the handoff ones; landing a named handoff is how a stopped attempt is
retried and an uncertain one reconciled.

| Operation | Required owner behavior |
|---|---|
| Dispatch landing | Operator context, current unrevoked authorization and no landing invalidation; open exactly one attempt per handoff and attach only the job that owns it |
| Publish merge intent | Recorded durably before the external call, after rechecking authority, candidate observation and pinned validation evidence |
| Reconcile merge intent | Resolve against the provider's actual state or the owner-local target ref; an unresolved intent blocks completion, revocation, recovery and reassignment |
| Complete landing | Requires an open attempt, a resolved intent, current authority and verified merge evidence; moves `review -> done`, settles the attempt and the outbox request atomically |
| Stop landing | Durable evidence for changed identity, conflict, refused protection or an exhausted check budget; the task stays in review and a repair needs fresh validation and a new handoff |

The landing step observes the pull request, the owner checkout's landing ref or the no-diff covering
commit itself; it reuses the pinned `pr_complete` delivery identity and merged-with-merge-commit
evidence without a follower run or path, checks the head on every poll, resolves candidate and base
objects locally, and requires the validated base to remain reachable from the landing ref. An
observation that is not the accepted candidate is refused before any external merge. Owner-local
candidates fast-forward the local landing branch and are verified from the ref, after a direct
landing intent naming the handoff's task is retained; no-diff delivery makes no external call and still requires typed evidence and completion authority. The owner never
rebases unvalidated code and no administrative bypass exists.

### Worker coordination transport

Internal seeded-claim execution binds `WorkerInvocation` at runtime. Task/dependency reads and
coordination mutations route to its owner destination, never a follower-local fallback. SSH login
provides destination access; the claim transaction independently fences task, machine, bound run
and phase. Neither tool arguments nor editable job input can replace the invocation or elevate a
managed proxy to operator. Protected process and Linux PID-namespace bindings carry it through
subprocesses, detached workers and same-bound-run retries; missing required context refuses.
Binding resolution is identity discovery, not authorization: a `/proc` entry the caller cannot
read leaves the process unbound, so an unrelated host process still opens a runtime on a machine
that holds binding rows, and only a child that requires a worker context refuses.

Generic task evidence/document updates and claim-scoped friction use the owner commit journal.
An omitted friction task inherits the bound task; conflicting arguments refuse. Friction allocation
and its deduplication receipt commit with the claim fence. Deliberate recovery prevents a late
attempt from publishing, including after reassignment. Identical accepted retries return the
recorded mutation result. Generic review transitions still require typed handoff acceptance;
executor-local Git checks are not forwarded as remote filesystem operations. Artifact bytes are
read locally, with origins and task run links derived from runtime claim provenance.

These internal seams carry no public entry point of their own; the registered executor lifecycle
([ORB-13625]) reaches them. Recovery and approval stay owner-operator actions. No schedules
change.

### Caller checkpoint status

The job-store caller checkpoint preserves request identity, unique leaf
binding, launch uncertainty and disconnected settlement. Its refill loop is the
follower's pull drain: `orbit run auto --pull <selector>` runs it as the
`workspace_pull_pipeline` job, invoking the owner's `orbit.task.pull`,
`orbit.drain.claim.bind` and `orbit.drain.claim.settle` operations over the runtime-owned
internal route (see [ORB-13625] below). These handlers are absent from ordinary MCP; the owner
exposes no other pull endpoint.

[ORB-12616] made the owner-local half executable. A claim's leaf is one of two
internal handoff-only definitions chosen by the owner-resolved ship mode —
`task_claimed_pr_pipeline` or `task_claimed_local_pipeline`. Both bypass
rediscovery and reservation, carry no completion input, contain no merge or
completion step, and end at the typed handoff. The owner-local one publishes
nothing at all, so the no-origin scenario needs no remote and no PR
credentials. Its refill loop now runs against real adapters: admission on the
owner's commit boundary, binding and settlement on the owner's claim journal,
and the leaf launched through the existing worker supervisor under the trusted
process binding.

The owner declares what a claim must pass in `workflow.required_validation_commands`.
With before-PR review on, admission freezes that list in `ship.review.required_validation_commands`;
the claimed leaf inherits it into its review admission, manifest and certificate. Every captured
command needs a required passing review record. Review settlement uses this owner-admitted
snapshot, never a later config value or the follower's own list. An explicit `[]` is a known
no-check contract; an absent legacy field cannot establish the validation contract and requires
a fresh claim under the current protocol.

Admission also freezes the owner's `review.baseline_commands` in
`ship.review.baseline_commands` [ORB-14684], omitted when empty. The leaf's settlement reruns only
these and the required commands to check a red-base claim, and refuses a failure of either filed as
a `diagnostic`. The certificate records the list, and acceptance refuses a certificate whose list
differs from the captured one as `review_contract_mismatch`. A missing field reads as no baseline
commands, so an older contract or certificate means what it meant when it was written; a leaf
that does not carry the list cannot deliver a before-PR claim from an owner that lists any.

Candidate validation can also carry `flaky` evidence on an exit-zero handoff log: the initial required-command failure, a comparable passing base, and one passing isolated candidate replay of at most three failed tests. The report pins the command, run, base and tested head; its `failing_tests` selection must match the named failures and its executed count must cover all of them. Acceptance refuses mismatched evidence, records `flaky_validation` in owner task history, and files each command/test signature once as a friction before dispatching landing. Pre-publication validation passes the same record to PR rendering and pinning. See [candidate-only flakes](../../../config/30-validation-holds.md#replay-candidate-only-flakes).

The separate deterministic candidate validation runs the owner's required commands captured
at claim admission, and the owner verifies its exact-run, exact-head logs against its current
list at acceptance. The executor's local configuration cannot replace those requirements.
For a before-PR claim, acceptance also requires the owner's current list and the certificate's
list to match the admitted snapshot,
so owner-policy drift fails closed with fresh-claim guidance. An explicit empty required list runs
no candidate-validation command and permits a handoff without validation logs; the other handoff checks still
apply. Each captured log is attached to the owner's task as a digest-pinned artifact. The typed
handoff is written as the claim's durable pending settlement before any owner call, so a disconnect
leaves one immutable settlement to retry.

[ORB-12500] delivered the owner's acceptance of a *published pull request*:
the owner reads the pull request from the provider, pins the reported head
branch, base branch and head commit against the submitted candidate, refuses a
closed-without-merge or self-contradictory state, and resolves the candidate
and base objects in its own checkout under the same tree-identity and ancestry
rules the executor applied. Accepted revisions go through one shared rule that
handoff acceptance and the landing attempt both call.

A claimed leaf that verifies a clean base instead delivers `NoDiff`, with a digest-pinned
clean-tree verifier checkpoint (`verified_no_diff`, `verified_already_landed` or `verified_already_resolved`) and captured
required validation. On the report route, the sandboxed implementer writes the report and every declared log beneath `.orbit/tmp/`
and returns `no_diff_artifacts` entries with artifact `path` and scratch `source_path`.
Commit confines and bounds those reads, imports only the report and its declared logs
through the claim, and reuses the existing no-diff/already-landed verifier; a skip flag
alone refuses this route. An `already_resolved` outcome names `cargo test` selectors that
`claim_validate` replays on the base outside the agent sandbox, each required to pass at
least one test; their logs join the handoff's validation [ORB-15747]. Those selectors may stand without a report [ORB-22407]: when neither clean-tree report artifact exists, commit records `verified_already_resolved` with the selectors and the implementer's summary as its evidence, and `claim_validate` still runs the required commands and the replays before handoff. A supplied report stays authoritative, so a malformed or failed one is refused, and a summary alone is refused. A `no-diff-expected` task whose implementer returns no report
(a review that files findings) instead commits to a `skipped_no_diff_expected` checkpoint
naming its task, run and pinned base [ORB-14791]. The owner's own pipeline skips the same
clean commit on the tag alone; the claimed checkpoint lets the owner recheck that its copy
of the task still carries the tag. As the owner's pipeline also skips `validate` for the tag,
`claim_validate` runs no required command, deferral replay or already-resolved replay for this
checkpoint and records `skipped_no_diff_expected` with no validation references. The owner
exempts exactly this checkpoint, on a task its copy still tags, from `required validation
missing` at acceptance, approval and landing; any log the handoff does carry is still checked
for the exact claim, run and candidate [ORB-15764]. A claim admitted before an owner upgrade and
settled after it was run by the older leaf, which still pins the required logs for this skip,
and the upgraded owner accepts them. A newer leaf's empty skip reaching an owner that has not
upgraded is refused as `required validation missing`; the settlement stays pending on the
follower, is redelivered with backoff, and is accepted once the owner runs the newer build. A claimed tagged leaf whose worktree changed or whose HEAD
moved is refused at commit as `no_diff_expected_changed`, before the index is touched: it has
no pull-request route for code, while the owner's own pipeline still commits such a change
[ORB-14247]. Both claimed leaves support it, and the PR leaf skips branch
preparation, rebase, push and PR creation. No before-PR reviewer runs because no PR exists.
The owner resolves its live base independently and requires it to contain the base
the run synchronized onto [ORB-15074]. Candidate and tested HEAD equal that synchronized
base, with no commits or pending changes of their own; advancement of the live base
alone does not refuse the handoff. Acceptance and completion recheck the report,
its underlying evidence and logs.
An already-landed checkpoint also retains scope, criteria and covering-commit ancestry/marker checks,
including a covering sibling task. The implementer and owner both check Git's recorded file contents
for subsequent edits to a covered file, even if the file was restored before the tested revision.
Each covering hunk needs unique before and after images, including the surrounding lines at a
deletion. Later edits descended from the covering commit must leave each covered region intact, and the
after image must still match uniquely at the tested revision. This proof is limited to regular UTF-8
text files within the verifier's size, hunk and history bounds. When proof fails, the refusal names
the path. Deliver any missing changes. If the pinned current revision satisfies the task, document
the criteria and capture fresh required validation on it through the `no-diff.json` route. The
executor's branch need not exist on the owner.
`NoDiff` completes through the same authorized `review → done` landing boundary without an
external merge. A review-only completion contract still waits for owner approval; a
base that no longer contains the synchronized revision, or changed evidence,
refuses completion. The legacy `AlreadyLanded` delivery variant still
reads persisted handoffs; claimed leaves use `NoDiff` for this case.

[ORB-13625] delivered the follower half. The owner's `orbit.task.pull` input is
the caller's durable `AdmissionRequest` (request ID, caller version and schema,
`caller_before_pr` and `review_gate`, run context, and the ship contract its probe reported); it
answers `{receipt, claim_state}`. A follower drain also sends its window's crew capability as `crews` [ORB-13941].
`orbit.drain.claim.bind` takes `claim_id`,
`run_id` and the receipt's `ship`; `orbit.drain.claim.settle` takes `claim_id`,
an optional `run_id`, and the executor's durable settlement (`AcceptHandoff`,
`Fail` or `Release`). Each resolves the caller machine from the session
(its caller-chosen label for SSH MCP, the accepting machine identity locally)
and replays under a per-claim mutation ID (`pull-bind:`, `pull-fail:`,
`pull-release:`, `pull-handoff:`). The follower's `RoutedPullPeer` calls them over the federated
transport, and `orbit run auto --pull <selector>` runs the refill loop as the
`workspace_pull_pipeline` job. A local request the owner refused and holds no
receipt for closes as `Refused` (a new terminal phase that releases its slot);
see the caller-side implementation status in design §3.

A settlement can carry a list of completed leaf invocations for usage
attribution. The owner retains up to 256 readable entries. An unreadable entry
or an entry with an execution crew name longer than 200 bytes is skipped.
When the owner drops such entries, the settlement answer includes
`dropped_invocations` with each entry's zero-based `index`, diagnostic `kind`,
and `field`. The owner logs the same diagnostic without the reported value.

## Task References

- [ORB-12488] — authored this design folder.
- [ORB-12495] — added the probe, receipt lookup and claim listing.
- [ORB-12500] — added published-PR observation and the shared entry-point admission decision.
- [ORB-12528] — landed the task/reservation commit boundary.
- [ORB-12616] — made the owner-local claimed leaf executable.
- [ORB-13625] — enabled follower pull, routed owner coordination and the mutating runtime entry points.
- [ORB-13895] — prepared [V1 review policy is none](../4_decisions.md#v1-review-policy-is-none) for before-PR review on claims and handoffs.
- [ORB-13908] — enabled the before-PR review gate on claimed leaves.
- [ORB-13918] — prevented pull from admitting a task already carried by an owner-local delivery run.
- [ORB-13941] — filtered pull admission by runnable executor crews and provider availability.
- [ORB-13992] — narrowed review admission to the captured `review.before_pr`; after-landing review never refuses a pull.
- [ORB-14192] — bound required review validation evidence to the owner-admitted command list.
- [ORB-14247] — stopped `no-diff-expected` tasks holding context locks.
- [ORB-14257] — typed claimed-leaf failure classes; only candidate and task-input failures block, others release within a per-task budget; host failures suppress the host for the window; a claimed PR leaf continues a kept candidate it can fetch.
- [ORB-14259] — added the verified NoDiff handoff for claimed work.
- [ORB-14474] — enabled remote admission of no-diff-expected tasks through the NoDiff handoff.
- [ORB-14684] — made captured baseline commands binding on claimed review settlement.
- [ORB-14724] — moved candidate discovery outside the exclusive admission section and revalidated inside it.
- [ORB-14791] — added a verified clean-base checkpoint for claimed no-diff-expected tasks.
- [ORB-14849] — added before-landing review against the published PR head.
- [ORB-14938] — added owner-relative OS affinity and the expiring-batch boost to pull admission order (§2).
- [ORB-15106] — removed host-wide stalls for partition-local admission: it runs under a shared host lock with the candidate's partition held exclusively, and only a decision reading another partition's dependency keeps the host-wide section.
- [ORB-15192] — made before-landing review selectable by executor machine.
- [ORB-15332] — removed the unused admission compaction helper without changing runtime behavior.
- [ORB-15514] — reserved owner-admitted wave footprints before leaf dispatch.
- [ORB-15573] — settled provider refusals as provider holds rather than candidate failures.
- [ORB-15747] — replayed already-resolved test selectors on the claim host for clean-base native evidence.
- [ORB-15764] — exempted no-diff-expected claimed deliveries from required validation, matching owner delivery.
- [ORB-15774] — filtered pull admission by the executor host forecast’s admissible work profiles.
- [ORB-17304] — ordered pull and owner-local admission against the live executor census (§2, §9).
- [ORB-17641] — removed the unused admission receipt accounting API.
- [ORB-19393] — verified base-merge chains, bounded inherited recovery and reconciliation of externally merged handoffs.
- [ORB-19424] — connected admission receipt compaction and separate logical storage accounting to `orbit doctor admission-receipts [--compact]`.
- [ORB-14149] — classified model-capacity failures without retrying the unavailable model.
- [ORB-22407] — enabled evidence-bearing already-landed and no-diff claimed handoffs.
- [ORB-22808] — fixed admission-affinity reach at the band and deprecated the old setting.
- [ORB-24115] — added the internal late effort report for settled claims.
- [ORB-15074] — accepted a clean NoDiff handoff when the live base advanced beyond its synchronized base.
- [ORB-40378] — added the live-leaf report for memory-stalled claims.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

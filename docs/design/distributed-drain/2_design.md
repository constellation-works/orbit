---
title: Distributed Drain — Design
owner: claude
created_date: 2026-09-18
updated_date: 2026-12-30
last_validated: 2026-12-30
status: Draft
feature: distributed-drain
doc_role: design
type: design
summary: "One owner, multiple execution hosts: idempotent claims, routed authority, manual recovery, explicit landing, shared entry admission, owner-captured review timing, and non-pruning context footprints."
tags: [distributed-drain, multi-host, pull, federated-mcp]
paths: ["crates/orbit-core/assets/jobs/workspace_auto_pipeline.yaml", "crates/orbit-core/assets/jobs/task_pr_pipeline.yaml", "crates/orbit-core/assets/activities/classify_workspace_auto_tasks.yaml", "crates/orbit-runtime/src/stored/locks/", "crates/orbit-cmd/src/registry/runtime/mod.rs", "crates/orbit-mcp/**"]
related_features: [distributed-drain, federated-mcp, host-registry, activity-job, policy-sandbox]
related_artifacts: [ORB-12488, ORB-12516, ORB-12582, ORB-12616, ORB-12968, ORB-13625, ORB-13642, ORB-13663, ORB-13941, ORB-13992, ORB-14149, ORB-14247, ORB-14260]
---

# Distributed Drain — Design

> **Status: Draft, live.** Live on the owner: the claim/admission substrate, owner-local
> claimed leaves, handoff acceptance and approval, the landing consumer, the runtime-owned
> drain protocol, operator CLI diagnostics and claim inspection, dashboard actions, shared
> capacity and entry-point admission. Live on a replica: the routed follower peer and
> `orbit run auto --pull`
> (`workspace_pull_pipeline`). `application::contracts::DISTRIBUTED_MUTATION_ENTRY_POINTS_ENABLED`
> is `true`; it remains the one source switch every mutating entry point names.

This doc covers v1: one owner checkout, any number of replica checkouts on other hosts, each
replica running the drain in pull mode against the owner, and the machinery the shape retires.
Deferred to [3_vision.md](./3_vision.md): a cloud-offloaded owner store, crew auto-assignment,
and follower-side merge. Rationale lives in [4_decisions.md](./4_decisions.md).

## 1. Roles: one owner, N followers

Roles are the host-registry catalog roles, unchanged. The owner checkout has no checkout-level
`owner_machine_id` (its logical owner is the local `machine_id`); a follower is a replica checkout
whose `owner_machine_id` names the owner machine. `RegisteredRuntimeFactory` carries the replica
owner into Core's coordination-write guard
(`crates/orbit-cmd/src/registry/runtime/selection.rs::replica_owner_for_checkout`), and
`automation/ownership.rs` refuses delivery automation on a replica. No role, fleet table or host
list is added.

**Operator precondition: one control plane per repository.** A repository initialized as owner on
two hosts is collapsed first by re-registering one checkout as a replica and migrating or draining
its tasks. The federated mux cannot detect the collision; this is a runbook step.

## 2. The ready queue and `orbit.task.pull`

The **ready queue** is a logical owner-side query over `backlog` tasks whose dependencies are all
`done`, ordered by the automatic-dispatch comparator (corrective tags, task-ID tie-breaker). No
materialized table is required; any projection is advisory until admission revalidates it.
Followers never compute readiness or priority. The owner orders each admission, pull and
owner-local alike, against its live
[executor census](./specs/task-pull.md#executor-census-and-affinity) ([ORB-17304]): one row per
executor machine, upserted with each pull receipt and on each pass of the owner's local drain,
live for ten minutes or while its machine holds a claim. Within a band, work only the
requesting executor can run leads, and among the rest work fewer live executors can run;
The reach is fixed at the band; the former `workflow.admission_affinity` key, which could narrow it to a priority or turn it off, was removed [ORB-22808].
[ORB-14938] first added owner-relative OS affinity; the census [ORB-17304]
implemented supersedes that narrower preference.

`orbit.task.pull` is an owner-only `control_plane` tool; its contract is
[specs/task-pull.md](./specs/task-pull.md). Candidate selection, readiness and footprint
validation, reservation, claim creation, `backlog → in-progress`, history and the request result
commit in **one store transaction**, and every other task-update and reservation path shares that
serialization boundary. Pre-checking outside the transaction is insufficient.

**Substrate (live, [ORB-12528]).** `orbit-store`'s task/reservation commit boundary publishes a
task transition, its history, a reservation and dependent coordination rows as one durable
decision ([task_commit_boundary.md](../../design-patterns/task_commit_boundary.md)). Normal runtime
construction uses `CoordinatedWorkspaceBackends::workspace_coordinated_backends`. Write-free opens
(`Stored::open` with `StateAccess::WriteFree`), read-only opens whose partition is
absent, and the supported storage-access fallback (`is_readonly_or_access_failure`) use
`CoordinatedWorkspaceBackends::workspace_observational_backends` instead. Both compose the same
task and reservation backends over the shared boundary; the observational route opens it with
`TaskCommitBoundary::for_observation`, so opening initializes nothing on a settled partition.
The internal owner
admission API builds immutable receipts and claim lock surfaces on that journal and shares
its ordering with readiness reporting; a host admission lock serializes cross-workspace
dependency checks.

**Request identity.** A caller durably allocates a `request_id` before each pull, scoped to the
owner workspace and runtime execution-machine namespace. A retry with the same input returns the
stored result, never another task; the drain run ID is context, not an idempotency key.

- `idle` results are stored too; a later poll uses a new ID. Refusals create no claim. A refill
  pass stops at its first idle response.
- No deletion may let an old ID become a new admission: v1 keeps compact tombstones forever and
  full receipts for unsettled claims and failed or revoked claims with a preserved PR,
  and exposes their counts and bytes. Bounded retention needs a
  protocol that rejects retired namespaces, not a time-based DELETE.

Admission compaction and accounting helpers were removed as unused by [ORB-15332]
and [ORB-17641]. [ORB-19424] subsequently restored the promised operational path.

**Operational retention ([ORB-19424]).** On the owner, `orbit doctor admission-receipts`
reports full admission receipt and permanent tombstone counts and logical payload bytes.
`orbit doctor admission-receipts --compact` runs maintenance under the admission boundary:
it replaces idle receipts, landed claim receipts and receipts of failed or revoked claims
without a preserved PR with tombstones carrying the original machine ID, request ID and
input digest. Failed and revoked claims with a preserved PR keep full receipts to authorize
later external-merge settlement, even if no handoff was accepted. Claimed, running,
handed-off and repair-pending claims keep full receipts; a missing claim also keeps its
receipt. No age or reservation expiry substitutes for settlement. Exact replay
of a tombstone returns `request_expired`; changed-input replay returns `request_mismatch`.
The diagnostic without `--compact` is read-only and refuses pending journal recovery.
Claim-mutation receipt counts and bytes are reported separately; their seven-day pruning
on settlement (§3.1) is unchanged and is not run by admission maintenance. While that
mutation receipt is retained, an already-recorded landing completion on a settled claim
replays before candidate observation, without requiring its full admission receipt again.
Changed completion input remains refused by the mutation receipt. Logical bytes
count UTF-8 JSON payloads, excluding row keys, SQLite indexes, free pages and WAL. Maintenance
is explicit: operators run `--compact` periodically; pulls do not scan historical receipts.

The response carries the task, resolved ship inputs, and a **claim handle** (`claim_id`,
`reservation_id`, reservation expiry, runtime execution machine). A claim identifies one attempt,
including the interval before a leaf run exists. Owner and follower drains use the same path.

**Footprints.** There is no epic path ([§7.1](#71-epic-machinery)); an `epic`-tagged task is an
ordinary entry using its own `context_files`, and sequencing is expressed with dependencies.

- `context_files` are optional, but an empty list holds no context lock. A single-slot local
  drain, an explicit `orbit run ship <id>` and owner pull admission admit a backlog task with no
  selectors on the next pass. A local drain or discovery ship with more than one slot applies
  the whole-tree footprint rule to selector-free editing work with no readiness waiver.
  While an enabled `preparation_eligible` routine this host owns would still prepare it
  (its eligibility admits the task, the pilot has not assessed it, and
  `max_wait_minutes + deadline_minutes` since its last change have not elapsed), the task
  waits as `awaiting_footprint`. Otherwise it starts only when no other leaf is in flight
  and nothing editing was selected ahead of it in the wave (`awaiting_exclusive_slot`).
  The first such waiter reserves the tree, so lower-ranked editing work defers to it
  (`exclusive_reservation`). While it runs, other editing work is deferred
  (`unknown_footprint`) and `no-diff-expected` work still admits. Conflicts from undeclared
  edits are handled at landing by rebase and conflict repair.
- An operator's `readiness-waived` tag or a checkout with no enabled
  `preparation_eligible` routine waives the whole-tree rule and unassessed-complexity gate
  for backlog work. A definition that cannot be read or parsed is not that absence: both
  guards stay and the drain reports the configuration problem. The local drain admits selector-free tasks beside other work without
  reserving the tree, and still locks declared selectors. It records `admitted_unprepared`
  for admissions under the pilot-off rule. An enabled pilot owned elsewhere, paused on the
  host or ineligible for the task keeps the whole-tree rule in effect
  ([spec](../automation-triggers/specs/unprepared-admission.md)).
- Remote pull claims tagged
  `no-diff-expected` work like any other: the claimed leaf hands off `NoDiff`
  ([task-pull](./specs/task-pull.md)). Work that must stay on the owner is pinned with an
  `os:` tag or a crew, not by this tag. Invalid declared selectors still fail canonicalization.
  The v2 reservation path admits an empty surface as a no-op, while `orbit.task.locks.reserve`
  refuses an empty task-scope reservation.
- Context is never pruned by filesystem existence. Selectors are canonicalized and held to
  repository boundaries, but selectors for not-yet-created files and symbols are preserved;
  `allow_missing_context` governs explicit operator existence checks and records the exact
  creation intent task-pilot honours; it never affects admission. Admission, reservation,
  status locks and task reads share `orbit-runtime` `base/path/declared_context.rs::declared_context_files` [ORB-12490].
- An entry matching `workflow.unlocked_context_paths` (default `["**/*.md"]`, matched against
  the selector's anchor path) stays in the task's context, so the agent envelope still lists
  it, but takes no context lock. `orbit-runtime` `stored/locks/index.rs::lock_context_files_for_task`
  and the indexed reservation surface leave it out, so local drain waves, readiness,
  `list_backlog_tasks`, `orbit task eligible`, surface reservations, lock contention and
  `reserve_locks` never conflict on it. Two tasks sharing only such a file beside their own
  code run together, and landing reconciles the text by merge and conflict recovery. A task
  whose every declared entry matches (a docs-only rewrite) keeps them all locked: two rewrites
  of one document are where a text merge can silently produce contradictory prose. Its lock does not hold back a mixed task that only
  touches the same file, because that task does not request it. Build and CI definitions and
  code never match the default. `[]` locks every entry. Owner pull admission still checks a
  claim's full declared footprint against in-flight tasks, so a remote claim may wait on a
  shared Markdown file that a local wave admits. The reverse holds too: the work-start guard
  (`guard_ordinary_footprint`) compares a task's whole canonical context with every protecting
  claim's frozen footprint, unlocked entries included, so the backlog snapshot and explicit
  `list_backlog_tasks` defer a task that guard would refuse (`ClaimHolders::refusing_work_start`,
  sharing `claim_refusing_work_start`) as `context_lock_conflict` naming the claim, rather
  than admit it and fail it at worktree setup on every pass [ORB-23894]. A known no-diff
  holder's claim still fences only its own task.
- `workflow.lock_modes` decides which overlaps block. It is an ordered list of
  `{pattern, mode}` entries, where `pattern` is a Rust regex searched for in the selector's
  normalized anchor path (the path `OverlapScope::Anchored` holds) and `mode` is `exclusive`
  (the default) or `shared`. The first matching entry wins. Two overlapping selectors meet at
  an **overlap point**: the narrower anchor, or the common anchor when the two are equal
  (`OverlapScope::overlap_point`). An overlap whose point is shared is waived, so `dir:a`
  against `file:a/mod.rs` is waived when `mod.rs` is shared, while `dir:a` against
  `file:a/lib.rs` still blocks. `module:` and `command:` selectors have no point and always
  block. The only overlap rule is `orbit-common`'s `FootprintLockModes::blocks`, and the
  checks below all call it rather than keeping their own copy of the all-exclusive rule.
  Local waves (`auto_admission`), readiness, backlog exclusion, surface reservations,
  `orbit task eligible`, `reserve_locks` (through `OverlapIndex` and the runtime lock index)
  apply it, and so do the owner's pull `Screen`, owner-wave admission, execution-claim
  checks, the in-progress footprint guard and the reservation store. The store-side checks read
  the modes from the `Store` handle the runtime opens with them. Diagnostics such as
  `deferred_conflicts`/`blocked_by` and lock-wait blockers name only overlaps that still
  block. A shared path is a choice to resolve a conflict at landing (`base_conflict`, rebase
  or landing repair) rather than prevent it. The setting is owner-side admission
  configuration. It is not in the follower request or its fingerprint, and receipts do not
  record it, so an owner or follower that predates it behaves as all-exclusive. Core ships no
  shared patterns.
- A task filed by a review (tagged `code-review`, `delivery-code-review`, `qa-full-sweep`,
  `qa-sweep` or `security-review`) keeps selectors the finding names as substantive change
  targets. Read-only evidence belongs in the description, not the lock footprint; incidental
  shared-reference edits such as a line in the [configuration reference](../../config/README.md) also stay out, while the implementer
  still updates affected docs in the same PR and auto-fix resolves textual merges. Task-pilot
  may drop a selector it verifies needs no substantive change by recording its exact selector
  and inspection reason in `context_evidence_dropped`. Apply accepts those records only for
  omitted, resolving review selectors, never proposed targets or operator creation grants,
  and persists them with the assessment audit. Unexplained omissions still retain filed order
  as `context_evidence_retained`, preserving the silent-omission guard [ORB-15285]. Retained
  selectors count toward the over-attachment finding. A selector that no longer resolves is
  dropped and reported like any other missing target, and an operator `orbit.task.update`
  that narrows the scope is respected.
  The canonical workspace-root selector `dir:.` resolves to the pinned commit's root tree.
  Proposed selectors, evidence retention and missing-target inspection share that lookup;
  they never infer its kind from the mutable checkout. Parent and absolute anchors, symlink
  targets, Git links and file selectors for directory trees remain refused.
- The original canonical footprint is immutable in the admission receipt. The live claim
  protects it through execution and review, including after reservation expiry; only owner-validated
  widening at handoff may add selectors, and checkout contents cannot shrink it.
- Previously pruned declarations are restored from task history where possible
  (`app/task/context_repair.rs`, via `orbit task lint --restore-pruned`) or reported for
  operator repair, never guessed.

**Preparation holds.** A successful prepare checkpoint of a pending, running, or
retrying task-pilot run withholds every task it prepared from local auto and ship
selection, readiness, and owner pull admission. Pull records the hold in
`deferred_conflicts` and excludes it from queue depth. A terminal pilot run releases
the hold, including after owner reconciliation. The checkpoint is an advisory
selection hold, so an admission racing its publication still settles the pilot's
old assessment as `superseded` without an ordinary write to the claimed task.

**Cross-workspace pilot dependencies.** A task's `dependencies` may name a
task owned by another workspace registered on the same machine. Task-pilot
apply keeps its dependency graph and its locks local to the assessed
workspace: a foreign dependency takes no local lock, and its completion is
read through the registered-owner lookup behind `resolved_dependencies`
(an archived dependency that reached `done` before it was archived counts
as done). A dependency no registered workspace holds is the only one that
fails approval as `task not found`. When a pilot applies its assessment
but approval then fails deterministically, the drain records the task
`pilot_unresolved` and holds it for the operator — it is not piloted again
until the task changes or an operator approves it. An apply that applied
at least one task while leaving others unresolved still reports `failed`
with its counts, but the pipeline guard passes it as held, so the applied
tasks' receipts stand and only the unresolved tasks are held. An apply
whose unresolved tasks are all apply-rejected assessments (`invalid`
after the targeted repair round) is likewise passed as held regardless of
its applied count, counted in the guard's `rejected_apply_held_count`: the
refusal is fail-closed by design and its tasks are already held. An apply
that failed for another reason — a failed or skipped partition whose
tasks are not all `invalid`, a missing apply envelope, or no unresolved
tasks — still fails the guard.

**Applied pilot holds.** The latest applied assessment's typed holds are read on
every admission path from its atomic audit (`app::task::pilot::pilot_admission_hold`).
Operator-validation and `host_operational` holds normally defer the task from every
executor. [ORB-21238] lets an operator skip ordinary pilot holds with `no-pilot`;
[ORB-21767] preserves a current host-operational hold before applying that skip.
The latter seals the assessed material and pilot evidence in
`host_operational_hold`; older receipts are backfilled at admission. Without an
applicable skip, both require an evidenced decision through the trusted human update path, a re-scope,
or a newer assessment to release them. Backlog approval and `no-diff-expected`
do not exempt host-operational work, and a decision grants no tools. A
`native_os_hold` (a criterion needing native evidence from an OS the task's `os:`
tags do not name) is judged against the requesting executor's
`AdmissionRequest::os`, so pull defers it only from a follower of another OS,
naming the criterion and the tag in `deferred_conflicts`; the in-section re-check
applies the same rule. A task whose `os:` tags exclude the executor is left to
the OS filter below. When the finding names one OS and the task has no `os:`
tag, the pilot's atomic apply adds that tag, so the OS filter routes it. The
same hold may carry a machine requirement (`required_machine`: evidence only
the owner's own store, services or data can produce), judged against the
requesting identity's machine id: pull defers the task from every other
machine with a `Machine requirement:` reason.

**Eligibility.** Pull filters on the executor's host OS and its crews. The OS filter
[ORB-14005] added it: each request carries the executor's OS (`AdmissionRequest::os`, protocol revision
4), and the owner skips a ready candidate whose `os:` tags (`os:linux`, `os:macos`,
`os:windows`; several mean any one) name no OS the executor runs, recording it in the receipt's
`os_unavailable`. The tags are parsed once, by `orbit_types::task::TaskOsRequirement`, which the
owner's local drain, ship discovery and `orbit run ship` read too, so a task no current host can
run stays in the backlog with the wait named rather than being claimed and failed. A task tagged
`ui` also needs a host with a verified headless browser kit: each request declares
`AdmissionRequest::browser_kit`, read from the follower's kit for every request, and the owner
records a `ui` candidate it skips in `browser_kit_unavailable`. A request without the field
declares no kit. The field is part of the request fingerprint, so a follower built before it is
refused as `protocol_skew` until it upgrades, and is never offered a `ui` task. The crew
filter [ORB-13941]: each request carries the executor's crew capability
(`AdmissionRequest::crews`), and the owner skips a ready candidate whose crew the executor cannot
run — its own `task.crew`, or the executor's `default_crew` for a task naming none — recording it
in the receipt's `crew_unavailable` diagnostics. The exception is a crew the executor excludes
because its provider is over a usage limit (the first matching exclusion has source
`provider_limit`): the owner records that task in `provider_limited` instead, with the reading and
reset, so the executor can say what it waits for and until when. An older owner lists those tasks
under `crew_unavailable`. A skipped task stays in the backlog for the owner or another follower; the
owner's order is otherwise unchanged. The capability comes from two sources, both scoped to the
drain's window (one `workspace_pull_pipeline` run):

- *Window preflight.* The first refill pass resolves every configured crew the way dispatch would
  — enabled, its provider's executor resolvable, and that executor's CLI found where a leaf would
  launch it — and stores the result on the drain's run state (`pull_crew_preflight`). It starts no
  provider process. The preflight runs no authentication probe, so an
  unauthenticated CLI passes the preflight and is caught by its first claimed leaf (below); a
  declared `auth_probe` runs only later, to recover an exclusion.
- *Provider-unavailable exclusions.* A crew whose claimed leaf could not use its provider is
  excluded while the exclusion stands. An authentication exclusion is scoped to the provider
  account that crew uses — the configured crews sharing that account, where a crew that sets
  `env` is its own account — and a provider whose executor declares an `auth_probe` can be
  re-admitted within the same window when the probe passes; without a declared probe the
  exclusion lasts for the rest of the window. The exclusions are derived each pass from this drain's own
  admission records, so they survive a follower restart and end with the drain.

A request without `crews` (owner-local admission) is unrestricted, as before. Crews are matched
by registry name, so a crew both sides configure must use the same name.

*Creation-time crew pools.* An owner may draw a crew whose executor excludes the owner's OS
when another host serving this workspace can run it. The owner reads registered hosts' optional
`host_os` snapshots from `~/.orbit/hosts.toml`; a remote host counts only when its execution
claim records show it pulled from this workspace in the previous seven days. The owner itself
also counts. Registration alone and an unknown host OS add no serving OS. The drawn crew stays
assigned, so the task waits for a capable host instead of being redrawn at admission. This
applies to creation, crew-clearing and complexity re-rate draws; admission and activity/purpose
pool draws still check the host that will execute them. Task `os:` tags still intersect with the
executor's declared host OS, and an explicitly assigned crew with an empty intersection is
refused before persistence.

*Host capacity* [ORB-15774]. Under `machine.auto_concurrency` `enforce`, a request also carries
`admissible`: the work classes, complexities and templates the executor's host load forecast
has room for. Every template the executor has a profile of is listed as fitting (`templates`) or
not (`unfit_templates`), and `unprofiled_template_classes` names the base classes under which a
template it has no profile of fits [ORB-16608]. The owner skips a ready or repair candidate
outside it, recording it in the receipt's `capacity_unavailable`, and the follower sends no
request when nothing fits. A request without the list is unrestricted. The follower side is
[auto-concurrency §6](../auto-concurrency/2_design.md#6-pull-drains).

*Operator restriction* [ORB-14174]. `orbit run auto --pull <selector> --allow-crew a,b` narrows the
declared capability for one drain. Submission canonicalizes the names against this host's
`[crews.*]` (an unknown or blank name refuses before the probe) and persists them as
`allowed_crews` in the `workspace_pull_pipeline` run input, so every refill pass and a resumed run
read the same set. Each pass declares only the preflight-runnable crews the allowlist permits (by
name or provider/model identity), minus exclusions; a pass with nothing left refuses
`no_runnable_crew` naming `--allow-crew` and requests nothing. The wire shape is unchanged: the
owner sees a smaller `runnable` list, never an exclusion. The restriction selects implementation
crews only. The owner's before-PR review crew is judged against the unrestricted window, so it
still has to run here (`before_pr_reviewer_unavailable` otherwise) but need not be named, and the
restriction is not forwarded to claimed leaves. No configuration, credential, owner pool or task
crew changes.

## 3. Pull-mode drain and the pulled leaf pipeline

### Caller-side implementation status

The job store's `local_pull` migration persists immutable requests, receipts, unique
claim-to-leaf bindings, launch intent and pending settlement; capacity allocation and leaf
creation share SQLite writer transactions with job state. An unacknowledged launch intent is
uncertain and refuses replay; a terminal leaf holds capacity until settlement is acknowledged.
Stopping parent admission leaves children intact. Queued-leaf cancellation is reconciled before
binding or launch, and the launch-intent transaction requires the bound run to still be pending,
so it cannot overwrite a cancellation.

**Claimed leaf definitions** ([ORB-12616]). A claim selects `task_claimed_local_pipeline` or
`task_claimed_pr_pipeline` by owner-resolved ship mode, never the merge-capable legacy pair. Both
skip rediscovery and reservation (the owner froze the footprint; settlement releases it), expose
no `completion` input, end at `claim_handoff`, and contain no `git_merge`, `pr_complete` or
`task_complete`. The local variant also has no `git_push`, `pr_prepare` or `pr_open`, so it needs
no origin or PR credentials.

- `claim_validate` resolves candidate and base from Git in the executor's worktree, refuses a
  candidate that does not descend from the base, and requires the checked-out branch and HEAD to
  match the candidate with no staged, tracked or untracked changes. It runs the owner's
  `workflow.required_validation_commands` on that exact candidate and checks the same Git state
  after each command. Passing logs are attached to the owner's task through the routed
  coordination transport only after all commands pass without changing the candidate. Git-ignored
  build output is allowed. An empty requirement list is no required check: `claim_validate` runs
  nothing and records `skipped_no_required_commands`, and the owner accepts the handoff with no
  validation logs, as `candidate_validate` does on the owner's own delivery path. Commands
  run in the executor's own resolved toolchain environment (`workflow.validation_env`); one that
  fails for lack of a tool is a typed `validation_environment` failure, which no step or final
  recovery repairs ([ORB-13987]). Before the claimed PR leaf pushes, `validate` runs the commands
  with no `pull_request`. That run attaches nothing and returns `publication: "pending"` with the
  captured results. A failing candidate therefore never publishes a PR. After `pr_open`,
  `pin_validation` passes the pending result back as `prevalidated`. It re-observes the
  candidate, now with its PR delivery, and requires the same commit, base and command list. It
  then attaches the logs without running the commands again. A command whose failing tests all
  fail on the candidate's base too is known red: its log keeps the non-zero exit with a report of
  the base and the failures, and the owner accepts it only when that base is in the history of the
  base branch it captured at admission and its own run of that required command on the base fails
  every reported test
  ([configuration reference](../../config/30-validation-holds.md#red-base-checks-on-followers)). Any other command that
  fails the same way on the candidate's base is a typed `baseline_red` failure. The drain releases the claim with
  `ClaimEvidence.baseline_red`, and the owner records a `baseline_red_hold` in the task's history.
  Owner pull admission defers the task until the held command passes on a new
  base tip ([ORB-14258];
  [configuration reference](../../config/30-validation-holds.md#a-red-base-is-held-not-blocked)).
- `claim_handoff` re-observes the same identity, refuses a worktree that moved or became dirty, and
  records the typed `TaskHandoff` as the claim's durable pending settlement *before* any owner
  call. The leaf's worker delivers it as the run terminalizes; a disconnect leaves one immutable
  settlement any later settle-only pass or refill retries idempotently ([ORB-13663]).
  Remote-base fetches retry timeouts and transport errors up to three attempts with bounded
  backoff, under each attempt's fetch timeout. If transport remains unavailable, candidate
  observation can use an already-fetched `origin/<base>` only when Git resolves its merge-base
  with the candidate. An absent or unrelated cached base preserves the typed `transient`
  failure, so settlement releases the owner's task rather than blocking it. Missing refs,
  authentication and permission refusals retain their existing failure class and never use
  the cache. NoDiff observations still require a successful fetch of the current base,
  which must contain the synchronized base.

**Claimed-leaf crew.** The claimed task lives in the owner's store, so the leaf's run input carries
the owner's snapshot of it (`claimed_task: {id, crew}`, from the receipt's task summary). Crew
resolution reads the crew from that snapshot instead of the executor's local store, which lacks
the task or holds an unrelated record under the same id. Precedence matches a local run: an
explicit run `crew`, then the task's crew, then the executor's `workflow.default_crew` only when
the task names none. A task crew the executor does not configure, or has disabled, fails the leaf
at run start with an error naming the crew, before `implement_one`. It never falls back to the
default crew. Recovery activities such as the recovery hooks draw from the executor's
purpose pools first — `workflow.purpose_crews.failure_recovery` (`workflow.purpose_crews.auto_fix`
for an applicable `--auto-fix` completion recovery; final recovery uses
`workflow.purpose_crews.final_recovery`) — falling back to the matching complexity pool
(`workflow.medium_complexity_crews`, or the low pool under `--auto-fix`) while the purpose pool
is unset, and then to its `workflow.default_crew`.

**Claimed-mode implementation** ([ORB-13642]). The implementer writes no owner task state. Both
claimed leaves pass `claimed: true` to `agent_implement`, and in that mode:

- The injected task envelope is the task. The claim is the authority to work on it, and the owner
  fences stale work when the claim settles (`stale_claim`). A read through `orbit.task.show` is
  scoped by the run broker to the claimed task's workspace ([ORB-19270]).
- The closed claimed-owner bridge carries `orbit.task.show`, `orbit.search`,
  `orbit.task.list`, `orbit.task.add`, `orbit.friction` action `add`,
  `orbit.task.artifact` action `get` / `orbit.task.artifact` action `put`, and
  `orbit.notice.post` / `orbit.notice.show` / `orbit.notice.close` through the run coordinator.
  Search and task listing read the owner's authoritative records only in the claimed
  workspace; search cannot request federated `workspaces` or `all_workspaces`
  (including their aliases). Task show and artifact get read any task in that
  workspace, except another task's `review-*` artifact.
  A `review-*` call naming another task is refused with
  `claimed_owner_bridge_refused` before any activity-dependent scope: an
  ordinary `agent_implement` read of another task's `review-report.json` or
  `review-manifest.json` never reaches the reviewer activity check. For the
  claimed task's own artifacts, an ordinary `agent_implement` read of
  `review-report.json` or `review-manifest.json` fails the reviewer activity
  check with `claimed_review_bridge_refused`, while an admitted reviewer, a
  live final recovery and the findings-read route serve their own named
  artifacts. For task show and ordinary
  artifact get, a task the owner does not hold in the claimed workspace is
  refused (`claimed_owner_bridge_refused`). Artifact put stays on the claimed task, and
  follow-up creation retains its claim relation checks. No additional
  mutations are bridged. A task requiring `orbit.task.update` remains held before
  claim admission, with a reason naming that exact denied tool; audit templates
  that require it must run on the owner. Claimed audits that do not require updates
  can deduplicate with search/list, file findings with `task.add`, and return
  dedupe evidence and their execution summary in the step output.
- The CLI runner denies `orbit.task.update` on top of the activity's own
  list (`orbit-types` `CLAIMED_MODE_DENIED_TOOLS`, applied in `cli_runner/orchestrator/policy.rs`; an allowlisted activity has
  it removed instead). The prompt is not the only guard. The runner treats an invocation as
  claimed when the host carries the claim's trusted worker binding, or the step input says
  `claimed: true`. The binding covers every agent the leaf launches, so `step_failure_recovery`
  and `pr_conflict_recovery`, which the claimed leaves use as step recovery hooks and whose input
  never carries `claimed`, lose task updates too. A run outside a claim keeps its activity grant.
- The agent returns `execution_summary`, plus any `context_files_added` and `comment`, in the step
  output. The handoff step reads that output (`implementation: "{{ steps.implement_one.output }}"`,
  one iteration, since a claim binds exactly one task). `claim_handoff` composes the handoff's
  summary from it: an explicit `execution_summary` input, else the output's `execution_summary`,
  else its short `summary`, else a generic delivery statement. The implementer's comment and
  reported selectors are appended as prose; typed widening requests are independently derived
  from the final candidate rather than trusted from the implementer output, then a line naming the delivered candidate. Each part is bounded, and a summary whose
  first line is `Outcome: failed` is refused before it becomes a settlement. Acceptance writes it
  as the owner's `execution_summary`.
- A claimed implementer cannot write its task's relations. When its task asks for a
  `regression_from` relation (a CI-failure sweep repair asks for one to the culprit task), it
  returns the culprit task IDs as the output's `regression_from`. The implement step refuses an
  entry that is not a task ID before any commit, push or PR, and `claim_handoff` refuses the
  claimed task itself. The handoff carries the IDs as `TaskHandoff.regression_from` and names
  them in its summary. The owner validates the task's relations with that addition as an
  ordinary relation write would (a target under a prefix this registry issued must resolve; a
  foreign prefix is accepted), refuses the settlement otherwise, and records the relations in the
  acceptance commit without a `regression` classification, since the output carries IDs only;
  the implementer states the nature, escape and severity it would have set in its summary (a recorded classification also carries `severity_source`, defaulting to the filer). The leaf's reviewer reads the
  culprit from the implementer's summary.
- A claimed implementer may change any path the work requires; the frozen footprint is a
  scheduling hint, not a delivery gate. Every added path the admission selectors do not cover
  becomes an owner-validated widening request for an exact `file:` selector. The follower
  recomputes `TaskHandoff.footprint_widening` from the final Git diff with rename detection
  disabled. Old payloads decode with an empty request; protocol revision 3 prevents newer peers
  sending the additive field to older endpoints.
  The owner independently reads the published candidate, refuses only paths no owner can track
  (Git or `.orbit` metadata, environment files, symlinks and malformed or redirected paths), and
  requires the request to equal its observed additions. Protected metadata names and environment
  patterns (including `.envrc`) ignore ASCII case on every host, so a Linux owner also refuses
  `.Orbit/`, `.GIT/`, `.ENV` and `.Env.local`. A competing live claim, in-progress or
  review selector, or reservation on an added path does not refuse it; a concurrent task meets
  the overlap as a rebase conflict instead. Acceptance journals the task selector additions, one
  `context_files_widened` history entry (step `implement`, activity `claim_handoff`), the enlarged
  live claim and handoff acceptance as one decision. The admission receipt remains unchanged.
  Refusals name exact paths and leave the task and claim unchanged. Scratch under `.orbit/tmp/`
  and gitignored output are never delivered. Owner-path runs widen the same way at delivery (activity-job
  design §7.6a, agent-changed paths).
- The delivery gate judges this attempt ([ORB-13755]). Until acceptance, the owner's stored
  summary is whatever an earlier attempt left, and after a failed attempt that is its
  `Outcome: failed` failure settlement. The `Outcome: failed` gate in `git_commit` and in the
  PR leaf's `pr_prepare`, `git_rebase`, `git_push` and `pr_open` (`load_handoff_context`) once
  read that stored summary, so every claimed retry of a once-failed task was refused at `commit`,
  however its new implementation went. Both leaves now pass those steps the same
  `implementation` output. Under the trusted worker binding, for the claim's own task, the gate
  judges that output's summary (the same text `claim_handoff` composes from), not the stored
  one. A current `Outcome: failed` is still refused before any Git mutation, and the claimed
  `git_commit` derives and writes no summary. An implementer that reported no summary is not
  refused, since its handoff carries the generic delivery statement. Without the binding, or on
  a step handed no implementer output, the durable gate [ORB-10313] added applies unchanged. The
  rejected alternative was having the owner clear the summary when it admits a claim. That
  erases the prior failure evidence, and it still leaves the leaf gating on owner state it
  cannot write.
- `step_failure_recovery` treats the implement step's output as the claimed task's summary of
  record and has only repair-and-retry: no direct delivery, resume or review transition.
- `pr_conflict_recovery` (the `sync_base` rebase hook) carries the same contract in its prompt: it
  identifies the task from `task_id` and `failed_step_input`, never reads the owner's task
  record, and treats an unreachable owner task store as no reason to stop.

This is what makes a follower leaf work under the agent sandbox, which denies `~/.ssh` and so
leaves a sandboxed agent no route to a remote owner. The sandbox is not relaxed and the agent is
given no owner transport of its own: the few claim-scoped owner calls it may make (the claimed
task's record and artifacts, search and task listing within the claimed workspace, a follow-up
task `spawned_from` it, or a review finding that is
also `regression_from` its culprit, and a friction) cross the run's
plugin broker outside the sandbox ([ORB-14260]; plugins
[specs/agent-call-broker.md](../plugins/specs/agent-call-broker.md) §3, "Claimed-owner calls").
Before this, every such agent finished its change, failed to save its summary through
`orbit.task.update`, and reported the step failed (`task_store_unreachable`), which blocked the
task with finished work uncommitted.

**Execution authority** is the trusted worker binding plus the durable admission, never a
payload: `execute_pipeline_run_worker` admits a claimed leaf only when the binding's task, claim,
execution machine, bound run and owner match the admission. The supervisor records the binding
against the child PID and sets `ORBIT_WORKER_CONTEXT_REQUIRED`. A bound leaf's worktree admission
reads the owner's admitted task instead of re-admitting; generic workers and generic resume refuse
these leaves.

**One capacity ceiling** ([ORB-12617]). The legacy classifier and the pull allocator read one
occupancy, `JobRuns::drain_leaf_occupancy`, which the allocator commits against inside
its transaction:

- a wrapper is replaced by the descendant carrying its work (a live run of any of the four leaf
  definitions, or a pull admission whose bound leaf went terminal before settling), not counted
  beside it;
- an admission with no live run holds its own slot;
- the drain's worker limit is the only ceiling: the leaf definitions declare none of their own
  ([ORB-13893]), so `orbit run concurrency` retunes a pull drain exactly as it does an auto drain;
- a slot returns when the claim settles, not when its leaf terminalizes.

`classify_workspace_auto_tasks` and the readiness diagnostic report `wrapper_leaf_runs` and
`leaf_occupancy_by_pipeline`.

**Leaf load-failure hold** ([ORB-22892], [ORB-44154], [ORB-45196]). A local drain excludes, for
the rest of its own window, a task whose leaf of that drain failed deterministically before the
task was admitted, in three cases:

- *Job load failure (`failed`).* A failed v2 leaf persists activity rows only when it succeeds,
  and on failure — at load or after real work, including a worker exit — it keeps a single
  job-targeted diagnostic step, or none. A started activity is an audit `step_started` event
  with a step id, the same event the run's audit projection turns into an activity step. The
  hold applies only when the job record has no other step and that event is absent. That covers
  a bad job or activity definition, an invalid catalog entry, a retired declaration, or a
  script manifest whose entry does not resolve.
- *Pre-claim worker startup configuration failure (`interrupted`).* When a spawned worker exits
  non-zero without a terminating signal or scope limit breach before claiming its pending run
  (`pid` is absent), `PipelineWorkerSupervisor` validates the workspace's effective
  configuration using the global and workspace `config.toml` layers and the supervisor's
  startup environment. It computes a SHA-256 fingerprint of the same file layers, independent
  of the environment. When validation fails, the supervisor persists a typed
  `WorkerStartupConfigFailure` (`config_fingerprint` and redacted `error`) on the leaf's
  `PipelineState` and records the `worker_startup_config_invalid` diagnostic step before
  terminalizing the run as `interrupted`. `leaf_load_failure_holds` decides this hold from
  those facts (matching `worker_startup_config_invalid`, `PipelineState.startup_config_failure`,
  absent claimed `pid`, no other step and no `step_started` audit event), never from
  error-message text. An `interrupted` leaf without that typed fact — a lost or signalled worker, stale-owner
  reconciliation, or an upgrade pause (`upgrade_quiesce`) — is not held and keeps ordinary
  re-admission.
- *Setup refused before admission (`failed`).* `worktree_setup` raises
  `OrbitError::PreAdmissionSetupFailed` when its own input decides the failure and no task of the
  run has been admitted: a task or dependency bundle that is corrupt, a dependency its owner does
  not know, an input value that does not parse, or a branch name Git does not take. The step then
  records the code `pre_admission_setup_failed` on `step.finished`, with `unreadable_task_id` in
  its diagnostic when a task record was the cause. The setup runs two dispatches below the leaf
  (wrapper, gate, delivery), so the hold follows `child_dispatches` down and reads the code from
  the newest finished step of each run. Failures that depend on anything else carry no code and
  keep ordinary re-admission: a failed or timed-out fetch, an unavailable origin, a busy lock, the
  state of the landing checkout or of existing refs, and admission's own refusals. So does any
  failure after a task of the run, or of an earlier run for it, was admitted. A done dependency
  missing from the base keeps its own wait.

None of these failures changes anything on the task, so live-leaf exclusion alone would re-admit the
same tasks on every drain iteration (one bad manifest produced 88 failed leaves in 21 s; one
invalid crew model produced 856 pre-claim startup failures across two tasks in under 8 minutes;
one dependency with a missing artifact file produced 1,350 failed starts of the task behind it).
The pass records each held task in its deferred list with reason `leaf_load_failed` and returns
it in `leaf_load_failed_holds`, naming the leaf run, its error and any `unreadable_task_id`. Readiness
reports that same hold across different startup environments (`eligible: false`, reason
`leaf_load_failed`, detail `leaf <run> failed at job load: <error>`,
`leaf <run> failed at worker startup: <error>` or `leaf <run> failed at worktree setup before
admission because task <id> cannot be read: <error>`), so a held task is not projected as ready
and does not take a slot from work the drain will start.

A task update after the failed leaf ended (`task.updated_at > finished_at`) lifts a job-load or
startup-configuration hold; for a setup hold, the comparison uses the delivery run's
`step.finished` timestamp for the refusal so an edit made before the gate and wrapper finish
unwinding still lifts it. A new drain carries no hold from an earlier one. A setup hold that names an unreadable
task also lifts, without an edit, once that task can be read: each pass and each readiness read
asks for it the way setup does. A setup hold with no such task, such as one for an unusable branch
name, waits for the task update or a new drain even when configuration was the cause. Admission and readiness compare the recorded
startup fingerprint with the current global and workspace `config.toml` layers. Changing
either file lifts a startup configuration hold without editing the task. Any other leaf whose
audit shows an activity started — a transient failure, a post-step failure, or a worker exit after
real work — is not held and keeps ordinary re-admission, however long it ran and however its job record looks. The
rule is generic over load, startup configuration and setup failures, never keyed to error-message text
or to the leaf's duration.

**Pull review replacement credit.** Owner/local drains continue to count every occupied child
against their worker ceiling. A pull drain uses the same ceiling N but computes its admission
load as `occupied - min(reviewing, N)` and admits only while that load is below N. A leaf enters
the reviewing count after the persisted before-landing admission has `applies=true`; validation
and publishing before that boundary count as implementing, while review revalidation and
handoff remain reviewing. The credit is capped at N, not the reviewing population: replacements
can also reach review, so reviewing leaves may exceed N. With an unchanged ceiling and no
pre-existing excess, total occupied leaves stay at most 2N and implementing leaves at most N;
for N=3, 2 implementing plus 4 reviewing leaves occupy all 6 leaves and leave no admission
credit. Lowering N preserves running leaves and can temporarily leave more than 2N already
occupied. `orbit run show <run-id>` reports the pull leaves by stage. A review that rebuilds still
competes for repository build-budget slots.

**Crash cuts.** Request, create, bind and launch cuts leave one claim and one leaf. A failed
launch leaves one settlement retried idempotently; a killed launch leaves a `Launching` record every
generic path (drain, `orbit job resume`) refuses, pending deliberate recovery.

**Published delivery** ([ORB-12500]). The owner accepts a PR handoff from its own observation
(`orbit_engine::observe_published_candidate`): it reads the PR from the provider, pins head
branch, base branch and head commit against the submitted candidate, refuses closed-without-merge
or self-contradictory state, and resolves candidate and base in *its own* checkout with the
executor's tree-identity and ancestry rules. A merged PR is observable, not refused (completion
still needs authority). Only `landing_branch` (owner-resolved ship configuration) is taken from
the submission. Acceptance and landing resolve revisions through one shared rule.

**Follower execution** ([ORB-13625]). `RoutedPullPeer`
(`adapter/engine_host/actions/pull/adapters.rs`, under the drain in `unit/pull_drain/`) speaks the protocol to the owner's registered
tools over a composition-supplied `orbit_tools::DrainOwnerTransport` — in production the
federated mux over the host's registered hosts (`~/.orbit/hosts.toml`), opened as `agent` (`orbit-cmd`
`worker_coordination.rs`). The owner serves the same code the owner-local adapter calls:
`unit::distributed::serve` resolves the caller machine from the trusted session, requires a
new request to carry the ship contract the owner resolves now (`ship_contract_mismatch`
otherwise), fences bind and settle through `ClaimInvocation` on that machine, and refuses a remote
`LocalCandidate` handoff. The follower's `LeafPullLauncher` routes its bound worker's coordination
through the same transport. Owner-local `run auto` / `run ship` still render a legacy pipeline
name for `pr` and `local` modes after taking the shared admission decision
([§7.3](#73-ship-sweep)).

**Refusal reconciliation.** An owner *answer* that refuses a request (a `RemoteTool` with
`invalid_input`, `capability_refused`, `capability_denied` or `policy_denied`) is reconciled
through `orbit.drain.receipt.lookup` before anything local changes: a found receipt is received
and carried forward (an earlier send committed, and a replay was refused, say after an owner
upgrade); an expired or absent one closes the local record as `Refused`, which releases its slot,
and the refusal ends that pass. The exception is `protocol_skew` on a persisted request whose
fingerprint differs from the running follower's (or predates fingerprints): when lookup confirms
there is no receipt, closing that obsolete request succeeds. A drain whose current probe matches
can then admit a fresh request in the same pass. Found receipts are still carried forward, and
skew on a request stamped by the current build still fails the drain.
A lost delivery, an unknown outcome or a store failure leaves the
request pending under the same ID. A refused *settlement* is reconciled the same way: when the
lookup shows the owner already ended the claim (revoked, failed or landed), or no longer holds it,
no settlement can ever be accepted, so the record settles locally with the refusal
(`LocalPullMutation::SettleObsolete`) and releases its slot [ORB-13639]. A claim the owner still holds keeps
its settlement pending. One record that cannot move forward does not stop the others from being
reconciled in the same pass, though its error still blocks fresh admission for that pass.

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
browser-kit waits for `ui` tasks (`browser_kit_missing`), unrunnable crews (`crew_unavailable`), crews over a provider usage limit (`provider_limit`, the reading and reset in `detail`) and work the host has no room for (`capacity_unavailable`), both lists bounded to 20 with `deferred_total` and `excluded_total` the full counts; and
`waiting_by_reason` counts every kept-off task by code. `waiting_recorded_at` dates the owner's
answer. A pass that sends no request (throttled, settlement held, breaker open, window closed,
owner unreachable), or whose requests all claim, keeps the previous diagnostics and their date
rather than recording an empty backlog. `consecutive_idle_passes` counts the idle answers in a row
that found tasks waiting; from three, `orbit run show` and the dashboard add an `idle:` line
saying how many tasks were kept off this host and why. Both print the same `Still waiting` lines
for a pull drain as for a local one.

### Pull-mode contract

`orbit run auto --pull <selector>` binds a local replica checkout to the owner's host-qualified
selector from federated discovery. Submission (`unit::distributed::follower`) refuses unless
the checkout is a replica whose owner is the selector's machine and whose logical workspace is the
selector's, and the owner answers the probe as that machine and would admit this executor. An
empty `workflow.required_validation_commands` is noted, not refused. It persists the resolved `PullDestination` (owner
machine, the owner's workspace id as its probe reports it, selector, execution machine) in the
`workspace_pull_pipeline` run input. A renamed or unavailable destination never falls back to a
local coordination store. Each `pull_refill` iteration re-probes before allocating, so a changed
ship contract or version stops new requests without failing the drain. The run keeps iterating
after its window until every admission has settled. It is no longer the only process that settles
them ([Settlement belongs to the admission record, not to the drain that admitted
it](./4_decisions.md#settlement-belongs-to-the-admission-record-not-to-the-drain-that-admitted-it)):
each leaf delivers its own settlement as it terminalizes, and the drain's pass is one of several
idempotent deliverers.

A drain started without `--for` (or with `--for 0s`) has no window but one admission pass
[ORB-14174]. Its zero deadline still reads expired through the shared `drain_window`, which is not
special-cased; `pull_refill` instead takes the pass from run state. The first iteration that finds
no admission stop and no cancel atomically records `pull_single_pass` (one SQLite run-state
transaction) before it probes or requests, then tops up to the free slots; every later iteration,
a retry of that activity and a resumed run (which clones the run state) see the record and only
settle. The pass also ends early when a stop or cancel lands between two requests. Requests
allocated before a crash are carried under their recorded IDs, so a retried pass neither loses nor
duplicates a claim. A positive window that has expired never gains the pass, and a windowless
drain ends once nothing it admitted is unsettled, including at once over an empty backlog.

Admission:

1. Reconcile pending local pull requests and claimed-but-not-launched work first.
2. Count live leaf runs **and pending admissions without a live run** against local capacity,
   across all four leaf definitions, under the configured ceiling and each `max_active_runs`.
   Queued bound runs count until terminal settlement. Persist a new request ID per free slot
   before sending it.
3. Persist the handle. Create or recover exactly one local leaf per claim (durable local
   uniqueness), then bind its host-qualified run ID on the owner. Binding is idempotent and never
   replaces another run for that claim.
4. Launch only after binding. A crash between steps resumes the same request, claim or
   not-yet-started run. Stopping the drain stops new admissions, not live children. Cancelling it
   is graceful: it releases unlaunched admissions to the owner's backlog and waits for launched
   leaves to finish and settle before the drain ends; `--force` stops them instead (see
   **Cancelling a pull drain** below).

**Interrupted execution** is left for deliberate recovery. `orbit job resume` refuses claimed
leaves (`submit_resume_run` creates a new run that cannot inherit the binding). Recovery fences the old
claim before admitting a new claim/run; preserved branches may seed it, but validation and handoff
are fresh. Step retries keep the bound run; pre-launch recovery may reuse the queued run, but an
uncertain run is never restarted.

**Claimed dispatch.** A claimed task never goes through `task_auto_pipeline` backlog discovery.
The claimed path verifies the claim and selects the claimed leaf for the owner-resolved mode; a
bare `pulled: true` flag is not authority. Followers cannot execute local mode. The local variant
keeps local base sync, stops before `git_merge`, and hands off a local candidate (repository,
branch, candidate/base SHAs, validation evidence) for the owner's authorized local merge.
Review-only local work stays an unmerged candidate.

**Settlement.** `reserve_locks` / `release_reservation` live in `task_gate_pipeline`, so the
claimed path settles explicitly on success, launch failure, cancellation and terminal failure.
Settlement is an idempotent owner mutation scoped to that claim's reservation and never releases
a newer attempt's. A terminal failure before review atomically records evidence, moves the task to
`blocked`, invalidates execution authority and releases the reservation. That evidence names the
leaf run, its last failed step and the step's error (bounded), since the owner cannot read the
executor's run. The leaf's generic terminal hook (`block_on_run_failure`) leaves a claimed task
alone: the claim's failure settlement is the one failure transition the owner accepts for it, and a
generic blocked update carries no evidence (`failure settlement requires evidence`). Disconnected,
the settlement is persisted locally and retried; the owner holds the claim until settlement or
recovery. TTL is not settlement.

**A refused bind** ([ORB-42153]). A leaf whose bind the owner refuses is never launched, and the
follower cannot tell whether the owner recorded an earlier send of that bind. It sends the
settlement naming the leaf, which ends a bound claim. An owner with no run bound refuses that as
`stale_claim`; for a leaf with no recorded start, the same delivery then sends the settlement once
more without a run, which the owner takes only for an unbound claim from the same machine. If that
unbound `Fail` or `Release` commits on the owner and its reply is lost, redelivery still sends the
leaf's run first and the owner refuses replay with `mutation_mismatch` (the stored receipt records
no run); for a leaf with no recorded start, the delivery resends without a run to replay that
receipt cleanly instead of closing the admission obsolete. The follower reads `stale_claim` from
the error answer's `claim_refusal` field and `mutation_mismatch` from the invalid-input refusal, so
against an owner that does not send `claim_refusal` a first refusal stays pending. When both sends
are refused (including a genuine payload mismatch), the first answer stands.

**Settlement ownership** ([ORB-13663]). The admission record is the outbox, and no single process
owns delivery:

- *Recording.* Run finalization (`finalize_job_run_with_reservation_cleanup_and_diagnostic`), in whichever
  process terminalizes a claimed leaf — its worker, a cancel, orphan reconciliation — records the
  settlement a terminal leaf implies: a `Launching` or `Launched` leaf ran and failed; a `Bound`
  leaf never launched, so its claim is released (below). Success already recorded its handoff. A
  `Created` admission is left to a pass that binds it first, because the owner fences a settlement
  naming a leaf against the claim's binding.
- *Delivery.* The leaf's own bound worker delivers right after recording and, once its run is
  finalized, retries with backoff (15s, 60s, 240s) while the owner is unreachable and no live
  drain carries that owner. The worker is an
  unsandboxed Orbit process with the host's federated route; only the agent subprocess is
  sandboxed. Everything else is a settle-only pass (`unit::pull_drain::settle::settle_pending_pulls`,
  `PullDrain::carry_settlement`) run by `orbit run cancel` / the dashboard's cancel (for a pull
  drain or a claimed leaf, including one already terminal) and by `orbit run auto --stop` / the
  dashboard's stop. A pass covers every owner and never requests work or launches a leaf. A live
  drain's refill pass delivers too, and first reconciles any launched leaf whose worker died, so
  an orphaned leaf's settlement is recorded and delivered without operator action. Once the
  worker and every drain are gone, the OS clock sweep retries: each tick also opens the host's
  replica checkouts (they fire only host-local worktree-GC and store-GC routines; owner-work
  schedules stay inert) and runs a delivery-only pass
  (`unit::pull_drain::deliver_recorded_pull_settlements`). That pass delivers what is recorded and
  records a terminal leaf's settlement, but never ends unlaunched work.
  Whether it is the settle-only pass or the live drain's reconciliation, a pass costs at most one
  failed delivery per unreachable owner: after the first transport error to an owner it stops
  delivering to that owner for the pass, and the remaining admissions stay pending for the next
  one. A live drain's refill still carries every admission for its owner, whichever drain made it.
- *Abandonment.* For an admission no live drain will carry — its own drain ended and no live drain
  pulls from its owner — a pass also ends what was never launched: an unanswered request is reconciled against the owner's receipt, a claim
  with no leaf is released, and a queued leaf's release is recorded before the leaf is cancelled
  through ordinary run cancellation. Live leaves are never cancelled by this, and a settlement
  never closes a leaf that has started.
- *Release* ([ORB-13892]). Work a follower took but never ran is not a failure. The executor's
  `ClaimMutation::Release` (a summary naming the drain and why, and a comment) is accepted from
  `claimed` or `running`: the owner revokes the claim, releases its reservation, returns the task
  to `backlog` with the reason as its status note, and adds the comment to the task. Only a
  launched leaf that ended without its handoff settles as `Fail`; the breaker counts only those,
  and not Orbit's refusal of an implementer's handoff. It half-opens after a cooldown to admit
  one probe claim ([ORB-15639]; see the
  [runbook](../../runbooks/RB-37-follower-drain.md)).
  A confirmed pre-spawn launch error records a typed `environment` release through the shared
  settlement recorder, cancelling the queued leaf before delivery. A failed cancellation is
  retried before the release is sent. This host failure suppresses the drain's remaining window
  and holds the affected task for an operator decision.
  A launch error after spawn retains `Launching` for reconciliation even when the supervisor
  kills and reaps the child: it may already have executed, so it cannot be treated as unlaunched.
  The exception is a provider that could not be used [ORB-13941]: the CLI runner stamps a failure
  whose own stderr, terminal error, or structured provider failure reports an authentication failure with the typed
  `[provider_unavailable]` marker, and a launched leaf that ended on such a step settles as a
  `Release` carrying `provider_unavailable { crew, reason }`. The task returns to `backlog`, the
  breaker does not count it, and the drain excludes every configured crew that shares the same
  provider account — labels are parsed, so `anthropic` groups with `claude`, and a crew that
  sets `env` is its own account — so the same login is not spent again on another crew of that
  account. A provider whose executor declares an `auth_probe` can be re-admitted within the
  same window when the probe passes; without a declared probe the exclusion lasts for the rest
  of the window. The named
  crew is the one the leaf resolved at start.
  Claude error results with HTTP 401/403 or authentication failure text, Codex error/failed-turn
  frames, and Grok/Gemini error objects are provider evidence, even when the CLI exits 0.
  Assistant transcripts, tool results, and Orbit work-failure envelopes are not provider evidence.
  A step ending with `provider_unavailable` skips step-failure recovery: signing in requires
  an operator, and a recovery agent cannot repair the provider credentials.
  A provider that reports its selected model at capacity on a failed exit (Codex's
  `Selected model is at capacity`, in its stderr, terminal error, or own failure frames) is a
  kind of unavailability [ORB-14149]: the runner stamps `[provider_capacity]`, which counts as
  `provider_unavailable` for the release, the failure class and recovery, so the leaf releases
  its claim and that crew is excluded. It does not exclude the provider's other crews, and
  capacity is transient, so the exclusion is a backoff [ORB-15791]: it carries `until`, 10
  minutes after the leaf ended, doubling with each further capacity failure of that crew in the
  window up to an hour, and the crew is runnable again in the same window once it passes. While
  it holds the owner's review crew, the drain's reviewer check refuses with that `until`. Neither step recovery nor its post-recovery attempt reruns the same model, and
  final recovery is skipped too. Capacity reported mid-turn on a turn that then finishes is not
  provider evidence. An authentication failure stamped `[provider_unavailable]` also skips step
  recovery and final recovery; the final-recovery skip is audited as
  `job.final_recovery_attempted` with outcome `skipped`, because another agent cannot sign the
  provider in [ORB-14262].
  A claimed worker whose owner call could not cross the run's broker (missing or gone) gets the
  typed `owner_route_unavailable` and ends its step on that `error.code` [ORB-14260]. The runner
  records that code as the step's typed failure code, step and final recovery are skipped
  (nothing inside the sandbox can open the route), and the leaf settles as the `owner_route`
  class below. The code
  grants nothing an agent could abuse: declaring it withholds repair and holds the task
  for an operator decision.
- *Typed failure class* ([ORB-14257]). Every launched leaf's settlement carries a
  `failure { class, reason, crew, candidate }`, and the class decides the owner's transition:
  `candidate` (the default: the candidate's implementation, checks or review failed) and
  `task_input` (final recovery decided `reject` or `archive`) settle as `Fail` and block the task.
  A before-landing review refusal awaiting a recorded decision carries
  `failure.review_decision_pending: true`, also kept on the settlement record and exposed by
  `orbit run settlements --json`. It remains `candidate` / `Fail`: the owner still blocks the
  task for that decision, without spending release budget or automatically retrying it. Failure
  scans count this designed hold separately, by the settlement's derived
  `accounting.outcome: review_decision_hold` ([ORB-21840]); only a failed `candidate` settlement
  qualifies, so the flag on any other settlement stays a counted failure. The flag defaults to false for older records, and
  older readers ignore the additive field; the wire enum vocabulary is unchanged.
  External-prerequisite classes `owner_route` and `environment` also settle as `Release`,
  retaining crew/host suppression evidence, but the owner immediately blocks their tasks for
  an operator decision. This includes `validation_route_unavailable` in the `environment`
  family. The leaf error appears immediately in `orbit attention`; blocked-task recovery does
  not launch another agent. Only operator recovery requeues the task; these holds do not spend
  release budget.
  The remaining classes settle as `Release` and return to `backlog`: `operator_cancel` (an
  operator cancelled the launched leaf, with the cancel's reason; a cancel with `--block` settles
  as `Fail` and blocks the task [ORB-14274]), `provider` (the
  `provider_unavailable` case above), `baseline_red` (the `[baseline_red]` failure with its hold,
  from `claim_validate`), `transient` (`[transient_failure]`, which `claim_validate` raises for a
  required command still network-inconclusive after its reruns on a base that is neither red nor supervisor-stopped (a stopped base classes as `environment`), which
  the worker route stamps on an owner call that lost only to the owner's lock-wait deadline
  (`lock_busy`) [ORB-15088], or a leaf whose worker died and was reconciled `interrupted`) and
  `base_conflict` (a committed
  candidate that `sync_base` and its conflict recovery could not carry onto a base that moved).
  The class is read from the last failed step's typed marker, then any provider or red-base
  failure the run recorded, then the terminalizing diagnostic, then the leaf's progress.
  `operator_cancel` withholds only the cancelled task from the same drain for
  the rest of its window, preserving its release count, candidate and settlement
  evidence without excluding the crew or host. Unrelated work and required
  reviewers on that crew remain eligible. `transient` excludes the leaf's crew
  for the rest of the drain's window (source `leaf_released`). `provider` uses source
  `provider_unavailable`: authentication excludes every configured crew sharing
  that provider account, until a declared `auth_probe` re-admits it within the window (without
  a declared probe it lasts for the window), and capacity excludes only the leaf's crew,
  until its backoff's `until`. A usage limit ([ORB-14695]) is a
  `provider` release with `failure.provider_limit` set and is not budgeted. After [ORB-14697]
  the release excludes no crew: each pass reads the follower's provider-limit store and excludes
  every crew whose provider reads at or over its threshold, with source `provider_limit` and an
  `until`, until that reading lapses within the same window. A content refusal
  (`[provider_refusal]`, [ORB-15573]) is a `provider` release with `failure.provider_refusal`
  set and no `provider_unavailable`: the provider works on the host, so the release excludes no
  crew from the window. The owner instead records the release as a `provider_failure_hold`
  built from its own crews and the task's history, exactly as a local run's refusal holds its
  task (every crew of the refusing provider, 24 h base backoff); its own admission draws another
  provider's crew or defers the task with `provider_backoff`. The owner's pull admission defers
  (`deferred_conflicts`) any held task an executor would run as an excluded crew, its own or the
  executor's default. A hold placed because a provider was unavailable on the owner
  (`[provider_unavailable]` on an owner-local run, [ORB-16379]) names the owner's machine and
  excludes from another executor, whose login is its own, only the crews it carries from an
  earlier standing capacity, limit or refusal hold, which exclude on every executor. The owner's own outage records keep only its local drain off
  the crew. `environment` and `owner_route`
  are the host's own failures: they suppress the host for the window (`crews.host_suppressed`),
  so the drain requests nothing more whatever crew a task names, and the owner holds every task
  from that drain run. Other drains may claim unrelated work but cannot claim the blocked task. A busy owner is not: a leaf whose owner call lost to the owner's own
  lock-wait deadline — an owner `lock_busy` answer, or an owner `orbit` that exited on its locked
  store before it answered the session — releases as `transient` with `failure.owner_busy`. That
  release excludes no crew, holds neither the task nor the host on the owner, and is outside the
  release budget for the task's first three such releases in the budget window (the owner
  honours the mark only on a `transient` release, and counts later ones like any other); the
  follower reads only the owner `orbit`'s final stderr error, and only when ssh carried the
  remote command's exit. The follower backs its requests off for 5 minutes from when the leaf ended
  (`crews.owner_busy_backoff`, refusal `owner_busy_backoff`). Releases within 5 minutes of the
  previous one are one episode, and a third episode in one window suppresses the host with a
  reason naming the episode and release counts (`crews.host_suppressed_by_busy_owner`), whose
  refusal points at the owner's lock holders rather than the host. For any excluding class the owner's admission also holds the released
  task itself from that drain run (`crew_unavailable`), so a release that reaches the owner after
  the follower built its next request is not pulled straight back. `baseline_red` releases with
  its hold, and the owner's admission withholds the task until the base moves to a commit where
  the command passes. The owner bounds the releases: a task released twice within 24 hours for a
  budgeted class is blocked by its third, with one comment
  listing every counted reason; releases before such a block no longer count. A `Release` naming
  a class that blocks is applied as a block. `orbit run show <leaf>` prints the class on its
  `Claim:` line (`pull_claim.failure_class`).
- *Candidate continuation* ([ORB-14257], [ORB-14338]). When the leaf had committed a candidate,
  its failure names it (`failure.candidate`) with the source run and the step it stopped at: for
  a claimed PR leaf, the branch and head it pushed, with the pull request it opened
  (`published`), or before the push the branch tip its failure hook carried; for a claimed-local
  leaf, its worktree branch at the commit checkpoint. A claimed PR leaf's job-level
  `failure_activity`, `claim_candidate_carry`, runs when the leaf fails after its commit and
  before its own push: it pushes the tip of the branch the leaf synchronized or prepared (review
  fixes included) to `refs/orbit/candidates/<task>/<run>` on `origin`, and its checkpointed output
  says where the candidate is. `orbit-types::workflow::CandidateCarryOutput` defines this
  persisted contract: `CandidateCarry` names `durable`, `failed`, `published` or `none`. The
  engine serializes it with the existing key order and optional fields; Core parses it once at
  the failure-checkpoint boundary and shares the typed value with candidate selection. Missing
  or unknown carry information means no carry outcome; a failed carry without a reason keeps
  the existing default diagnostic. Stored checkpoints need no migration.
  The settlement names that ref (`durable_ref`), or, when the push
  failed, why (`carry_failure`); either way the candidate also stays on the follower that made it.
  A leaf that pushed and then committed past its pushed head before failing (a rejected
  before-landing review's fix) has that local tip carried the same way; the settlement keeps the
  carried tip, unpublished, with its pull request, rather than the pushed head.
  A claimed-local leaf runs only on the owner, in the owner's repository, so its candidate needs
  no push. The owner keeps the reference with the task's spec digest and the machine that
  committed it, on a `Fail` as on a `Release`. Admission attaches the latest one to the claim
  (`task.resume_candidate`) unless the task's description or acceptance criteria changed (a
  selector edit keeps it), an operator discarded the candidate since, or the candidate is neither published nor
  carried and the claim runs on another machine, which could not fetch it. Each of those is
  recorded in the task's history in the admission transaction, as a `candidate_resume` event
  whose note starts `fresh:` and names the claim, machine, source candidate and typed reason
  (`spec_changed`, `discarded`, `not_durable`), so a fresh implementation is never silent. The
  follower passes the candidate to either claimed leaf. Its `resume_candidate` step
  (`candidate_resume` in claimed mode) fetches the candidate from `durable_ref`, or else its
  branch, when the object is not already local, squash-applies it onto the new base and hands the
  implementer a `continuation` repair (`review` when the before-PR review refused it, `conflict`
  when it no longer applies cleanly); the implementer runs, and the leaf's own validation
  judges the result. Even a completion stop runs the implementer again because the claim does not
  carry the earlier implementer's deferred sandbox record. A candidate that is not on `origin`
  or in the executing host's object store
  is implemented fresh with the reason in the step's output. Carried refs are not deleted by
  Orbit; the runbook covers pruning them.
- *Held owner-local candidates* ([ORB-14905]). An owner-local run whose failure handoff holds a
  committed candidate without judging it — `held_baseline_red`, `blocked_validation_environment`,
  `held_provider_failure` — pushes it to the same `refs/orbit/candidates/<task>/<run>` on
  `origin` and records a `candidate_held` history entry whose typed decision is the
  `HeldCandidate` (run, machine, branch, head, `durable_ref` or `carry_failure`, spec digest);
  its note carries the same record after `[candidate_held]` for people and older binaries, and
  admission reads the note only for an entry written before typed decisions. The handoff output carries `carry` (`durable` or `failed`) with
  `durable_ref` or `carry_failure`, and its comment says whether the candidate is on `origin` or
  host-local, with the push diagnostic. A refused push never stops the hold. While the task's
  `job_run_id` still names that run, admission offers the held candidate to the task's next
  claim (`task.resume_candidate`, with no failed step, so the leaf continues it) under the same
  spec, discard and fetchability checks, recording a `fresh:` `candidate_resume` event when it
  sets the candidate aside; any later run linked to the task supersedes it. The agent-blocked
  handoff commits nothing and is never resumed, so it carries no ref.
- *Owner-local continuation after a failed claim* ([ORB-14603]). A task whose claim failed with
  a kept candidate may next run on the owner itself, an owner-local `task_pr_pipeline` or
  `task_local_pipeline` (on-call returns a task tagged `os:linux` to the backlog after a
  follower's review failure, for instance). The task's `job_run_id` then names the follower's
  leaf, and run ids are unique only per machine, so `worktree_setup` never resolves it locally:
  when `job_run_machine` is not this machine it outputs `prior_foreign_run` (run and machine)
  instead of `prior_job_run_id`. `candidate_resume` then asks the owner's coordination store for
  the same offer admission makes (`kept_claim_candidate`): the latest kept candidate, under the
  same spec, discard and fetchability checks against the owner's machine. A usable candidate is
  fetched and squash-applied as on a claimed leaf and resumes as `resumed_repaired` with trigger
  `continuation` (`review` when the before-PR review refused it, `conflict` when it no longer
  applies); the implementer always runs, because the follower's summary did not reach the task,
  and the run's own validation and review judge the result. A refused one implements fresh with
  its typed `reason_code` (`spec_changed`, `candidate_discarded`, `not_durable`). Either way the
  run writes a `candidate_resume` event naming the claim, the machine that committed the
  candidate and its source run, and the step output carries `source_machine_id`. With no kept
  candidate the fresh reason names the foreign run's machine; a local run that happens to share
  the leaf's id is never read. A prior run on the owner that left no failure handoff — a claim's
  leaf the owner executed itself — falls back to the candidate kept from that leaf's claim.
  This fallback requires both the source run and machine to match. A later owner-local
  attempt without a preserving checkpoint or hold implements fresh, even if an older claim
  candidate remains available to claimed admission. Requeue reports that distinction with
  `resumes.owner_local: false`, the kept candidate's source run and machine, and route-specific
  `next_step` guidance; it does not broaden owner-local candidate selection.
  A `Release` for a leaf that is still running (not `pending`, not terminal) is *held*: no pass
  delivers it until the leaf is seen to stop. The task is never back in the backlog while its
  first executor may still be working.
- Two processes delivering the same settlement is safe: the first recorded value is immutable
  locally, and the owner's per-claim mutation IDs make a second delivery a replay.

**Cancelling a pull drain** ([ORB-13892]). `orbit run cancel` on a running pull drain records a
`drain_cancel` request on the drain's state (actor, source, reason, time), which also stops
admissions, and returns `cancelling` with the claimed leaves still running. The drain's own next
refill pass sees the request and runs a settle-only pass in place of a refill: unanswered requests
are reconciled (or withdrawn when the owner holds none), unlaunched claims and queued leaves are
released, recorded settlements are delivered. When nothing it carries is unsettled, the pass ends
the drain `cancelled`, audited under the requesting actor; the engine's own finalization leaves
that state alone. `--force` instead cancels the drain at once and releases everything unlaunched.
For each launched live leaf it records `Release`, then cancels the leaf, stopping its process
group. A leaf that already recorded its handoff keeps it. Force acts only on what the drain carries:
the admissions it made and, while it was live, those for its owner whose own drain had ended.
Never another live drain's. The set is read before the drain stops. Before recording anything,
force asks whether the leaf's worker can be signalled and seen gone. A worker in another PID
namespace, with an unverifiable identity, or in this process's own group is refused. Its claim
stays, and the leaf is reported in `unstopped_leaves`, which fails the CLI (exit 1) and the MCP
stop. The leaf's cancel accepts only a confirmed stop: an unconfirmed one fails before the run is
finalized, so its recorded release stays held, as above. The MCP stop control
(`orbit.workflow` with `action: auto`, `mode: stop`) takes `force` and applies the same cancel to each live
drain after stopping its admissions. A queued drain, or one whose worker is gone, has
no pass to wait for and is cancelled immediately. The owner's local drain keeps detach-on-cancel;
its `--force` cancels the detached children too, accepting only confirmed worker stops.
An unconfirmed or failed child cancellation is reported in `unstopped_children` with its run
ID and reason, alongside the successfully stopped `forced_runs`; it fails the CLI (exit 1)
and the MCP forced-stop control.

**Branches** carry attempt identity: the run-derived branch suffices because each claim binds
one run; `orbit/<task-id>-<claim-id>` is also valid. The follower implements, validates, pushes and
opens the PR, then hands off; it never runs merge completion.

### 3.1 Attempt ownership and recovery

Claim phases are `claimed`, `running`, `handed_off`, `repair_pending`, `failed`, `revoked` and
`landed` (`ExecutionClaimPhase`). Only `claimed` and `running` authorize execution writes;
`claimed`, `running`, `handed_off` and `repair_pending` protect the footprint. Current claim ID, trusted runtime machine, bound
run and allowed phase are checked **inside the same transaction as every claim-scoped mutation**:
task summaries, artifacts, comments, friction, run binding, failure settlement, promotion and
cleanup. Mutation request IDs deduplicate append/create retries. Operator edits remain separately
authorized and audited.

Any other write to a protected task is refused with `active execution claim requires a
claim-scoped mutation`, naming the task and the claiming run. The one exception is a human
operator's comment: a write through `orbit task update <id> --comment` or the dashboard comment
path whose only effect is appending one comment. Orbit-core classifies it as an operator write
from the entry point's authority: the command's resolved caller, or the dashboard's operator
session (`orbit web serve --operator`). The label a comment carries grants nothing, so a comment
from a dashboard without that session, or from a command nothing identifies, is refused like any
other write. The store re-checks that the write appends exactly one comment
and changes nothing else, inside the same fence. The comment joins the owner's comment log, so the
claimed leaf's steering gate sees it ([mid-run steering](../mid-run-steering/2_design.md)), and
the write changes no status, field, relation, tag, crew, footprint, artifact, creation grant or
claim state. A comment combined with any other change, or any write from an agent identity
(agent variables in the environment, an agent or model identity, or the agent-facing
`orbit.task.update` tool route), is still refused. The operator classification trusts the
caller's process environment, as other operator writes do; it is not an authentication boundary.

- Ownership is the claim plus machine/run pair, enforced on the owner; the local run-ownership
  read in `vcs/commit/handoff.rs::load_handoff_context` is not sufficient alone. Worker task writes must
  carry claim context; omitting it cannot bypass fencing.
- Changing a claimed task's status, run binding, dependencies or footprint must preserve the claim
  invariant or revoke it through recovery. Footprint expansion during execution is refused.

**Manual reclamation only**: no heartbeat or failure inference. The claim listing shows age,
phase, reservation expiry, execution machine/run and last event; none of these proves death.
`scan_unresolved_work` is not a remote-claim detector. Status locks on `in-progress` and `review`
tasks survive reservation expiry using the live claim footprint. A task tagged `no-diff-expected`
is not one of those holders ([No-diff-expected work does not hold context locks](./4_decisions.md#no-diff-expected-work-does-not-hold-context-locks)).
Readiness, `list_backlog_tasks`, and `reserve_locks` treat its context as unlocked, so an
overlapping backlog task stays eligible and a drain can admit it. The tagged task still waits on
its own dependencies, on locks other tasks hold, and on its claim. Its own `reserve_locks` grant
checks the original context against persistent file reservations and frozen claim footprints at
the serialized store boundary, then records a reservation with no files. The file-reservation
conflict check and insert share one SQLite transaction. Release still has an id and the grant
does not serialize anyone else. On the owner-local delivery route, `git_commit`
commits an unexpected
non-empty stage and `sync_base` reports a recoverable rebase conflict. A claimed
`no-diff-expected` leaf instead refuses changed files or a moved HEAD as
`no_diff_expected_changed` before staging; its handoff-only route delivers no code
([pull spec](./specs/task-pull.md#caller-checkpoint-status)).

**Recovery** preserves branch, PR and failure evidence; an authorized operator or supervised
orchestrator revokes the claim and picks the transition (usually `blocked` or `backlog`).
Revocation, landing-authority invalidation, reservation release and transition are atomic. A
replayed pull cannot reactivate the attempt, and a returning worker gets `stale_claim` even if a
newer attempt made the task `in-progress`; its candidate can never become task state or land.

The substrate is `ClaimInvocation` (non-deserializable trusted context), `ClaimMutation` and
read-only `ClaimInspection` (which refuses pending journal repair rather than writing), committed
through the task journal.

**Claim row retention** [ORB-15705]. Claim mutation receipts (`distributed-claim-mutation-v1`)
hold each mutation's full input and dominate the coordination table's size. Retention covers
them only. The other claim kinds stay, as do admission receipts.

- **Prunable:** the receipts of a claim that is settled (`failed`, `revoked` or `landed`) and whose
  last mutation (`ClaimInspection.updated_at`) is more than 7 days old. Their
  `distributed-claim-friction-v1` replay rows go with them. A receipt whose commit the journal has
  not finished applying is kept for recovery.
- **When:** every claim mutation that leaves its claim settled prunes afterwards, outside the
  admission section (`lifecycle/retention.rs`). A failed prune is logged and retried by the next
  settlement; it never fails the settlement. Freed pages return to the filesystem only after
  `VACUUM`.
- **Never pruned:** claim (`distributed-execution-claim-v1`) and lifecycle
  (`distributed-claim-lifecycle-v1`) rows, about 2 KB per claim. The settled claim row is the
  retired namespace that keeps an old mutation ID from acting again. Release budgets, drain
  releases, kept candidates, the one-leaf-per-attempt bind check and claim listings read these rows.
  Handoff, landing and admission rows are out of scope.
- **Late replay:** a replay of a pruned mutation finds no receipt and reaches `claim_authority`,
  which refuses the settled claim as `stale_claim`, the answer any other mutation of a settled
  claim gets. The mutation never runs a second time; the caller loses only the recorded outcome.
  The single exception is an operator's `recover` of a `failed` claim, which a settled claim still
  accepts. A pruned ID reused for it is applied as that recovery, just as a fresh ID would be.

### 3.2 Durable review and landing handoff

[ORB-13992] separated before-PR admission from the after-landing review auto-task.

**Handoff contents.** An idempotent submission of claim and execution run identity, repository
and PR identity, source branch, published candidate head SHA, validated base SHA, intended base
and landing branch, execution summary and validation artifact references.

- The owner captures its `review.timing` contract at admission; one key selects at most one
  review layer before landing [ORB-14849]. With it `off`, `review.before_landing_hosts`
  turns before-landing on for the claims of the executor machines it lists, so the owner's own
  deliveries can skip it while a follower's claims review before landing [ORB-15192]; it is
  refused beside `review.timing = "before_pr"`. When either timing applies, the owner admits
  only PR-mode executors that declare `review_gate`; the executor's captured `caller_before_pr`
  is diagnostic. Local ship mode is refused because it has no claimed leaf on which to run the gate.
  Before-PR review runs on the leaf before the PR opens. Before-landing review runs on the leaf
  after `pr_open`, against the open PR's published head, and merges nothing; `handoff_land` merges
  only the head that review settled. After-landing review is the owner's `delivery-code-review`
  auto-task and never affects admission. Its `deliveries_landed` batches list a landed follower PR
  under the claimed task, which the owner reads from the handoff it accepted for that repository,
  landing branch and PR number [ORB-13894]. The handoff carries typed review evidence matching the
  captured timing: `before_pr` evidence when the contract captured before-PR review, `before_landing`
  evidence (disposition `before_landing`) for the head it settled when the contract captured
  before-landing review, or `{ policy: none, disposition: not_required }` otherwise. The owner
  refuses evidence of the other timing or for another head (`review_evidence_missing`,
  `reviewed_head_mismatch`), and refuses a required timing lacking a review contract with
  `review_contract_mismatch`. Every claimed leaf — initial and landing-repair alike — records
  the owner's captured review timing in `input.review` (`timing_source: "claim"`), including an
  explicit `none` when the owner disabled review, and `ClaimRepair.owner_review_timing` plus
  `pull_claim.owner_review_timing` expose that same captured decision. The leaf's review gate
  cross-checks `input.review` against the durable pull admission: a missing or mismatched
  required admission fails closed, while a legacy owner-off claim without `input.review`
  resolves as `timing: none` (`review_before_pr_off` / `review_before_landing_off`) without
  reading follower settings. Pull-supervisor runs mark their own local snapshot
  `scope: "supervisor_local"` so run views report the supervisor's local config distinctly from
  each claimed leaf's owner-captured review policy. Task
  status `review` means a delivery handoff awaiting completion authority, not that a review
  occurred. The claimed-leaf gate and its owner-captured policy are described in
  [the decision](./4_decisions.md#a-claimed-leaf-runs-the-before-pr-review-its-claim-captured).
- Validation runs on the exact candidate/base pair and refuses staged, tracked or relevant
  untracked candidate changes before checks, after each check and at handoff. Artifacts must live
  in the owner's store; a follower-local path is not evidence.
- No-diff/already-landed work carries its typed evidence instead of a PR; the owner observer
  itself runs the Git ancestry, delivery-marker, unchanged-scope and clean-tree checks.
  A NoDiff candidate is the base its run synchronized onto, with no commits or uncommitted
  changes of its own; `claim_validate` refuses either and names them. That base need not be
  the current tip: acceptance and landing require only that the owner's current base still
  contains it, so a base that advanced during a long chore is not a refusal ([ORB-15074]).
- A `no-diff-expected` NoDiff skip runs and carries no required validation, as the owner's own
  pipelines skip `validate` for the tag; acceptance, approval and landing exempt exactly that
  checkpoint while the owner's copy of the task keeps the tag ([ORB-15764]). A verified clean
  tree, an already-landed proof and every candidate with a diff still carry the owner's list.

**Acceptance** (`app::review`, `TaskCoordination`; journal commits use `TaskCommitBoundary`).
`TaskHandoff` binds workspace, task, claim, execution machine/run, repository, delivery variant,
branches and candidate/base commit/tree identities. Owner observations and required validation
commands are trusted runtime context, never deserialized from worker input. Each validation
reference pins the digest of an owner task artifact holding the exact identity, command, exit
status and captured output. A log passes with exit status 0; a nonzero log is accepted only as
known red when it carries the leaf's known-red report for the handed-off base. For a matching
or unknown host OS, the comparable owner base evidence must contain every reported failing test
and may contain additional failures. For a different recorded OS, the owner confirms captured
base-branch ancestry without rerunning the validation command. Acceptance, approval and
merge-intent publication each re-read the pinned logs; the later rechecks carry no fresh owner
observations and recheck what acceptance already judged. The
summary-only handoff shape stays readable but refuses new writes. Handoff, `review` transition,
claim closure, reservation release, and any grant-backed authorization and pending landing-start
record commit together; the task's review lock keeps protecting the footprint. A lost response
replays the same result.

**Completion authority.** Completion defaults to `review`; pull eligibility or `agent` access
never authorizes a merge. `completion: done` requires durable, explicitly granted task/workspace
authority, persisted with the handoff and rechecked at landing. The one such authority is the
owner's `workflow.distributed_completion = "done"` [ORB-13637]. Admission pins it as the contract's
`authorization_reference`. Acceptance records it as an `owner_policy` authorization only while the
owner's own configuration, observed for that decision, still grants it, and dispatches landing.
Landing rechecks it before merge intent and completion.

- **Approving a handoff** is owner-only, operator-authorized and idempotent. Input: workspace, current
  handoff/claim, exact candidate/base, mutation request ID. One transaction verifies `review`
  state and current evidence, persists an immutable candidate-scoped authorization (ID, scope,
  approver, time, revocation state), and creates one deduplicated landing-start request. A
  follower's `agent` grant cannot approve.
- **Revocation** writes a separate immutable audit row and cancels the pending request; recovery
  does the same while revoking the claim. An unresolved merge intent blocks both until reconciled.
- Acceptance and merge-intent publication recheck the grant (including revocation) inside the
  commit; a replay is never renewed permission.

### Landing consumer implementation status

The landing consumer is the durable owner job `task_landing_pipeline`, one attempt per handoff
at a time, keyed by handoff identity. Recording completion authority (accepting a
completion-authorized handoff, or approving a review-only one) dispatches it from the outbox in the
same call; no drain, routine or schedule is involved. A merged handoff refuses
re-dispatch, a live owner job is left alone, and a pending request whose job never started or died
is taken by the next explicit dispatch pass. Landing a named handoff is also an explicit owner
operation (retry or reconcile).

The merge intent is persisted before the external call; after a crash or lost reply the next
attempt reconciles the provider's state or the local target ref for the same pinned candidate
before retrying, and the store refuses revocation, recovery and reassignment until then. Repairs
are a new authorized attempt with fresh validation and handoff; the owner never silently rebases.

A stop on a base conflict (`DIRTY`), a stale base (`BEHIND`) or a local candidate that can no
longer fast-forward is repairable ([ORB-14261]). The stop revokes the handoff's authority, moves the
claim to `repair_pending` and returns the task to `in-progress`, still holding its footprint. The
next pull by the claim's original executor — or, once 30 minutes have passed, the repair-only pull
the owner's own `orbit run auto` drain starts against itself ([ORB-17303]); never another follower
— admits the repair before any backlog task: a new claim carrying
`ClaimRepair` (the superseded claim, its handoff, the preserved candidate and the stop evidence),
with the superseded claim settled as `revoked` and a `pulled_by` event naming both, in one commit.
The pull's ship contract must match the candidate's base, landing branch and delivery route. The
claimed leaf receives `claim_repair`; its `resume_candidate` step squash-applies the candidate onto
the leaf's fresh base and hands the implementer a `conflict` or `landing` repair, and the leaf then
commits, rebases, revalidates and hands off again under the same task. `claim_repair` takes
precedence over a kept `resume_candidate`, and a repair whose candidate cannot be restored fails the
leaf rather than implementing afresh. Only one automatic repair is
allowed: a repairable stop on a repair claim fails it and blocks the task with a comment carrying
both attempts' claim, handoff, candidate and stop evidence. A repair leaf publishes from its own
run branch, so the superseded pull request is left open for an operator to close.

`handoff_land` reuses `pr_complete`'s pinned delivery identity (branch, base and head-commit pins,
merged-with-merge-commit evidence, provider-state classification) with no follower run or path.
The owner checks the head on every poll, resolves candidate and base in its own checkout, and
verifies the validated base is reachable from `origin/<landing branch>`, fetched once from `origin`
per attempt so a commit landed from another machine is not misread as missing. Changed identity, a
conflict, unsatisfied protection or an exhausted check budget records a durable stop and leaves the
task in `review`, except that a repairable stop starts the automatic repair above. A hosted check the
accepted before-landing review owed the owner (`owner_owed_evidence`) must report an explicit success on the
pinned head before the merge is sent; a skipped or neutral result keeps the owner waiting [ORB-15677].
A `BLOCKED` pull request with no failed and no pending check is refused only after the owner reads
current branch policy for the pinned head [ORB-16339]: a required check that policy names and the
freshly pushed head has not reported yet keeps the owner waiting within `max_wait_seconds`, and a
check that never appears stops at that deadline with the missing check named. Absent-context base
refresh still diagnoses such a head. When the policy cannot be read, the owner waits at most four
polls before stopping as before; a reported-but-running policy-required check keeps the owner waiting within `max_wait_seconds` even when nothing is unreported [ORB-21458]. A readable policy with neither an unreported (missing) nor a reported-but-running (pending) policy-required check, on a head whose every reported check explicitly succeeded, is also re-polled for at most four polls within `max_wait_seconds`, because the provider merge state can lag behind checks that have already passed; it still stops as before after that bound and is never bypassed [ORB-22350].
A `BLOCKED` head with readable running checks, no failed check and no review refusal also
keeps the owner polling within that same budget when the required-check views have not identified
those checks as required. This grants another observation, never a merge: the provider must still
report a mergeable state and all required and owner-owed checks must pass. Persistent pending checks
stop at the original deadline. A stopped authorized handoff with typed `waiting_gate` evidence
resumes through the owner clock sweep after a fresh observation confirms the gate has cleared,
subject to fresh candidate and authority checks and to the persisted base-update reservation check:
before probing the waiting gate or reserving another attempt, the sweep parks the handoff whenever
reservation history is unreadable or the latest persisted reservation for the repository and PR
bounds later attempts (causes other than `base_inherited_refresh`, `inherited`, and
`auto_fix_landed`) and has passed its original absolute deadline, regardless of which
`waiting_gate` the stop recorded. The one exception is a readable `Merged` PR status whose
`head_sha` differs from the reserved head, allowing a readback attempt to verify and settle that
delivery. While parked (unmerged, unreadable, or merged at the unchanged reserved head), the
attempt and automatic retry budget remain intact; operators inspect the PR and reservation before
explicit recovery (`orbit task recover-claim`) [ORB-43641]. The sweep counts the landing attempt
number minus earlier attempts stopped on `task_held` (`LandingAttempt::counted_attempt`). It allows
at most three ordinary automatic retries after the first counted attempt (counted attempts 2–4),
waiting at least 60, 120 and 240 seconds after counted attempts 1, 2 and 3; explicit retries count
toward that ceiling. A stop on `task_held` skips that ceiling and backoff, so once the task is
readable and clear the next sweep can open a new attempt without delay, even at or beyond counted
attempt 4; the persisted base-update reservation guard still applies. Other stops and stops after the
automatic retry budget is exhausted use the operator's
**Try landing again** or `orbit task retry-handoff` procedure (an expired bounding reservation
keeps its original deadline and requires inspection and `orbit task recover-claim`). Pre-write transient forge-observation
failures that exhaust all three landing passes on a pull request likewise record a resumable
`delivery_forge_observation_unavailable` hold with the `forge_observation_unavailable` waiting gate,
so the owner sweep re-observes the forge and opens the next attempt automatically once it answers.
After an answered check rerun or branch update with no merge intent open, a transport failure on any
verdict read (pull request status, pending check runs, required-check evidence, required-check
policy, base-refresh or post-update current-gates checks, merge-method capabilities, or the final
base read before merge) records that same hold and waiting gate at once without retrying another
pass; a rerun or branch update whose own request failed with an unknown outcome keeps the un-gated
stop, except for a lost final base read, which holds behind the same waiting gate.
The verdict's read of the base's required-check policy is one of these reads; a permission or
not-found answer to it stops the landing without a waiting gate.
Exhausted GitHub quota records the same hold and gate: a rate-limited landing read, or a merge the
host's quota guard refused before dispatch, whose intent resolves as unmerged first. The gate stays
closed while the host's quota record shows `core` or `graphql` exhausted. A merge that may have
reached GitHub keeps its intent open for the next attempt to reconcile before any write.
An operator-revoked refusal requires a
recorded revoked authority.
When no failed-job log can be read, including a collector timeout, landing retries the read
after 5, 10 and 20 seconds within its original deadline. Exhaustion records a resumable
`delivery_forge_observation_unavailable` hold with the `job_logs_unavailable` waiting gate.
The owner sweep probes the failed jobs' logs, with a shared 60-second log-read deadline,
and wakes the existing landing when they become readable even if the checks remain red.
The ordinary classification then admits candidate requeue or base update/wait; the evidence
gap itself authorizes neither. This gate shares the three automatic retries and authority
checks above. A readable job can still decide a mixed set with an unreadable sibling.
Only attributable readable log answers are cached; older cache entries that could retain
unattributable output are ignored.
A failed pull request check, owed or not, is classified from its failed-step log with the CI sweep's
error signature [ORB-15956]: `inherited` (the signature also fails on the candidate's base, or the
same job passes on the moved landing tip) stops before reserving or sending a branch update when
the handoff carries an approved completion hold (store base-update admission also refuses it),
and otherwise updates the pull request branch from the landing branch within the
inherited-recovery budget below. Logged infrastructure/transient failures use the
configured per-PR-head `workflow.ci_infrastructure_retry.max_attempts` budget (default 3) and its
exponential backoff, when the complete authenticated failed-job set is eligible; a candidate
failure in the set vetoes that shared action. Flaky failures and sets transient solely because jobs
concluded `cancelled` or `timed_out` retain one shared rerun. A job with either conclusion is in
that single-rerun set even when its log cannot be read, as is a failure job whose log is only a
`ci-await` of those conclusions or only a `ci-await` timeout. A job that concluded `failure` keeps
log classification; a mixed failure is not reduced to this set. When that single rerun is already
spent and the set is still only those conclusions or a `ci-await` timeout, landing records
`required CI jobs keep cancelling or timing out` and the job names, and dispatches no repair agent. An untouched-path
failure waits for same-check base evidence: a successful completed push
run of the same job on the accepted base or a descendant through the landing tip authorizes one
rerun of the failed `pull_request` run on its unchanged head. The base run may predate the
candidate failure; there is no run-time or job-start freshness test. Orbit requests
`gh run rerun <id> --failed`, and GitHub retains the original event's `GITHUB_SHA` and
`GITHUB_REF` on a rerun ([GitHub documentation](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs)).
Orbit CI's candidate-build jobs explicitly check out `github.event.pull_request.head.sha`; they do
not build a merge with the current base. The change-scope job uses the event merge ref only for
GitHub API path classification and does not build candidate code. The lookup is bounded to 100
recent base-branch push runs and retains the latest run per workflow and commit; evidence outside
that window cannot authorize repair. A passing rerun clears the failure; the same signature
failing again while the same-check base run passes makes the failure `candidate`. When the rerun's
own evidence (plan authentication or a log it reads) stays unreadable for `max_base_ci_cycles`
consecutive polls, a same-check base pass sends a flaky failure to repair (or requeue once spent).
Candidate failures keep their backlog requeue route, and inherited failures keep their
base update/wait route (except approved held handoffs, which stop before reserving or sending
a branch update). Other failure classes whose rerun evidence stays unreadable stop in review
naming the read failure. A provider throttle keeps its paced hold. Without both
results, `handoff_land` holds the candidate in review as
`delivery_base_checks_pending` after
`max_base_ci_cycles` observation cycles (default 3) or `max_wait_seconds` (default 3600 seconds),
whichever comes first. Each observation cycle rechecks the failed job against the accepted base
ancestry. At the cycle limit the landing reads the base once more: a same-check pass on a base-branch
push run at a commit containing the candidate's base, with no same-check failure there or on the
landing tip, reclassifies the failure as `candidate` (`ci_base_suspect_reclassified`) and requeues it
instead of holding. A hold at the `max_wait_seconds` deadline never reclassifies. Reruns share the
eligible-set planner with owner-local `auto_fix=true` completion. Before the
workflow-wide `--failed` action, it authenticates the **complete** latest-attempt job and step
listing, not only required failed checks. Every failed job must be an independently eligible
transient/flaky root or a dependency-only waiter whose versioned evidence reaches those roots.
An independent candidate failure vetoes the shared action and returns the task to the backlog for repair.
Dependency-only records hold only when no other job failed: any other failed sibling, including
a candidate whose log cites no changed file, takes its own class's route. Owner-local completion
records each planner hold on the task and bounds it (15 minutes per head, or the last poll),
after which the failure takes the ordinary repair path;
unreadable, pending, unknown or ambiguous evidence holds without granting retry or repair authority,
except a `cancelled` or `timed_out` conclusion, which is transient without a log.
Neither matching text nor sharing a run proves a dependency.

Retry authentication distinguishes a shortened display from an incomplete source. A fully
scanned source can supply a complete failing command (up to 256 KiB), or complete selected
failure regions (up to 64 KiB), without retaining its entire output. Every region must have
both command-completion and selection-completion proof. The authorization retains source
kind, original byte counts/ranges when available, run/job references, provider failed-step
identity and the binding used; omitted bytes never become complete source evidence. Dependency
authentication requires the complete producer command or complete failed-step log, because
selected regions could hide a second record. The existing 8 MiB scan limit, process timeouts,
absolute completion deadline and 512 KiB authorization limit still apply.

For gh failed-step logs, every retained line must name the exact job and its unique failed
step. When gh returns no text, the verified completed job API fallback can also authenticate
evidence: the collector must have found exactly one complete failed command and retained its
complete bounded runner command display (up to 64 KiB). Its literal script must match exactly
one named step in the unchanged, accepted workflow job and that provider job's unique failed
step. Runner shell metadata and the closing display boundary are required; timestamps and
record contents alone prove no step identity. The first physical runner timestamps of retained
source lines must also fit the failed provider step's interval, with at least one witness
attributable to that step alone among all executed provider steps. Provider timestamp seconds
that overlap remain ambiguous; quoted timestamps cannot supply a witness. Missing timestamps,
short steps with no exclusive witness, dynamic scripts, duplicate scripts or step names,
unsupported workflow mappings and missing/oversized displays hold with a reason asking for
step-column logs. This grants no new infrastructure-recovery authorization: missing-check
prerequisite recovery keeps its separate read-only workflow and full-log requirements.

The generic `orbit-dependency-evidence:` v1 producer record is emitted only for an actual
`dependency_failed` result. It binds repository, workflow execution revision/ref, producer source
revision, run/attempt, waiter job and failed step, and exact dependency identities/conclusions.
Filing, recovery look-ahead and adapter authentication decode this payload through the shared
`CiDependencyEvidenceRecord` contract in `orbit-types`. Each reader applies its own field
requirements. The authenticated result renders the original JSON object, including extra fields.
The adapter independently binds the record to complete provider logs/steps, the current required
integration/policy, PR/head/branch, and trusted source. The workflow and producer file must have
identical blobs at accepted base, event base, PR head and execution revision. The execution merge
must still be the provider's current PR merge with the exact event parents; otherwise evidence
holds. The producer executes in a **complete separate event-base checkout**, selected by an
immutable checkout action and the trusted workflow's `ORBIT_DEPENDENCY_PRODUCER` and
`ORBIT_DEPENDENCY_PRODUCER_SHA` bindings. Its working directory is that checkout. Checkout parity
alone does not authenticate execution: the workflow also declares
`ORBIT_DEPENDENCY_EXECUTION: isolated-source-v1`, bound to the record's `execution_contract`.
This workspace-owned promise requires trusted source acquisition before candidate commands,
an absolute invocation entrypoint that excludes ambient import, shell-hook, configuration and
executable search inputs, and re-established producer bytes after the last candidate-controlled
operation. Earlier job steps share the workspace and could overwrite the checkout with ordinary
writes; GitHub blob parity alone cannot detect that runtime overwrite. The adapter authenticates
the promise and exact workflow/producer blobs; it does not interpret a programming language or
treat a record as proof of isolation. Maintainers must validate the invocation's implementation.

This workspace checks out the producer before candidate scripts, starts `/usr/bin/python3 -I`
directly as the step shell, clears the environment to explicit identity/token bindings, fixes
tool search to `/usr/bin:/bin`, creates an empty gh configuration directory, and verifies the
actual helper bytes against the isolated base checkout with `/usr/bin/git` before executing
them. It hashes the actual file bytes and verifies each commit/tree object's content identity
from the immutable trusted base to the helper blob. Mutable HEAD/refs, clean filters, replacement
refs and substituted object-file contents cannot supply the expected identity. It executes the
verified bytes with the producer's original argv and main-module globals, without reopening
the writable path. Python startup and imports cannot use candidate `PYTHONPATH`, user site or the
working/script directory; `GITHUB_PATH` cannot substitute the interpreter or gh; an overwritten
helper fails closed without emitting evidence. The executable workflow fixture actually attempts
those interpositions plus a helper overwrite between checkout and launch. Repository imports, if needed by another workspace, must come
from the authenticated source tree under its own isolation implementation. Core remains
language-neutral. This boundary trusts runner/OS binaries, installed system libraries, Actions
runtime and filesystem integrity. It does **not** attest against same-user filesystem writes,
process-loader injection (for example `LD_PRELOAD`), privileged runner compromise or log forgery
by a compromised runner. Such a threat model requires a separate trusted execution boundary;
this contract grants no such protection. Sparse checkouts, legacy/spoofed records,
changed sources, step-only dependency claims and cyclic/unresolved dependency graphs confer no
dependency-only authority. Source records are evidence, never mutation consent. The current
single-workflow planner holds explicitly if more than one workflow needs a shared first retry.

`ci_check_rerun_reserved` retains the bounded exact authorization and consumes the shared
once-per-head transient/flaky budget **before** the provider call, under the owner task lock or
live handoff claim journal. Admission rechecks native/source/PR authority; the initiating caller
confirms the reservation again and the adapter re-reads identities, policy, sources, diagnostics
and the whole failed set before sending. Only the caller that created the reservation may send.
An unknown/lost reply leaves that reservation intact. After a recorded first send error and a
60-second observation, the same completed attempt may be sent once more; the owner atomically
claims that second send in `ci_check_rerun_second_send` before attempting it. A restart or
concurrent observation never sends a third time, even when the second outcome was not recorded.
A send error may also be a refusal before the provider call. A definite accepted request records
`ci_check_rerun`. Current provider attempts
and every current required check are still observed; a reservation is no passing-check evidence.
Only the same PR/head/workflow/run's next attempt repeating a reserved root's job/signature can
attribute that repeat to the candidate. Other signatures or runs inherit neither attribution nor
another retry. `auto_fix=false` remains non-mutating and retains its manual-repeat hold. Existing
cycle/deadline bounds, reviewed-head checks and merge/review policy remain gating. Existing heads
without the producer cannot be retroactively authorized by this contract.
A `candidate` failure stops for a requeue with the failed job, its signature and a log
excerpt. An `inherited` failure that still fails after an update onto a passing base tip
keeps the existing repairable stop [ORB-16322]. For a candidate-classified failure,
the stop revokes the handoff's authority, settles the claim `revoked` with a kept candidate that
carries the stop's reason (`landing_stop`) plus source claim/machine/handoff provenance, returns the task to `backlog` and records
`landing_repair_requeued` with additive typed `TaskDecision::LandingRepairRequeued` (`handoff_id`, `claim_id`, `machine_id`, `failed_head_sha`, `branch`, optional `producing_run_id`, optional `pull_request`, redacted bounded `cause`, `attempt`, `budget`) alongside `claim_candidate_kept` (`TaskDecision::ClaimCandidateKept`). The landing run is held as `delivery_landing_repair_requeue`
rather than failed, and that hold is not resumed. The task's next claim or owner-local run resumes that candidate as a `landing` repair whose
prompt names the failed check and its signature, records typed `TaskDecision::CandidateResume` on `candidate_resume` (bound claimed leaves write it through the host-only `_worker_update` channel verified against the owner's bound run and claim, never trusting forged identities; a worktree-private pending record lets retries after transient or outcome-unknown owner write failures recover without failing on the leaf's own dirty checkout while owner receipt replay still enforces active running claim authority and records the resume once; admission-time refusals record `outcome: fresh` with `run_id` omitted), publishes its own pull request rather than adopting
the stopped one, and closes the stopped one once its own is open. After two requeues since the last
`landing_repair_exhausted`, the next such stop settles the claim `failed`, still keeping the
candidate, blocks the task with a comment carrying that stop and each counted requeue's note, and
records `landing_repair_exhausted` with `TaskDecision::LandingRepairExhausted`. Unknown optional fields stay absent rather than invented, repeated attempts stay separated by handoff/claim/attempt identity, pre-change history entries without `decision` remain readable without invented identifiers, and existing notes, workspace access checks, redaction and retry budgets remain unchanged. An approved held handoff stops before reserving or sending a branch update (store base-update
admission also refuses it); for other handoffs, an inherited failure on a still-red or unproven
base waits within the landing deadline
[ORB-19393]. After the first update, the same job must pass on a newer base commit the
head does not contain before another update is reserved; the cumulative limit is three
inherited updates per handoff, each onto a distinct base. The wait records
`landing_waiting_for_base`; deadline expiry records that the base never recovered.
Transient reruns retain their one-rerun budget. A branch-updated head is accepted only
when its first-parent chain reaches the validated candidate and each hop has exactly
two parents, a base-side commit on the landing branch, and the clean `merge-tree`
of its parents. The accepted candidate and its evidence stay the validated commit. A claimed leaf whose required
command failed on a red base that the follower has since recorded green releases `baseline_red`
without a hold, keeping its candidate for the next claim. Owner-local candidates fast-forward the local landing branch and are verified
from the ref; before the branch moves, the owner retains a direct landing intent naming the
handoff's task, so delivery consumers attribute the fast-forward. No-diff delivery verifies its covering commit on the landing ref with no external
call. Every completion re-runs authorization, candidate and validation checks inside the
`review → done` transaction, and the activity's observation must equal the accepted candidate.

**Externally merged handoffs ([ORB-19393]).** A live landing completes from the
verified merged PR on its next poll. A stopped handoff uses the existing external-merge
settlement, verifying the same base-only chain before atomically completing its task,
claim, attempt and landing request. A missing deleted source branch can be recovered
through `refs/pull/<n>/head`; a foreign or edited head still requires review reconciliation.
The current checkout includes that implementation, including bounded inherited
updates and reconciliation of externally merged handoffs.

### Owner dashboard surface

[ORB-12516] added claim state and actions to the owner's existing task and run views. There is no
distributed tab or route; the panel appears on a task detail only when this workspace holds a
claim for it, and a replica says the owner holds that state.

- **Read:** one owner projection (`app::review::handoff`) of execution machine, claim
  phase and bound run, current lock footprint, reservation expiry, the accepted handoff and its
  authority and landing state. Wording is load-bearing: an elapsed reservation is *not*
  revocation or death; `review` awaits authority, not a passed code review; merged means into the
  landing branch, not deployed; a remote run names the host to inspect; absent provenance is
  *unknown*.
- Detailed claim rows include `current`, derived from the task's latest `pulled_by`
  claim identity, and `recover_targets` is empty for a non-current claim. The Delivery
  tab offers **End this attempt** (**Move the task** once it failed) only on the current unsettled
  or failed claim; a historical failed attempt retains its facts without recovery
  controls. These fields are advisory: recovery still rechecks authority atomically.
- **Act:** `approve_task_handoff`, `revoke_task_handoff` and `ClaimMutation::Recover` remain
  available through the operator-only dashboard governed rows `handoff.approve`,
  `handoff.revoke`, `claim.recover`. Recovery and revocation also have operator-only CLI commands
  and MCP tools: `orbit task recover-claim` / `orbit.task.recover` action `recover_claim` and
  `orbit task revoke-handoff` / `orbit.task.recover` action `revoke_handoff`. Each dashboard action carries the
  identity shown plus a replay identity; approval rebuilds its observation from the owner's record.
  Stale identity, replica checkout and unresolved merge intent are distinct typed refusals.
- **State:** the Delivery tab reads the claim once and says one state, with a five-step strip
  (Built, Submitted, Approved, Landing, Done). The same read drives a warning above the other tabs
  for a stopped, held or uncertain landing and a withdrawn approval; its buttons open the Delivery
  tab's own dialog rather than sending anything. Two fields exist for that sentence:
  `distributed_completion` (whether the workspace asks a person to approve every landing) and
  `landing.automatic_retries_spent` (whether a stop on an ordinary waiting gate still resumes by
  itself, so it reads as waiting and not as stopped; a stop on `task_held` keeps reading as
  waiting even after ordinary retries are used up, as long as retry is offered). The section is described in the
  [dashboard design](../user-interface/2_design.md#delivery-section).
- `ClaimInvocation` and `HandoffObservation` are not constructible outside trusted runtime code,
  so the HTTP layer holds no lifecycle state. These are owner-local actions; the follower gate is
  unaffected.

## 4. Follower preconditions

Before new admission, check execution requirements and local capacity; a failed check records a
diagnostic and sleeps. Probes reduce failures but guarantee nothing after pull.

| Check | Source of truth |
|---|---|
| Required crews and providers available and authenticated | The window's crew preflight (section 2, *Eligibility*); the first typed `provider_unavailable` authentication leaf excludes every crew sharing that provider account, until a declared `auth_probe` re-admits it within the window |
| Binary version and type-derived pull request fingerprint match the owner | Owner read-only capability/version response; pull enforces parity again |
| Workspace identity, SSH owner access, and session capability match | Federated discovery and the read-only probe below; never call pull as a health check |
| Owner's review timing and executor gate capability | The owner captures the review contract at admission; when before-PR or before-landing review applies, only a PR-mode executor that declares `review_gate` is admitted |
| Sandbox and required OS/toolchain capabilities available | Existing doctor checks plus workspace execution prerequisites |
| Repository readable and credentials configured for push and PR operations | Git transport checks and provider authentication; `gh auth status` alone does not prove Git push permission |

The owner resolves ship mode, base/landing branches and completion authority. Follower execution
always stops at handoff; local ship mode is refused for followers. Equal binary/schema versions do
not imply equal crew, policy or toolchain configuration. Crews may differ: a follower declares
what it can run and the owner admits only that. Policy and toolchain must still match.

### 4.1 Read-only admission probe

The owner serves a read-only probe ([ORB-12495]). Input: the host-qualified workspace selector.
Response: owner/workspace, binary version, type-derived request fingerprint, legacy protocol revision, effective
session capabilities, diagnostic caller machine, resolved ship mode and `review`: all three review
switches with their sources (before-PR on/off, minutes and crews; before-landing on/off and its
host list; after-landing enabled and its next batch due). It creates no receipts, reservations,
claims or tasks. A caller may declare its version, protocol schema and `caller_before_pr`, and
the probe reports the first refusal admission would raise by running the same ordered ladder
(`orbit_store::admission_refusal`).

- Protocol revision `2` introduced executor crew capabilities. Request field compatibility,
  including optional fields and nested types, now uses the derived schema fingerprint. The follower
  compares the owner probe's fingerprint before sending admission fields; typed `protocol_skew`
  names both fingerprints.
  Matching crate versions alone are insufficient on development branches. This is not the
  scoreboard's `ORCHESTRATION_SCHEMA_VERSION`, and MCP initialization metadata is insufficient.
- The seven distributed-drain protocol operations are `orbit.drain.probe`,
  `orbit.drain.receipt.lookup`, `orbit.task.pull`, `orbit.drain.claim.bind`,
  `orbit.drain.claim.settle` ([ORB-12495], [ORB-13625]), `orbit.drain.claim.effort`
  ([ORB-24115]) and `orbit.drain.claim.observe` ([ORB-40378]). The owner serves them over its
  deterministic internal runtime route; a follower uses that route, with no public MCP
  fallback. The MCP adapter omits all seven from ordinary discovery and refuses public calls
  under both their dotted names and underscore aliases, including in an operator session.
  Their handlers remain active in the CLI/runtime tool registry. Owner-side diagnostic calls
  use `orbit tool run`: probe and receipt lookup are read-only, while the separate
  `orbit.drain.claims` listing is operator-only ([§3.1](#31-attempt-ownership-and-recovery)),
  except for a live resident cycle holding `recover`
  and is not a public MCP tool or one of the seven protocol operations. `orbit run settlements`
  lists only settled claims' failure and release settlements and needs no operator capability
  ([ORB-14439]). Handoff approval is dashboard-only; operators can also recover claims and
  revoke handoffs through the `orbit task recover-claim` and `orbit task revoke-handoff` CLI
  commands and matching operator MCP tools. A resident cycle holding `recover` may recover an
  abandoned claim through its broker ([mandate and authority](../resident-orchestrator/specs/mandate-and-authority.md#claim-recovery)).
- Each settlement reports the crew and model its leaf run resolved, for attribution only
  ([ORB-17292]): a failure or release in its evidence's `crew` and `crew_model`, and every
  settlement, a typed handoff included, as the same two optional fields on the
  `orbit.drain.claim.settle` call, since the strict typed handoff has no room for them. The owner
  keeps them on the claim's settlement record, which a typed handoff now writes too (kind
  `handoff`; `orbit run settlements` still lists only failures and releases), and the agent
  scorecards read them. They are not part of the mutation's identity, and nothing that validates
  or decides a settlement reads them. An owner that predates them ignores the evidence fields and
  warns on the call fields; a follower that predates them leaves the record without a model.
  The same call carries the `branch` and `worktree_path` the leaf's `worktree` step recorded,
  attribution only and kept on the same record, so the owner's task detail can name where the
  run executed (`job_run_worktree`); a follower that predates them leaves both unrecorded, and
  the owner never derives them.
  It also carries `reasoning_effort` ([ORB-23825]): the effort the leaf's main implementing
  invocation ran at, from the follower's own invocation and launch records, as its wire name or
  `provider_default` (tool input drops a `null`), and omitted when the follower does not know
  it. The record keeps it as the agent scorecards encode effort (`null` for the provider
  default), and they count the pulled attempt under it. Attribution only, like the crew; an
  owner that predates it warns and ignores it, and the owner never derives it from its own crew
  configuration.
  A follower reports the effort of a leaf it settled without one afterwards through
  `orbit.drain.claim.effort` (`claim_id`, `run_id`, `reasoning_effort`, optional
  `crew_model`, optional `crew`), sent by `orbit migrate --backfill-claimed-effort` on the
  follower ([ORB-24115]; `crew_model` [ORB-24150]; `crew` [ORB-24206]). The `crew` is the crew
  the leaf run used, read from the follower's run record. It is kept with the effort row, so an
  attempt settled without a settlement record is keyed to that crew and its model together, not to
  the crew history held at the attempt's start; an owner that predates `crew` ignores the field and
  keys such an attempt as before. The owner accepts it only from the claim's executing
  machine (the trusted session's, as for settlement), for the run bound to the claim, once the
  claim is settled. A claim that settled before the owner kept settlement records is accepted
  when the task's history also names the claim as pulled. The owner keeps the effort and the
  model in immutable `distributed-late-leaf-effort-v1` and `distributed-late-leaf-model-v1`
  rows keyed by claim id that lifecycle readers never touch. If the settlement or an earlier
  crewless effort row already holds the effort, a newer report keeps its crew in a companion
  immutable `distributed-late-leaf-crew-v1` row, so a rerun can enrich old attribution without
  rewriting either row. Inspection fills the settlement's absent effort and crew from these rows,
  and projects them for a claim with no settlement record. A held effort or model value replays; a
  newly reported crew may still be recorded in the companion row. A different effort or model is
  refused as `effort_conflict` or `model_conflict`, the held values stand, and that report writes
  neither values nor crew. The answer carries `model_outcome` when the report named a model. An owner that
  predates the operation refuses it on its internal route before any store write; one that
  predates `crew_model` ignores the field with a warning and records the effort; it changes no
  claim, task, run or settlement outcome. A settlement's existing crew remains authoritative;
  otherwise the later report can supply crew even when its effort was already held.
  The live-leaf report `orbit.drain.claim.observe` (`claim_id`, `run_id`, optional
  `memory_stalled_since`) is sent by the follower's clock sweep ([ORB-40378]), which runs
  outside the leaf's own throttled scope. It covers a running leaf that is stalled on its memory
  limit, was last reported stalled, or whose reservation has expired or is about to, at most
  every 5 minutes. The owner accepts it only from the machine running the claim's bound leaf
  while the claim is `claimed` or `running`, and keeps the newest one in a
  `distributed-leaf-observation-v1` row that lifecycle readers never touch. It is a diagnostic
  for attention: it renews no reservation and changes no claim, task or run. Attention ignores
  it after 15 minutes. An owner that predates the operation refuses it; the follower retries at
  the same interval and its leaf is unaffected.
  Handoff settlements are stored separately as immutable
  `distributed-handoff-settlement-v1` rows, committed with handoff authority and projected
  into inspection results. The lifecycle row keeps its released `fail` / `release`
  vocabulary, so older readers remain compatible and lifecycle rewrites preserve
  attribution. v57 is `ReadCompatible`: new older-client opens are read-only, and
  database triggers explicitly refuse inline handoff writes even from an already-open
  intermediate development writer, rolling back its transaction before publication.
  Store v57 atomically relocates inline handoff records from pre-repair development
  builds without rewriting authority, receipts or bundle recovery intents;
  see [state compatibility](../state-compatibility/2_design.md#9-handoff-settlement-attribution-and-older-lifecycle-readers).
- Their governed-operation rows allow `agent` or `operator` — an identification floor, not an
  operator gate ([ORB-12582]). Cross-attempt receipt inspection requires `operator`, resolved by
  `runtime::authorization::resolved_caller_capabilities`, not read off the session.
- SSH login establishes owner access; there is no destination callers file, forced-command
  requirement, key-bound proof or identity registry. Managed callers cannot gain operator
  capability by changing tool input or launching a privileged child.

## 5. Transport and authority routing

SSH login to the owner is the admission; session agent/operator capabilities and caller-side
managed-run restrictions still apply. Runtime/session invocation context fences a claim and its
run. For remote bind/settle, the session's caller-chosen machine label supplies that context
and selects the receipt namespace; the journal compares it with the admitted execution machine,
bound run and phase. An SSH initialize worker binding must name the same execution machine.
The label grants no capability and authenticates no machine: local account access and SSH login
are already owner access in this single-user model. The fence prevents mixed attempts among
cooperating executors, not impersonation by a caller able to start a server with another label,
including locally from a managed agent context.
Followers initiate federated MCP over SSH stdio, locating the owner through their host file
(`~/.orbit/hosts.toml`). SSH connection reuse is an optimization, not a delivery guarantee; every coordination
mutation has an idempotency or reconciliation contract before step recovery retries it.

| Data or operation | Authority and execution location |
|---|---|
| Tasks, dependencies, comments, history, coordination artifacts, claim state | Owner for reads and writes; no replica-local fallback |
| Ready ordering, lock admission, claim settlement, handoff acceptance | Owner transactions |
| Worktree, Git operations, agent execution, build/test, local run/step state and logs | Executing host |
| Review policy | The owner captures the before-PR or before-landing contract; a declared claimed-leaf gate runs on the executor at that timing, and typed review evidence or a not-required disposition is verified and retained by the owner |
| Completion authority, landing intent, merge verification, task completion | Owner |

**Worker invocation.** `WorkerInvocation` carries owner destination/workspace, task, claim,
execution location and immutable bound run. Runtime composition installs it; `ToolSessionContext`
JSON cannot set it. Core routes task/dependency reads and task/friction writes through
`OwnerCoordinator` over the federated SSH or in-process transport, with no fallback to a follower
store; owner identity and workspace are rechecked at dispatch. SSH initialization carries the
binding apart from tool arguments, and bound sessions and their proxies lose operator capability.

- Detached workers and provider subprocesses recover their invocation from the host
  recovery-authority database, keyed by kernel process identity (plus namespace-init identity in
  Linux PID namespaces), never from env labels or job inputs. A managed child without a binding
  refuses to start; unsupported platforms fail closed.
- Only task activity/automation writes cross the owner seam (run identity checked first); Git and
  worktree checks stay local. Generic updates cannot promote or complete a task. Source-file
  artifacts are materialized on the executor and routed path-free.
- Clean-tree verification reads only its named checkpoint, structured no-diff or
  already-landed report, and declared validation logs through the existing artifact
  read mechanism. Internal host reads use `orbit.task.artifact` action `get` under the active
  claim and bound task, sharing path ownership and the 1 MiB inline limit with the
  public tool. Missing or oversized required evidence is refused; bytes are never
  truncated or replaced by manifest metadata. Checkpoint digests, task/run/base
  identity, live tags and clean-tree checks still govern acceptance. Unrelated
  reports and media remain stored without entering the verification response.
  Named reads share lock-busy retries; an unknown transport outcome remains an
  error and grants no permission to hand off.
- Evidence, document and friction writes share one SQLite commit with the claim comparison and
  mutation receipt. Omitted `during_task` means the bound task; conflicting arguments refuse;
  canonical digests (excluding friction timestamps) deduplicate retries.
- Delivery coverage (`automation-coverage.json`) a claimed worker puts is witnessed by the owner
  in that same commit: `automation-evidence-authority.json` binds the bytes' digest to the task,
  claim, follower machine and bound run. Workers cannot write it. Settlement checks it against
  the retained claim and lifecycle rows, never the follower's run, a live claim or a receipt, so
  coverage stays verifiable after landing and receipt pruning
  ([operations](../automation-triggers/references/operations.md#evidence-submission)).

Payload host labels are diagnostic; session capability and attempt context are revalidated on
retries. An uncertain request stays pending until its receipt is reconciled and never licenses a
replacement. Receipt lookup preserves the original namespace and input across compatible upgrades
without granting execution authority; workers see their own namespace, owner operators all of
them. No inbound follower connection or fleet registry is required.

## 6. Execution provenance

Execution identity is required for claim fencing and handoff acceptance. The key is the stable
`machine_id` in an `ExecutionLocation { machine_id, machine_name }` (`machine_name` is display-only
and reads the legacy `host_id` spelling). Nothing is inferred from hostname, cwd, SSH target or
audit label, and absent historical identity reads as *unknown*, never as "the owner".

Registry composition supplies the configured `[machine] name` alongside the stable id for new
local runs. A follower also sends that name in the pull request's `run_context.machine_name`,
which the owner uses as a display-name fallback when the transport does not supply one.
The machine id still comes from the session. The claim captures both fields, and its leaf run
and task binding retain that location. Existing records keep their original provenance.
Dashboard execution labels prefer the name; their tooltip includes the name and full machine id.

| Record | Field | Set by | Notes |
|---|---|---|---|
| Job run | `executed_on` | the runtime that inserts the run | immutable; steps inherit; nullable |
| Task | `job_run_machine` beside `job_run_id` | the pipeline that links the run, via the owner | a pulled task's run lives in the follower's store; run ids are unique per machine, so run-keyed task lookups match both fields; the legacy `job_run_host` name is still read |
| Task history | `pulled_by` event | `orbit.task.pull` | request and claim identity |
| Task history | `candidate_resume` event | owner admission; an owner-local run's or a bound claimed leaf's `candidate_resume` step | a kept candidate the claim implements fresh instead, or the in-run outcome for the candidate kept from the last claim (including `fresh`/`candidate_missing` when the bound leaf cannot fetch the offered candidate): claim, machine, source candidate, typed reason |
| Task artifact | `origin` | the owner, at put time | from trusted invocation context; remote labels alone leave it unknown |

Until federated run inspection ([3_vision.md](./3_vision.md#1-open-questions)) exists, these
fields only say where to inspect a run manually.

## 7. Retirements and entry admission

Epic execution, failed-run triage and the ship sweep are retired; the remaining entry points
share one admission boundary.

### 7.1 Epic machinery

Retired by [ORB-12491] (decision "Epic is a tag, not a pipeline"): the epic pipeline job and its
activity, the `start_epic` step and its outputs, the epic exclusion in leaf admission, the
descendant-union footprint for `epic`-tagged roots, and the epic-specific worktree identity and
GC handling are gone. Decoding needed to reap historical worktrees is preserved.

Kept:

- **Parent/child relations**, for reading a backlog only; a child is an ordinary leaf.
- **The `epic` tag** as a size hint (one large task a top-tier crew takes whole). Admission
  ignores it except for one carve-out: a tagged root with no `context_files` of its own *while a
  descendant has some* is withheld, since nothing inherits the union it used to reserve. A tagged
  root with its own surface, or a tagged family with none anywhere, is an ordinary leaf.
- **`workspace_auto_pipeline`'s drain window, slot refill and detached leaves**
  (`crates/orbit-core/assets/jobs/workspace_auto_pipeline.yaml`).

**Migration.** There is no automated migration command or code readiness check. Operators
reconcile leftover epic executions, child executions, reservations, and uncertain landings
manually before treating a workspace as migrated (see the runbook checklist in
[`distributed-drain.md`](../../runbooks/RB-40-replica-cleanup.md#migration-recipe-leftover-epic-child-review-and-reservations)).

**Enforcement.** `orbit_types::task::inherited_only_epic_roots` is the one definition of the
withheld population: `backlog_snapshot` excludes such roots (`inherited_only_epic_root`, naming
descendants and repair), `list_backlog_tasks` applies it to explicit ship overrides, and
`prepare_reserve_with_index` in `crates/orbit-runtime/src/stored/locks/command.rs` refuses them before the
`EmptyTaskSurfacePolicy` compatibility `Admit`.

### 7.2 Failed-run triage

Decided in this design ([ORB-12488], decision "Blocked tasks wait for a reader, not a
classifier") and retired by [ORB-12492]: the owner cannot see a follower's failed run, and
automatic re-backlogging would hide host-specific failures. The triage job, its activities and its
recursion guard are gone, and the routine survives only as the provenance shape
`crates/orbit-core/assets/routines/retired/task_triage.yaml`, which lets `orbit workspace sync`
tell a seeded copy from an operator's (`RETIRED_ROUTINE_FILES` in
`crates/orbit-core/src/app/routine/seed.rs`). That name stays reserved.

A failed run parks its task in `blocked` with the failure and `job_run_machine` attached. Final
recovery (or, outside a pipeline, the blocked-task backstop) is the single decider for each block
([ORB-20629]). The seeded `blocked_task_triage` routine ([ORB-17744]), the `block_escalated`
trigger and the `blocked_task_triaged` producer are retired; the `escalation_triage_pipeline` now
reads pilot warning holds only.

- **Bounded mechanical steps first.** Before it escalates, final recovery may `resume_run` the
  failed run from its checkpoints, `rerun_ci` on the task's pull request, `requeue` it,
  `complete_no_diff` it, or link a friction record (`friction_reported`). Each runs at most once
  per head or run and is recorded in the task history (`final_recovery_resumed`,
  `final_recovery_ci_rerun`, `final_recovery_requeued`). Resume, CI rerun and requeue share the
  one `FinalRecoveryRequeueBound` (2 per 24 hours), and an unreadable count refuses. A refused
  step escalates, with the refusal in the comment. For a head with failed required checks,
  `rerun_ci` polls every 5 seconds for workflows still `in_progress` on that exact head,
  for at most 120 seconds before requesting any reruns. Completed failed workflows are
  rerun together once no workflow remains in progress. Expiry refuses with the last
  observed workflow names, run IDs and `in_progress` state; a head with neither a failed
  nor an in-progress workflow is refused immediately.
- **A deterministic recheck.** The backstop tick settles, with no agent, a blocked task whose pull
  request merged outside Orbit (it follows the merge to `done`), whose failing required check is
  green on the base again, or whose infrastructure block cleared. It also archives a blocked
  delivery-automation attempt superseded by a scheduled or minted retry, or by a settled coverage
  receipt. Each recheck appends a `blocked_task_rechecked` history entry naming the kind and why.
- **A decision card for what remains.** Final recovery `escalate`s with the diagnosis and the one
  human action, or `decide`s: a short summary, two or three options with consequences, and a
  recommendation. An option carries an optional field rewrite and an optional action (`requeue`,
  `re_pilot`, `change_crew`, `split`, `reject`, `archive`), and one with neither is refused. The
  request opens at the `block_triage` gate of the [human decision
  channel](../human-decision-channel/2_design.md).
- **One human answer applies it.** Answering records a comment naming the option and note,
  applies the rewrite, runs the action, moves the task out of `blocked` and closes the request in
  one operation. An answer attributed to an agent is refused.
- **Guards.** A requeue, resume or CI rerun is refused for a task tagged `security` or
  `security-review` or a run another machine executed; a CI rerun is also refused when the head
  moved, no required check failed, or the head's failure is recorded as inherited from the base
  (`pr_auto_fix_base_red`, `ci_base_suspect`).
- **Retired provenance.** A seeded `blocked_task_triage` routine file is removed by
  `orbit workspace sync` when unedited; one that still loads is skipped as retired. The earlier
  `blocked-task-triage` auto-task introduced by [ORB-17245] stays retired provenance (`RETIRED_AUTO_TASK_FILES` in
  `crates/orbit-core/src/app/auto_task/retired.rs`).

### 7.3 Ship sweep

Retired. The design first kept it as an admission entry point ([Ship sweep remains an
admission entry point](./4_decisions.md#ship-sweep-remains-an-admission-entry-point)); the
seeded `ship_sweep` routine, `workspace_ship_pipeline`, the registry-driven `orbit run
ship-sweep` CLI and its `workflow.auto_ship` opt-in have since been removed. Owner dispatch is an
`orbit run auto` drain or an explicit `orbit run ship`; follower dispatch is a pull drain. A
workspace that still holds the routine loads it as retired and never fires it, and a config that
still sets `workflow.auto_ship` loads with the ordinary unknown-key warning. Landing never depended on a
sweep.

[ORB-12500] put every entry point behind one decision, `unit::distributed::drain_entry_admission`,
taken before dispatch: `orbit run ship` (and the MCP and dashboard surfaces behind
`submit_ship_run`) and `orbit run auto`. Every entry point takes the shared decision before
dispatch. The decision carries the scheduled host shutdown and an optional refusal; after the
replica and named-task claim checks, it also records any active resource throttle. It checks:

- **Destination authority.** A replica serves no owner coordination from any entry point.
  Followers execute through pull.
- **The claim ledger.** A named task with a live claim is refused so it cannot be admitted a
  second time. `submit_ship_run` and explicit overrides in `list_backlog_tasks` consult the
  ledger. Automatic discovery need not, since a claimed task is `in-progress` or `review` (a
  status lock holder) and the journal refuses ordinary mutations of it.
- **Host resource throttle.** While host resource pressure is active, ship discovery without
  task IDs and replay without task IDs are refused with `resource_throttled`. An owner drain
  (`orbit run auto`) and an explicit task selection proceed past this entry check with a warning.
  The entry check does not decide what starts under a throttle; the owner drain's wave gate does.
  When CPU alone is held and reserved light slots remain, that gate still starts eligible
  CPU-light leaves, up to the remaining reserved slots (two live CPU-light leaves in all) and the
  ordinary drain capacity, and every other leaf waits. Memory, disk, or I/O pressure holds all
  leaves, CPU-light ones included, and a CPU hold with no reserved slot left starts nothing.
- **Scheduled host shutdown.** The decision carries the pending schedule. An entry inside the
  host shutdown hold window logs a warning when it reaches this check; shutdown itself does not
  refuse the entry. The drain's wave gate holds its own work while the shutdown is near.

### 7.4 Host shutdown hold

[ORB-12968] A host with a shutdown or reboot scheduled kills every run started before it, so
unattended admission holds new work while one is pending. The signal comes from a host-signal
probe on `Host` (`runtime::host_signal`). On Linux it reads logind's
`/run/systemd/shutdown/scheduled` (`USEC=`, `MODE=`), which is unprivileged and is the state behind
the `org.freedesktop.login1.Manager.ScheduledShutdown` D-Bus property. `shutdown -c` removes the
file, and `/run` is a tmpfs, so the hold lifts on its own either way. A `dry-*` mode
(`shutdown -k`), a missing file, an unreadable file, and a malformed file all mean "nothing
scheduled". Other platforms have no probe and never hold. Tests inject a fixed probe
(`with_host_signal_probe`; the sweep takes one explicitly), and orbit-core's unit-test build never
reads the real host. Admission holds only while the schedule is within
180 minutes (fixed since [ORB-22808]), including that instant. A later schedule is
still reported — readiness, doctor, and the pass record name the mode and time — and unattended
admission continues, so a reboot set for tomorrow does not idle the host all day. Work admitted
on the near side of the horizon can finish before the reboot. A schedule already in the past
holds. A horizon that cannot be added to now holds, rather than starting work into an unknown
reboot.

- **Scheduler tick.** Inside the horizon, `run_sweep` fires no routine (cron,
  delivery, or state) and mints no auto-task. Each routine row reads `skipped` with a
  `host_shutdown_scheduled: …` reason naming the mode and time, and every such tick logs
  `sweep.host_shutdown_hold`. Cursors do not advance, so each routine's `missed_run` policy decides
  what happens to the held slots once the hold lifts, as after any other downtime. Beyond the
  horizon the tick fires normally. The sweep reads the global setting itself; it does not go
  through `Run`.
- **Drain waves.** While holding, `classify_workspace_auto_tasks` sets `free_slots` to 0, reports
  `host_shutdown` and `host_shutdown_holding`, and admits no leaf. Beyond the horizon it admits
  and still reports `host_shutdown` with `host_shutdown_holding` false. It does not signal or
  cancel live children.
- **Pull drain.** A holding pass requests no claim and records `admission_refusal` beginning
  `host_shutdown_scheduled`, so `orbit run show` says `Requests held:` instead of an unexplained
  `queued=0`. A later schedule does not set that refusal. Settlement still runs either way. Host
  pressure keeps its own field and does not also set this refusal.
- **Entry admission.** While holding, `drain_entry_admission` admits the explicit operator
  commands (`orbit run ship`, `orbit run auto`) with a warning and `host_shutdown` on the
  decision. That is the documented override: an operator who ships one task during the window
  chooses to risk it. Beyond the horizon the decision still carries the raw `host_shutdown`. An
  explicit drain started during a hold still holds its own waves.
- **Surfaces.** `orbit run readiness` names the schedule either way. Inside the horizon every
  waiting backlog task has reason `host_shutdown_scheduled` and the text says admissions are held.
  Beyond it, admissions continue and the text names the 180-minute hold.
  `orbit doctor` warns only while the schedule holds; a further schedule is `ok` and names the time.

## 8. Required validation scenarios

Acceptance criteria, not reported as passing. [ORB-12617] completed the mixed
legacy/claimed admission and end-to-end fixture slice. The broader closing audit
[ORB-12501] was explicitly deferred by the owner on 2026-09-20 and is now archived;
this table retains its requirements without claiming the entire matrix was executed.

| Scenario | Required result |
|---|---|
| Concurrent pulls and ordinary task/reservation writes | One current claim per task; no overlapping admission; readiness revalidated transactionally |
| Pull commits, response lost | Same request returns the same claim; no second task consumed |
| Idle result replayed after new work arrives | Same request stays idle; a new poll may claim |
| Crash before/after local run creation or before binding response | Same claim reconciled; at most one leaf per claim; pending admission holds capacity |
| Invalid dependency or invalid lock surface | Diagnostic exclusion; other eligible tasks progress |
| Reservation expires during valid execution | No automatic revocation or duplicate admission; status lock remains |
| Old worker returns after recovery and reassignment | Cannot bind, mutate evidence, promote, settle, or release the new reservation |
| Failure/cancellation while owner disconnected | Settlement stays pending locally; later idempotent settlement or explicit recovery |
| Pull drain cancelled while its leaves are live | Graceful: unlaunched claims return to `backlog` with a comment; launched leaves finish and deliver, then the drain ends `cancelled`. `--force`: the drain's own launched leaves are released and stopped, their tasks return to `backlog`; another live drain's leaves are untouched; a leaf whose stop is unconfirmed keeps its claim and fails the cancel. No claim is left `running` without a responsible follower process ([ORB-13663], [ORB-13892]) |
| Forced release while the owner is unreachable | The release stays recorded; the clock sweep delivers it once the owner answers, with no drain running ([ORB-13892]) |
| Detached child or in-run step retry reads a task | Owner routing and claim context survive; no local fallback |
| Claimed implementer with no SSH route to the owner (agent sandbox) | Scoped owner calls cross the run broker; task updates stay denied, and the output summary reaches `claim_handoff` as the owner's `execution_summary` |
| Owner's own drain admission pass times out on a task or database lock | The pass is deferred, not failed: it admits nothing, releases any `enforce` gap-fit reservations it wrote for its wave (any it cannot release expire with their TTL), records `lock_busy` and the lock error (naming the holder) as the drain's last pass, and the next pass retries after the poll interval. Only durably recorded deferred passes increment the ten-pass threshold: ten consecutive recorded deferred passes fail the drain with that error, and a completed pass resets the count. If the store lock also holds out the diagnostic write, the worker warns and retries on the next pass within the existing drain window; the last durable diagnostic may be stale while writes are unavailable, and an unsaved pass does not increment the counter. Any other admission error fails the drain as before |
| Owner times out waiting on a task or database lock | The owner answers the retryable `lock_busy`, not `internal_error`; a bound worker retries an owner read twice (1 s, then 3 s) before failing, so an agent envelope's task load (final recovery's included) outlasts a burst; a step it still fails settles as `transient`, never as `candidate` or `base_conflict` ([ORB-15088]) |
| Claimed agent's owner call from inside the sandbox | Only the closed owner-tool list crosses the run's broker. Search, task listing, task show and artifact get read the claimed workspace ([ORB-19270]); federated search, a task outside that workspace, another task's `review-*` artifact (on the remote route), an artifact put or friction for another task, and unsupported relations are refused. A missing broker is `owner_route_unavailable`, settled with release evidence and an operator block |
| Claimed run creates files under an admitted `dir:` selector | Committed and handed off with no exact `file:` selector; eligible additions outside the original module footprint request owner-validated widening; ineligible paths are refused before any index change; `.orbit/tmp/` scratch is never delivered ([ORB-13756]) |
| Claimed retry of a task whose previous attempt failed | The delivery gate judges this attempt's implementer summary, not the stored `Outcome: failed`; a current failure is still refused before any Git mutation ([ORB-13755]) |
| Generic resume of an interrupted claimed leaf | Refused; recovery creates a fenced new claim/run, preserving branch evidence |
| Handoff commits, response lost | Exactly one handoff and review transition |
| Review-only handoff reaches the landing consumer | No merge without recorded authorization |
| PR head/base changes or conflicts | Stop with evidence; fresh validated repair required. A base conflict or stale base gets one automatic repair claim that re-hands off; a second blocks with both attempts' evidence ([ORB-14261]) |
| PR fails a required check classified as caused by the candidate | Claim revoked, candidate kept with the stop, task back to `backlog` for a repairing run; the third such stop since the last block blocks the task with every counted stop's evidence ([ORB-16890]) |
| Merge succeeds, owner crashes before completion | Reconcile pinned PR and merge evidence before done or retry |
| Recovery with an uncertain external merge | Reassignment waits for merge-intent reconciliation |
| No-diff/already-landed delivery | Typed evidence and completion authority still required |
| Two backlog tasks share only a Markdown file beside distinct code | Both join one local wave and are ready; an in-progress holder of the file excludes neither; each reservation holds only its code; the envelope still lists the file. Two docs-only tasks on one file still conflict, and `workflow.unlocked_context_paths = []` restores the conflict for the mixed pair |
| In-progress `no-diff-expected` task overlaps a backlog task | Backlog task stays eligible; no `context_lock_conflict` names the tagged task; ordinary overlaps still conflict ([ORB-14247]) |
| Critical or high-priority task waits on several locks that free one at a time | It reserves its surface: lower-ranked backlog work overlapping it waits as `surface_reserved` naming it, non-overlapping work admits, and it takes the wave once its locks free. At most two reserve per pass; nothing persists between passes ([ORB-14310]) |
| Backlog task with no `context_files` in a multi-slot local drain or discovery ship, with an enabled pilot and no waiver | Waits for this host's task pilot (`awaiting_footprint`), else runs only with no other leaf in flight (`awaiting_exclusive_slot`) and holds the tree while it runs; single-slot runs, explicit ship and owner pull admission keep admitting it on the next pass ([ORB-15191]) |
| Same task tagged `readiness-waived` or in a checkout with no enabled pilot | Admitted beside other editing work without file locks or a whole-tree reservation. When the pilot is off, the local drain records the waived gaps in task history ([ORB-25084]; the pilot-off waiver was proposed in [ORB-30077] and implemented in [ORB-30082]) |
| Authorized handoff with no drain running | One pending landing-start request survives restart and is dispatched once; review-only work has none |
| Explicit ship, owner drains, leftover `ship_sweep` routine | Ship and drains take common admission and none grants merge rights or bypasses slot accounting; a leftover routine loads as retired and never fires |
| Epic retirement with active old runs, including roots in review | Operator reconciles execution and reservations before migration following the runbook checklist |
| Missing file selector, then reservation expiry | Full declared footprint stays protected |
| Truly empty legacy task/epic context | Empty context holds no file lock; apply the multi-slot unknown-footprint rule above. An epic root with no own selectors while a descendant has some is withheld as `inherited_only_epic_root`; never infer the descendant union |
| `review.timing` `off`, `before_pr` or `before_landing`, after-landing auto-task on or off | With `off`, admit and hand off a typed not-required disposition without reviewed SHA or artifact; with either timing, admit only a PR-mode executor declaring `review_gate` and require typed review evidence for the captured timing: before-PR evidence before the PR opens, or before-landing evidence for the settled head after `pr_open`. After-landing does not affect admission |
| Owner-local task without origin | Local candidate handoff and authorized local landing; no PR or remote credentials |
| SSH session and managed worker invocation | Session capability gates operator actions; managed runs never propagate operator authority; payload labels cannot replace claim/run authority |
| Revocation during a live attempt | Revoked attempt cannot bind, mutate, settle or promote; its receipt reports the revoked phase |
| Probe and receipt lookup after binary upgrade | No admission side effects; original outcome found without rewriting input; incompatible protocol refuses; `not_found` licenses no replacement |
| Approve twice, or revoke before merge | Operator required; one immutable authorization/start request under concurrent retries; revoked or stale candidate cannot publish merge intent |
| Missing, failed, replaced or wrong-candidate validation artifact | Acceptance, approval and merge-intent publication rejected with no partial effects |
| Idle polling and receipt compaction | One idle request per pass; tombstones cannot re-admit; unsettled receipts kept; growth metrics visible |
| Host shutdown or reboot scheduled | Inside 180 minutes (the instant included): sweep fires and mints nothing, drain waves admit nothing, a pull drain records `admission_refusal` `host_shutdown_scheduled`, and readiness and doctor name mode and time. Beyond the horizon those admissions proceed and readiness still names the schedule. In-flight runs untouched; no schedule, or a non-systemd host, admits unchanged |
| Mixed legacy and claimed admission under one ceiling | One occupancy reading; wrapper → gate → queued claimed leaf is one slot; terminal leaf holds its slot until settlement; `max_active_runs` per definition |

## 9. Concerns & Honest Limitations

- **Receipt metadata grows** as permanent tombstones (§2).
- **Manual recovery limits availability.** A dead or unreachable follower can hold its task's
  footprint indefinitely; claim age and TTL are diagnostics, not failure detectors.
- **Revocation cannot stop remote compute or retract external writes.** An old attempt may push
  or open an orphan PR; fencing keeps it out of delivery, and GC does not delete remote branches
  or close PRs.
- **Eligibility is declared, not inferred.** Per-executor OS, crew and browser-kit filters
  support different hosts, but each executor must still meet its admitted task's sandbox and
  toolchain requirements. Auth probes alone cannot establish that a Mac and a Linux host are
  interchangeable.
- **Coordination requires the owner.** Task reads, evidence writes, settlement and handoff stall
  during partitions; large tasks hold their slots for as long as they run.
- **Undelivered settlements wait for the clock.** A leaf whose own delivery and short retries
  fail while no drain is running keeps its settlement recorded until the next clock-sweep tick
  delivers it ([ORB-13892]). On a follower without the OS clock installed, it waits for the next
  drain, cancel or `orbit run auto --stop` ([ORB-13663]). A graceful cancel waits on such a
  settlement for as long as the owner is unreachable; `--force` ends the drain without it.
- **A forced stop is only as good as the signal.** Force refuses a leaf it cannot signal and see
  gone, and holds the release of one whose stop was not confirmed. Such a leaf needs an operator
  on its host. Releasing it blind could let a second executor run the task beside the first.
- **One owner is an operator prerequisite** (§1): two stores can admit overlapping work, so the
  demoted host's drains and coordination routines must be quiesced before replica pull.
- **Throughput is not guaranteed to scale**: shared CI, provider limits, file conflicts, serial
  landing and per-host compiler caches.
- **Placement is first-fit; capacity is not tracked at slot granularity.** Admission takes the
  first eligible task in the owner's order for the requesting executor. Under
  `machine.auto_concurrency.mode = "enforce"`, the request also filters out task classes its host
  load forecast cannot support. The census puts work only that executor can run first, but it
  does not report remaining slots: a fungible task can wait while the only other executor that
  could run it is saturated. The former `workflow.admission_affinity = "priority"` escape hatch
  was removed with the key [ORB-22808]; the reach is fixed at the band.
- **Auto-task minting stays owner-only.** Claim-scoped friction writes route to the owner.

## Task References

- [ORB-12488] — authored this design folder.
- [ORB-12490] — replaced context pruning with `declared_context_files`.
- [ORB-12491] — retired epic machinery.
- [ORB-12492] — retired terminal failed-run triage (§7.2).
- [ORB-12495] — added the probe, receipt lookup and claim listing.
- [ORB-12500] — added published-PR observation and the shared entry-point admission decision.
- [ORB-12516] — added owner dashboard claim state and actions.
- [ORB-12528] — landed the task/reservation commit boundary.
- [ORB-12582] — moved the probe's capability floor into the governed-operation registry.
- [ORB-12616] — made the owner-local claimed leaf executable.
- [ORB-12617] — unified capacity accounting and added fault-injection acceptance fixtures.
- [ORB-13642] — added claimed-mode implementation and evidence-bearing failure settlement.
- [ORB-13663] — moved settlement ownership from the admitting drain to the admission record.
- [ORB-13755] — scoped the claimed delivery gate to the attempt being delivered.
- [ORB-13756] — let claimed runs deliver new files inside their frozen footprint.
- [ORB-13992] — narrowed review admission to the captured `review.before_pr`; after-landing review never refuses a pull.
- [ORB-13894] — attributed handoff landings to their owner tasks in `deliveries_landed` batches.
- [ORB-14247] — stopped `no-diff-expected` tasks holding context locks.
- [ORB-14257] — typed claimed-leaf failure classes; only candidate and task-input failures block, others release within a per-task budget; host failures suppress the host for the window; a claimed PR leaf continues a kept candidate it can fetch.
- [ORB-14338] — carried an unpublished claimed candidate to a durable ref on `origin` so any host resumes it, gave claimed-local leaves candidate continuation, and recorded a typed reason in task history when a kept candidate is set aside.
- [ORB-14261] — added one automatic repair of a handoff whose landing stopped on its base.
- [ORB-14603] — made an owner-local run after a failed claim continue the kept candidate, and stopped resolving a follower's run id in the owner's own run store.
- [ORB-14905] — carried a candidate an owner-local red-base, validation-environment or provider-failure hold kept to a durable ref on `origin`, and offered it to the task's next claim on any host.
- [ORB-14439] — kept each claimed leaf's failure or release settlement on the owner's claim state and listed settled claims through `orbit run settlements`.
- [ORB-14695] — released a claimed leaf whose provider account hit its usage limit as an unbudgeted `provider` failure that excludes every crew of that provider for the window.
- [ORB-15088] — answered an owner's lock-wait timeout as the retryable `lock_busy`, retried a bound worker's owner reads on it, and settled a step it still fails as `transient`.
- [ORB-14697] — excluded crews whose provider the follower reads at or near its usage limit from each pass's crew window (`provider_limit`, lifting at `until` in the same drain), replacing the window-long exclusion a limit release added.
- [ORB-15191] — made a multi-slot local drain or discovery ship wait for the task pilot to prepare empty-context backlog work (`awaiting_footprint`), then run it only alone (`awaiting_exclusive_slot`), after three such tasks edited one stylesheet concurrently.
- [ORB-15285] — kept a review-filed task's evidence selectors through task-pilot assessments that propose only modification targets.
- [ORB-15705] — pruned settled claims' mutation receipts 7 days after their last mutation, keeping claim and lifecycle rows as the namespace that refuses a late replay.
- [ORB-15956] — classified a landing's failed pull request check as inherited, transient or candidate, each with a one-time recovery, and let a red base recorded green release without a hold.
- [ORB-16322] — handed an inherited check that still fails after the one branch update, on a base tip where the same job passes, to that same one automatic repair.
- [ORB-16890] — returned a task whose spent repair's candidate still fails a required check at landing to the backlog with that candidate and stop, within a two-requeue budget, instead of leaving it in `review`.
- [ORB-17245] — shipped the `blocked-task-triage` auto-task: one disposition per escalated block episode, requeues within the shared final-recovery bound (§7.2).
- [ORB-17744] — replaced that auto-task with the `blocked_task_triage` routine: a `block_escalated` event trigger on the hard-tier escalation triage pipeline (§7.2).
- [ORB-20629] — retired that routine: final recovery became the single decider for blocked tasks, with bounded mechanical steps, a deterministic recheck and a decision card (§7.2).
- [ORB-14938] — added owner-relative OS affinity and the expiring-batch boost to pull admission order (§2).
- [ORB-17304] — ordered pull and owner-local admission against the live executor census (§2, §9).
- [ORB-17292] — reported each claimed leaf's crew and model with its settlement and kept them on the owner's settlement record, handoffs included, for the agent scorecards.
- [ORB-19270] — widened a claimed worker's task show and artifact get to the claimed workspace.
- [ORB-10313] — refused unsuccessful execution outcomes before delivery mutates Git.
- [ORB-12501] — owned the closing fault-matrix audit, explicitly deferred by the owner and now archived.
- [ORB-12968] — held unattended admission when host shutdown or reboot is imminent.
- [ORB-13625] — enabled follower pull, routed owner coordination and the mutating runtime entry points.
- [ORB-13637] — added owner-policy completion authority for accepted handoffs.
- [ORB-13639] — closed local settlements when the owner had already ended their claims.
- [ORB-13892] — added graceful pull cancellation, forced stops and eventual settlement delivery.
- [ORB-13893] — removed the fixed leaf concurrency cap so pull drains can be retuned.
- [ORB-13941] — filtered pull admission by runnable executor crews and provider availability.
- [ORB-13987] — resolved required-validation toolchain environments on the executing host.
- [ORB-14005] — routed tasks by validated executor OS requirements.
- [ORB-14149] — classified model-capacity failures without retrying the same unavailable model.
- [ORB-14174] — implemented per-window crew restrictions and single-pass pull admission.
- [ORB-14258] — distinguished red-base and transient validation failures from candidate failures.
- [ORB-14260] — routed sandboxed claimed-owner calls through the parent broker.
- [ORB-14262] — excluded provider crews after authentication failure and skipped futile recovery.
- [ORB-14274] — made operator cancellation release a task to backlog unless blocking was requested.
- [ORB-14310] — reserved contended surfaces against starvation by lower-ranked work.
- [ORB-14849] — added before-landing review against the published PR head.
- [ORB-15074] — allowed verified no-diff handoffs after the base branch advances.
- [ORB-15192] — made before-landing review selectable by executor machine.
- [ORB-15573] — settled provider refusals as provider holds rather than candidate failures.
- [ORB-15639] — made the pull failure breaker half-open after cooldown and excluded evidence holds from failures.
- [ORB-15677] — required explicit hosted success for owner-owed before-landing evidence.
- [ORB-15764] — exempted no-diff-expected claimed deliveries from required validation, matching owner delivery.
- [ORB-15774] — filtered pull admission by the executor host forecast’s admissible work profiles.
- [ORB-15791] — bounded model-capacity crew exclusions with a retry backoff.
- [ORB-16339] — waited for required checks a fresh PR head had not reported yet.
- [ORB-16379] — scoped provider-login outage holds to the host whose credentials failed.
- [ORB-16608] — admitted unprofiled auto-task templates through their fitting base classes.
- [ORB-17303] — added the owner fallback for landing repairs whose original executor stopped pulling.
- [ORB-19393] — implemented inherited-check waits and externally merged handoff reconciliation.
- [ORB-15332] — removed the unused admission compaction helper without changing runtime behavior.
- [ORB-17641] — removed the unused admission receipt accounting API.
- [ORB-19424] — connected admission receipt compaction and separate logical storage accounting to `orbit doctor admission-receipts [--compact]`.
- [ORB-21458] — kept the owner waiting for reported-but-running required checks within `max_wait_seconds` instead of stopping the handoff.
- [ORB-21840] — counted review-decision holds separately from failure accounting (`accounting.outcome: review_decision_hold`).
- [ORB-22350] — bounded re-polling while a BLOCKED provider state catches up with passing checks.
- [ORB-22808] — retired the configurable admission-affinity reach; admission uses the band.
- [ORB-22892] — held deterministic leaf load failures for the local drain window.
- [ORB-23825] — reported follower implementation effort with claim settlements.
- [ORB-23894] — applied protecting claim footprints before admitting overlapping local work.
- [ORB-24115] — backfilled effort for settled claimed attempts.
- [ORB-24150] — carried the follower model with late effort reports.
- [ORB-24206] — carried the follower crew with late effort reports.
- [ORB-25084] — let an operator waive backlog readiness gaps without waiving declared locks.
- [ORB-30077] — proposed admitting unprepared backlog work with a warning when no task pilot is enabled.
- [ORB-30082] — implemented the pilot-off waiver: admission without file locks, task warnings and drain history.
- [ORB-21238] — made no-pilot an operator skip of ordinary pilot admission holds.
- [ORB-21767] — kept current host-operational holds when no-pilot is added.
- [ORB-45196] — held tasks whose worktree setup refused its own input before admission.
- [ORB-40378] — reported running claimed leaves stalled on their memory limit for owner attention.
- [ORB-42153] — repaired the interrupted-commit check and never-launched claim settlement retry.
- [ORB-43641] — qualified owner landing retries when a persisted reservation has expired.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

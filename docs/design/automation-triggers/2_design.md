---
title: Automation Triggers — Design
owner: codex
created_date: 2026-09-05
updated_date: 2026-12-31
last_validated: 2026-12-29
status: Draft
feature: automation-triggers
doc_role: design
type: design
summary: Proposed trigger contract for immutable delivery batches, separate coverage checkpoints, preparation freshness, and correlated failure triage.
tags: [automation-triggers, scheduling, coverage, pilot, triage]
paths: ["crates/orbit-core/src/app/routine/**", "crates/orbit-core/src/app/auto_task/**", "crates/orbit-store/src/contract/**", "crates/orbit-types/src/workflow/**", "crates/orbit-core/src/adapter/engine_host/actions/**"]
related_features: [routines, auto-tasks, review-gate, activity-job]
related_artifacts: [ORB-11315, ORB-11314, ORB-11316]
---

# Automation Triggers — Design

**Delivery triggers are implemented in [ORB-11330]; bounded state consumers in [ORB-11331].**
The supported configuration, evidence contract and operational limits are in
[Operations](references/operations.md). The broader design intent, specified in [ORB-11315], is retained in later sections;
the schema-v2 YAML in section 8 is illustrative and is not accepted configuration.
Historical ADRs are not inputs to this design.

## 1. Current implementation and gaps

- `orbit-automation` owns the extracted routine and auto-task scheduling rules,
  plus delivery and state-member evaluation and their deterministic coverage validators. Core
  supplies source facts, executor authority, ordinary task creation and job submission.
- Existing cron/interval YAML, cursor semantics, manual mint and host placement
  remain compatible. Legacy cursor I/O is owned by Store. Legacy time-triggered
  defaults remain unchanged; the delivery QA/review defaults are separately disabled.
- Store persists consumer checkpoints, immutable batches/receipts and direct
  delivery intents in the existing host SQLite database. The existing task
  allocation authority and job store persist action-key admission. No new database
  or clock loop is introduced.
- PR membership is provider-verified; Git first-parent ranges order obligations.
  Authorized direct intents become deliveries only after verified branch landing.
  Pending evidence survives partial pages. Task status, markers, epic closures
  and no-diff completion cannot manufacture a delivery.
- The existing artifact tool records trusted executor origin in a Store-authored
  artifact. The owner checks assignment, exact frozen input/revisions, completeness
  and provenance before accepting an immutable receipt. Job-only consumers use
  persisted step results. QA and review remain independent.
- State-member pilot freshness and the original causal triage used the same Store
  checkpoint path [ORB-11331]; failed-run triage is now retired (§7). Pilot batching
  shipped in [ORB-12746], with mixed-crew partitioning in [ORB-16839]. Broader
  cross-consumer coordination,
  policy-driven waiver/migration workflows and usage accounting below remain
  separately owned proposals. The implemented before-PR review gate excludes
  only deliveries whose certificate, task meaning, repository, reviewed trees,
  and landing evidence pass validation [ORB-11333];
  missing usage is unknown.

## 2. Shared contract and ownership

A definition has one typed trigger and one action. Supported candidate variants:

| Trigger | Due work | Completion obligation |
| --- | --- | --- |
| `cron` / `interval` | One UTC slot identity; missed slots collapse or skip according to explicit policy. | Accepted action outcome; legacy definitions keep legacy semantics. |
| `deliveries_landed` | Oldest uncovered verified deliveries reach `threshold`, or nonempty pending work reaches `max_wait_minutes`. | Validated coverage of the captured delivery/range obligations. |
| `condition` | Due on a subject edge (true for `for_minutes`, held until `rearm`), owner only, under a durable fire identity. | Durable condition state per consumer; `orbit automation explain` shows arm state, holds, stalls and fires. |
| `preparation_eligible` | Eligible proposed/backlog task has no applied assessment, or its description/criteria changed. | Per-task accepted assessment, including an unready verdict. |
| `execution_failed` | Still parses and observes qualifying blocked incidents. Its removed stock target is retired only when the workspace catalog does not resolve it; a valid workspace job override can run. | The configured job's accepted outcome. |
| `finding_unverified` | Still parses and observes no members. The loader does not retire this trigger; its removed stock target is retired only when absent from the workspace catalog. | None. |
| `pilot_warnings_held` | Retired [ORB-22844] ([§6.1](#61-pilot-warning-holds-pilot_warnings_held)): still parses, and the loader skips a routine that uses it. | None. |
| `block_escalated` | Retired ([§6.2](#62-retired-escalated-blocks-block_escalated)): still parses on a persisted definition, but the loader skips a routine that uses it. | None. |

The last five are the state-transition/eligibility vocabulary; only
`preparation_eligible` (with `resident_due`, [resident orchestrator](../resident-orchestrator/2_design.md))
still schedules work. They are not
arbitrary `on status = ...` subscriptions: a human block or routine metadata
change must not invoke a model. Evaluation returns a stable reason code, such as
`not_due`, `threshold_reached`, `debouncing` or `fresh_unready`, with source
evidence. It cannot promote, complete, or diagnose tasks itself.

The internal `orbit-automation` crate owns shared evaluation, discovery and
scheduling policy [ORB-11330]. Core composes explicit source descriptions,
authoritative evidence and narrow task/job lifecycle adapters. Routines retain
job submission; auto-tasks retain the single template-to-task creation boundary.
Their existing sweep entrypoints invoke Automation for their own consumers;
neither additionally dispatches the other's consumers. No second ticking loop.
Store contracts/drivers own cursor I/O, atomic claims and durable checkpoints;
workflow types own serializable contracts; Engine retains execution. Cmd retains
registry/host composition and clock installation. The enforced direction is
Core -> Automation -> Store/Common/Types, with no reverse Core/Engine edge.
The extraction preserves legacy time-trigger semantics; delivery-trigger and
coverage rules now have one implementation; the broader non-delivery contracts below remain proposals.

Consumer identity is `(authority machine, workspace ID, definition kind, name)`.
An immutable definition epoch binds trigger semantics, target/template, and
coverage contract. QA and review have separate consumers and coverage, even when
their delivery inputs overlap. V1 state consumers have one authoritative host;
reject ambiguous multi-host placement rather than imply distributed exactly-once.
Existing multi-pin time routines continue their independent per-host behavior.

Each pass captures `now`, effective definition revision, source head and scan
ceiling. The delivery trigger ships these limits: 200 first-parent commits per
pass, 10 provider lookups, 50 batch members, one active batch per consumer, and a
30-second source deadline. A batch is also capped at 1 MiB, and the pending commit
set at 5,000 IDs;
oversized indivisible deliveries defer with an explicit reason until an operator
selects a supported larger-work path. Limits never silently shorten coverage.
Persist continuations and rotate consumers/sources for
fairness. Existing lower job/provider caps still win. Cap pending materialization
at 1,000 items/consumer; on saturation, stop advancing the source continuation,
retain the durable source range and report backpressure. Do not silently truncate
or repeatedly list all tasks and merely cap the resulting output.

Use repository-owned pagination over stable IDs and bounded reconciliation laps
for existing task/run state. Persist each lap's upper ID and continuation; new
IDs enter the next lap, and updates to already-scanned IDs are caught next lap.
Capture each entity revision under its store boundary. Thus eligibility may lag
one lap but a mutable timestamp cannot skip it permanently. Failure episodes
come from retained run/history records, not only today's task status. An action
rechecks current eligibility before any write. Optional dirty-ID hints accelerate
this path; their loss must not affect correctness.

## 3. Delivery identity and captured coverage

A delivery is a verified landing into the configured repository and branch, with
nonempty resulting content change. For PR delivery the canonical key is
`(repository identity, target ref, provider PR identity)`; store merge/base/head
commits, trees, landed time, evidence source and all included task IDs as evidence.
Provider identity must include the repository, not only a numeric PR number.
For an authorized direct landing, the delivery owner records a stable receipt
with before/after revisions and member commits/tasks. Its key is
`direct:<repository>:<branch>:<handoff or run ID>`.
Do not synthesize direct deliveries from every task-marked commit.

| Case | Threshold treatment |
| --- | --- |
| One PR closes five tasks / epic parent and children | One delivery; all task IDs are provenance. An epic closing alone contributes zero. |
| Epic children land through three separate PRs | Three deliveries; no additional count for the parent. |
| Squash, rebase, merge commits, wrapper retries | Resolve to the same PR/receipt key; member commit count does not multiply it. |
| PR open, branch pushed, task set done, no evidence | Zero verified deliveries; retain unresolved evidence and explain why. |
| Side-effect-only/no-diff completion, completed QA/review | Zero code deliveries. A real code change carrying a no-diff tag still needs actual evidence and is counted. |
| Revert or repair lands through a distinct PR/receipt | A new delivery, even if it restores old content. |
| External/manual PR lands outside Orbit | Count once when verified on the configured branch. Missing task IDs do not disqualify code. |

The normal source is a bounded walk from the recorded integration head to a
newly pinned head, supplemented by delivery owner/provider evidence. First-parent
ordering supplies stable coverage ranges, not delivery grouping: a rebased PR
can span several first-parent commits. Record all commits in `(from, through]`,
including unattributed changes and covered neighbors needed for context. Pending
provider lookups have stable identities and remain revisitable after the main
scan moves. Provider failure is `evidence_unavailable`, never a zero-change
success. If a provider cannot prove a rebase span, leave grouping unresolved.

Only verified, consumer-eligible, uncovered delivery keys count toward its
threshold. Coverage range can be broader than that count: all unexamined changes
between the prior accepted boundary and the captured upper revision are disclosed
as obligations, including unattributed commits. Late evidence for content at or
before the explicit baseline retains its baseline exclusion. Later content already
validly examined attaches to that coverage and does not trigger a redundant
batch; otherwise it enters pending work. Force-push/non-ancestral history pauses
range advancement with `history_diverged`. The supported replay is an explicit,
audited recovery: it captures the configured head and consumer generation,
walks at most 1,000 first-parent commits, and maps each orphan uniquely by its
exact parent-relative binary patch plus `.orbit` tree. The fetch that resolved
the head keeps the shared source deadline; the proof runs on a fresh one and
batches those git reads, so an admitted range is not failed by the fetch's
leftover time. The provider observation after proof uses its own source pass,
including its provider lookups, so neither fetch spends the signature proof's
budget. A deadline or command budget while signing canonical commits is
returned as that deferral. A canonical commit that simply has no signature is
still skipped. Replay observes and applies the entire admitted range in one
page, up to the same 1,000-commit bound; ordinary observation keeps its
200-commit pages. A range over the replay bound is refused as
`history_traversal_limit` before proof or provider observation. It then obtains ordinary
provider associations for inserted commits and reconciles debt by delivery key.
Missing objects, ambiguous content, unreachable covered/frozen boundaries,
provider gaps, contract drift, or a changed head/generation fail closed. Never
silently replace the baseline with current HEAD.

An unresolved orphan with no delivery or provider association is itself unpaid
debt. When the exact mapping proof uniquely identifies its canonical replacement,
replay moves the same unresolved reason to that replacement without inventing a
provider identity. This exception applies only to the mapped pre-existing debt;
every inserted canonical commit still requires ordinary provider proof.

When the checkout has an `origin` remote, each observation pass fetches only
the configured branch (`git fetch --no-tags --no-recurse-submodules`,
non-interactive, refspec `+refs/heads/<branch>:refs/remotes/origin/<branch>`,
within the source command deadline) and pins the head from that remote-tracking
ref. The fetch does not touch the worktree, index, or local branch, so a pull
request merged on the remote is observed even when nobody has fast-forwarded
the checkout. A failed fetch defers as `source_fetch_failed` and does not fall
back to `refs/heads/<branch>`. That reason retries rather than stalling the
consumer; `orbit doctor` reports when the observed cursor has diverged from the
remote-tracking head, or trails it for longer than `max_wait_minutes`. A
repository with no remote still
resolves `refs/heads/<branch>`. The ancestry check runs against the same head
the pass just resolved, so a force-push still defers as `history_diverged`.

Batch input contains batch/consumer/epoch IDs, ordered delivery IDs and evidence
digests, exact `from_exclusive`/`through_inclusive` revisions and trees, full
commit membership, required examination class, exclusion certificates, effective
policy/grant reference, and bounded resource settings. It is captured before
mint/submission. Workers inspect that pinned revision, not whatever HEAD is when
they start. Retain source objects and manifests until obligations settle and the
audit retention window ends; missing objects make coverage unverifiable.

The [review gate's coverage contract](../review-gate/2_design.md#7-delivery-coverage)
from [ORB-11333] determines whether before-PR coverage maps to actual landing
content. Trigger code consumes that validated result; it does not infer review
from a tag, patch ID, timestamp, or task status. Exclude proven patch coverage
from redundant review counts, retain neighboring context, and keep QA independent.
For six deliveries with four valid review exclusions, review threshold three sees
two; the next uncovered delivery makes it due. QA can count all seven.
[ORB-11333] implements this: certificates are produced by the before-PR gate
and consumed as `excluded` state and batch `exclusions`; see
[Operations](./references/operations.md#before-pr-coverage-exclusions-orb-11333).

## 4. Observation, dispatch, and successful coverage

Keyed task mint retries return the existing task without appending creation
crew provenance. They preserve
the task's current crew and revision, including operator changes after minting.
A durable key reservation whose bundle has not yet been published still counts
as a new creation when recovery publishes it; replay is determined under the
bundle lock.

Three separate checkpoints are essential:

- **Observed (`O`)**: source continuation plus evidence durably classified or
  retained as pending/unresolved. Advancing `O` never means successful work.
- **Dispatched (`D`)**: immutable batch has an acknowledged job run or minted task
  identity. This measures action creation, not the executor's success.
- **Covered (`C`)**: the highest contiguous boundary that is no longer a
  scheduling obligation — accepted examination receipts, or a proven
  before-PR-excluded prefix that advanced without a consumer receipt. Never
  jump over a coverage hole. Excluded-only progress is not an examination
  receipt and does not count toward a review threshold.

Use member sets, not one timestamp, for pilot tasks and incidents. For deliveries,
range boundaries are Git revisions while observation continuations are source
positions; do not compare them numerically. `D` is a batch record, not a universal
high-water mark. Baseline-excluded history is recorded as such, never labelled
successfully covered.

Observations accumulate while overlap, `skip_if_open`, capacity, missing grants,
or debounce prevent dispatch. Pending membership is never appended to an active
batch. At threshold freeze the oldest pending range, bounded by `max_items`;
the threshold must be positive and at most `max_items`. Later arrivals belong to
the next batch. A nonzero maximum wait optionally flushes a subthreshold batch;
it starts at the oldest pending observation and never creates empty work.

For an auto-task, acknowledgement attaches the batch to the minted task. It may
wait indefinitely for normal approval/admission; do not recreate it merely because
it has not run. `skip_if_open` still includes manually minted open instances of
the same definition. Manual mint stays unconditional and cursor-neutral and
gets no automatic batch claim; it cannot consume scheduled coverage implicitly.

Successful process exit, task `done`, summary prose, or an empty findings list is
not a coverage receipt. Core validates the expected batch identity, exact input
digest/revisions, required work evidence and writer authority before accepting
coverage. Review with verified findings can count as examined while finding tasks
remain open; QA counts exercised obligations, not a promise that defects are fixed.
Unavailable validation is incomplete, with skipped obligations exposed. For v1
code batches accept all required range obligations together; partial progress is
saved as evidence but retries retain the full range. Pilot and triage can accept
independent per-member results, retrying only unresolved members.

Delivery retries are opt-in (default zero), with five-minute backoff and a frozen
24-hour automatic-retry deadline. The captured attempt budget survives restarts;
routine retry limits can reduce it. Ordinary job admission still applies its
existing capacity and grant limits. Broader configurable aggregate deadlines
remain future work.

Failure retains the batch and coverage gap. Retry the same immutable input after
applicable execution recovery settles, within one durable batch budget. An open
blocked task is the same action, not permission to mint a replacement. If a closed
failed action needs replacement, record a new attempt under the same batch only
after its predecessor is known stopped and policy authorizes retry. Exhaustion
leaves `needs_attention`, not covered. A withdrawn/rejected task suppresses further
automatic attempts; an operator must choose retry, replacement, or a reasoned
waiver. Waivers settle scheduling debt separately from successful coverage and
remain visible gaps in coverage telemetry.

## 5. Crash safety, concurrency, and minimal state

Proposed durable records, host-local and store-owned:

| Record | Minimum fields |
| --- | --- |
| Consumer cursor | Identity, epoch/config digest, baseline, source continuations, accepted range boundary, revision, debounce/next retry timestamps. |
| Work membership | Source key/revision, pending/claimed/covered/waived state, evidence reference, first-seen time, exclusion/rejection reason. |
| Batch/attempt | Immutable input digest/manifest, member keys, action key, task/run linkage, attempt counter, consumer generation, outcome and retry budget. |
| Accepted receipt | Batch/member identity, input/contract digest, accepted evidence, accepting actor/time; per-task fingerprint or incident disposition where applicable. |

Extend the existing host SQLite scheduler store with namespaced records rather
than another database or user-edited state file. Task/run bundles retain action
input/results and a stable creation key; scheduler records hold coordination and
references. Forward-only store migrations and a recoverable cross-store protocol
are required: task bundles and scheduler SQLite are not one current transaction.

The Automation boundary claims pending members through Store and writes batch intent with compare-and-swap
plus unique keys. It releases database locks before external I/O. Routine job submission
and common task creation now use durable action keys: the job store maps a key and input to one run
identity, while the task registry reserves a key, input digest and task ID before bundle I/O.
Replaying the same input returns the existing identity; changing input under the same key is
refused. This makes action admission idempotent, but does not make arbitrary worker side effects
exactly once. The scheduler SQLite state and task bundles remain separate commit domains.

SQLite consumer writes match the generation and decoded prior snapshot inside
the write transaction, then use the raw stored JSON as the compare-and-swap
fence. Commit, waiver, recovery, stall and reset therefore accept legacy rows
with omitted defaulted fields or different JSON formatting without accepting
a stale generation or a changed prior snapshot.

Creation must reserve and persist key-to-ID mapping before launch, or recover
that mapping from an atomically written canonical bundle. Store operations must
define the recovery order for a crash at every file/SQLite boundary. Merely
searching recent task titles after a crash is not idempotency. Poll outcomes by
the returned identity; receipt acceptance and membership/C advancement share a
store transaction and can replay safely.

| Failure window | Required behavior |
| --- | --- |
| Before observation commit | Replay source page; source-key uniqueness removes duplicates. |
| Intent saved, action not created | Recover/resubmit the same action key. |
| Action created, acknowledgement lost | Resolve key to original task/run; never mint or launch a second one. |
| Outcome persisted, coverage not accepted | Revalidate and accept the same receipt once. |
| Evaluator dies or two evaluators race | Store consumer generation fences stale writers; uniqueness and action-key admission fence side effects. The sweep lock is an optimization, not the only guarantee. |
| Lease expires / worker liveness unknown | Reconcile identity and owner. A lease timeout alone cannot authorize duplicate execution. Keep ambiguous work held for investigation. |
| Pause, disable, or authorization expiry | Stop new admissions, preserve pending/input, reconcile admitted outcomes. Ordinary expiry does not cancel admitted work; explicit cancellation remains separate. |

A generation token must be checked at action creation as well as receipt writes;
otherwise an old evaluator can submit after losing its lease. Existing routine
timeout reclamation cannot be copied into this protocol as proof of worker death.
This contract promises idempotent action admission and receipt application, not
exactly-once arbitrary worker side effects. Finding creation still requires its
own existing symptom/evidence dedupe. Retention must preserve action-key tombstones
long enough to reject replay; missing state is a diagnostic, not a fresh baseline.

## 6. Pilot eligibility and freshness

Observe proposed/backlog tasks authorized for preparation. No-diff tasks retain
the current exclusion unless an explicitly supported preparation contract needs
them. Missing selectors are one reason for a first assessment. Edits to the
description or acceptance criteria queue a fresh automatic pilot, and so do
shipped pilot feasibility rules, except for a backlog task that keeps a
publication. A kept publication is a pipeline branch and pull request that a
requeue preserved on this machine and that the task's next run would still
adopt, as `has_kept_publication` decides: a final-recovery publication, or a
requeued failure-handoff `[BLOCKED]` pull request. For such a task, automatic
pilots skip feasibility-only re-pilots, and stale feasibility rules alone neither
hold its dispatch nor queue a pilot, so its selectors and crew stay as adopted.
The exemption does not reach a proposed task or a task with an unresolved failed
pilot. It is wider than `published_resume`, not the same test:
`published_resume` still accepts only final-recovery publications, so a
failure-handoff pull request kept for this exemption gets no lock bypass or
follower pull hold from it. A discarded candidate, or a task change adoption
refuses, ends the exemption, while an unreadable publication record keeps the
dispatch hold and withholds the automatic pilot. A description or criteria edit
still queues a pilot. An
ordinary selector edit also queues one when the latest receipt holds a warning
or admission hold; a clean receipt remains settled.
Zero-input preparation uses the same held-selector rule. An `--approve-proposed`
drain also repilots when other certified material drifted. Automatic work
requires that no live execution claim or unresolved failed pilot holds the task.
Tasks in progress, review, terminal, withdrawn, or
human-blocked are not automatic pilot candidates. Preparing proposed work does
not approve it.

A material fingerprint (`material_v2`) covers the pilot contract version, the
shipped pilot feasibility rules, the eligibility verdict and the task inputs
the consumer's resolved freshness names
[ORB-13638]. By default those are normalized title, description, acceptance
criteria, plan and selectors: what an assessment is about. Tags, crew and its
resolved model/provider, required tools, type, complexity, relations, dependency
evidence and repository instructions are opt-in fields, and the pinned
integration revision is recorded as evidence but is material only under
`source_sensitivity: context_files` (a commit touched a selector path) or `any`
(every head move). The retired pre-2026-09-27 contract hashed all of them and
treated any head move as stale, so every merge re-piloted every assessed task.
An assessment accepted under that contract is piloted again; it is not compared
against the old hash. Resolve dependency
evidence, not raw done statuses, when it is opted in. Priority-only edits
reorder candidates; comments, summaries, timestamps, run linkage and
instrumentation never invalidate. Proposed/backlog share an eligibility class
so authorized promotion alone does not cause a pilot loop.

The seeded `task_pilot` routine defaults to a two-minute quiet period, a
ten-minute maximum wait, 50 candidates per evaluation (`max_items`) and five
tasks per run (`batch_size`), preserving partitions of at most five. Coalesce repeated
changes to a pending task into its newest fingerprint. One in-flight assessment
per task/fingerprint; changes during execution remain pending and do not mutate
the captured snapshot. Any active pilot run also holds its tasks across
consumers: prepare reserves its selection inside the workspace's commit
boundary, checking every live holder and writing its own reservation in one
critical section, and its successful preparation checkpoint holds the same
tasks afterwards. Observation and admission withhold them as
`already_preparing: <run id>` until that run becomes terminal. This prevents a
routine, a drain or the CI sweep from duplicating another pilot that started
seconds earlier, even when the task's material changes while held. The
task-pilot routine alone also withholds preparation, as `provider_hold: ...`,
while a host provider failure hold covers every crew its pilots could draw,
until the backoff ends or a success on this host that started after the
failure clears it; drains, the CI sweep and explicit selections are not
withheld this way. An auth probe clears unavailability. A pool that still has
another crew is admitted, and the draw uses the crews the hold leaves. Explicit
pilot selections report held tasks as `already_preparing` exclusions with
`prepared_by_run_ids`, settle each as superseded `piloted_elsewhere` naming its
holder, and prepare the free tasks; an all-held selection succeeds without
agent work. A claimed member whose material changed between its claim and
prepare is set aside as superseded on its own and claimed afresh, while its
batch siblings are piloted.
An operator may combine `repilot: true` with an `orbit.task.update` while a
pilot run holds the task only when its description or acceptance criteria
changed. The update saves the requested fields without submitting a duplicate
run; freshness discovery selects the stale task after the current pilot
finishes. A `context_files`-only, no-op or metadata-only update keeps the
`PilotRunning` refusal. Selector edits do not reopen a clean assessment, so
they cannot use this deferral; a direct `orbit.task.repilot` request likewise
remains unavailable while the run holds the task.
At pilot apply, a companion status-neutral fingerprint
allows one fresh read and retry when only the task's status or a dependency's
status changed. A dependency-only status change may then apply; a task that
entered in-progress remains unwritable and is reported as `status_changed`.
Any other material change, or a second mismatch on that retry, still refuses
the assessment. That `material_changed` refusal names the freshness component
that drifted — title, description, criteria, plan, selectors, or an opted-in
field such as dependencies, crew, instructions or source — when preparation
recorded the component. Stable ordering by oldest pending time then task ID
prevents repeatedly edited work from starving other tasks.

Pilot audits live in task artifacts `pilot/assessment-<operation-id>.json`.
The single-line receipt comment carries the summary, artifact path and digest;
readers resolve that reference and retain the legacy inline-JSON fallback.
See [Task pilot — assessment persistence](../task-pilot/2_design.md) for write
ordering, evidence integrity and the mixed-version follower bridge.

The prepare/apply domain boundary recomputes fingerprints and eligibility under
task locks. Accepted selectors/assessment fields written by that same apply are
part of the certified *post-apply* fingerprint, with the pre-apply fingerprint
retained for audit. A preparation routine also reuses the latest atomic task
receipt as evidence that the task has already been piloted, including an
unready verdict and evidence from an explicit pilot. Routine windows report
`fresh` or `fresh_unready` without another provider run or consumer-local
receipt. Description/criteria edits renew automatic preparation eligibility for
proposed and backlog tasks without an applied assessment. For tasks with an
applied assessment, the routine requires a fresh pilot after an edit to the
description or acceptance criteria, and after a change to the shipped feasibility
rules. A receipt without the current feasibility digest also withholds dispatch,
except for a backlog task that keeps a publication (section 6): its
feasibility-only re-pilot is skipped and the stale rules do not hold it. An
`--approve-proposed` drain also repilots when other certified material changes.
Active pilots and live execution claims keep their holds, and failed attempts
retain their retry bounds before reuse. Other repilots, such as one for a
configured freshness policy change or one held by an
unresolved failed attempt, need an explicit operator request:
`orbit task repilot <id>`, tool `orbit.task.recover` action `repilot`, task update `repilot: true`,
or a decision option action `re_pilot`. The explicit legacy command
`orbit run task-pilot <id>` remains supported. Pending/live pilot and delivery
holders and owner authority guard explicit submission, subject to the deferred
meaning-edit behavior above.

Description or acceptance-criteria edits invalidate the assessment for delivery.
Shared admission fails closed (`pilot_assessment_stale`) and names its remedies:
a new assessment via `orbit task repilot <id>` (an `--approve-proposed` drain also repilots a stale assessment automatically when no live execution claim holds it), or an operator's skip with the `no-pilot` tag. It
never silently dispatches using old requirements unless an operator explicitly
skips with `no-pilot` [ORB-21238]. A task carrying the tag is not held by a stale
assessment or by an ordinary receipt hold (operator validation, native OS,
duplicate, already landed) at drain, `orbit run ship` or pull admission. A
current host-operational hold stays: `no-pilot` is removed from that hold's
fingerprint, and admission returns the hold before the general skip. It remains
until an operator records `task-pilot-admission: evaluated`, `clear` or
`approve-anyway` with evidence, the acceptance criteria are re-scoped, or a
newer assessment supersedes it. Unverified review findings, readiness gaps,
context locks, dependencies and delivery holds still apply, and an explicit
repilot still works. Adding the tag to a task with a pilot receipt or a pending
pilot is operator authority: any other writer is refused, never stripped. The
operator's write records a `pilot_skipped` history entry naming the actor, the
receipt and the requirements digest the write leaves. Filing a task with the
tag keeps its first-pilot meaning, and removing it restores the gate for holds
the tag releases. The dashboard Readiness card offers "Skip pilot" only for a
hold the tag releases
([decision](4_decisions.md#no-pilot-is-an-operator-skip-of-pilot-admission)).
A `host_operational_handoff` offers re-scope and the operator decision instead,
and does not say dispatch proceeds while that hold remains
([narrowing](4_decisions.md#no-pilot-leaves-a-current-host-operational-hold)).
The atomic receipt seals those requirements independently of configurable
scheduling fingerprints. A subsequent accepted assessment (explicit, routine, or drain repilot) clears the
stale hold. Administrative edits and promotion leave it current.
Apply owns the prepared `context_files_before` snapshot and fills it
into the persisted assessment; an agent need only return `context_files_after`.
Legacy before echoes are ignored, so ordering, selector spelling, or an omitted
echo cannot invalidate a fresh assessment or change its replay receipt.
A durable task edit or ownership change settles as a typed `superseded` skip,
with no pilot write. A context edit is named `material_changed` with a selectors
component, or `context_files_changed` when selectors are outside the configured
freshness fields. The run
succeeds when every partition applied or was superseded, and records each skip
in `partition_decisions` and `task_outcomes`. The state consumer releases these
members for observation and preparation under their current eligibility and
fingerprint, without a failure record or spending retry budget. Retired or
active tasks therefore leave the eligible set; an edited eligible task is
prepared afresh. An apply whose unresolved tasks are all apply-rejected
assessments (`invalid` after the targeted repair round) passes the guard as
held regardless of its applied count; other invalid outcomes and unresolved
write failures still fail.
A blocked-by-decision, duplicate, or low-utility verdict is a fresh
assessment with `ready=false`; do not rerun it every clock tick. Invalid or failed
assessments retry within budget, then wait for material change or explicit reset.
A member whose holder closed (done, archived, deleted) cannot change and
must not hold the consumer in `needs_attention`. Far below capacity the
evaluation asks the owner, by identity and in one read bounded by the stored
failure records, which exhausted failed members the page did not list it still
observes. Those it no longer observes lose their failure record and working
state, and dispatch nothing. When no exhausted failure sits outside the page
and the in-flight attempt, the eligible set is empty and the evaluation skips
the read entirely. When a page does not fit (a deferred entry) or the failed
records leave no room for a full batch, the evaluation instead asks about the
broader retained working set — every pending, assessed, withheld and failed key
the page did not list — so that query is not bounded by the failure records.
Members a page lists, the in-flight attempt's members, and members the
owner still observes although the page did not reach them stay. Receipts stay
durable.

A claim freezes its members' source, and the branch head can move under it
while the pilot runs: a drain lands every few minutes, an operator pull or
deploy jumps many commits. Prepare and apply, and the write boundary again
under task locks, judge each claimed task on its own [ORB-14476]. A task is
stale when a changed path lies under one of its selectors (current, prepared,
or the ones apply is about to write), when a changed `AGENTS.md`/`CLAUDE.md`
sits in a selector's directory or an ancestor, or when a selector has no
filesystem anchor to compare. `source_sensitivity: any` makes every move
stale, `instructions` as a material field makes any instruction change stale,
and a rewritten branch or unreadable diff makes every task stale. This
selector-path check is the floor under `ignore` and `context_files` alike: the
pilot read those files at the frozen source. A stale task settles
`superseded_by_source` without a write; its disjoint siblings still apply.
Prepare sets stale tasks aside before any pilot runs, and a run that stopped
before apply after its source moved settles with every member superseded
instead of retrying. A superseded member gets no failure record, spends no
retry budget and is not retired at its fingerprint. Its pending entry moves to
the head with its timestamps, so the next admission claims it there, as a
first attempt. A member whose input changed while it ran keeps its newer
pending entry. One that is back at the frozen source leaves pending and is
observed again.

A preparation state routine best-effort fetches `origin/<branch>` under the
shared `orbit-git-fetch` lock once per evaluation and pins that revision. A
local branch already ahead of origin stays current. Fetch failure falls back
to the local head captured before fetching, including when the fetch exhausts
its deadline. Fetching never moves primary HEAD, the local branch, index or
working files. Other local-head callers, including delivery intents and
inspection, remain network-free. A local branch still behind the fetched pin
does not supersede the pilot; local advances beyond it and rewritten histories
retain the stale-claim checks above. When local is at or behind the pin,
prepare and apply also check an existing tracking ref that descends from the
pin, without fetching. An overlapping cached change supersedes the task even
after a fetch failure selected the local fallback; disjoint tasks can apply.
Preparation records `source_age`
(`committed_at`, `age_seconds`) of the pinned revision and apply carries it,
including for a local fallback.

Before supersession, a task stale this way failed, retried against the same
source and was retired at its fingerprint, shelved until someone edited it.
Automation store schema v4 releases such members once: an exhausted
preparation failure record at the fingerprint the member is still pending at,
while pending at another source, is removed and the consumer's generation
advances. Persisted state does not record why an attempt failed, so a member
that failed for another reason costs at most one more pilot attempt.

A member settles only from the run's deterministic `prepare`, `apply` and
`apply_repairs` checkpoints. Core finds each by step id and action in the
definition the run executed (its pinned snapshot, otherwise the catalog job),
never by position, and reads a checkpoint only when the pipeline entry under
that id agrees with it. Only an apply record counts: an output that carries
`repair_count` or `member_evidence`. Until a running run records one, its
members stay claimed. When apply requests repairs, the claim stays until
`apply_repairs` records. Positional reads once took the `pilots` fan-in output
for the apply record after a step was inserted before `apply`. Every member
of those runs was recorded failed, often while apply was still running, and a
later repair apply found its claim gone. Automation store schema v5 releases
those records once: an exhausted preparation failure record is removed when
its task-pilot run's checkpoint at apply's former index 2 is not that run's
`apply` output. Its withheld reason goes with it, and the consumer's
generation advances. Those members are then observed again, and the next
pilot certifies them.

The routine passes explicit batch task IDs and the claimed attempt to the
existing pilot job, which checks the claimed source revision, task IDs and each
member's fingerprint before preparing. A trigger never bypasses domain
eligibility.
Mode-driven promotion must consume a fresh accepted readiness record and its
separate grant; populated selectors or a successful wrapper are insufficient.

### 6.1 Pilot warning holds (`pilot_warnings_held`)

A pilot warning finding (an unenforced prerequisite, a conflict, or a holding
surface, utility or validation-tool warning) withholds a proposed task's
promotion. An unenforced prerequisite stops holding promotion automatically
when its named task finishes or a dependency edge enforces it; any warnings
that remain continue to hold promotion until an operator decides them. The
`pilot_warnings_held` trigger and
its seeded `pilot_warning_triage` routine are retired [ORB-22844]: a definition
on the kind loads as retired and names the dashboard's Triage action
(`POST /tasks/{id}/triage`), which still runs `escalation_triage_pipeline` for
one held task. The pipeline, decision and trust rules below are that lane's.
The membership, exit and timing rules record how the trigger read each hold
once:

- **Membership.** A `proposed` task is a member while the shared promotion
  predicate (the one drain approvals and the CI sweep apply, and task show
  prints) finds a holding warning in its latest applied task-pilot assessment.
  A task in any other status holds nothing, so backlog tasks are never members.
  The member key is the task ID; the freshness fingerprint is the assessment
  receipt's `operation_id`. An explicitly requested pilot that produces a new holding
  assessment is a new member; one that assesses clean retires it. A material
  edit alone starts no pilot and creates no new triage member or decision.
- **Exit.** A member leaves when an operator who is not Orbit's automation
  records a task-pilot admission decision on that assessment, when it leaves
  `proposed` (an approval to backlog included), or when a
  `pilot_warning_triaged` history marker names its `operation_id`.
- **Timing.** The seeded `pilot_warning_triage` routine shipped `enabled: false`
  with debounce 2 minutes, max-wait 10 minutes, at most 50 candidates and
  batches of 5 that share one stored crew, until it was retired.
- **Pipeline.** `prepare_escalation_triage` pins the source revision,
  re-checks each claimed member (or, on a manual run with no claim, each
  `task_ids` entry) and draws one triager per task from
  `workflow.purpose_crews.pilot_warning_triage` when it is set and holds an
  inspection-capable member (recorded as `purpose:pilot_warning_triage`),
  else from the hard tier, passing over
  the crew that wrote the assessment (the pilot run's frozen draw) while the
  pool offers another, else the inspection-capable default crew. It
  partitions the tasks by crew, at most five per partition.
  `triage_escalation` then reads each hold at the pinned revision. There is
  no apply step: a task settles from its marker. The shipped job runs with
  `state_automation` null, so no routine member settles it: a run that leaves
  a hold unmarked records no outcome and is not retried automatically. Under
  the retired routine, member settlement failed a stopped attempt's unmarked
  member as `no_triage_marker` only while its assessment still qualified with
  the same fingerprint; a changed or no-longer-held assessment superseded it.
- **Decision.** The triager calls `orbit.task.block_triage` with
  `subject: "pilot_warning"`. `candidates` lists the qualifying holds and why
  each other held task is excluded. `propose` records two or three options with
  a recommendation on a new `DecisionRequest` unless a plugin decision is
  already open. Each action writes one concise
  system comment headed `pilot_warning_triage` (a `disposition`, `outcome`,
  `by`, and `summary:` line plus a `decision: <id>` line, or a notice that no
  pilot decision request was opened because a plugin decision is already open
  on the task) and one `pilot_warning_triaged` marker, and changes no other
  field. The comment does not quote the holding findings or restate proposal
  options or recommendation: findings stay on the assessment, and proposal
  options and recommendation are carried by the `DecisionRequest` when one is
  opened.

  `report` takes a required `reason` for the human action and an optional,
  separate `summary`. When pilot triage opens a `DecisionRequest`, it stores
  the trimmed, redacted reason in that request's `human_action` field. The
  request and comment summary use the supplied, trimmed and redacted summary;
  when it is omitted, they use the trimmed, redacted reason as a fallback. If
  any plugin decision is already open, triage opens no new pilot
  `DecisionRequest` for either action, but still writes the comment and marker.
  In that branch, the reason is not saved as a pilot request's `human_action`:
  a separate summary leaves the report's action out of the pilot-triage record,
  while an omitted summary makes it visible in the comment through the fallback.
  Both actions refuse a task that no longer qualifies. `requeue`, a `blocker`
  argument, a task with no hold awaiting triage and an assessment already
  triaged are refused, and nothing is recorded.
- **Trust boundary.** The lane only proposes. It cannot approve, promote, clear
  a hold or edit task material, and an automation-authored admission comment
  does not count as an operator decision. Drain approval and no-diff
  verification read past the marker, so recording a triage does not re-pilot
  the task.

### 6.2 Retired: escalated blocks (`block_escalated`)

Final recovery handles failures inside a pipeline; the owner-side backstop
covers block episodes outside that path, such as a crashed or interrupted run
or a gate failure before a leaf starts. Before dispatching an agent, the
backstop rechecks deterministic outcomes: a superseded delivery attempt, an
external merge, now-green checks that failed as inherited from the base, or
cleared infrastructure can settle without an agent. Only an unresolved episode
with no prior final-recovery decision is considered for a backstop run. Episodes
older than 72 hours, touched by a human after the block, or changed later with
no recorded actor are left for an operator; these limits apply to agent
dispatch, not the earlier deterministic recheck. The owner and a non-empty
final-recovery crew pool are also required. An eligible run can settle the task
or request human action; a decision card appears only when the recovery outcome
requires a human answer ([human decision channel](../human-decision-channel/2_design.md)).
Unlike in-pipeline recovery, the backstop cannot resume its ended run in place
(`resume`); it can offer `resume_run` or `rerun_ci` where applicable.

The `block_escalated` trigger kind and the `subject: block` claim of
`escalation_triage_pipeline` are retired with the seeded `blocked_task_triage`
routine and the `blocked_task_triaged` producer:

- **Persisted definitions.** The kind still parses so a stored definition does
  not fail to load. The routine loader skips a state routine that uses it as
  retired, reporting a migration message that names final recovery, so an
  existing `blocked-task-triage-*` routine file is inert rather than an error.
- **Seeding.** `orbit workspace sync` removes an unedited seeded
  `blocked_task_triage` routine, keeps an edited copy inert and never
  re-seeds it. It likewise retires a seeded copy of the older
  `blocked-task-triage` auto-task.
- **Tool.** `orbit.task.block_triage` refuses `subject: block` with a message
  naming final recovery; `pilot_warning` is the only subject left.
- **History.** Old `blocked_task_triaged` markers and comments still render.

## 7. Retired: failed-run triage

Terminal failed-run triage is retired ([distributed-drain §7.2](../distributed-drain/2_design.md#72-failed-run-triage)): a failed run parks its task in `blocked` with the failure attached. `execution_failed` still parses and observes qualifying blocked incidents. Its former stock target, `task_triage_pipeline`, is absent from the shipped catalog, so a definition is retired only when the workspace catalog does not resolve that name. A workspace job with that name loads the routine and can receive the observed incidents.

## 8. Proposed YAML examples

**Illustrative schema candidates, not loadable definitions.** `schemaVersion: 2`
below proposes a new routine/auto-task schema; it does not refer to Job schema v2.
Replace legacy schedule/trigger only through explicit migration. Unknown keys,
zero thresholds, invalid budgets, unsupported trigger/target combinations, and
both `schedule` and `trigger` are rejected. Provenance fields are omitted here.

```yaml
# Proposed auto-task: QA after five actual deliveries, or one-hour pending age.
# This candidate named coverage integrated_qa_v1. That contract is retired:
# persisted batches, evidence and automation state still decode it, and new
# definitions cannot select it. Hands-on QA is qa-sweep and qa-full-sweep.
# New definitions select landed_code_review_v1 or scoped_security_review_v1.
schemaVersion: 2
name: qa-sweep
description: Validate a captured integration range hands-on
enabled: false
trigger:
  kind: deliveries_landed
  branch: agent-main
  threshold: 5
  max_wait_minutes: 60
batch:
  max_items: 25
  max_active: 1
dedupe: skip_if_open
template:
  title: Perform QA validation
  description: Exercise the supplied immutable batch and persist evidence and findings.
  acceptance_criteria: [Exercise affected user paths, Record coverage and verified findings]
  task_type: chore
  tags: [qa-sweep, no-diff-expected]
  status: backlog
```

```yaml
# Proposed auto-task: review counts only uncovered eligible deliveries.
schemaVersion: 2
name: code-review
description: Review a captured landed range
enabled: false
trigger:
  kind: deliveries_landed
  branch: agent-main
  threshold: 3
  max_wait_minutes: 360
  coverage: landed_code_review_v1
  exclude_valid_coverage: before_pr_code_review_v1
batch:
  max_items: 20
  max_active: 1
dedupe: skip_if_open
template:
  title: Review recently merged changes
  description: Review supplied obligations and context; persist coverage and confirmed findings.
  acceptance_criteria: [Examine captured obligations, Record range and verified findings]
  task_type: chore
  tags: [code-review, no-diff-expected]
  status: backlog
```

```yaml
# Proposed routine: preparation does not promote or dispatch the assessed tasks.
schemaVersion: 2
name: task_pilot
enabled: false
target: job:task_pilot_pipeline
trigger:
  kind: preparation_eligible
  statuses: [proposed, backlog]
  freshness: {source_sensitivity: ignore}   # material_v2 defaults
  debounce_minutes: 2
  max_wait_minutes: 10
batch:
  max_items: 50
  max_active: 1
policy:
  overlap: forbid
  timeout_minutes: 90
  retries: {max: 1, backoff_minutes: 5}
```

Preparation eligibility includes both selector-free tasks and tasks whose
persisted complexity remains `unassessed`. Task-pilot records the bounded
repair's certainty, behavioral change, coupling, validation difficulty,
rationale, confidence, evidence gaps, validation approach, and reassessment
triggers. A footprint the pilot cannot establish is not a reason to return
`unassessed`: `unassessed` means the repair cannot be identified at all. When
an `unassessed` recommendation reaches a task that already has an assessed tier,
apply keeps that tier and its pool and writes a `footprint_unresolved` hold
that drain approval reports whatever the tier or selectors are [ORB-22153]. Its
apply step commits concrete selectors, complexity, audit evidence,
and the idempotency receipt at one task-bundle boundary. `context_files` are
optional for admission, but empty context holds no context lock. A
single-slot local drain, an explicit ship and owner pull admit selector-free
backlog tasks on the next pass. A local drain or discovery ship with more than
one slot waits for a task-pilot routine this host owns to prepare an unwaived
task (`awaiting_footprint`, bounded by the trigger's
`max_wait_minutes + deadline_minutes` from the task's last change). With a pilot
enabled somewhere, an unwaived task runs only alone once no pilot here will
supply selectors (`awaiting_exclusive_slot`) [ORB-15191]. A pilot assessment that
leaves the task without selectors ends the wait.

The operator's `readiness-waived` tag ([ORB-25084]) or the absence of any enabled
`preparation_eligible` routine waives the footprint rule and complexity gate
([ORB-30077] designed the pilot-off waiver; [ORB-30082] implemented it).
Absence counts only when every routine definition was read and parsed. A
definition that cannot be read or parsed keeps both guards, and the drain
reports the configuration problem instead of the pilot-off waiver.
When the waiver applies, admission gives selector-free work no file lock or whole-tree reservation, and
counts it as editing work in its wave. Declared selectors still lock. Task
readiness reports the waiver source, the write warning uses the same gap text,
and the local drain records an `admitted_unprepared` history event for a task
admitted under the pilot-off rule ([spec](specs/unprepared-admission.md)).
`GET /api/workflows/auto/readiness` and `orbit run readiness --json` carry the pilot-off
block `task_pilot: {state: "off", unprepared: {total, tasks: [{task_id, gaps}]}}` ([ORB-30083]).
Plain `orbit run readiness` text instead prints a heading carrying the total — tasks
with no context files run beside other work without file locks, and tasks with
selectors keep their file locks — and one bounded line per unprepared backlog task
whose readiness the waiver covers — task id and its waived gaps — ending with
`and N more; use --limit N` when the limit cuts the list. The dashboard Drain card
reads only the state and `unprepared.total` and shows the compact status
`Task pilot off: N unprepared.` when the count is positive and `Task pilot off.`
when it is zero, with the waiver sentence (`The pilot-off waiver applies to N
unprepared backlog tasks.`) and the lock policy (`Tasks with no context files run
beside other work without file locks; tasks with selectors keep their file locks.`)
behind its **Details** disclosure — at zero the disclosure carries only the lock
policy — never task ids or gaps. On a replica checkout the readiness payload omits the
`task_pilot` block — its owner orders and prepares its work — so neither the CLI
readiness output nor the Drain card reports the pilot as off there. A
local multi-slot drain prints one line at start while the pilot is off; a pull
drain never emits that line. `orbit routine disable` on the last enabled
preparation routine and `orbit routine enable` on the first print what changes for admission; the dashboard toggle API (`POST /api/routines/toggle`) and MCP `orbit.routine.control` toggle include `task_pilot: "off"` or `"on"` only when the edit switches that state.
A live pilot's preparation reservation or successful checkpoint still holds
its tasks until that run settles.

Local automatic admission withholds still-unassessed work unless
`no-diff-expected` exempts it [ORB-12118] or a readiness waiver applies.
Exempt and waived tasks use their configured or default crew. Missing
validation permission still holds admission. The low/medium/hard examples in the activity contract are
deterministic policy fixtures, not a claim about live-model accuracy.

For scheduled task-pilot preparation, Core supplies `state_automation` (the
state-member claim) alongside explicit `task_ids`; `task_pilot_pipeline`
forwards both to `prepare_task_pilot`. This preparation input is distinct from
delivery automation: when a routine's delivery action targets a job, Core
submits its `BatchAttempt` as the `automation` input, with the batch, input
digest, attempt and action key; templates and arbitrary run input cannot
override that server-issued batch. When a delivery action targets an auto-task,
Core mints the task and attaches that same manifest as task-input evidence
without invoking a job. [ORB-11330] implemented delivery-batch attachment,
[ORB-11331] implemented state-preparation input, and [ORB-12746] extended
preparation to explicit batches of task IDs.
The schema-v2 spelling above remains illustrative; the accepted schema-v1 forms
are in [Operations](./references/operations.md).
Time alternatives are `trigger: {kind: cron, cron: "0 6 * * *", missed_run: catch_up_once}`
or `trigger: {kind: interval, every_minutes: 360}`. UTC slot identity and existing
host-local cron/DST behavior remain; intervals retain a fixed baseline and do not
drift from task completion time. No OR/AND trigger language is proposed.

## 9. Example timelines

| Sequence | Durable result |
| --- | --- |
| Enable QA at H0; D1, D2, D3 land, threshold three | Baseline is H0; observation retains three keys; freeze B1 through H3 and mint T1. C remains unset beyond baseline. |
| D4 and D5 land while T1 waits/runs | O advances with durable pending members; B1 remains D1–D3. No second task while T1 is open. |
| T1 fails, then an authorized attempt succeeds on B1 | Failed attempt advances no coverage. Accepted receipt advances C to H3 once; D4/D5 still pending. |
| D6 arrives / max pending age expires | Freeze B2 for D4–D6 / D4–D5 respectively; never silently include them in B1's receipt. |
| Crash after T1 creation before scheduler acknowledgement | Action-key lookup recovers T1. A second evaluator cannot mint T2 for B1. |
| Pilot captures task fingerprint F1, user changes criteria to F2 | F1 apply is stale; F2 stays pending. Successful F2 selector write certifies its post-apply fingerprint and does not loop. |
| Pilot claims T1 and T2 at H0; a pull moves the head to H1 through T1's selector file | T1 settles `superseded_by_source` with no failure record and is claimed afresh at H1 as a first attempt; T2 applies and is certified. |

## 10. Compatibility and migration

Cadence, thresholds and batch/resource defaults come from the definition
itself. Operation mode ([ORB-11314], [ORB-11316]), which once proposed supplying them as global →
workspace → run defaults plus scoped grants, was removed on 2026-09-21
([orbit-core decisions](../orbit-core/4_decisions.md)). An explicit operator
invocation may provide an audited override for that invocation, subject to the
same hard ceilings. Never let an unrelated run's override retune global
scheduled consumers. Record each effective value's source, definition hash and
policy revision at batch admission.

Authority is an intersection, not a numeric precedence ladder: definition enabled,
host ownership, local pause, job availability, capacity,
task approval and repository rules all constrain action. A lower threshold
creates no permission to promote/commit/merge. Current
`--complete` is default-off; triggers do not alter it. Orbit task PRs target
`agent-main`; a trigger never merges one. A finding task is not authorization to implement it. Routine
enablement remains deliberate and worker tool/sandbox/crew restrictions survive.

Preserve schema v1 bytes and behavior, including user-edited schedules, disabled
defaults, cron timezone/missed-run policies, intervals, manual mint and existing
dedupe. Use managed-asset provenance and an explicit preview to convert selected
definitions; never overwrite edits or automatically enable new triggers. Legacy
code-review summary cursors require validated ancestor/range evidence for import,
not automatic trust in the newest done task. Show old/new owners to prevent a
legacy cron review and migrated delivery review from both running unintentionally.

Cold-start defaults differ by source: time and deliveries record a current
baseline without replaying old slots/landings; eligibility performs one bounded
inventory of current eligible tasks; failures inventory currently unresolved,
retry-exhausted episodes subject to coupling and cancellation checks. These are
explicit initialization choices. Historical replay requires an operator-selected
range and budget; baseline exclusions are never successful coverage.

Threshold/debounce/cap edits retain pending work and apply to future batches;
admitted batches keep captured settings. Trigger kind, target/template, branch,
coverage contract or source identity changes create a new epoch. Reconcile old
actions, then explicitly carry compatible pending obligations or record a waiver/
reset; never drop them because the name is unchanged. Disabling preserves debt.
Renaming/moving hosts requires explicit identity transfer after old work is fenced;
v1 offers no automatic cross-host state migration. Missing/corrupt new-state data
fails closed. Rollback disables new admissions and preserves receipts/legacy state;
older binaries must not reinterpret schema v2 as time-only work.

## 11. Implementation phases and validation

The original rollout is delivered or retired as follows. The validation scenarios
remain the contract; this table records implementation, not a fresh execution of every fixture.

| Phase | Implementing task and current disposition |
| --- | --- |
| Typed evaluation, bounded scans and delivery evidence adapters | [ORB-11330] implemented (done). |
| Store batch/receipt records, action-key admission and immutable inputs | [ORB-11330] implemented delivery batches; [ORB-11331] implemented state checkpoints (done). |
| Opt-in delivery consumers, baseline preview and coverage acknowledgement | [ORB-11330] implemented (done); [ORB-11333] added content-specific review exclusions (done). |
| Pilot fingerprints, per-member apply and bounded preparation | [ORB-11331] implemented (done); [ORB-13638] made freshness configurable; [ORB-12746] added batching; [ORB-16839] added crew partitions (done). |
| Failure triage and warning/finding routines | [ORB-11331] originally implemented failure triage; failed-run triage is retired (§7), and [ORB-22844] retired warning/finding routines (done). |

Optional event wakeups and broader coordination remain future work. Operation mode
was removed; it is not an unfinished prerequisite of the shipped triggers.

| Validation scenario | Required assertion |
| --- | --- |
| Cron/interval startup, sleep gaps, DST and time rollback | Legacy slot identities/baselines remain stable; no work before baseline. |
| Bundle/epic/no-diff/rebase/squash/revert/manual delivery | Count canonical real landing units exactly once; unresolved evidence stays visible. |
| Arrivals during backlog/running/failed sweeps; delayed provider evidence | Immutable input, preserved pending debt, no false coverage or lost late member. |
| Two evaluators and crashes at each durable boundary | One action per action key, no stale-generation submit, idempotent receipt application. |
| Partial QA/review versus partial pilot results | No partial range advancement; independent valid task results survive wrapper failure. |
| Task/source/contract edits, own apply writes, decision blockers | Correct freshness invalidation, debounce, no self-loop or repeated unready diagnosis. |
| Retry chain, child/wrapper propagation, human cancellation/block, triage failure | One causal incident, exhausted retries only, preserved human intent, no recursive triage. |
| Backpressure, source retention gap, malformed state, host move, edit/rollback | Bounded I/O, fair eventual reconciliation or explicit gap; no silent reset/debt loss. |
| Denied authority, expired window, manual mint, independently enabled legacy definition | Existing controls win; no implicit promotion/completion or duplicated automatic owner. |

Implement tests at the shared domain/store boundaries using existing sibling
test layouts and fake clocks/providers; add no generic harness. Include end-to-end
fixtures exercising actual job/task creation and crash recovery, not only due math.
Follow the current [workspace gate guidance](../../../AGENTS.md#gates) for
delivery validation: run focused behavior checks for the changed contract,
Clippy for changed crates, and `make goldens` when CLI help, MCP text, or
another golden surface changes. Whole-workspace commands are not blanket local
pre-handoff gates; the delivery pipeline owns required PR checks and any
configured final validation. Documentation validation uses
`python3 scripts/docs/check-doc-links.py`; when an indexed row changes, regenerate
with `make docs-index` and verify with
`scripts/docs/generate-doc-indexes.sh --check`. Metadata, YAML consistency and
timeline invariants are not yet automated.

Extend existing routine/auto-task/task/run/audit projections with effective trigger
and policy provenance, baseline, O/D/C, pending count/oldest age, threshold and
exclusion counts, batch/input/revision links, retry budget, coverage gaps, incident
lineage and stable deferral reasons. Distinguish evaluator health from consumer
health; report clock lag, scan continuation/backpressure, unavailable evidence,
unknown worker liveness, and skipped validation. Do not claim implemented CLI/API
fields here. Coverage summaries must distinguish examined, excluded, baseline,
waived and unknown content, with a denominator and observation window.

Compare opt-in cohorts against time-triggered baselines: mechanical orchestrator
turns per accepted change, total pilot/review/QA/triage consumption including
failed attempts, idle fires, coverage latency and repeated-work rate. Track
regressions/reverts, useful findings, human/Astra interventions and unresolved
coverage debt alongside cost. Missing usage is unknown, not zero. Graduation
requires fewer mechanical actions without hiding skipped work or degrading
quality; exact thresholds are an open product decision.

## 12. Concerns & Honest Limitations

Delivery grouping, configurable pilot fingerprints and recoverable action-key
admission are implemented by [ORB-11330], [ORB-11331] and [ORB-13638]. The broader
coordination and schema-v2 proposals above remain future intent, and retired
triage contracts do not imply an active incident consumer. Conservative source
invalidation may repeatedly stale
pilots on a busy branch; retained evidence has storage cost. Bounded reconciliation
adds clock/lap latency and requires source retention. A missing provider or
ambiguous orphan can stop a consumer until someone resolves it. This is preferable
to duplicate execution or manufactured coverage, but must be operationally visible.
This reference does not establish that any live host definition is enabled or safe
to change; future implementation scope and changes to live defaults still require approval.

## Task References

- [ORB-11315] — specifies shared triggers, batch/coverage and pilot/triage semantics.
- [ORB-11330] — establishes the automation crate, shared triggers, delivery
  sweeps and artifact-based coverage.
- [ORB-11331] — implements state-driven task preparation and failure triage.
- [ORB-11333] — implements review timing and content-specific coverage exclusions.
- [ORB-12118] — exempts `no-diff-expected` tasks from assessed-complexity admission.
- [ORB-13638] — makes task-pilot freshness inputs configurable.
- [ORB-14476] — releases claims whose frozen source is known to be superseded
  without retrying that source; the next admission claims them afresh at the
  current head and recomputes freshness. An unavailable source comparison can
  still follow ordinary-failure handling.
- [ORB-15191] — bounds how long multi-slot admission waits for a task pilot to prepare empty-context backlog work.
- [ORB-25084] — lets an operator waive a backlog task's readiness gaps with the `readiness-waived` tag.
- [ORB-30077] — designed the workspace-wide backlog waiver when the task pilot is off.
- [ORB-30082] — implemented the waiver, task warnings and admission history.
- [ORB-30083] — added the drain readiness readout, routine notices and dashboard cards for the pilot-off state.
- [ORB-11314] — designed the operation-mode presets for automated preparation and delivery; the mode concept was later removed.
- [ORB-11316] — extended the operation-mode design with review timing and repair policy; the mode concept was later removed.
- [ORB-21238] — let an operator skip a stale pilot with the `no-pilot` tag, which admission honors even when a receipt exists.
- [ORB-22153] — kept an assessed complexity tier when a later pilot cannot establish the footprint, recording a `footprint_unresolved` hold.
- [ORB-12746] — batched due preparation members into one task-pilot run.
- [ORB-16839] — partitioned mixed-crew preparation into bounded pilot groups.
- [ORB-22844] — retired finding-verification and pilot-warning-triage routines.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
summary: "Activity / Job — Design"
type: design
title: "Activity / Job — Design"
owner: codex
created_date: 2026-04-21
updated_date: 2026-12-31
last_validated: 2026-12-09
status: Draft
feature: activity-job
doc_role: design
tags: ["activity-job"]
---

# Activity / Job — Design

This document describes the shipped Activity / Job substrate across `orbit-types`, `orbit-engine`, `orbit-core`, and `orbit-cli`: asset shape, normalization, dispatch boundaries, DAG execution, audit, and retained legacy edges. Section 8.14 records shipped auto-task execution, shipped completion contracts ([ORB-20165], [ORB-22649], [ORB-20397]) and the disabled release-readiness example ([ORB-20166]). See [1_overview.md](./1_overview.md) for purpose and [3_vision.md](./3_vision.md) for open questions.

---

## 1. Asset Shape and Header-First Loading

Activity / Job assets are `schemaVersion: 2` YAML envelopes, except that a job using the [auto-task step extension](./specs/auto-task-step.md) is `schemaVersion: 3`. Each envelope has:

- `kind: Activity` or `kind: Job`
- `metadata.name`
- typed `spec`

The loader in `crates/orbit-engine/src/activity_job/asset_loader.rs` checks the schema header before accepting the typed `ActivityV2` or `JobV2` envelope. Its fast path parses YAML once into an untyped document, checks the header and retired `role` declarations, then deserializes the typed body from that document. When that path cannot judge the document, it falls back to separate parses from the original text to preserve compatibility, error messages, and source positions. The envelope shape arrived in [T20260418-2010]. `schemaVersion: 1` is retired after [T20260419-2156], and `kind` mismatches are structural errors, so an activity cannot dispatch as a job or vice versa. [ORB-20237] A job using an `auto-task:` target, a step wait field or a job `expire_when`, at any nesting, declares `schemaVersion: 3`, so an older loader refuses it as an unsupported version instead of dropping its fields. Under 2 the loader refuses any of those keys by presence, null or nested, in both the fast path and the fallback; it refuses 3 on an activity. `JobV2.schema_version` carries the declared version (omitted when 2) instead of inferring it, and phase 1 kept every 3 job disabled and unrunnable even with no extension field left.
[ORB-20158] subsequently enabled auto-task jobs with durable parked execution (§8.14). Breaking layout migration 5 (`auto-task-job-schema`) fences older binaries and live clients from a workspace this binary has opened ([Auto-task jobs declare schemaVersion 3](./4_decisions.md#auto-task-jobs-declare-schemaversion-3)).

---

## 2. Activity Surface

`ActivityV2` carries shared fields:

- `description`
- `input_schema_json`
- `output_schema_json`
- optional `fsProfile`

and then flattens one `ActivityV2Spec` variant:

- `AgentLoop(AgentLoopSpec)`
- `Deterministic(DeterministicSpec)`

The common `agent_loop` fields are:

- `instruction`
- `tools` (allowlist mode)
- `tool_disallow_list` (deny mode; mutually exclusive with a non-empty `tools`, see §7)
- `on_denial`
- optional `model`
- `max_iterations` (inert; see §5)
- `provider`
- `wall_clock_timeout_seconds`
- `require_response_envelope` (default `false`; opt in only when downstream
  templates consume structured response fields)
- `require_completion_envelope` (default `true`; opt **out** only for an
  activity whose non-completion is harmless — see §7.6a)
- optional `incomplete_continuation` (`{max_rounds, min_remaining_seconds}`;
  bounds the fresh invocations an implementer that declares the typed
  `implementation_incomplete` signal may get inside its own wall-clock budget;
  `max_rounds` bounds the rounds that make no progress, and a shrinking
  `remaining_work` or a new/modified task artifact earns more up to a fixed
  ceiling — see §7.6a; only `agent_implement` declares it)
- optional `response_correction` (`{max_rounds, min_remaining_seconds}`; bounds
  the fresh invocations a read-only activity may get to replace a reply that
  says `success` and carries `error`, or a clean ending with a missing or
  malformed envelope, inside its own wall-clock budget — see §7.6a; `task_pilot`
  declare it)
- `provider_denial_guidance` (default `false`; when `true`, every dispatch
  appends the engine's built-in provider CLI permission-denial text,
  `crates/orbit-engine/assets/provider_denial/guidance.txt`, to the
  instruction. The activity's own instruction still names what else a denial
  never excuses. The implement, review-repair and recovery activities opt in)
- `steering_guidance` (default `false`; when `true` and
  `workflow.mid_run_steering.enabled` is on, dispatch inserts the engine's
  built-in operator-steering definition,
  `crates/orbit-engine/assets/steering/guidance.txt`, immediately before
  `steering_instruction`. With steering off the rendered prompt stays
  byte-identical. The text says what the prompt snapshot is, which comments
  after it are steering, and the oldest-first order. A checkpoint that names
  a different watermark or a per-task scope decides the snapshot. The
  implement, review-repair, final-recovery and step-failure-recovery
  activities opt in)

A former `Groundhog(GroundhogSpec)` variant (a sibling activity kind from [T20260420-0510-2]) was removed as unused in [ORB-10332]; activity specs are now only `agent_loop` and `deterministic`.

`DeterministicSpec` is just `{ action, config }`. A fourth variant, `Shell(ShellSpec)`, was removed in [ORB-00374] as a fail-closed security fix (see [The v2 shell activity surface is removed, not sandboxed](./4_decisions.md#the-v2-shell-activity-surface-is-removed-not-sandboxed)); `type: shell` now fails to deserialize at load rather than spawning an unsandboxed subprocess.

---

## 3. Job Surface

New run ids use `jrun-<YYYYmmdd-HHMM>-<role><sequence>`, with separate `t`
(top-level) and `c` (child) sequences shared by every workspace in the host's
SQLite store. Allocation probes live runs and retained id reservations in the
same immediate transaction as insertion, including routine, automation, resume
and local-pull submissions. Archiving or deleting a run never frees its id in
another workspace. Historical colliding ids remain workspace-scoped; the
non-unique host lookup indexes preserve those rows without rewriting references.
This prevents new same-slot routines from sharing a host run identity. Older
binaries still allocate per workspace, so all host dispatchers must be upgraded
for that guarantee to hold.

`JobV2` carries:

- `state`
- Optional `checkout: none` requires an owner-issued binding with an explicit tool list and precludes `owns_task_worktree`. Foreground, replay and retry runs hold no binding, so they refuse such a job before inserting a run. Admission records the choice with the binding. The CLI provider starts in a fresh empty temporary directory outside any Git checkout, even when inputs name another working directory. Git, SSH and forge environment variables are removed after provider and crew environment composition. The owner plugin keeps its own storage. Scratch data is removed on return.
- optional `default_input`
- `max_active_runs`
- `kind`
- `steps`

`JobKind` is currently `workflow` or `subroutine`, added in [T20260419-0339]. The more interesting surface is the step grammar from [T20260418-2018]:

- every step has `id`
- every step may add `when`
- every step may add `retry`
- every step may add `stage`: display metadata naming the delivery stage the step starts, as a bare stage id (`stage: implement`) or a mapping with a display label (`stage: { id: landing_review, label: Review }`). A stage id is a lowercase letter followed by lowercase letters, digits, `_` or `-` (at most 64 bytes); an invalid `stage:` value is refused at job load with an error naming the step. A step without `stage:` inherits the stage of the nearest earlier step in its own list; steps inside `fan_out`, `parallel` and `loop` bodies inherit from their parent step, and a stage declared inside a nested body does not leak back to the steps after the parent. A job with no `stage:` keys loads and runs unchanged. Execution ignores stages: the task detail's stage strip reads them (see the user-interface design), preferring the job definition the run recorded and otherwise the currently loaded job of the same name, so a YAML edit can relabel a catalog-backed run's history
- every step chooses exactly one body

The body is one of:

- flat `TargetStep`
- named `TargetRef`
- `parallel`
- `fan_out` plus matching `fan_in`
- `loop`

`TargetStep` is the executor-facing form. It inlines an `ActivityV2Spec` plus optional `fsProfile`, `default_input`, and `timeout_seconds`. `TargetRef` is the authoring-facing form. `target: activity:<name>` resolves to a concrete
activity before execution. `target: script:<name>` resolves against the workspace script
catalog and remains a reference dispatched under an operator grant and the script profile
([ORB-19983], [ORB-19985]); see [Script steps](../script-steps/2_design.md) for the current
file-input/output and platform contracts. `target: auto-task:<name>` is a shipped
task-binding/waiting step ([ORB-20158], §8.14), also retained through resolution. Neither
extension restores the retired `type: shell` activity.

Step-local input layering landed earlier, but the shipped job-level `default_input` behavior changed in [T20260423-0445]:

- if the caller passes `null`, the run input becomes `job.default_input`
- if both the caller input and `job.default_input` are JSON objects, Orbit performs a shallow merge and caller-supplied keys win on conflict
- if the caller input is any non-object JSON value, it replaces `job.default_input` entirely

Step-level `default_input` is still recursively template-rendered before dispatch. Support landed in [T20260413-0141], entered the v2 DAG path in [T20260418-2018], and was corrected for job-level merges in [T20260423-0445].

An exact `default_input: "{{ input }}"` forwards the complete inherited input as
opaque JSON. It preserves absent optional fields and literal template tokens in
caller strings, bypassing recursive rendering and optional-string normalization.
The operator invocation job uses this to carry its internally derived checkout
pair without manufacturing an empty `repo_root` for primary invocations. The
reserved trusted-host admission stays at the run input's top level, where ordinary
submission and replay apply their existing admission guards.

---

## 4. Load-Time Normalization Pipeline

orbit-core normalizes raw YAML before dispatch.

Job catalog listing uses `MergeByKey` precedence after [T20260425-0204]: `ORBIT_JOB_DIR` / `ORBIT_V2_JOB_DIR` entries first, then workspace jobs, then global seeded jobs. The first valid `metadata.name` wins, so listing can show a workspace `task_auto_pipeline` in place of the global default without making the catalog ambiguous. Duplicate names inside one directory tree remain invalid because that single layer would otherwise be ambiguous.

Job execution deliberately has a different order: explicit `ORBIT_JOB_DIR` / `ORBIT_V2_JOB_DIR` entries, then global seeded jobs, then workspace jobs only for names that are not shipped defaults. Thus an explicit environment catalog can opt in to a replacement for testing or smoke runs, but a workspace-local file cannot shadow a shipped job when Orbit resolves that job by name for execution.

`orbit run show` reports the path, layer, and activity references of the job selected by named execution. Its catalog-layer report can therefore differ from the workspace-preferred job listing. A default-name job loaded from an explicit catalog is reported as `explicit`; the filename alone does not establish shipped provenance.

Activity resolution is likewise execution-oriented, but its directory order is explicit `ORBIT_ACTIVITY_DIR`, then global seeded activities, then workspace activities. Explicit and global directories use first-wins loading. Workspace activities may add names that are absent from the catalog, but any workspace name matching a shipped default is skipped even if the global file is missing; a workspace activity also cannot replace an earlier explicit or global entry. Duplicate names inside one activity directory tree remain invalid.

Active plugin job and activity files load after those directory layers, retaining existing entries; `orbit run show` identifies their layer as `plugin:<namespace>`.

This is an intentional default-shadowing asymmetry: job *listing* is workspace-preferred, while named job execution and activity resolution keep shipped defaults authoritative over workspace resources. The split follows [L-0060] and its originating security fix [ORB-00356]: display/catalog override semantics must not make checked-in workspace YAML executable in place of a trusted shipped default. That learning is the rationale; the runtime and job catalog code are authoritative for the exact loading behavior.

### 4.1 Managed materialization and retirement

Global activity and job defaults materialized by `orbit init` are managed
resources, not merely additive examples. After [ORB-10684] / [Track bundled activity and job ownership by content digest before retirement](./4_decisions.md#track-bundled-activity-and-job-ownership-by-content-digest-before-retirement), each
resource directory carries a hidden `.orbit-managed-assets.json` manifest. Its
entry for a bundled file is the SHA-256 digest of the content Orbit last wrote;
the manifest is therefore the ownership authority for later retirement, while
the YAML filename alone never authorizes deletion.

Refresh applies the same reconciliation to activities and jobs:

- a previously managed name absent from the current embedded list is deleted
  when its bytes still match the recorded digest;
- a locally modified retired managed file is moved to
  `resources/.retired-managed/{activities,jobs}/`, preserving its content while
  keeping recursively loaded catalogs from activating it;
- an installation without a manifest adopts only exact current bundled bytes
  as managed; other YAML remains in place and `orbit init` warns with the paths
  plus the manual remedy to move or delete a stale legacy file;
- every create, refresh, retirement, and preservation is confined to its
  catalog: each component beneath the managed directory is inspected without
  following links, and an asset with a symlink (dangling or not) or wrongly
  typed component — or a preserved copy whose `.retired-managed/` destination
  has one — is reported with a warning in both apply and check modes and left
  untouched. Such a path keeps only the provenance already recorded, never a
  digest for bytes Orbit did not write, so a later pass can finish once the
  operator repairs it. Existing assets are replaced by rename and new ones
  created exclusively, so neither write follows a final link;
- the new manifest contains only current assets whose managed ownership is
  established, plus refused retirements still awaiting repair, so repeating
  refresh is idempotent;
- a needed manifest write that hits EROFS/EACCES (immutable or shared global
  root, sandboxed runner) records a warning and continues. Read-only commands
  such as `orbit task show` must not fail closed on that maintenance write.
  Malformed manifests, unexpected `asset_kind`, and non-permission write
  failures (ENOSPC, EIO) stay rejected. A writable directory whose embedded
  digest changed still refreshes the asset and writes the manifest
  ([ORB-10840]).

This means a manifest-aware upgrade cannot leave a retired managed activity
with removed tool grants—or a retired managed job with removed actions—in the
catalog. Legacy files whose history cannot be proven remain operator-owned:
Orbit will not guess from their names, and the warning is the recovery contract
for installations predating managed provenance.

#### 4.1.1 All five artifact kinds, and the standing doctor surface

After [ORB-10800] / [All five definition-artifact kinds carry managed provenance, and doctor reports it](./4_decisions.md#all-five-definition-artifact-kinds-carry-managed-provenance-and-doctor-reports-it), the same mechanism governs all five definition
artifact kinds. Skills, auto-tasks, and routines previously used an additive
seeding path that skipped existing files and retired nothing, so a default
dropped from a release stayed on disk — and dispatchable — in every existing
workspace.

Two generalizations made that possible. `reconcile_managed_assets` takes a
layout: manifest keys are `<name>.yaml` stems for the four flat catalogs, and
*relative paths* for skill directory trees, so `orbit-task/references/review.md`
is managed independently of `orbit-task/SKILL.md`. And the recorded digest is
always taken over the **rendered** document, which is what gives honest
provenance to the two kinds that substitute placeholders before writing —
routines (host id, workspace-scoped name) and skills (`ORBIT_ROOT_TOKEN`).

`orbit doctor` reports one row per kind, classifying each artifact as *faulty*
(fails to load), *deprecated* (digest proves Orbit wrote a default no longer
shipped), or *stale* (an Orbit-written copy of an older release, or an untracked
file occupying a bundled default's name). Classification reads the manifest
only, never loader precedence — precisely because precedence is *not* uniform
across kinds (§4 above): skills merge workspace-over-global while activities
keep shipped defaults authoritative. Provenance of the file Orbit wrote is the
same question for every kind.

Workspace-local activity files that fail to parse — the stale-copy case, such
as a copy of a bundled activity a release retired or one declaring a removed
key like `trustedHostExecution: true` — are isolated at catalog load rather
than failing the whole catalog: the runtime withdraws that one file, logs a
warning naming its path and the remedy, and records it unavailable with the
parse error, so unrelated jobs still build and run while a job referencing
that name is refused with the same named error (`ActivityUnavailable`).
The withdrawal reserves the name against lower-precedence layers loaded
afterwards: plugin activity files (and any later `prefer_existing` layer)
with the same name are skipped rather than reviving the name, so the job
keeps failing with the workspace-local parse error instead of silently
running a different implementation. Entries already loaded from an
authoritative explicit or global layer before the stale workspace file is
seen are untouched — the stale file neither displaces them nor records a
withdrawal for that name — and unrelated activities from every layer keep
loading. Global and explicit catalog layers stay fail-closed, and duplicate names
inside one directory remain a hard error. `orbit doctor` reports the same
stale file as an activity fault with its path and the fix-or-remove remedy.

Older workspace initialization also materialized copies of still-shipped
activities and jobs under `.orbit/resources/`. Every writable runtime open
(including direct registered-checkout composition) now refreshes those copies
against the binary's embedded defaults when their bytes match their recorded
managed digest. This pass is independent of the host-global defaults stamp.
`orbit workspace sync` performs the same pass, and `--check` reports it without
writing. It only refreshes existing tracked files: it never creates missing
workspace catalog defaults, adopts untracked files, or changes opt-outs.
Tracked files whose activity or job is no longer shipped are retired by their
recorded digest: unmodified files are removed, while modified files move to the
catalog's `.retired-managed/` area and sync reports the destination. Modified
copies of still-shipped defaults and user-authored definitions keep their bytes
and provenance.
An unreadable legacy manifest or denied refresh warns without preventing
unrelated jobs from opening; explicit sync returns the repair error. Doctor
checks these workspace manifests too, naming an unmodified stale managed copy
and the writable-path / `orbit workspace sync` remedy if refresh could not
persist. Observation-only and foreign-generation runtime opens do not refresh.

Activity *fault* detection is the exception: it walks every production catalog
directory (env override, global managed tree, workspace `.orbit/resources/activities/`)
and applies the same `load_activity_catalog_asset` + tool-policy validation catalog
construction uses, so a workspace file that fails job
dispatch cannot be reported healthy. Retired `spec.backend: http|auto` findings
name the rejected field and require a manual edit. The scan stays confined to each
configured catalog directory (which may itself be a link): links below it and special
files such as FIFOs are reported rather than followed or read.

`orbit doctor --fix-stale-artifacts` retires only deprecated artifacts whose
digest still proves Orbit wrote them, preserving locally modified ones under
`.retired-managed/` rather than deleting them. Faulty and user-authored files
are reported and never touched by that flag. Retirement skips any asset with a
symlink or non-file component beneath its managed catalog, before reading its
bytes; doctor reports the linked component and keeps its manifest provenance
so a later pass can retry after the operator repairs the path. A
workspace-authored fault is a
`Warning`; only an unloadable *shipped default* is an `Error`, which keeps the
`orbit doctor` exit code stable for existing cron and CI callers.

Direct single-activity runtime helpers:

1. Read YAML from disk.
2. Parse via `load_activity_asset(...)`.
3. Build audit sinks and run id with `system` as the v2 envelope `agent_identity`.
4. Dispatch the concrete `ActivityV2Spec`.

Job runs:

1. Read YAML from disk.
2. Parse via `load_job_asset(...)`.
3. Build the activity catalog from seeded/workspace activity directories.
4. Resolve every `target: activity:<name>` into a concrete `TargetStep` and resolve any job-level or step-level `recovery_activity` into a cached activity spec.
5. Build audit sinks and run id with `system` as the v2 envelope `agent_identity`.
6. Execute the normalized `JobV2`.

Activities execute only through jobs (`orbit run job` and the workflow aliases under `orbit run`); there is no standalone activity runner [T20260426-0047]. `orbit job list` inspects the job catalog.

Some module comments still describe older phase ordering; the authoritative behavior is the orbit-core call path in `crates/orbit-core/src/app/run/pipeline/exec/entry.rs`.

Seeded direct shipment workflows (`task_local_pipeline` and `task_pr_pipeline`) opt into recovery activities on specific steps. Most use `step_failure_recovery`; after [ORB-11281], the PR pipeline's `sync_base` checkpoint instead uses `pr_conflict_recovery`, and [ORB-11488] extends that same typed leaf to `complete_pr`. The completion path acts only when GitHub reports `DIRTY` under retained `completion: done` authority, or under `--auto-fix` repair authority: a review-only `auto_fix: true` run's leaf admission then also requires the conflict repair the watcher recorded in the pull request's auto-fix ledger for this run on the stopped rebase's original head, and that run keeps `completion: review`, so it never merges [ORB-35410]. It verifies that the task branch still equals the published SHA, fetches and pins the PR base, and invokes the existing `git_rebase` boundary. Only actual unmerged index entries produce `RecoverableVcsConflict`; the executor retries `complete_pr` once after recovery, recognizes the recovered pinned rewrite through the original published SHA, lease-pushes the same branch, and continues polling the same PR. A base advance after a certified recovery is chased as described below rather than refused. A changed remote task branch, exhausted recovery episode, missing completion authority, fetch/push/auth failure, protection or review/check refusal, or any other VCS diagnostic remains untyped and cannot invoke the agent. The typed recovery envelope carries the original and target base SHAs plus conflicting paths, bypasses ordinary retry, and permits one recovery-crew invocation followed by one executor-owned retry of the same deterministic step per conflict stop. After [ORB-14332] a multi-commit candidate whose rebase stops again on a later commit is not refused: the host continuation keeps the resolved progress, certifies nothing, and leaves the rebase stopped at the new pick; the retried step reports that stop as a new typed conflict pinned to the rebase's own `onto`, and the executor dispatches `pr_conflict_recovery` again, at most four rounds per failure and only while each retry reports a different stop (the stopped pick, a new base, or new paths), after which the step fails like any failed post-recovery attempt. Activity routing accepts a rendered `crew` after [ORB-10622], a `crew_config_key` that asks the host to resolve configuration, or the run's resolved crew when neither is present. [ORB-11242] adds one gate on top of that selection: a run whose input carries `allowed_crews` refuses to dispatch any activity whose *resolved* crew is outside it. An activity input that sets `required_provider` adds a second gate on the same resolved crew: a crew whose provider differs is refused before launch with an error naming both providers, and an empty `crew` alongside it refuses instead of falling back to the run's crew [ORB-37945]. Recovery activities and the task pilot name their crew source with `crew_config_key`: step-failure and PR conflict recovery draw from `workflow.purpose_crews.failure_recovery`, falling back to `workflow.medium_complexity_crews` while that pool is unset; the pilot draws from `workflow.purpose_crews.task_pilot`, falling back to `workflow.low_complexity_crews`; and final recovery draws from `workflow.purpose_crews.final_recovery` (its persisted `crew_config_key` keeps the spelling `workflow.final_recovery_crews`). Each draw keeps the pool's weights, skips disabled and provider-limited crews, and is frozen per key in run state; an empty complexity pool falls back to `workflow.default_crew` and the frozen record says so. A draw for an activity whose input carries the inspection fields (`inspection_revision` and `partition_index`, the task pilot) keeps only crews whose provider has a CLI runtime and whose executor declares `inspection_args`, passes to the next tier and then the default crew when a tier has none, fails with `inspection_crew_unavailable` before dispatch when the default cannot inspect, and names the filter in the frozen record's source [ORB-15792]; no provider is named in code. The retired `workflow.system_crew` key and an undefined `crew: system` resolve through the medium pool with a warning [ORB-15663]. The same allowlist gate applies to the resolved crew. Higher-level orchestration workflows do not enable recovery because replaying child dispatch or planning orchestration is not a safe leaf action.

[ORB-11982] narrows what that completion step is allowed to call delivered. The same `head`, `base`, and `published_head_sha` checkpoints that authorize conflict repair also pin the pull request the run may complete on, and the pin follows the one rewrite a bounded repair produces. Completion refuses a pull request whose head branch or base branch no longer matches those pins, before any merge is requested; refuses a merged state whose head is not the pinned candidate or that names no merge commit; and refuses a provider answer that reports a merge timestamp while still calling the pull request open or closed, which is the F2026-09-102 shape where a task reached `done` with its PR open. The evidence that did permit the transition — pull request, branches, merged head, and landing commit — is written to the activity output and named in the durable authorization note, so task history distinguishes an evidence-backed automatic completion from any other writer of the same transition. A protection or required-check refusal additionally reports locally measured candidate/base ancestry when available. Ancestry alone cannot establish which merge CI tested or distinguish stale CI from a failure against the current merge.

Typed `DeliveryRefusal` decisions cross the engine/common/core error boundary
without being flattened into message text. `HeldFailure` classifies their
stable diagnostic codes, so delivery steps stop `held` and the gate and auto
success guards pass them. `delivery_origin_unavailable` is raised only by the
pre-admission `worktree_setup` boundary: a bounded transport fetch failure, or
a fetch-lock timeout followed by a bounded origin probe that confirms
transport unavailability while every task being admitted is still in backlog.
Those tasks remain there for a later admission. If a task is already in progress,
ordinary run failure handling applies (or claim settlement for a claimed leaf)
instead of an unresumable hold.
`delivery_dependency_not_delivered` is raised at the same boundary, when a done
dependency's commits are on other refs than the base and every task is still in
backlog; backlog selection withholds such a task (`dependency_not_delivered`)
until they reach the base.
Authentication, permission and missing-ref failures keep their ordinary failure
behavior. The named outcomes and exclusions are in
[delivery refusals](../../config/30-validation-holds.md#delivery-refusals-are-held).
The existing action records remain authoritative for task and repair state;
these decisions bypass retry, recovery and the terminal failure handoff.

[ORB-16339] A freshly pushed head reads `BLOCKED` for a few seconds before the provider queues its first check run, so neither the status rollup nor the required-check read names anything yet. Completion therefore reads the current effective branch policy for that exact head (the authenticated current-gates read a base update is held to) before it treats a `BLOCKED` head with no failed and no pending check as refused. A required check that policy names and the head has not reported in any state keeps completion waiting within its existing deadline; it merges only once the provider reports the pull request mergeable, and a check that never appears ends the wait at that deadline with a timeout naming it. An absent check is never treated as passed. When that policy cannot be read, completion without auto-fix waits at most the four unsettled polls auto-fix already grants before the ordinary refusal. A failed check and an outstanding review stop as before. A `null` rollup, which GitHub reports for a new head before any check run exists, reads as an empty rollup and so waits in the same way; only an absent or malformed rollup is unreadable and stops as before [ORB-30362]. A reported-but-running policy-required check keeps completion waiting within its existing deadline even when nothing is unreported [ORB-21458]. A `BLOCKED` head whose readable policy names nothing missing or pending and whose every reported check explicitly succeeded is re-polled for at most the same four polls, within the existing deadline, because the provider merge state can lag behind checks that have already passed; it still stops as before after that bound and is never bypassed [ORB-22350]. A `BLOCKED` head whose readable policy names nothing missing, pending or failed but whose rollup still reports a running check that policy does not require stops completion without auto-fix at once as `delivery_requirements_unsatisfied`; only owner landing keeps polling on that shape within its budget, and completion on such a head never arms auto-merge. Completion with auto-fix on the same shape keeps its own bounded wait of up to four polls before it stops the same way [ORB-22486].

Prerequisite snapshots retry transient unavailable evidence (not reported yet, or a garbled read) within the same absolute completion deadline, waiting 5 seconds and then doubling up to the caller's poll interval (30 seconds by default) between reads. A cause no retry can clear (a list over 100 entries, a ruleset or branch rule shape the reader does not accept, a review decision that is neither approved nor absent) is returned at once; the snapshot reader classifies each permanent cause where it arises. Each attempt authenticates the whole snapshot again; no partial snapshot authorizes a mutation. Persistent unreadability retains its original diagnostic at deadline exhaustion. Provider transport, credential and permission failures keep their existing classification and recovery policy.

The blocked-task recovery backstop freezes its final-recovery crew draw in
the recovery run's state. Its activity's `run_id` retains the originating
failed run as evidence; the executor injects the executing recovery run as
`job_run_id` before crew resolution and dispatch. That identity takes
precedence for draw persistence. Run IDs are machine-local: when the task's
`job_run_machine` names another machine, preparation never reads that ID
from the owner's run store, even if an unrelated local run shares it. It
names the execution machine and uses the failure settlement recorded in
the task's execution summary, falling back to the block history note if
the summary is empty. Local bindings and legacy records without a machine
binding continue to resolve local run state. Task crew projections,
activity attribution, incident diagnosis, completion checks, and CLI resume
guidance apply the same machine check to task-derived run lookups.
The agent can inspect additional owner-side task comments and artifacts for
preserved candidate evidence. When the failed run ran here, preparation also
names its retained worktree and changed paths, read with optional Git locks
off, and the backstop's input lists only the decisions it applies (no
`resume`). The backstop applies the typed decision under the recovery run's
identity, names the retained candidate in any escalation, and removes its
detached base checkout.

Recovery preparation creates an empty, ignored `.orbit/` directory in that
checkout before launching the agent. Managed task worktrees already create
this root through `.orbit/tmp` scratch setup. Seeding the root gives
Bubblewrap an existing inode for its read-only bind and macOS Seatbelt the
same denied subtree. No runtime stores are copied, and failure to prepare
the root stops the launch. Both backends resolve recovery's profile against
its own checkout and append its `.orbit/**` deny after policy exceptions
and runtime/provider conveniences. Recovery retains source writes while its
local Orbit stores stay read-only. The existing `.orbit/tmp/**` exception
remains writable for required artifact uploads; subsequent policy denies,
including `.env` globs, still constrain scratch. No other local Orbit store
or config exception is re-allowed.

The host-prepared recovery checkout also uses the managed sandbox path:
Bubblewrap's post-run guard catches future filename denies such as
`**/.env`, which a direct invocation cannot enforce with mounts alone.
A new match fails the step, except under the run's `.orbit/tmp` scratch
(resolved before the provider starts): commit never includes scratch, so
the guard removes the match there and records it as a denied modify.
Seatbelt enforces those dynamic filters in the kernel; the common checkout
boundary guard still checks the assigned and primary checkouts after the
agent exits on either platform. Recovery does not acquire task-worktree
ownership or delivery transitions. Recognition requires the exact checkout
directly beneath the recovery pool, excluding the pool itself and aliases
outside it. Direct Bubblewrap calls still refuse absent write-deny roots;
macOS kernel coverage checks both absent and prepared roots, including file
creation, modification, and moving the root aside to replace it.

Task-pilot source inspections use each CLI's own native file-read and command
tools independently of the Orbit MCP tool list; every inspecting run gets one
generic instruction naming that surface. Core names no provider here: an
executor declares `inspection_args`, the arguments that turn those tools on
(the shipped Codex executor enables its shell and unified exec features, and
the shipped Claude executor declares none beyond its `--tools default`), and
dispatch appends them. An installed executor that omits the field takes the
shipped default's declaration of the same name. Inspection draws keep only
crews whose provider has a CLI runtime and whose executor declares the field
[ORB-15792], passing to the next tier and then the default crew, and the
frozen draw names the filter and the crews it skipped; with no such crew the
activity fails with `inspection_crew_unavailable` before dispatch. That refusal
is typed end to end (`OrbitError::InspectionCrewUnavailable`,
`DispatchError::InspectionCrewUnavailable`,
`StepFailureCode::InspectionCrewUnavailable`), so the failed step records the
code and the pilot's failure classification reads it; a step recorded before
the code existed is still read from its message. An explicit
or run crew that still reaches dispatch with no declaration, a provider with
no CLI runtime, or a profile other than `reviewer` fails before allocating the
inspection checkout or starting a provider session with the non-retryable
`InspectionToolsUnavailable` configuration error. This also applies to
non-Git pilots (`inspection_revision: null`). Read-only is the `reviewer`
profile's boundary, not the provider's. The inspection checkout's scratch
directory, where a provider that reads its prompt from a file finds it, is
listed in the checkout's `.git/info/exclude`, so the post-run cleanliness
check never counts the host's own files, whenever they are removed. What
proves an inspection happened is the result's observed-revision proof: the
pilot reports `observed_revision` (`git rev-parse HEAD`) and `observed_tree`
(`git rev-parse 'HEAD^{tree}'`) from its checkout, and apply refuses the
partition — feeding the repair loop, as any validation error — when either
is missing or the tree is not the pinned revision's tree, recomputed
host-side with the shared commit-id and tree helpers. Hex case is
normalised, since Git accepts either. The envelope carries the revision,
which a blind result could echo, but never its tree. A null
`source_revision` (non-Git workspace) skips the check. Each prepare step
stamps its checkpoint `inspection_proof_required: true`; a run prepared
before the proof existed, still in flight across an upgrade, carries no
stamp, and its results are checked only when they report a proof. Finding
verification applies the same proof per partition. Escalation triage passes
it on each pilot-warning `orbit.task.block_triage` decision: while a live triage run holds
the task, the tool requires that run's proof (or, for a non-Git run,
`source_revision` null and no observed values) and refuses before recording,
proposing or requeueing anything. It validates the action, subject and task
before reading the proof, so a malformed call spends no `git` process. The pilot contract's
`partition_index` and `inspection_revision` fields select this preparation;
other source-inspection activities retain their own provider/tool contracts. Native commands
remain inside the same reviewer filesystem sandbox; the pilot uses them only
to read files and inspect with git/rg, never to build or validate a repair.

The other checkout callers do not need this preparation: delivery and
step/final-recovery activities reuse managed worktrees; source inspections
create standalone repositories and require the read-only `reviewer` profile,
so neither backend grants source writes. Managed `proc.spawn` inherits its
worker's Bubblewrap/Seatbelt boundary without adding Landlock. On Linux,
Landlock confinement is the separate plugin backend boundary
(`spawn_under_linux_landlock_boundary`), which handles reads, writes, and TCP
for all confined plugin backends, whether invoked directly or brokered.
Brokered backends additionally pass caller read exclusions into that boundary;
`proc.spawn` does not use it. That boundary creates
absent concrete write-grant roots before binding them and carves out absent
read exclusions. Brokered
plugin admission drops a write root containing an exact/subtree caller
exclusion even if the excluded `.orbit/` root is absent. Future wildcard
exclusions are a separately reported Landlock limitation, not an absent-root
mount refusal; no Landlock behavior change is needed for this recovery fix.

Both shipped PR pipelines request an authenticated `pr_prepare` output and
pass the complete prepare output, including its certificate, to `sync_base`.
A persisted output from before certificates existed still renders and retains
the ordinary pinned refusal; missing evidence authorizes no automatic refresh. The ordinary `git_rebase`
stale-pin equality refusal remains authoritative for direct invocations. At
that exact refusal, a certified delivery may replace its preparation through
host-owned recovery: the host rechecks the live run, task lineage and assigned
worktree checkpoint, unchanged branch, candidate and remote lease, cleanliness
and absence of a rebase. It observes Git again using the certified base/sync
mode, requires the same base ref and a strict descendant of the previous pin,
and issues a new preparation. No caller-provided replacement SHA is accepted.
If conflict recovery already rewrote the candidate, refresh authenticates that
exact HEAD with the same recovery-checkpoint provenance checks as synchronization
and pins it for every subsequent candidate check. The replacement certificate
records the recovered HEAD as `head_sha_before`, while `source_preparation`
retains the original candidate identity. A base that advances after certified
conflict recovery can therefore be retried without discarding its resolution;
an unexplained rewrite still refuses refresh.

One run may reserve at most two fresh preparations in `sync_base_preparation`,
within one signed 120-second deadline starting at its first refresh. All fetches
and reads in a refresh share its remaining subprocess deadline; the ensuing
rebase retains its normal timeout and owned-rebase cleanup. Host reservations
survive retries, and missing or altered advisory evidence fails closed. The
original refusal and the old/new-base trace are retained in each certificate;
exhaustion reports both. Each preparation also has a separately named durable
artifact under `validation/<run>/preparation/<step>-<attempt>.json`. Neither
previous preparation nor historical failure evidence is edited.

A fresh preparation feeds the ordinary pinned rebase. A real conflict uses the
same authenticated replacement pin in the recovery leaf and its retry; an
absorbed candidate uses existing certified no-diff settlement and captured
validation. Successful synchronization still proceeds through the captured
exact-candidate validation, review and lease-checked publication. This recovery
never dispatches a source-repair agent. PR completion prepares its own published
candidate and base on each attempt; it retains its published-head, review and
base-chase contract rather than inheriting the pre-publication preparation.
Preserved-failure resume likewise retains its independent ownership and bounded
re-preparation checks; it does not edit any earlier certificate.

Conflict recovery projects the failed target's rendered task IDs and assigned
worktree into its own input. `repo_root` defaults to that same assigned path,
and `failed_step_input` retains the candidate branch, the original
publication (`head_sha` / `published_head_sha`), and other phase checkpoints.
The host nests `authenticated_published_head_sha` for the leaf: the stopped
rebase's pre-rewrite HEAD. Completion recovery sets it by walking the
host-recorded contiguous auto-fix chain from that publication; `sync_base`
sets it to `head_sha`. The leaf does not infer a head from the live branch.
Admission recomputes the chain and does not read the pin. The run ID comes
from the executor. This lets normal task-context loading, worktree-pair
validation, and sandbox preparation use the
same assignment as the failed step; no primary-checkout fallback is needed.
System-crew selection still enforces the original run's crew allowlist.
The dedicated conflict-recovery leaf edits conflict files only. Its managed
sandbox deliberately retains the read-only linked-worktree Git metadata
boundary: the leaf does not stage, abort, continue, or restart a rebase. After
a successful terminal invocation, the host-side worktree boundary rechecks the
live run and task owner, retry-lineage worktree checkpoint, prepared branch,
original HEAD and merge base, stopped-rebase metadata (whose `onto` is the
pinned target SHA), and exact unmerged path set. It rejects incomplete conflict
repairs, stages the authenticated conflict set and companion edits, and runs one `rebase --continue`. A later conflicting
pick preserves the stopped rebase for the next bounded recovery round described
above; a changed or cancelled owner refuses recovery. A completed continuation
requires target ancestry and either a remaining candidate commit or the
authenticated absorbed-candidate settlement described below. Terminal handoff
retains the failure and preserved candidate/PR evidence. Ordinary providers
still cannot move HEAD; primary-checkout drift checks apply to recovery too.

After [F2026-10-237], a conflict file repaired before the recovery invocation
counts as repaired. Final recovery repairs a stopped rebase's conflict files
without Git writes and resumes; the retried `sync_base` reports the same stop,
and the next `pr_conflict_recovery` may have nothing left to change. Its
earlier repairs are adopted when they no longer hold what Git left at the stop:
no `<<<<<<<`/`>>>>>>>` hunk remains, and, where Git could not merge text (a
side is missing, as in modify/delete, or a side is binary or `merge`-unset), the
content is not just the side Git left. A path Git would have written but that is
now absent is a deletion resolution. A symlink or directory in the way is not
adopted. Unstaged tracked repairs present when the invocation starts join the
continued commit as companions. Untracked files that predate the invocation and
host-owned `.orbit/` state stay out of it. Admission also requires HEAD to keep
a stopped rebase's shape (detached, descending from `onto`), so an earlier
actor that re-attached or moved HEAD is refused before the provider launches.
Every other check is unchanged: the metadata, ownership, index and unmerged-set
checks, and `git diff --check` over the whole conflict set. Where Git left
one side of a non-textual conflict, an earlier resolution that keeps exactly
that side looks the same as an untouched conflict, so content alone still
refuses it as unrepaired.

After [F2026-11-277], a modify/delete conflict whose correct resolution keeps
one side unchanged (or deletes the path) is adopted through an authenticated
resolution intent instead. Before dispatching `pr_conflict_recovery` the
executor names a fresh slot under the canonical worktree's
`.orbit/tmp/rebase-resolution/`, created one real directory at a time, in the
leaf's input as `resolution_intent {path, schema_version, run_id,
failed_step_id, attempt, nonce, target_base_sha, task_ids}`; a worktree that
does not resolve gets no slot. Admission binds that slot into the in-memory
checkpoint only when it names this run, failed step and pinned base at its
exact allocated path and nothing is there yet. The leaf writes
`{…bindings, resolutions: [{path, resolution: keep_candidate |
keep_target_base | delete}]}`. After the provider exits the host reads it
without following links (a regular file, at most 64 KiB, unknown fields
refused, every binding equal to the slot's, no path named twice); a missing
file is no intent and an invalid one refuses continuation. Each entry must
name an authorized, non-host-owned, non-regenerated conflict path that is a
modify/delete conflict (exactly one of stages 2 and 3). `keep_target_base`
(stage 2) and `keep_candidate` (stage 3) require that stage to exist as a
regular file, and the worktree to hold that exact blob and executable bit as
a regular, marker-free file; `delete` requires the path to be absent. Any
mismatch refuses the continuation, and every later check (metadata, ownership,
unmerged set, `git diff --check`, staging, `rebase --continue`, completion) is
unchanged. Content conflicts, including binary-ancestor and custom-driver
stops, are never adopted by an intent. Final recovery that repairs such a
stop and resumes its rebasing step makes no host repair commit while the
checkout is a rebase stopped on unmerged entries with HEAD detached: the
resumed step reports the stop, and this continuation completes it. Any other
dirty checkout without its symbolic branch is still refused.

After [DANI-10439], the base ref itself is not part of that identity. A linked
worktree shares remote-tracking refs with every sibling checkout, so on a busy
integration branch `origin/<base>` has usually advanced past the pin before
the leaf even starts; requiring the ref to still equal the pin turned the
common case into a guaranteed failure. The leaf instruction lists only the
identity checks that remain (cancelled run, task refusing writes, checked-out
branch or pre-rewrite HEAD mismatch against `authenticated_published_head_sha`,
missing completion authority) and treats the repository gates as advisory:
`make ci-fast` / `make ci-lint` outcomes are
reported in the result's `gates` field, and only a failure involving a
resolved path is the leaf's to fix. After the pinned continuation the host
reads the base ref again; when its tip descends from the pin it rebases the
continued candidate onto that tip, so the candidate lands on the newest base
rather than a stale one. A follow-up that conflicts is aborted and the
resolved pinned result is kept. The persisted checkpoint records both
`target_base_sha` (the pin) and `base_sha` (the base the candidate now sits
on); the deterministic `git_rebase` retry recognizes the checkpoint by the pin
it still carries and judges freshness against the landed base, so its output
`base_sha` — which `pr_open`, the review gate, and `pr_complete` consume — is
the base the candidate was actually integrated with. For `sync_base`, whose
retry keeps its pin, a base that moves on again after the host landed the
candidate is still the ordinary stale-pin refusal.

Completion re-pins instead: each `pr_complete` retry fetches the PR base, so
under concurrent landings that base routinely advances between a certified
recovery and the retry. After [ORB-14393] the provenance guard still requires
the certified checkpoint to match the published head, branch, remote lease and
tasks the retry prepared, but a checkpoint whose landed `base_sha` is a strict
ancestor of the newly prepared base is a base chase rather than a mismatch.
The retry rebases the recovered HEAD onto the new base; a clean result is
certified as the step's newest recovery attempt for that base (original HEAD
the published head, `chased_from` the recovered HEAD), so a further retry
reuses it and the guard keeps judging the checkpoint the current attempt
prepared. A conflicting advance is aborted and the rebase redone from the
published head, the shape `pr_conflict_recovery` is admitted on, whose
diagnostic names the earlier resolution. If the replay drops every candidate
commit, it follows the ordinary empty-rebase checks. Only a single-task
`sync_base` with a verified covering commit may settle as absorbed. Completion
refuses the empty branch before it can republish it. The distinct pinned bases
the host reserved attempts for (`RuntimeHost::rebase_recovery_attempts`) bound the
chase: past two chases per step per run, the retry yields the typed
`base_chase_exhausted` delivery hold, keeping the last certified recovery
and the PR in review. The next authorized owner drain adoption pass resumes
the held leaf through its certified checkpoints with a fresh bounded chase
budget [ORB-21441]. The source checkpoint's base counts as the resumed run's
starting base, so resuming never grants a third chase within one run.

The stopped index also contains the candidate's nonconflicting changes. Host
continuation commits those staged paths normally; their disappearance from the
dirty-path map is not unrelated editing. After continuation, tracked state must
be clean and pre-existing untracked contents must be unchanged. Only after all
boundary checks succeed does the host transactionally persist the exact recovered
HEAD, original HEAD/base, pinned target, landed base, branch, task IDs, workspace,
run/step and pre-rewrite remote lease in `PipelineState.rebase_recovery_checkpoints`. This is
recovery provenance, not a successful workflow step. Missing run storage or a
checkpoint write failure prevents recovery success.

The same failed step still executes once after recovery. Reusing a rewritten
HEAD requires an exact host checkpoint; a fresh-looking manual replacement is
insufficient. Once recovery succeeds, a subsequent step error describes the new
failure rather than reviving resolved conflicts. Failure handoff derives conflict
paths from the live stopped rebase, retains the immutable worktree base in its
preservation evidence, and does not infer unresolved paths from an old error after
Git has completed. A resumed run authenticates copied recovery evidence against
the source run and retry lineage before refreshing preparation for that exact
preserved candidate. Recovery checkpoints survive ordinary step checkpoints and
process restart, including interruption before the recovered step completes.
If execution stops after Git changes HEAD but before the host persists verified
completion, there is no authenticated completed-head record: resume fails closed
and requires inspection. It never reconstructs success from the agent's result.

#### Recovery authority is host-only

`PipelineState.rebase_recovery_checkpoints` lives in the run row of
`<global>/orbit.db`. The rows are progress data, not authority. A managed leaf
once held modify grants on that database and its WAL/SHM sidecars, so it could
write bytes that looked exactly like a host checkpoint, and authenticating them
against the same store proved nothing. A leaf now holds no grant on any Orbit
store: its `orbit.task.*` and audit calls reach the host through the run's
broker. The separate certificate below stays the record a resume trusts.

After [F2026-09-063], the record a resume trusts is a separate certificate the
host writes to `<global>/state/recovery-authority/authority.db`. That root
appears in no leaf write grant, and sandbox resolution appends an explicit
subtree deny for it after every convenience grant, alongside the Git-metadata
denies. The subtree form covers the database together with its `-wal` and `-shm`
sidecars, and Bubblewrap binds the root read-only, so it is unwritable through
its own path, unreachable through a symlink alias a leaf builds in its worktree,
and unrenameable as a mountpoint. Removing the `orbit.db` grants alone was
rejected as that fix: at the time it would have broken admitted leaf writes
without making the remaining evidence authentic.

The trusted root is established before any filesystem effect. The configured
global root must be absolute and traversal-free and must already exist; it is
resolved once, without writing, and the canonical result anchors every later
join. Aliasing in the configured root itself — a symlinked `$HOME`, a macOS
`/var` prefix — is a supported operator layout, and anyone able to redirect that
root already owns the run store the authority exists to outrank. Below the
trusted root the tree is created one component at a time, so a symlink standing
in for `state` or `recovery-authority` is refused instead of followed, and the
database and its sidecars are refused when any of them is a link.

The checkpoint location enforces the boundary. Bubblewrap mounts host
entries read-only beneath a private root. A key stored alongside the
checkpoint would still be readable by every leaf with access to that
mount, so a keyed MAC would add no authority.

Each certificate binds the run ID, step ID, recovery attempt, canonical
workspace path, recovered `head_sha`, landed `base_sha`, and a BLAKE3 digest
over the whole checkpoint payload, so an edit to any field — including
`task_ids` and `rewritten`, which the bound columns do not name — no longer
matches.

**Recovery attempts.** One run can legitimately recover the same step more than
once: recovery A keeps its pinned result when the advanced base conflicts
again, the retry correctly refuses the moved base, final recovery resumes from
preparation, and the re-pinned rebase stops again for recovery B. Each admitted
`pr_conflict_recovery` therefore has its own identity. When the boundary guard
admits a stopped rebase, after every checkpoint check and before the provider
launches, it calls `RuntimeHost::begin_rebase_recovery_attempt`. The host
reserves the next attempt number for that run and step in the authority
database (`rebase_recovery_attempt`), bound to the canonical workspace, the
original HEAD and the pinned target base. The guard holds the number in memory
and stamps it into the completion it builds as `recovery_attempt`, so the
payload digest covers it. Neither the provider nor the run store selects it.

Issuance runs in one `BEGIN IMMEDIATE` transaction against
`rebase_recovery_attempt_certificate`, keyed by `(run_id, step_id, attempt)`.
An attempt the host never reserved is refused. So is one a later reservation
superseded, and evidence whose workspace, original HEAD or pinned base differs
from the reservation. Re-issuing identical evidence for the current attempt is
a harmless retry, while different evidence for an attempt already certified is
refused. No certificate row is ever updated or deleted. Verification accepts a
payload only when it equals its own attempt's certificate and no later attempt
of that step is certified. Once B is certified, A's record still exists, but A
no longer vouches for the step: a leaf that replays A's bytes into the run store
gets nothing. The run-store map stays keyed by step and holds the latest
attempt's copy. `recovered_head_checkpoint` checks the certificate before it
consults the source run, so a payload relabelled into another run, step or
attempt, or replayed after a host restart, fails at the first gate. Lineage
and source-equality checks continue to apply behind it.

Interruptions are fail-closed. A reservation whose recovery never completed
certifies nothing and leaves the previous certified attempt current. A newer
reservation supersedes it, so the interrupted identity cannot certify later.
A certificate whose run-store copy failed to persist makes the older copy stale
without replacing it. The step then has no usable evidence until the identical
completion is issued again, and Git has already moved HEAD past the older
copy. This is the documented inspection case below, never a silent fallback to
older evidence.

**Attempt upgrade.** Certificates written before attempts existed live in the
original `rebase_recovery_certificate` table, one row per `(run_id, step_id)`,
for payloads that carry no `recovery_attempt`. That table keeps its schema and
rows, and current code never writes it. A pre-attempt payload still verifies
against it, so a run resumed across the upgrade keeps its certified recovery,
until an attempt of the same step is certified. From then on it is stale and
takes the uncertified path: the rebase is redone from the preserved candidate,
or refused while the worktree is dirty, never reset over local work. A
pre-attempt payload relabelled with an attempt matches no certificate.
Binaries older than this change read only the original table, so they treat
attempt certificates as uncertified and fail closed, never as authority.
Upgrading needs no migration and no store edit, and a downgrade cannot strand
a run in a half-migrated shape.

**Migration.** Checkpoints written before this boundary have no certificate and
are never backfilled — a row in a store the leaf can write is not evidence that
the host wrote it, so blessing old rows would import exactly the forgery the
boundary removes. `recovered_head_checkpoint` refuses an otherwise matching but
uncertified checkpoint with a typed error naming the run and step, rather than
reporting it absent. The operational consequence is bounded: an in-flight run
resumed across the upgrade redoes its rebase from the preserved candidate
instead of inheriting the rewritten HEAD, and a resume that has no other
authority (no preservation commit and no successful workflow commit) fails
closed for inspection. No durable data is discarded; the stale rows remain
readable and inert.

`step.recovery_attempted` retains a bounded, redacted `error_message` and
`failure_phase` when authorization, input preparation, crew resolution, dispatch,
or the recovery activity fails. These optional fields are absent from older
events and successful attempts. Failed attempts supplement the original step
conflict. Successful recovery supersedes that conflict; any failure of the
post-recovery step becomes the returned error and terminal handoff evidence. An
admitted attempt settles its recovery budget even when preparation fails before
launch.

After [ORB-10382], a recovery activity's structured result is **advisory only**, and its `output_schema_json` declares no `required` fields to keep it that way. A `recovery_activity` is a step attribute rather than a step, so it has no step id and no `{{ steps.<id>.output.* }}` template can consume it; `attempt_recovery_activity` gates the executor's single post-recovery attempt on dispatch success and, after [ORB-14152], on the durable decision described below — never on a returned `recovered` field. `pr_conflict_recovery` no longer advertises such a field at all. Its host-side continuation is authorized by the executor-selected activity and authenticated checkpoints, not response JSON. Final success is established when the deterministic `git_rebase` retry verifies a clean index, no stopped rebase, pinned target-base ancestry, and the expected branch rewrite; later push/open/promote/complete checkpoints remain the normal authorities.

After [ORB-10499], an implement invocation can cancel itself once its task stops accepting writes. The executor's single post-recovery attempt re-dispatches the implement step by design, and another actor may move the task to a terminal status while that attempt runs ([F2026-07-174]: the two `implement_one` invocations were serial and deliberate, not a double dispatch). `agent_task_context_json` therefore injects `status` and `terminal` into the `task` envelope (`terminal` mirrors the `update_task` write gate: `Done` refuses every non-comment mutation and `Archived` refuses everything but a bare restore), and `agent_implement`'s instruction opens with a terminal-task precheck that stops before resolving context files and returns `success` with `skipped_reason: "task_terminal"`. Because a task can go terminal mid-run, the contract also requires re-reading status through `orbit.task.show` at each checkpoint where the remaining work is still expensive, and treats a terminal-status write rejection as a stop rather than something to retry around. The guard is advisory in the sense of [L-0115]: the executor still gates on durable state and still pays subprocess startup. An engine-side claim/lock refusing the re-dispatch was rejected as hard-coding a task-lifecycle judgment into the generic step executor, and as ineffective here, since the task was still `in-progress` when the attempt was dispatched.

After [ORB-10306], retry classification and recovery eligibility are separate decisions. `WorktreeIntegrity` still bypasses ordinary retry and backoff, but an explicitly configured step- or job-level recovery activity receives the rendered diagnostic and may run exactly once before the executor's single post-recovery attempt. After [ORB-12467] that diagnostic is bounded before it enters the recovery input: `error_message` and the serialized `failed_step_input` each keep a head, a tail, and a marker naming the original size and `orbit run show <run-id> --json`, so the envelope stays far below the 1,048,576-character turn ceiling a provider such as `codex exec` enforces. The untruncated text remains on the run's step record; only the copy handed to the agent is bounded. Without configured recovery—or when recovery or that post-recovery attempt fails—the original integrity error is preserved and the executor performs no automatic checkout reconciliation. Other non-retryable error classes remain ineligible for recovery.

After [ORB-10232], `task_pr_pipeline` exposes the PR handoff as ordered durable checkpoints: `commit` (`git_commit`), `prepare_branch` (`pr_prepare`), `sync_base` (`git_rebase`), `push` (`git_push`), `pr_open`, and `promote_tasks` (`pr_promote`). After [ORB-13915], `validate` (`candidate_validate`) sits between `sync_base` and the review gate, and in `task_local_pipeline` between `commit` and `merge`: it runs `workflow.required_validation_commands` on the clean, committed candidate through the same runner, environment, output capture and failure text as `claim_validate`, attaches one log per command to every delivered task (`validation/<run_id>/<n>.json`, the failing one included), and fails the step on the first command that does not pass. `step_failure_recovery` may then repair the candidate; Orbit commits that repair on the task branch (below), and the post-recovery attempt reruns the whole suite on the new head. After [ORB-34199], when `sync_base` rewrote the candidate, `workflow.post_sync_check_commands` run first, ahead of the required list, even when that list is empty; otherwise an empty list with no deferred-sandbox replay is a no-op. The no-diff-expected path skips the remote phases and uses its own promotion checkpoint. Each performed activity returns a `phase` and `decision`, so persisted step output distinguishes work performed on the first attempt from a current/skipped phase or a recovered/reused phase; job recovery audit records the recovery decision around the one retried step. `pr_open` no longer commits, rebases, pushes, or mutates task lifecycle state.

A clean deterministic `sync_base` rebase that drops every candidate commit also uses the absorbed settlement below. The engine requires a single-task `sync_base`, a clean checkout on the synced base, and the same exact-content covering commit evidence; it certifies the result through the host before reporting absorption. Final recovery re-observes that certificate and settles `complete_no_diff` without running candidate validation or dispatching an agent. A rebase retaining commits follows normal validation. The zero-executed-tests deferral refusal remains unchanged.

After [ORB-14668], a `sync_base` conflict recovery whose continued rebase drops every pick as empty, leaving the branch exactly on the pinned base (or on the advanced tip the host then follows), is no longer refused as an empty branch when the base already holds the change. The host continuation requires content evidence, not path names (after [ORB-14824]): the base the branch landed on must hold the candidate's exact version (mode and blob) of every path the candidate changed, and the covering commit is the oldest commit reachable from that base, and not from the candidate's original base, that holds that version. A base commit that merely touched the same paths, as the commit the rebase conflicted on always did, is no evidence. It certifies the continuation with `absorbed {covering_commit, candidate_paths, task_scope_digest}`; the digest covers the task's title, description and acceptance criteria as they stood when recovery was admitted. When the base holds other content (the resolution discarded the candidate for the base's side, or the change landed alongside further edits to the same files) the continuation is refused as before, naming `absorbed_candidate_refused: no_covering_commit`, and the final-recovery agent decides from the step-recovery evidence. The `git_rebase` retry re-observes that certificate and fails the step with `OrbitError::CandidateAbsorbed`, carrying head, base SHA, base ref and covering commit. The dispatcher and post-recovery wrapper retain the matching `DispatchError::CandidateAbsorbed`; its display and serialized execution error keep the existing `[candidate_absorbed]` diagnostic text, but recovery classifies only the variant; `step.post_recovery_attempt` records outcome `absorbed`, not `error`. Final recovery is admitted as usual, re-verifies the evidence, and hands `RuntimeHost::apply_final_recovery` a `complete_no_diff` for the covering commit without dispatching its activity. The applier keeps its reachability check and the run's completion authority (`review` unless the run holds `done`), and a claimed leaf still only records the decision for its owner. Nothing is published, so no review gate is exempted. Every check is repeated at settlement, and each failure is typed: `no_absorbed_checkpoint`, `stale_checkpoint` (another run, step, task, attempt or checkout, or not the host's current certificate), `rebase_in_progress`, `wrong_branch`, `not_on_pinned_base`, `dirty_worktree` (tracked or untracked changes), `no_covering_commit`, `covering_unreachable` (not reachable from the freshly resolved `base_ref`), `task_scope_changed` and `unverifiable`. A refusal at the retry fails the step with today's empty-branch error and the reason. A refusal at settlement dispatches the final-recovery agent as before, with the reason as `absorbed_refusal {reason, detail}`.

After [ORB-13987], required validation and `local_shell` steps run in an environment the owner resolves itself (`RuntimeHost::validation_subprocess_environment`): PATH and toolchain locators from the owner's login shell, or `workflow.validation_env.path`, over the allowlisted agent environment, so a drain launched from a minimal PATH still finds the user's toolchain. The resolved source (`login_shell`, `config`, `launcher_fallback`) is recorded on each log and step output. A command that fails because a tool is missing carries the typed `[validation_environment]` marker. The executor skips step and final recovery for it, maps the failure activity's `error_code` to `validation_environment`, and `pr_failure_handoff` blocks the task under `validation_environment_blocked`. The handoff pushes no branch and opens no PR, so `orbit job resume` revalidates the same candidate once the host is fixed; it pushes the candidate only to its durable candidate ref, for a claim elsewhere if the task returns to the backlog instead. Keys and detection: [configuration reference](../../config/05-workflow-validation.md#workflowvalidation_env--the-toolchain-required-validation-runs-with).

After [ORB-16784], a repair that changed only prose need not rerun the whole required list. `candidate_validate` asks `RuntimeHost::validated_tree` for the last tree this run passed the full list on, which Core keeps in the memory of the process that ran it (`RuntimeHost::record_validated_tree`). Agents cannot write that record, so neither run state nor task artifacts can forge a comparison point. When `workflow.unlocked_path_validation_commands` is set and `git diff --no-renames` between that tree and the candidate's tree touches only paths matching `workflow.unlocked_context_paths`, only those commands run. Any other difference, such as a rebase onto a base that brought a code change, runs the full list: the decision is the tree diff, never the agent's account of its edit. A record from another run, task set, checkout or full list does not apply, and neither does one from a claimed leaf, which never narrows or records. A host that lost the record (another process resumed the run) validates in full. Only a full pass replaces the record, so successive prose repairs are compared with code the full list passed. Every log and step output carries `validation_scope {kind, reason, tested_tree, validated_tree, validated_head, changed_paths, …}`. A narrowed output lists only the commands that ran, so completion reuse, which requires the full list, refuses it. After [ORB-34291], the applicable `workflow.post_sync_check_commands` are prepended to whichever commands the decision selected, so a rewritten narrowed candidate runs them first, ahead of the unlocked commands, and a check both lists name runs once at its post-sync position. A candidate that `sync_base` did not rewrite runs only its unlocked commands, in configured order. An empty full list (no required command and no deferred-sandbox replay) never narrows: it records no comparison point and runs no unlocked command, so a rewritten candidate then runs only its post-sync checks. Keys: [configuration reference](../../config/05-workflow-validation.md#revalidating-an-unlocked-path-repair).

After [ORB-16784], a conflict on a `workflow.generated_paths` match is regenerated, not merged. `pr_conflict_recovery`'s input lists the matches as `regenerated_paths`, and the leaf leaves them conflicted. After the leaf exits and the continuation has authenticated the stopped-rebase metadata, HEAD, branch and index, the host writes one side of each match into the worktree (`checkout --ours`, the upstream side while rebasing, else `--theirs`). It then runs each distinct command once in the checkout under the validation environment, and authenticates metadata, HEAD, branch and index again before the usual staging, `git add --all` over conflict and companion paths. A command that fails, times out or leaves conflict markers refuses the continuation like any other refusal. A regenerated path is exempt from the repaired-by-the-provider check and from `diff --check`, which judge hand merges. Files the command rewrites beyond the conflict set join the commit as companions. The certified continuation records `regenerated_paths`. Keys: [configuration reference](../../config/22-workflow-concurrency.md#generated-paths-are-regenerated-not-merged).

After [ORB-14268], an allocated slot with no file written no longer admits the attempt by itself. Just before the provider launches, the executor observes the slot's worktree (the HEAD, index, tracked and untracked fingerprint `git_fingerprint` computes; ignored scratch such as `.orbit/tmp/` is outside it), the tip of the run's `base_ref` (the failed step's own `base_ref` input, else the completed step output naming that worktree), and a secret-safe hash of the complete effective `validation_subprocess_environment`. It observes them again after a successful dispatch. The attempt runs only when one of them differs, and the decision's `detail` names which; otherwise it returns the original failure, except for the narrow check-repair exception recorded in the [ORB-14152] paragraph below. A component it cannot observe never counts as a change. The `external_blocker` verdict carries `blocker: {kind, evidence}` (the implementer's token rules); every `external_blocker` decision must carry one, no other verdict may, and a malformed or mismatched blocker is `invalid`. It skips the attempt and fails the step with `AgentBlocker::step_failure_message` ahead of the original diagnostic: the `[task_blocked_by_agent]` marker and kind for an ordinary kind, so final recovery and `pr_failure_handoff` treat it like the implementer blocker below, or the `[upgrade_pending]` marker for a kind that names an upgrade refusal (`AgentBlockerClass::of_kind`, below), which follows the upgrade-pending outcome: owner runs and claimed leaves share the per-task readmission episode. The first two qualifying outcomes return the task to `backlog` under `upgrade_pending_requeued`; a claimed settlement has phase `revoked` and `last_event` set to that event. The third outcome blocks the task with its candidate kept under `upgrade_readmission_exhausted`; a claimed settlement has phase `failed` and that `last_event`. Owner runs do not spend the separate claim-release budget, which counts qualifying claimed releases only (two in 24 hours). If that budget alone is exhausted, task history uses `claim_release_budget_exhausted` and its note/comment and the claim settlement identify the hold. If the same third refusal exhausts both limits, `upgrade_readmission_exhausted` owns the task hold and settlement `budget_exhausted: true` records the claim-budget cutoff. The readmission episode ends only when the task moves to `review` or `done`, or an operator records `upgrade_readmission_reset`; requeues, probes, waiting and time do not end it. Only an operator may requeue an exhausted task after compatibility is rechecked: `orbit doctor` confirms readiness, then `orbit task requeue <task-id> --reason '<why>'` records the reset if no upgrade is pending and live processes admit the installed binary. See [RB-20](../../runbooks/RB-46-binary-swap-handover.md#in-flight-agent-steps-during-a-binary-swap). The nested `orbit` raises the marker itself: generation admission refuses a process in a managed activity (`ORBIT_MANAGED_RUN_CONTEXT` with a run id) at once whenever an upgrade holds admission, and never lets it record or wait behind a pending switch.

After [ORB-14269], an implementer declares a blocker by returning `blocker: {kind, evidence}` from `implement_one` instead of writing task status `blocked`. A well-formed value (a short `kind` token and non-empty `evidence`) fails that step with the `[task_blocked_by_agent]` marker before retry. Step recovery and final recovery skip it, and the failure activity's `error_code` is `task_blocked_by_agent`. `pr_failure_handoff` returns `blocked_by_agent`: no commit, push, or `[BLOCKED]` PR, and the task is blocked under `task_blocked_by_agent` with the kind in the note. The worktree, dirty or clean, is left as the implementer left it. `orbit.task.update` from that activity refuses `status: blocked`, including a guarded edit. A malformed blocker is ordinary output. Resume does not undo the block. Operator description: [configuration reference](../../config/30-validation-holds.md#agent-declared-blockers-stop-the-run).

After [ORB-25393], the step boundary (`agent_blocker_from_declared_failure` in `agent_blocker.rs`) also normalizes an implementer's exit-0 `status: "failed"` envelope to a blocker when `error.code` is a well-formed, unreserved kind token and `error.message` supplies non-empty evidence. The code qualifies if it contains a `DECLARED_BLOCKER_CODE_WORDS` word (blocker, blocked, contradiction or unavailable, split on `_ . : -`) or is exactly `unresolved_policy_decision` [ORB-25668]. `AgentBlockerClass::of_kind` classifies the kind and the message becomes the blocker evidence. Reserved codes, including the provider classes and `implementation_incomplete` with its continuation path, keep their existing outcomes. Missing or malformed evidence and timeout envelopes keep their ordinary outcomes.

`AgentBlockerClass::of_kind` (in `agent_blocker.rs`) classifies every kind once. A kind that names an Orbit upgrade refusal fails any agent step, not only `implement_one`, under `[upgrade_pending]`/`upgrade_pending` instead of the blocker marker. The words `upgrade` with `admission`, `pending` or `quiesce`, or `generation` with `switch`, mark such a kind. Retry, step recovery and final recovery skip it. `pr_failure_handoff` returns `held_upgrade_pending`, which commits the candidate and carries it to its durable ref with no PR, and `candidate_resume` resumes it. Run finalization ends an owner-local run `held` (`upgrade_pending`, passing parent `pipeline_success_guard`s) and returns the task to the backlog under `upgrade_pending_requeued`, while a claimed leaf's settlement keeps its release-based accounting (`transient`, `upgrade_pending`). [ORB-32026] Both count in the owner's per-task readmission episode (`UpgradeReadmissionEpisode`, read from the task's history and keyed by run or claim), whose third outcome blocks the task under `upgrade_readmission_exhausted` instead; only an operator's requeue after an upgrade-compatibility recheck (`upgrade_readmission_reset`) starts a new one. See [RB-20](../../runbooks/RB-46-binary-swap-handover.md#in-flight-agent-steps-during-a-binary-swap). The nested `orbit` raises the marker itself: generation admission refuses a process in a managed activity (`ORBIT_MANAGED_RUN_CONTEXT` with a run id) at once whenever an upgrade holds admission, and never lets it record or wait behind a pending switch.

After [ORB-14258], a network-inconclusive failure (an HTTP `000`, a curl or DNS error, a TLS timeout) is rerun up to twice, with backoff. A command that still fails is then rerun on the run's `base_sha` in a detached worktree. The base result is cached under a file lock per (git common dir, base commit, command). A base run that is itself network-inconclusive is inconclusive and never cached, so matching network errors on both runs cannot establish a hold. Only a conclusive base run that fails the same way makes the step fail with the typed `[baseline_red]` marker, followed by a `BaselineRedHold` (`base_ref`, `base_sha`, `command`, `run_id`, and `failures`: the failure identities the base output names, or its last lines when it names none [ORB-15374]). Step and final recovery skip it, and the failure activity's `error_code` is `baseline_red`. The run ends `held`, not `failed` [ORB-15202]. `pr_failure_handoff` returns `held_baseline_red`: no commit, branch push or PR, the task is moved to `backlog` under a `baseline_red_hold` history event, and the candidate is preserved and pushed to its durable ref `refs/orbit/candidates/<task>/<run>` on `origin`, so a claim on another host can continue it ([ORB-14905]; a refused push leaves it host-local, which the output and comment say). Run finalization does the same for local pipelines. The backlog snapshot, and an owner's pull admission, exclude a task whose latest status event is that hold until the owner runs the command on a new base tip and it passes; a failing or inconclusive check keeps the task held. `candidate_resume` treats `held_baseline_red` as preserving, so the next run on this host resumes the same candidate. When the base passes, an attributable candidate failure remains a candidate failure for step recovery to repair. In owner `candidate_validate` and claimed `claim_validate` alike, a still network-inconclusive candidate result after the retries is transient when the base passes: the candidate was not judged. A base run the supervisor stopped instead makes the result a validation-environment failure (`[validation_environment]`) on both routes, not transient.

After [ORB-14149], a provider CLI that exits non-zero having reported its selected model at capacity (Codex's `Selected model is at capacity`) in its own stderr, terminal error, or failure frames fails the step with the typed `[provider_capacity]` marker. It is a kind of `[provider_unavailable]`: the executor skips step recovery and its post-recovery attempt, which would only rerun the same model, and skips final recovery, so the failure handoff keeps the candidate for a resume and a claimed leaf releases its claim. The agent's transcript, tool output and Orbit envelopes never set it, and a step's own `retry:` policy is unchanged.

An authentication failure stamped `[provider_unavailable]` (HTTP 401/403 or authentication text the provider CLI wrote) likewise skips step recovery and final recovery. The final-recovery skip is audited as `job.final_recovery_attempted` with outcome `skipped`: another agent cannot sign the provider in [ORB-14262]. A claimed leaf releases the claim, and the drain excludes every crew sharing that provider account, until a declared `auth_probe` re-admits it within the window (without a declared probe it lasts for the rest of the window).

After [ORB-14266], a content-policy refusal is a third typed provider failure, `[provider_refusal]`. Two cases count: a Codex `error` or `turn.failed` frame naming flagged content, and a Claude `result` frame with `stop_reason: "refusal"` or an `is_error` usage-policy message. Only the failing provider's own frames or stderr count. A Claude refusal fails the step even when the CLI exits 0. Each of the three markers is followed by `provider=<name>`.

Step recovery and final recovery skip every provider failure. The failure activity's `error_code` is the marker's name. `pr_failure_handoff` returns `held_provider_failure`: it commits the candidate, pushes it only to its durable candidate ref, opens no PR and writes no task status. `candidate_resume` treats that decision as preserving.

Run finalization moves the task to `backlog` under a `provider_failure_hold` history event whose note carries a typed `ProviderFailureHold` (`class`, `provider`, `excluded_crews`, `machine`, `carried_crews`, `not_before`, `run_id`).

- **Capacity or unavailability** excludes the run's crew. When the failing step ran on another provider, it excludes that provider's crews instead.
- **Host scope** ([ORB-16379]): an unavailable hold names the failing host's `machine` and excludes its crews only there; pull admission reads the hold as the executor's machine sees it. Capacity, limit and refusal holds name no machine and exclude everywhere, as does a hold stored before `machine` existed. A new hold keeps a still-standing earlier hold's crews in their own scope: everywhere-crews move to `carried_crews` under a machine-scoped hold, and machine-scoped crews stay scoped under a new everywhere hold.
- **Host outage**: the crews an unavailable failure excluded are also recorded in the host's `provider_crew_outages` until that failure's backoff ends. Local admission adds every live outage to each task's hold, so one expired login keeps every task on this host off the crew, independent of the held task's status.
- **Refusal** excludes every crew of the provider.
- **Backoff** doubles for recent holds in the last 24 hours, capped at 24 hours (6 hours for a usage-limit hold without a reported reset). Usage-limit growth counts only earlier limit holds on the same provider. A reported limit reset instead sets the deadline, clamped to between 5 minutes and 7 days from now.
- **Admission** (`auto_task_crew_candidates`) draws around the excluded crews while the hold is the task's latest status event and `not_before` has not passed, or while a host outage of the crew lasts. For a usage-limit hold (`ProviderFailureClass::Limit`), a newer gating `event` reading below 100% of the same provider account on this host releases the covered crews from the hold's exclusions (unless another live exhausted gating window covers them) without changing task status; capacity, unavailability and refusal holds are unaffected. When nothing is left, the backlog snapshot excludes the task with `provider_backoff`.

After [ORB-14697], admission also reads the host's `provider_limit_observations` before dispatch. A live reading that is exhausted, or used at or above 90% (or the provider's `workflow.provider_limit_overrides` entry; the threshold is fixed since [ORB-22808]), removes that provider's crews (or its model's) from the draw that follows the hold. An override written `provider:off` leaves every reading of that provider, including a ledger budget reading, out of that draw; the reading is still recorded and shown, and a usage-limit failure still holds the task. It counts until its reset, else for its window's length, or 60 minutes when the length is unknown, or 30 minutes for an exhausted error reading; a newer gating `event` reading below 100% of the same provider account that covers an older `error` row removes that `error` row early. The sweep clock reads Antigravity (`agy usage --json`) directly at most once every five minutes while the host has an enabled crew on it, leaving stored rows unchanged on failed, timed-out or unreadable reads; Claude, Codex and Muse continue to be read after runs. A purpose-sourced task retries the unlimited members of its purpose pool before any complexity-pool fallback. A pool or default task falls back to the unlimited members of its complexity pool, never to the default. An explicit crew waits under `workflow.provider_limit_explicit_crews = "wait"`, as does a usage-limit hold on it, and draws from the pool under `"pool"`. With nothing left, the backlog snapshot excludes the task with `provider_limit`. An explicit run-input crew is not gated; `crew_selection.provider_limit` records the reading. A provider that reports no usage can be given a `workflow.provider_limit_budgets` entry [ORB-14699]: admission then reads its spend from the host invocation ledger as a `ledger` observation, computed on each read, which a live stored reading of the provider overrides.

After [ORB-14152], `step_failure_recovery` records its decision about the post-recovery attempt in a file it writes, not in its final response. Before dispatch the executor asks the host (`RuntimeHost::allocate_step_recovery_decision`) for a slot: Core resolves the failed step's absolute `workspace_path`, creates `.orbit/tmp/step-recovery/` beneath the canonical worktree root one real directory at a time (a link or non-directory component refuses the slot and the recovery, with `failure_phase: "decision"`, before any provider launches), and names a fresh file bound to the run id, failed step id, attempt and a 128-bit nonce. The executor injects `recovery_decision {path, schema_version, run_id, failed_step_id, attempt, nonce}` into the recovery input. `.orbit/tmp/` is already the leaf's writable run-local scratch under the default sandbox and is never delivered, so no profile changes and a claimed follower writes only into its own worktree, with no owner task write. The leaf writes `{schema_version, run_id, failed_step_id, attempt, nonce, decision: "retry" | "not_recovered" | "external_blocker", reason?, blocker?}`, where `blocker` is `{kind, evidence}` and is required on `external_blocker` and refused on every other verdict. Only after a successful dispatch does the executor ask the host to read it back (`read_step_recovery_decision`): every directory on the path must still be a real directory, the file a regular file opened without following links and unchanged between inspection and open, at most 16 KiB, of exactly that shape (unknown fields refused), with every binding equal to the slot's. A verified `retry` is input to retry admission, not an unconditional attempt: it admits exactly one post-recovery attempt, whose own deterministic checks remain authoritative, only once the admission checks below pass. For an admitted `--auto-fix` check repair (`pr_auto_fix_check_repair`) routed to `step_failure_recovery`, a verified `retry` or an `absent` decision with an observed change (including a base-ref or validation-environment change) first binds the repair (`check_scope::bind`). A delivery edit requires a scope record matching the admitted run and head, then is committed under [ORB-14822] before the attempt. If there is neither a delivery edit nor a scope record, `check_scope::bind` records the rerun in the per-PR ledger against the unchanged candidate head and returns `NoEdit`, so the host runs the post-recovery attempt without creating a repair commit. A worktree edit with no scope record refuses. When the scope check or the no-edit ledger write refuses, the step fails with the refusal followed by the original diagnostic, no post-recovery attempt runs, and `decision.retry_admitted` is `false`. A host commit refusal under [ORB-14822] also fails the step without its retry. Both are step failures, not a `RepairDispatched` hold. A verified `external_blocker` skips the attempt and fails the step as the typed agent blocker described at [ORB-14268] above, for a check repair too. For an admitted check repair whose recovery ran and admitted no retry, the caller returns the typed `RepairDispatched` hold (`delivery_repair_dispatched`) embedding the original diagnostic, and the admission stays recorded. That covers a `not_recovered` decision, or an `absent` decision with no observed change, while `step_failure_recovery` left a worktree delivery edit or wrote a scope record; it also covers an unsuccessful recovery and an `invalid` or `unavailable` decision. Ordinary recovery returns the original failure in those same no-admission cases and never holds. The clean no-edit rerun is the exception: when the check repair made no worktree delivery edit and wrote no scope record, a verified `not_recovered` decision or an `absent` decision with no observed change takes the clean-only preflight (`check_scope::bind_no_edit_only`), while a verified `retry` or an `absent` decision with an observed change reaches `check_scope::bind`; either route records the rerun in the per-PR ledger and admits one post-recovery check-rerun attempt on the unchanged head. That attempt emits `step.recovery_attempted` with `decision.retry_admitted = true` while preserving the recorded `decision.status`, `decision.verdict`, and `decision.detail`, and suppresses the no-retry warning. If the no-edit ledger write refuses, the step fails as above with `retry_admitted` `false`. A host without the capability allocates no slot and keeps the legacy retry-on-success. A malformed, stale, mismatched or unsafe file is `invalid` and a read failure is `unavailable`; neither ever admits the attempt. The response's `recovered` field and result content stay diagnostics; an unsuccessful dispatch (including a missing completion frame or `status: failed`) is never read and never retried. Provider-unavailable and validation-environment skips, authority refusals and the sandbox are unchanged, and `pr_conflict_recovery` and custom recovery activities keep the dispatch-success gate. `step.recovery_attempted` carries `decision {status: verified | absent | invalid | unavailable, verdict, retry_admitted, detail}` beside `recovery_succeeded`, which still means only that the activity completed; `step.post_recovery_attempt` records the retried step's outcome, and `orbit run show` lists both `decision` and `retry_admitted` per recovery attempt.

After [ORB-14822], the host commits a step recovery's working-tree repair. The recovery sandbox mounts the worktree's Git metadata read-only, so `step_failure_recovery` edits files and leaves them uncommitted. When it admits the retry of a deterministic step other than `git_commit`, and the run's pipeline already holds a `git_commit` outcome (`phase: commit`), the executor commits every tracked change and untracked path outside `.orbit/tmp/` before the post-recovery attempt. This covers `validate` in `task_pr_pipeline`, `task_local_pipeline` and `task_claimed_pr_pipeline`, whose `claim_validate` step now has step recovery. The commit is authored `orbit[<recovery model>] <recovery@orbit.invalid>` by default, using the recovery activity's resolved model (`orbit <recovery@orbit.invalid>` when unavailable); `commit.recovery_email` overrides the address ([workflow identities](../../config/12-delivery.md#identities)). Orbit commits it under its committer identity, and it follows the [commit-message standard](../../config/12-delivery.md#the-commit-message-standard) with the task type's subject, and carries `Orbit-Recovery-Run`, `Orbit-Recovery-Step` and `Orbit-Recovery-Activity` trailers; the retried step on that head is the evidence. Before staging anything the host refuses, and the step fails without its retry under `recovery_commit_refused:<reason>`, when the repair changes Git or `.orbit` metadata, an environment file or a malformed path (`protected_path`), leaves a symlink or gitlink that footprint widening cannot accept (`outside_footprint`), follows a commit step that skipped a no-diff-expected candidate (`no_diff_route`), or would move a head that a before-PR review attempt was admitted on or settled, bypassing that review (`reviewed_candidate`; a pin on an earlier head, as after a final-recovery `resume`, does not count). The repair stays uncommitted. A recovery before or of the `commit` step leaves the repair to that step; agent steps, whose changes the commit step or review settlement own, and `pr_conflict_recovery`, whose host continuation commits its resolution, are unaffected; a clean worktree retries as before.

After [ORB-10380] / [Pipeline steps consume a base commit pinned at worktree setup, never a moving ref name](./4_decisions.md#pipeline-steps-consume-a-base-commit-pinned-at-worktree-setup-never-a-moving-ref-name), the base a run was created at is a pinned commit, not a name. `worktree_setup` resolves its start point once, creates the worktree at that commit, and emits `base_sha` alongside `base_ref`; both task pipelines pass `base_sha` into `commit`. After [ORB-10519] / [Workflow alone creates shipment commits while dirty failures remain recoverable](./4_decisions.md#workflow-alone-creates-shipment-commits-while-dirty-failures-remain-recoverable), `commit` rejects a ref name in `input.base_sha` and compares the resolved immutable commit directly with HEAD without traversing provider-created history. A mismatch fails as an `OrbitError::Execution` whose message begins `commit_batch_changes: worktree_head_changed for task …` and names the pinned base and observed HEAD; `worktree_head_changed` is a diagnostic label inside that message, not a dedicated error variant, and the public commit action returns the error unchanged. The provider boundary should already have rejected the move. The guard then admits a moved HEAD only through its named exceptions: the durable failure-handoff preservation below, the `no-diff-expected` descendant and `allow_moved_head` routes named in this paragraph, the final-recovery repair receipt, and the before-landing settlement route. After [ORB-24328], `head_matches_settled_review` admits HEAD without a final-recovery repair receipt when a review settlement the gate published for this task records that exact commit as its final candidate and HEAD descends from the pinned base: settlements are read from typed task history. A legacy comment settlement counts only when its stored author is `system`, the host stamp on a system write from before typed history; the display format alone is not provenance, so a comment an implementer or other agent authors does not authorize HEAD. A system comment is still suppressed when its paired typed record exists. The match is exact and provenance-hardened — a legacy hexadecimal abbreviation resolves only to the commit it prefixes, while a symbolic revision such as `HEAD`, an unrecorded HEAD, an extra commit above the recorded final commit, and a recorded HEAD that is not a descendant of the pin all gain no permission. A clean admitted tree returns `already_committed`; dirty edits resumed on top of it are staged and committed as one workflow-authored commit whose parent is the settled reviewer commit. `ReviewSettlementGate::BeforePr` settlements are deliberately skipped, so a before-PR settlement never authorizes a moved HEAD. This is commit admission only, not landing approval: the admitted candidate still runs fresh required validation and fresh review for its tree, and no settlement verdict is reused as that approval. After [ORB-12683] / [ORB-12690], [No-diff-expected tasks bypass repository change gates](../auto-tasks/4_decisions.md#no-diff-expected-tasks-bypass-repository-change-gates)'s `no-diff-expected` tag is not an unconditional changed-HEAD bypass: it proceeds past a moved HEAD only when that HEAD is a descendant of the pinned base (the run's own commits sitting above the pin), so leftover or already-committed work still delivers; a tagged run whose HEAD is not a descendant of the pin still fails closed with `worktree_head_changed`. The empty-stage skip remains when HEAD still matches the pin. After [ORB-14247], that tag also does not hold context locks, and a non-empty stage is still committed: `sync_base` (`git_rebase`) is the conflict boundary, the same recoverable conflict any other shipment uses. The tag does not refuse the diff and does not skip a dirty tree. A claimed leaf differs after [ORB-14791]: its tagged clean stage returns a `skipped_no_diff_expected` checkpoint that names the run and pinned base for the NoDiff handoff, unless the implementer returned a clean-tree report, and a tagged change or moved HEAD is refused as `no_diff_expected_changed` before staging, because the claimed NoDiff route cannot deliver code. After [ORB-13145], an untagged run whose implementation correctly changed nothing is not forced to invent a commit: when the caller sets `verify_already_landed` (as `task_pr_pipeline` and, after [ORB-14644], `task_local_pipeline` do) and HEAD still equals the pin, a clean empty stage is accepted as `verified_no_diff` (`committed: false`, `skipped_no_diff_expected: true`) only with a `no-diff.json` task artifact (`NoDiffEvidence`: schema version 1, this `task_id`, this run or its retry lineage as `run_id`, the pinned HEAD as `tested_head`, a non-empty `reason`, and non-empty `validation[]` of unique `command`, zero `exit_code`, and `log_artifact`) whose captured logs name the same run, HEAD, command, zero exit, and output, and with a clean worktree. Otherwise the step falls back to `already-landed.json` verification, and without either the refusal is still `nothing to commit` and names both `no-diff.json` and `already-landed.json` as the routes (the `already_landed_unverified:` reason prefix is unchanged); a stale artifact of one kind never shadows valid evidence of the other. `pr_promote` and `pr_complete` recheck the live evidence against the accepted checkpoint, as for already-landed work. The failed-outcome gate, `worktree_head_changed`, and committing a non-empty stage run before and unchanged by this path. No failure path stages or resets another checkout. `base_ref` still flows as the moving name to `sync_base` and `pr_open`, which remain the reconciliation with a base that moved.

After [ORB-11456] / [Resumed shipment accepts only its durable Orbit preservation commit](./4_decisions.md#resumed-shipment-accepts-only-its-durable-orbit-preservation-commit), a successful terminal `pr_failure_handoff` is checkpointed separately from successful steps. Its output records the task, handoff run, reused worktree owner, original base, exact preserved HEAD, and whether the hook itself created that commit. Before a resumed implementation runs, the executor compares the checkout with the unchanged worktree `base_sha`. A moved HEAD is accepted only when the task still belongs to the checkpoint owner, the active run descends from the handoff run, the source run's immutable state contains the exact same evidence, and HEAD equals either the hook-created preservation commit or the source run's successful workflow commit recorded at that same handoff HEAD. `git_commit` repeats those checks against the active and source run states before staging. Missing evidence, an unrelated retry, changed task ownership, or any later commit fails without changing HEAD, the index, or worktree files. The original base remains the delivery base and the preservation commit remains in history, so resumed edits become one new workflow-authored commit on top of it. For a published blocked PR (`blocked_failure_pr` / `blocked_conflict_pr`) `pr_open` reuses that PR; a `blocked_pr_refused` receipt instead records a pushed candidate with `pr_created: false` and no `pr_number`, so there is no PR to reuse and a later `pr_open` applies the ordinary publication policy (`pr.missing_required_section` draft/refuse), as for any new PR.

After [ORB-11493], a resumed `task_pr_pipeline` may replace one stale
`prepare_branch` checkpoint when its authenticated terminal handoff says
`sync_base` failed. The executor first proves the exact candidate HEAD, branch,
task owner, immutable source checkpoint, and retry lineage; the PR number is
proved — and matched against the task's GitHub PR ref — only for a published
blocked PR (`blocked_failure_pr` or `blocked_conflict_pr`). An authenticated
`blocked_pr_refused` receipt carries no `pr_number` and needs no GitHub PR ref,
so it resumes on the branch, HEAD, ownership, lineage, and refresh-limit checks
alone. It then
reruns only `prepare_branch`; implementation and commit remain successful
checkpoints and are not replayed. The descendant run's new preparation output
records `resume_refresh` with the handoff run, previous base SHA, attempt, and
limit, while the source run retains its original checkpoint unchanged. The
ordinary `git_rebase` boundary consumes the fresh pin, so a real conflict still
reaches the existing one-shot `pr_conflict_recovery` path and later steps reuse
the same branch and, for a published blocked PR, the same PR (`blocked_pr_refused`
has none to reuse; see the moved-HEAD paragraph above). One preparation refresh
is allowed. A later
`sync_base` failure carrying an already-refreshed checkpoint stops with
`resume_checkpoint_refresh_exhausted`; changed candidate or (for a published
blocked PR) PR identity,
changed/live ownership, unrelated lineage, inconsistent downstream success,
and absent evidence stop earlier. Cancellation admission and the explicit
completion authorization remain owned by their existing Core and `pr_complete`
gates; checkpoint refresh cannot grant either.

The provider boundary now admits only worktree-file changes from an implementation provider. Any assigned HEAD or branch movement is a typed `worktree_content_conflict` regardless of commit count, message trailers, or changed paths; Orbit does not try to prove that provider history belongs to the task. `git_commit` stages the task worktree diff, creates exactly one workflow-owned commit, and returns that SHA. It never enumerates or adopts commits above the pinned base, parses `Agent-*` trailers, or validates a commit against `context_files`. An owner (local) delivery refuses, before staging, any candidate Git would not stage as a regular file or a removal: a symlink, a path with a `.git` component, or a directory such as an agent-created nested repository, which `git add` would commit as a gitlink. The error names the paths and leaves the index unchanged; claimed delivery keeps its own new-path validation. Every delivery commit (owner, claimed, claimed partial snapshot and step-recovery repair) also refuses, before staging, a candidate whose name is not valid UTF-8: delivery stages and records paths by their UTF-8 names, and a lossy U+FFFD name would make staging omit the native path (or address a distinct tracked one) while the rest committed. The error shows each such name with its bytes escaped (`loose-\xff.pyc`) and leaves the index, HEAD and files unchanged; such names under `.orbit/tmp/` are ignored like any scratch.

Host Git children always carry a finite `ExecRequest.timeout_ms`. Light commands default to 30s; `fetch` 60s; `worktree add` and `rebase` 120s. Activity input may overlay those values with `git_timeout_ms` or `git_timeouts` (`default`, `fetch`, `worktree_add`, `rebase`); 0, non-integers, unknown keys, and values above 600s are rejected, and the request never uses an unbounded deadline. A fetch under the shared `orbit-git-fetch` lock is further bounded: each attempt gets at most 15s and the lock is held at most 25s in total across attempts and backoff, so it never outlasts the 30s wait of other lock waiters; a larger `fetch` overlay does not lengthen that hold. This budget also covers the linked-worktree snapshots taken before and after provider execution and the host's authorized rebase continuation. Snapshot stdout and hash-object stdin remain byte-preserving. A timeout raises a typed host Git error and terminates the owned process group; recovery continuation leaves its stopped-rebase metadata in place for diagnosis rather than aborting it. Hook disabling (`core.hooksPath=/dev/null`, `gc.auto=0`, `--no-verify` on commit/push), `core.fsmonitor=false`, `diff.ignoreSubmodules=all` (porcelain status and diff never recurse into a gitlink's checkout, so its own repository config such as a filter never runs on the host) and the cleared VCS environment stay in force. Host Git children use `LC_ALL=C` with no `LANGUAGE` so stderr classification is independent of the operator's locale. Source inspection applies the same locale, hook, maintenance and fsmonitor disabling policy; its shared Git runner preserves an inherited `GIT_CONFIG_NOSYSTEM` only when its value is exactly `1`, which disables system Git configuration, and discards inherited `GIT_DIR`, `GIT_CONFIG` and every other `GIT_CONFIG_*` override, including `GIT_CONFIG_NOSYSTEM` with any other value, leaving repository selection and admitted configuration to explicit argv.

Read-only delivery `ls-remote` probes share a supervisor-timeout retry: up to three attempts, with 250 ms and 500 ms waits. This covers the `git_push` pre-push branch probe, branch freshness lookups (including `pr_prepare`, rebasing, review and completion), and PR head settling reads of both the pull ref and task branch. Each attempt uses the current default Git budget (30 s unless the caller installs an overlay); the default total deadline budget plus waits is 90.75 s per probe, excluding process setup and cleanup. Completed Git failures are not retried. Exhaustion retains the typed timeout and reports the caller's stage, attempts, elapsed time including waits, per-attempt timeout and contention evidence. Local lock evidence comes from Git stderr; the probe acquires no Orbit lock. On Linux, an advancing host IO PSI stall counter reports IO contention during the probe, without attributing it to Git; unavailable counters report unknown. Successful `git_push` outputs record `remote_probe_attempts`, `remote_probe_elapsed_ms` and `remote_probe_waited_ms`, including when the remote head is already current. Each caller keeps its existing SHA parsing and delivery checks. This read retry does not change push refusal or timeout handling.

The private push-recovery confirmation read retains its separate 120 s process budget and stops further mutations on any failed confirmation. It runs within the transient push retry described below, rather than this activity-budget read retry. Worktree GC's publication lookup also remains separate: it is a reclamation probe, and an unreadable origin falls back to preserving the candidate as a rescue patch rather than failing a PR handoff.

Timeout recovery is not conflict recovery and not failure-handoff recovery. A `worktree add` that times out after this attempt registered the path is removed only when the checkout is owned and nothing unique is retained; otherwise the registered leftover is refused with path/HEAD/branch evidence and is never admitted incomplete. An unregistered leftover directory created by that same timed-out attempt is also removed, but only when the path was absent immediately before the add (`symlink_metadata` returned `NotFound`), the registration lookup conclusively returned unregistered, and `symlink_metadata` confirms a real non-symlink directory; if no path remains, the attempt instead reports that it timed out before registration. Either removal still reports the typed `OrbitError::ExecutionTimeout`, including any removal failure details, so the next attempt starts clean. An inconclusive registration inventory fails closed and leaves the checkout in place without owned-worktree cleanup, and a pre-existing unregistered path or a symlink (or other non-directory) leftover is never removed by timeout recovery and never admitted incomplete. Before `worktree add`, `ensure_worktree` atomically quarantines a pre-existing non-empty unregistered real directory directly under the repository's managed worktree root by renaming it to a `.quarantine-<name>-<pid>-<nanos>` sibling (with `-<attempt>` if that name exists), logging both paths with `tracing::warn!`, leaving its contents intact and unrecognized by worktree GC, and then creating the worktree; pre-existing unregistered directories outside the managed worktree root, nested non-direct-child directories, regular files, and symlinks (pointing to an unregistered directory or dangling) remain left in place and refused. Deleted tracked files, dirty files, and extra commits are not completeness failures and are not restored or deleted as a shortcut. A rebase this attempt started is aborted on timeout when provenance matches (`orig-head` / `onto` / `head-name`); a pre-existing or foreign rebase is left intact and refused diagnostically. Unmerged paths still produce `RecoverableVcsConflict` for `pr_conflict_recovery`. `pr_failure_handoff` still preserves the candidate. See [Timeout recovery is not conflict or failure-handoff recovery](./4_decisions.md#timeout-recovery-is-not-conflict-or-failure-handoff-recovery) [ORB-11606].

After [ORB-11639] / [Worktree setup refuses unexplained stale branch reuse before publishing checkpoints](./4_decisions.md#worktree-setup-refuses-unexplained-stale-branch-reuse-before-publishing-checkpoints), `worktree_setup` validates an existing branch or registered checkout against the freshly resolved `base_sha` before admission. A successful setup still means HEAD equals `base_sha`; `base_ref` remains the moving start-point name. An unexplained mismatch fails closed with branch, tip, and requested base, leaves retained commits and dirty files untouched, and does not relabel old candidate history as a new base. Retrying setup without recovering the leftover refuses again. Authorized moved-head (epic `allow_moved_head`) and validated failure-handoff resume keep using the original setup checkpoint at commit/resume time; they are not setup-time branch-reuse escapes. Recovery is operator-led: inspect the leftover, then move the branch aside or delete it only after confirming no retained candidate is needed.

`pr_prepare` is the pre-rewrite authority boundary. It records the exact head SHA, base SHA, and observed remote task-branch SHA before `git_rebase` may rewrite history. `git_push` classifies the remote ref as missing, current, fast-forwardable, remote-ahead, or diverged. Missing refs use normal push; fast-forwardable refs use normal push too, except that a fast-forward carries the exact published-head lease, as a divergent push does, when the candidate branch was adopted or the push names an explicit `lease_remote_sha`, so a branch deleted or rewound after observation is refused; current refs are reused; remote-ahead refs fail closed. Divergence may use force-with-lease only when the persisted preparation SHA still exactly matches the observed remote SHA and `git_rebase` reports a performed or recovery-reused rewrite. The engine-private VCS operation emits a branch-scoped `--force-with-lease=refs/heads/<branch>:<expected-sha>`, so a concurrent remote update rejects the push instead of overwriting it. This is [PR handoff recovery follows job checkpoints and exact remote leases](./4_decisions.md#pr-handoff-recovery-follows-job-checkpoints-and-exact-remote-leases). After [ORB-33115], when an auto-fix check repair's head is authenticated by its run's push checkpoint or the recorded repair publications that follow it (`published_head_in_run`), `publish_local_repair` names that head as `lease_remote_sha`. The lease applies to an ordinary, non-adopted PR branch too, so a fast-forward of that head is pushed with `--force-with-lease=refs/heads/<branch>:<that-sha>`, not as a normal push. A branch that no longer holds the head is refused, not overwritten. A repair can also publish from an adopted head without a publication in the current run: it does not name an explicit same-run lease, and the existing adopted-head publication lease protects the push.

Private branch and candidate-ref pushes allow six attempts for transient remote
failures, with jittered exponential backoff between attempts (10 s doubling to a
160 s cap, about five minutes in all; a step's `forge_retry` input may narrow it).
These include generic remote `(failed)` rejections without policy diagnostics,
`[remote rejected]` refusals for `Internal Server Error`, `Service Unavailable`,
`Bad Gateway`, `Gateway Timeout`, or `missing necessary objects`, `remote: Internal Server Error`, HTTP 5xx,
RPC failures, early EOF, connection resets, and TLS handshake timeouts. A
`(failure)` ref rejection is retried only when accompanied by
`remote: fatal error in commit_refs` or `remote: fatal error in commit_refs_rules`;
the generic reason alone is insufficient. A
`missing necessary objects` refusal means the thin pack named bases the server
advertised and then did not have, which happens while refs are moving. Later
attempts of that push pass `--no-thin`, so the pack carries its own objects
instead of those bases. Other transient retries stay thin. The operation output
records the retry as `attempts` and `waited_ms`; `git_push` copies them to
`push_attempts` and `push_waited_ms`. Authentication, permission,
non-fast-forward, hook, protection, and stale-lease refusals fail immediately,
even when accompanied by a transport error, an internal `commit_refs` failure,
or `missing necessary objects`. After each transient failure,
`ls-remote` checks the exact target ref: if it already holds the intended local
SHA, the operation succeeds without resending the push or consuming the lease
again. A failed confirmation read stops further pushes; a different remote SHA
permits another attempt only within the retry budget, using the original lease.
A branch push whose budget the forge exhausts with transient refusals does not
fail its step: the run ends `held` with a typed `ForgeUnavailableHold` in its
state, bypassing step recovery, final recovery and `failure_activity`, and the
clock resumes it from its checkpoints for two hours from the lineage's first
hold ([stuck job runs](../../runbooks/RB-30-environment-and-provider-holds.md#a-delivery-held-for-the-forge)).
A `forge_retry.window_ms` (at most two hours) keeps a branch push retrying past
its attempt budget, at the backoff cap, until that long after the first transient
refusal; the hold's `held_since` is that first refusal. `task_claimed_pr_pipeline`
sets it, because the clock never resumes a claimed run: the leaf holds its claim
while it retries, and past the window it releases the claim as `transient`
carrying the hold, which excludes neither its crew nor its host [ORB-14634].
A candidate-ref push fails its step as before.

After [ORB-10363], `JobV2.failure_activity` is a terminal, best-effort hook distinct from retry recovery. It receives the merged job input, all completed pipeline checkpoints, the failing step/action, and the structured error; it runs once and never replaces the original failure. `task_pr_pipeline` binds this hook to `pr_failure_handoff` ([Terminal PR shipment uses a job-level failure handoff](./4_decisions.md#terminal-pr-shipment-uses-a-job-level-failure-handoff)). When [ORB-11281]'s bounded conflict repair fails or its deterministic retry still conflicts, this action aborts the stopped rebase back to the prepared branch, commits any remaining candidate, performs non-overwriting push classification, and opens or reuses the same blocked PR. Its body retains original/target SHAs and conflicting paths, and the task stays `blocked` with `pr_conflict_blocked`; it never restarts implementation or loops recovery. After [ORB-17710], a `worktree` failure before its checkpoint returns `no_candidate` and touches neither the task nor Git, because the run never created a checkout; a missing checkpoint after any later step is still refused. Task and run ownership do not prove ownership of a Git rebase: after [ORB-13455] the hook aborts an in-progress rebase only when its `orig-head`, `onto`, and `head-name` match this run's `prepare_branch` head SHA, base SHA, and branch — the rebase `sync_base` started. Any other rebase, including the pre-existing one `git_rebase` refused, keeps its metadata, index, and worktree edits; the hook commits, pushes, and publishes nothing, blocks the task with `pr_foreign_rebase_refused` and the recorded provenance, and returns `foreign_rebase_refused`, which resume never accepts as preservation evidence. After [ORB-35396], a conflict `candidate_resume` handed its repair worker as plain uncommitted bytes (`repair.trigger = conflict`) is never committed or published by the hook: when a named path's worktree bytes hold more `<<<<<<<` / `=======` / `>>>>>>>` blocks than its committed `HEAD` version, the hook commits, pushes and opens nothing, leaves the worktree as found, saves a redacted patch as the `adoption-conflict-<run>.patch` task artifact, blocks the task under `pr_failure_handoff` with the unresolved paths in `conflicts=`, and returns `blocked_adoption_conflict`. The task's `github-pr` reference and the PR's head stay as published, and the decision is not automatically resumable as a candidate; a subsequent authorized `source_repair` targeting either the failed run or the original publisher is admitted under the existing task, lease, and review checks only when checkpoints, V2 audit events, and the conflict worktree (matching `adoption-conflict-<run>.patch`) prove no implementation or publication step ran beyond candidate adoption, preserving the existing PR identity and leaving the conflict checkout intact. Marker text already committed, or a resolved file, publishes as before. A successful recovery continues the original run through push, PR open/reuse, and review promotion. If that run carried `completion: done`, the unchanged verified-merge checkpoint retains the authorization and moves the task to `done` only after GitHub reports the same PR merged.

After [ORB-13907], `JobV2.final_recovery_activity` is a job-level hook that runs between the two: after a top-level step's own retry and step recovery are spent — or skipped, for non-retryable error kinds such as a permanent CLI failure or a tool denial that bypass step recovery — and before `failure_activity`. The catalog resolves it like `failure_activity`, validation refuses an unresolved name, and only the top-level executor carries it; steps inside `parallel:`, `fan_out:` and `loop:` fail into their enclosing top-level step. The seeded `task_pr_pipeline`, `task_claimed_pr_pipeline` and `task_local_pipeline` bind it to `final_recovery` ([Final recovery decides; a deterministic applier acts](./4_decisions.md#final-recovery-decides-a-deterministic-applier-acts)). The hook needs a run that carries exactly one task and an earlier step output naming its `workspace_path`; otherwise it is skipped and audited. The engine then asks `RuntimeHost::admit_final_recovery`, which skips when `workflow.purpose_crews.final_recovery` is `[]` and otherwise records a `FinalRecoveryCheckpoint` in `PipelineState.final_recovery` before the activity is dispatched. The checkpoint holds the idempotency key (admitting run id and attempt), the failed step, the task revision it observed and the worktree's `base_ref`. The revision is the task's status plus a digest of its lifecycle content (fields, scope, crew, relations, transition count and comments not written by Orbit for a run); the applier refuses a decision when either differs, so writes recovery itself may cause, such as a recorded friction or the selectors widened over its repair after the failure, leave the decision standing. Only that recovery's widening is set aside, and only while its selectors stand as appended; a later edit to the task's selectors refuses the decision, including one to selectors an earlier recovery widened. A checkpoint written before the digest existed compares the task's update time instead. That record is what makes the hook at most once per run: admission refuses a run that already holds one, and `orbit job resume` clones the state, so a resumed run never dispatches it again, whatever fails next. When the cloned checkpoint already holds a decision other than `resume`, the resumed run's next failure hands that decision back to `RuntimeHost::apply_final_recovery` instead of skipping.

`JobV2.steering_gate` (`before`, `round`, optional `candidate`) is mid-run steering's promotion gate. With `workflow.mid_run_steering.enabled`, the top-level executor asks `RuntimeHost::steering_gate` before running `before`; outstanding operator steering sends the run back to `round` (run even when its `when:` is false, with `input.steering_round` on its targets) under a durable per-run budget the host admits through `RuntimeHost::admit_steering_round`, and exhaustion blocks the task as `steering_unconsumed`. Its stops bypass final recovery and `failure_activity`. Validation requires `round` to name a top-level step before `before`, and `candidate`, when set, a top-level step before `round`; when that step's output reports `implement: false`, its `source_run_id` goes to both host calls as the carried candidate's baseline run. The seeded `task_pr_pipeline` and `task_local_pipeline` gate `commit`; the claimed local and PR pipelines gate `commit` too, reading the comment log and watermark from the owner and failing closed when it cannot answer. See [mid-run steering §3](../mid-run-steering/2_design.md#3-promotion-gate).

When final recovery returns `resume` with file edits after the candidate's commit, the host adopts them through the same guarded repair commit path as step recovery. The engine first checks that the canonical checkout, task checkpoint, branch and HEAD still match the source handed to recovery and that the candidate descends from its pinned base. Protected paths, non-regular files, a no-diff route and a head already admitted to or settled by before-PR review refuse adoption before staging; the refusal is recorded as an escalation, without a validation retry. Recovery agents retain read-only Git metadata. Before the candidate's commit, the normal commit step owns file repairs.

After host adoption, or when final recovery itself appended a repair commit, the engine supplies an optional `FinalRecoveryRepairCommit` to the host with the decision. Its canonical worktree path and HEADs before dispatch and after adoption come from engine Git observations, never the activity response; only a descendant advance is recorded. The host persists it atomically with the resume decision and stale-checkpoint removal. A repair resumes no later than the job's first deterministic `git_commit` step, so validation and before-PR review judge the new candidate. The batch commit guard accepts only the exact recorded repair HEAD for that task and worktree, with ancestry through the observed prior HEAD to the pinned base. Later HEAD drift, unrelated history and older checkpoints without the optional field retain the ordinary `worktree_head_changed` refusal.

Built-in step recovery (`step_failure_recovery` and `pr_conflict_recovery`) and final recovery receive the failing run's evidence directly: `step_recovery_attempts` contains its recovery dispatch and post-recovery audit records in chronological order, including the activity, outcome, diagnostic and available dispatch or re-attempted step output. Historical records without output remain readable. The records and their collection are bounded with the existing recovery-input limits; oversized string leaves retain both ends.

When all records still cannot fit, step and final recovery keep the newest contiguous detailed records in chronological order within the 64 KiB serialized collection budget, preceded by an explicit summary with the omitted record count, original serialized byte count and full audit reference (run ID and event kinds). The summary groups every attempt by failure signature: failed step, recovery activity, phase, outcome, failure phase and error. Each group includes a SHA-256 identity over those original fields, an occurrence count and a bounded error preview. Signatures use at most three quarters of the collection budget; if readable groups exceed that share, they reduce to hashes and counts. If even those exceed it, the newest groups are retained and the omitted signature and attempt counts point to the same full audit trail. The original audit records are never changed. Evidence that already fits retains the existing representation. Only actual audit or log read failures prevent recovery evidence injection.

`log_tail` contains only this run's bounded, redacted worker-log tail, or an empty string when no log exists. Audit or log read errors follow those same failure paths rather than silently claiming there were no attempts. Custom recovery activities keep their existing input contract. The built-in activities read this input and task/worktree checkpoints; final recovery also uses `orbit.task.show` with `field: "delivery"` and, when the run reached review, the before-PR gate's evidence artifacts. On a claimed leaf, whose task lives on its owner, the run's broker answers that delivery view from the follower's record of the leaf and carries those gate artifacts read-only while the leaf's final recovery is undecided ([ORB-14661]; plugins [specs/agent-call-broker.md](../plugins/specs/agent-call-broker.md) §3). The prompt treats a refused or missing evidence read as a gap, not a stop condition. Their tool policies withhold `orbit.run` action `show` and `orbit.run` action `list`. Both run observers remain operator-only.

The activity's answer is parsed as a `FinalRecoveryDecision` from the agent's own result keys (`response_result_fields`); a failed dispatch is `escalate`. A successful agent dispatch whose answer fails strict parsing gets one response-only correction, except when an explicit non-resume carries repair evidence; a failed correction or a still-refused answer escalates with both refusals. A deterministic hook is not corrected and escalates on a malformed answer. `resume{step_id}` is admitted only when it names the failed step or an earlier step of its phase. Phases are top-level steps, the executor's checkpoint unit, and the job's first step (task admission and worktree setup) is a phase of its own. Recovery input and the dispatched instruction list `allowed_resume_step_ids`: the failed top-level step and its predecessors after admission. A resume naming a later step of this job is downgraded to the failed step, so the failed contract reruns over the persisted worktree; the recovery event and a task comment record the requested target and the downgrade. A missing step or the admission step still becomes `escalate` with the invalid-target diagnosis. The comment uses the existing host automation update capability, including owner routing for a claimed leaf; a comment write failure is recorded in the recovery event without changing the admitted resume. An admitted resume drops the pipeline outputs and durable step checkpoints from that step on and reruns the run in place, so it then completes, fails into `failure_activity`, or is interrupted and resumes from the rerun's own checkpoints. `RuntimeHost::apply_final_recovery` takes every other decision. For a task this workspace owns it calls the deterministic applier with the observed revision, the run's worktree and `completion` authority. The settlement is crash-safe through run state alone. The decision is recorded in the checkpoint before the task is touched. The applier is idempotent per admitting run. When the task holds that run's typed decision, the applier returns the recorded outcome without writing another decision. An escalation that asks for a human decision commits any new block transition, the typed outcome, the request bound to the block episode, and the comment naming the request in one task history commit. A preparation failure leaves the task unchanged and the decision can be retried against the observed revision. The run records the outcome last. If a write after the applier's own fails, the host re-reads the task, and when the task holds this run's decision, the decision stands: the run settles instead of escalating into `failure_activity`. A crash between any two steps leaves state that a resumed run replays to the same outcome. `escalate`, or an applier refusal or override to `blocked`, continues into `failure_activity` as before; `complete_no_diff`, `reject`, `archive` and `requeue` settle the task, and the run fails without `failure_activity`, so no blocked PR is opened for settled work. A claimed leaf never writes its owner's task. Its decision is recorded in run state and carried, as `ClaimEvidence.final_recovery`, by the leaf's ordinary failure settlement. Once the owner's claim journal has failed the claim, the owner applies it through the same applier with its own checkout, its own base branch and `review` completion. It does so only when the journal fenced the same run and the task is still the `blocked` task the failure left. The applier skips a run whose decision it already applied, so a replayed settlement changes nothing. Each attempt is audited as `job.final_recovery_attempted` with its outcome (`skipped`, `resume`, `settled`, `escalated`) and decision.

Every final-recovery decision also carries a `fault` (`implementer`, `specification`, `review`, `infrastructure`, `orbit`, `external` or `unknown`) and a one-line `fault_evidence`, stored beside the decision rather than in each variant [ORB-23301]. The agent's answer must supply both: one without them is malformed; an agent gets one correction, and an uncorrected refusal escalates with fault `unknown`. Decisions Orbit takes itself carry their own fault: a transient infrastructure failure is `infrastructure`, and an absorbed failure, a policy requeue, a watch-budget requeue or a failed dispatch is `unknown`. Orbit stamps `fault_judged_by` with the provider Orbit observed for the judging agent, never from the agent's answer; it is `null` when no provider was observed. The fault is persisted on the run's checkpoint (an older checkpoint reads `unknown`), carried to the owner on a claimed leaf's `ClaimEvidence.final_recovery`, recorded on the task's typed `final_recovery` history decision, and shown by `task show`, `run show` and the `final_recovery` task field. The recovery packet withholds the implementer's model: the identity keys (`model`, `provider`, `crew`, `argv_redacted`, effort and the like) are stripped from the evidence fields, and the run's crew and model names are masked in their text. The `recovery-fault-audit` auto-task re-judges a blind sample; ORB-27816 demoted it from the shipped defaults, so a workspace runs it only when it keeps its own copy ([model ranking §5.2](../model-ranking/2_design.md#52-fault-on-final-recoveries)).

When an ordinary completion failure reaches final recovery after the completion watch ends, final recovery independently observes the current required checks. Pending checks or checks without a concluded state yield an engine-owned wait outcome: no repair activity is dispatched, and the existing bounded `requeue` decision preserves the published candidate for a later run. This wait/requeue path applies only to an ordinary, non-held completion failure and does not renew the completion deadline or the per-task requeue limit. A completion watch that expires on its own budget is instead held as `delivery_completion_budget_expired` before final recovery; the task stays in review, pending checks are not requeued by final recovery, and the PR state is only the last one the watch observed, which was unmerged. The PR may have merged since through forge auto-merge that was already enabled (the hold leaves that automation in place; completion newly requests no auto-merge) or through another actor, so the forge is authoritative. Once all required checks conclude on the ordinary failure path, every required failure and its diagnostic evidence reaches the recovery activity, except when an untouched-path failure still lacks its base evidence: that wait withholds the whole set and requeues, as the `complete_pr` bullet in the [final recovery pool reference](../../config/28-crew-recovery-details.md#final-recovery-after-complete_pr) describes; a partial failure set never authorizes a diagnosis.

A local final-recovery requeue also survives the run's terminal failure cleanup. Cleanup holds the task write lock while re-reading its run binding, status and latest status decision. It preserves `backlog` when that decision is `final_recovery_requeued` and names the same run; the task keeps its run link for diagnosis. Requeue records this event even when the task is already in backlog, so the decision survives cleanup and counts toward the retry bound. The task history is authoritative even if the run's final-recovery outcome write failed after application. A requeue by another run or one superseded by a later status transition does not exempt an ordinary backlog task from failure blocking. Escalated, review, done, rejected and archived tasks retain their existing cleanup behavior.

A final-recovery requeue (or `rerun_ci` requeue) of a run that pushed or opened its own pull request preserves that publication only when the run passes the owner-source identity the next run's `candidate_resume` authenticates: a `task_pr_pipeline` run executed on this machine, the task bound to this machine, unclaimed input carrying exactly this task, no local pull for the run and no execution claim for the task. When the source fails one of these, the requeue escalates instead of admitting a successor that would fail before implementation. The task is blocked with the failed predicate in its diagnosis and a typed `final_recovery_unresumable_publication` history entry whose JSON note carries `source_run_id`, `step` and `reason` (`local_identity_missing`, `job_kind`, `source_machine`, `task_machine`, `claimed_input`, `task_set`, `local_pull`, `execution_claim`, `pr_checkpoint_missing` or `publication_binding`). The same reason codes end every owner-source refusal except `local_identity_missing`, which keeps the retained `source repair refused: local identity missing` refusal (the others read `published candidate is not an exact owner-local single-task execution: <reason> (<detail>)`), so an operator can tell the failed predicate apart. A `publication_binding` refusal (the task is not bound to the publishing run, or that run is not its newest delivery) does not discard: its escalation is a `Keep blocked` decision (answer `dismiss`) that offers only that answer, not a discard, and its diagnosis directs the operator to keep the task blocked until every attempt has stopped and claims have cleared, verify the open pull request and its recorded head, and, when only the base needs updating, use `orbit.workflow` action `refresh` on the task.

`pr_checkpoint_missing` means the run pushed but recorded no authenticated successful `pr_open` checkpoint, so the successor has no authenticated pull request to adopt. Ordinary publication requeue always needs that checkpoint. When the read-only check permits it, `orbit job resume <run>` creates a new run in the stopped run's retry lineage, using the named run's checkpoints. If the check is unavailable or refuses resume, inspect the run first. To start over instead, discard the candidate (`orbit task update <task-id> --status backlog --discard-candidate`), which does not resume the stopped run; the next run implements fresh. The failed-open exception applies only to explicit source repair, which may adopt a failed `pr_open` only when the failed source already carries operator source-repair input and the failed `pr_open` attempt is authenticated. This exception does not admit a first publication or widen source-repair admission.

After [ORB-10385] / [The runtime reports its deterministic-action registry, and job validation gates on it](./4_decisions.md#the-runtime-reports-its-deterministic-action-registry-and-job-validation-gates-on-it), a job's reachable deterministic actions are checked against the executing runtime before its first step runs. `Dispatch::has_deterministic_action` reports the shared typed registry; `validate_job_deterministic_actions` walks the job's `recovery_activity`, `failure_activity` and `final_recovery_activity`, every step's `recovery_activity`, and every resolved deterministic target (recursing through `parallel:`, `fan_out:`, and `loop:`) and fails the run with `DeterministicActionUnavailable` naming both the activity and the action. Because the check runs inside `execute_job_with_resume` ahead of step one, the run never reaches `worktree_setup`, so no task is admitted and no worktree is created. Unknown actions are never skipped, and a host fixture without an action registry reports `true`, so it keeps surfacing the miss at dispatch. The gate does not weaken the failure hook: an action that becomes unavailable after admission still leaves the original failed-step error authoritative.

[ORB-10630] centralizes action names and core-versus-engine ownership in `orbit-types` ([Typed deterministic action declaration spans core and engine](./4_decisions.md#typed-deterministic-action-declaration-spans-core-and-engine), Proposed). The generated typed enums now derive core's advertised capability check and its engine forwarding path, while the engine matches its ownership-specific enum exhaustively. A declared action without its matching core or engine implementation therefore fails compilation rather than becoming runtime registry skew; an implementation cannot name an undeclared typed action. The duplicated dispatch-table assertion and standalone core asset scan were removed because they only compared duplicate lists. Catalog coverage remains: shipped YAML action strings are external inputs and must still be checked against the generated registry.

Add an action to its domain fragment under `crates/orbit-types/src/workflow/activity_job/deterministic_actions/` and implement the new variant in the owning dispatcher. The fragments declare the YAML name, typed variant and dispatch owner together. The catalog macro composes them into the shared registry and both exhaustive enums. For an existing domain, the fragment and the owning handler are the only catalog and dispatch files to edit.

The linked-worktree boundary guard treats a primary fast-forward of the workspace base branch as concurrent base movement, not provider escape. The primary's baseline is the workspace base branch (the registered workspace base branch, else `workflow.base_branch`) and that branch's tip when the guard captures the primary, never whichever branch the primary has checked out [ORB-19177]. A primary that sits on another branch at capture (a hand hotfix branch, a detached HEAD) is admitted by design with a warning naming both branches; it stays benign while it does not move, and its only benign move is a clean return to the base branch at or ahead of the captured tip. Such a return must leave the primary clean apart from `.orbit/` record-store dirt disjoint from the run. Other primary moves can fail as `primary_checkout_drift`. The diagnostic names `primary_base_branch` and `primary_base_tip`. A stationary primary working tree or index is not attributed by snapshots. A nonempty stationary primary dirt delta is benign only when HEAD and branch stay unchanged, every changed path is under `.orbit/` or is one of Orbit's root-level generation records (`.generation-compat.json`, `.generation-image-digest.json`, or a `.generation-participants/` record), and no changed path intersects the run: that is concurrent record-store movement. Any other stationary primary edit, including a source edit disjoint from the candidate, is `primary_checkout_drift`, because an unrestricted provider can produce the same bytes [ORB-13933]. The assigned checkout retains its own HEAD and candidate files, so the later `pr_prepare` fetch and `git_rebase` against the pinned remote target decide whether integration is clean. Inadmissible history or branch movement inside the assigned worktree surfaces as `worktree_content_conflict`. Conflict diagnostics report `run_changed_paths`, `primary_changed_paths`, and their `conflicting_paths` separately. Local pathname overlap does not decide a base-branch fast-forward — that integration is the fetched-target rebase — but it does keep stationary dirt fail-closed. After [ORB-12467] the diagnostic carries only an identity summary of each checkout fingerprint — `head`, `branch`, `index_sha256`, `tracked_patch_sha256`, and `dirty_paths`. The per-path `path_states` digests and the `untracked_content` map, which grow with the dirty set and drove one drift diagnostic to 2.5 MB, are written to the run's audit blob store and named by the diagnostic's `fingerprints_blob_ref`. The step error for `primary_checkout_drift` names up to five of `primary_changed_paths`, each quoted and cut to 120 bytes, with a count of the rest, and states whether the primary HEAD moved, the branch alone changed, or HEAD did not move; a diagnostic without those path fields keeps the fixed message.

[ORB-29907] / [Claimed runs hold on disjoint primary commit moves](./4_decisions.md#claimed-runs-hold-on-disjoint-primary-commit-moves) adds a hold after the ordinary primary allowances. A successfully completed provider must have both a trusted claim binding for the run and an effective OS sandbox that protects Git metadata. Orbit verifies that the assigned fingerprint is unchanged and checks the primary's changed commit and dirt paths against the task's path selectors and the assigned checkout's committed and dirty candidate paths. The primary must have moved to a different commit, and any primary dirt delta must be confined to Orbit-owned records. A verified disjoint move stops the run as `held` under `claimed_primary_checkout_moved`. Claim settlement releases it as transient for later admission. There is no same-run retry, recovery or failure handoff. Overlap, source dirt and unverified movement remain integrity failures, and an independent post-run error takes precedence over a hold.

Git lists an untracked nested repository as one directory (`path/`), even with `--untracked-files=all`, and `git hash-object` cannot hash a directory [ORB-14084]. The fingerprint records that path as `git-head:<oid>` when the directory is a repository whose HEAD resolves, and as the stable marker `opaque-directory` otherwise (an unborn repository, or a directory with no resolvable HEAD). A plain untracked file remains a `git-blob:` identity. The directory marker does not change across two snapshots of the same tree, so a checkout that already contains the nested repository still dispatches; a later HEAD move changes `git-head`.

Before any dirty integrity failure leaves the boundary, Orbit writes content-bearing recovery evidence under the repository Git common directory at `orbit/worktree-recovery/<run-id>/attempt-<n>/`, one directory per dirty failure so a later failure in the same run never reuses an earlier snapshot: `tracked.patch` is a binary/full-index diff against the recorded HEAD, `untracked/` mirrors every untracked path (a symlink is recreated as a link, never followed; a directory, including a nested repository, is copied as a tree without following links inside it), and `manifest.json` records the task, run, attempt, HEAD, branch, and payload inventory. The typed diagnostic names those paths. Because the Git common directory survives forced removal of a linked worktree, an operator can recreate a checkout at `recordedHead`, apply `tracked.patch` with `git apply --binary`, and copy the untracked payload back even after pipeline cleanup. The store is bounded: after each write Orbit keeps the newest four attempts of the run and the sixteen most recently written runs, and prunes the rest; the payload just written is never pruned.

Fingerprint and recovery diffs explicitly disable color and use `a/` and `b/` path prefixes. Global `diff.noprefix`, `diff.mnemonicPrefix`, and `color.ui` settings therefore leave both fingerprint identities and recovery patch bytes unchanged; further edits to already-dirty tracked files remain detectable.

[ORB-10471] / [Primary fast-forward acceptance is decided by interference with the run, not primary dirty-state byte-identity](./4_decisions.md#primary-fast-forward-acceptance-is-decided-by-interference-with-the-run-not-primary-dirty-state-byte-identity) introduced path-scoped primary dirt evidence. The guard still derives `primary_dirt_paths` — the paths whose index entry, index-to-worktree patch, worktree presence, or untracked blob identity actually moved — deliberately excluding the HEAD-relative `staged_patch_sha256`, which a fast-forward alone rewrites for every already-dirty path. `conflicting_paths` remains the intersection of that dirt with `run_changed_paths`. ORB-10471 originally used an empty intersection as an acceptance condition. ORB-12443 dropped that condition for a same-branch fast-forward, because local primary dirt is outside the fetched candidate-integration boundary. ORB-13933 kept the empty-intersection requirement for stationary dirt and its then-current `.orbit/` path-class limit; ORB-23736 later extended that path class to Orbit's root-level generation records.

After [ORB-12443] / [Primary dirt is isolated from candidate integration](./4_decisions.md#primary-dirt-is-isolated-from-candidate-integration), a same-branch primary fast-forward stays admissible even when its working dirt overlaps candidate paths. Those facts do not describe the tree fetched from the remote target. [ORB-13933] / [Stationary primary source edits stay a worktree-boundary failure](./4_decisions.md#stationary-primary-source-edits-stay-a-worktree-boundary-failure) restores the stationary half of that rule: a nonempty dirt delta is benign only while HEAD and branch stay put, every changed path is under `.orbit/` or is one of Orbit's root-level generation records (`.generation-compat.json`, `.generation-image-digest.json`, or a `.generation-participants/` record), and none intersects the run. Every other stationary edit, including source edits and overlapping record-store dirt, is `primary_checkout_drift`. Orbit still does not stage, commit, reset, clean, or copy either checkout; it commits only the assigned worktree candidate. The ordinary preparation step fetches the current target, the assigned-worktree rebase proves clean integration or produces real unmerged index entries, and existing conflict recovery and failure handoff handle the latter. Review, validation, freshness, push leases, completion authorization, and verified merge checks retain their existing authority.

PR creation is restartable within its own checkpoint. `pr_open` first looks up the open PR by head branch and reconciles its live `baseRefName` against the prepared base; a mismatched or unreported base refuses reuse without creating a second PR, and only the explicit no-PR result permits the engine-private PR-create operation. The failure handoff's unchecked reuse follows the same live head/base reconciliation. Blocked-completion diagnostics report only measured local candidate/base ancestry and state that no CI run or tested merge-commit provenance was read, rather than calling ancestry proof that checks ran against a stale (or current) merge ref. If creation succeeds but PR metadata refresh or local step-output persistence fails, the retry finds that same external PR and returns it as reused. Within the step, transient create failures use the same GitHub gateway/GraphQL classification as lookups and allow at most three create attempts, with a 500 ms delay before each retry. Every retry first looks up the head again and reuses a PR an earlier attempt created before reporting failure. Permanent create failures and transient exhaustion retain the create phase and original diagnostic; a failed reconciliation lookup stops in the lookup phase without another mutation. Push, PR lookup/create/view, and merge execute through this private VCS boundary rather than the public tool registry, so ordinary agents cannot discover, authorize, or dispatch shipment operations. `pr_promote` then idempotently applies the GitHub PR external ref and the per-task implementation attribution before moving tasks to `review`. [ORB-10738]

The seeded `list_backlog_tasks` deterministic activity starts `task_auto_pipeline`. Automatic mode admits tasks by `status: backlog`. It emits `task_count`, `task_ids`, `tasks`, singleton `bundles`, and an `excluded` array for admitted backlog tasks filtered because their context files overlap `in-progress` or `review` locks. `excluded` covers only lock overlap; status-based admission and `max_tasks` truncation stay silent, and explicit `task_ids` mode omits it. [T20260421-0542-2]

`task_gate_pipeline` reserves a bundle's context files before it dispatches `task_pr_pipeline` or `task_local_pipeline` through `invoke_and_wait`. The reservation owner is the gate run that executed `reserve_locks`, not the child shipment run. Its 3600-second admission-starvation limit remains independent of delivery. A gate whose wait expires defers rather than fails [ORB-15514]: `gate_starvation_defer` audits `gate.starvation` and returns a deferral naming the blocking tasks and any execution claim holding them, `invoke_and_wait` stops on it without submitting a child, and the gate run ends `success` with its task still `backlog` for a later drain pass. After admission, the seeded 46800-second child wait covers the maximum 43200-second implementation activity override plus a bounded 3600-second delivery/review tail, and `ttl_seconds` matches that full dispatch budget. The outer `task_auto_pipeline` wait is explicit at 54000 seconds: gate admission plus child delivery plus a bounded 3600-second parent tail. These finite nested budgets fit under the validated 86400-second `invoke_and_wait` ceiling; the generic omitted wait remains 3600 seconds. Workspace overrides must preserve `ttl_seconds >= dispatch_timeout_seconds` and an outer wait greater than or equal to gate admission plus dispatch [T20260427-36]. Owned reservations are engine-cleaned when that owner run reaches a terminal state (`success`, `failed`, `cancelled`, or `timeout`), so correctness does not depend on every workspace override preserving a YAML release step. The seeded deterministic `release_locks` activity still calls `orbit.task.locks.release` after a terminal child wait as an early-release optimization; idempotent terminal cleanup then finds nothing left to release. After [T20260427-34], `invoke_and_wait` remains a raw child-status join primitive, and seeded shipment parents use `pipeline_success_guard` to fail after required cleanup whenever a child run reports anything other than `success`. `task_gate_pipeline` guards the direct child after release; `task_auto_pipeline` guards collected gate results after fan-in and skips that guard for an empty backlog. After [ORB-15202], the guard passes a `held` child (`held_count`), ends its own run `cancelled` with a null `error_code` and the diagnostic message retained when every child that did not succeed was cancelled, and otherwise records on its run the leaf the failure echoes: `root_cause` `{leaf_run_id, task_id, step, code}` on the pipeline state, inherited from a child that recorded one. Its error names that leaf instead of nesting the child's text, so `orbit run history --state failed --incidents` folds a leaf and its gate and auto parents into one row. What a caller's wait deadline does to a child still pending or running is the caller's `on_timeout` input [ORB-15643] ([A blocking wait that expires cancels its child](./4_decisions.md#a-blocking-wait-that-expires-cancels-its-child)). The seeded gate and auto pipelines pass `cancel_child`, so a run graph never ends with terminal parents and a live child: the parent cancels the child (source `parent_wait_timeout`, task disposition `backlog`), and the cancelled run's blocking children cascade with the same reason. Before the child is finalized, the host that stopped it runs the child job's `pr_failure_handoff` with `error_code` `child_timeout` on the first top-level step whose output the child had not recorded. The handoff returns `held_child_timeout`: what the child left is committed on its branch (a stopped review's edits stay the cancellation's own repair commit instead), carried to its durable ref, recorded as a `candidate_held` history event and a task comment, and no PR is opened. The cancellation note the task returns to the backlog with names the timeout and that candidate, and `candidate_resume` treats the decision as preserving, so the task's next run resumes it. `invoke_and_wait` reports `timeout` with `child_cancelled: true`, the kept `candidate`, and an `error` that leads with `child_timeout`; a child that finished before it could be cancelled reports its own status instead. The dispatch timeout is a hard ceiling: the wait is never extended, because the wait observes only durable run state and has no progress signal to extend on. `release_reservation` skips a `timeout` child, so the gate's terminal cleanup frees its reservation. Timeout and cascaded child cancellation require a confirmed worker stop before candidate handoff, terminalization or reservation release. An absent or unverifiable live owner identity, an unobservable PID namespace or a self-owned worker cannot confirm a stop; the child stays live and the parent lineage records the failed cancellation. Already-exited owners and conclusively reused PIDs can settle without signalling the replacement process. A cancel that fails leaves the child live and says so in the `error`, and `invoke_and_wait` then reports `child_live: true`. A caller that omits `on_timeout` (`leave_running`) keeps the earlier contract: the deadline reports a still-running child as `timeout` with `child_live: true` without terminalizing it, so operators can inspect and continue supervising it by run ID. A child already durably timed out also reports `timeout`, but returns on the first wait snapshot with its finish time and recorded failure reason. `invoke_and_wait` returns only that bounded summary (`run_id`, `status`, `finished_at`, `duration_ms`, `error`); the child's pipeline stays on the child run, so the parent never stores a copy of it [ORB-14587]. Unowned/manual reservations remain explicit-release-or-TTL only. TTL is the fallback for abandoned/manual reservations or cases where no terminal cleanup or reserve-pressure reconciliation trigger runs. This lifecycle was tightened in [T20260430-26] and made engine-owned in [T20260505-10].

`reserve_locks` checks dependency edges before locks, and after [ORB-10593] / [Dispatch admission separates unmet dependencies from unsatisfiable ones](./4_decisions.md#dispatch-admission-separates-unmet-dependencies-from-unsatisfiable-ones) it splits them by whether waiting can ever help. A dependency that has not reached `done` but still could — `proposed`, `backlog`, `in-progress`, `review`, `blocked`, `someday` — yields `reserved: false` with `waiting_on_deps` populated, and the gate's `wait_for_window` loop polls as before. A dependency that can never reach `done` — `archived` without having reached `done` first, `rejected`, or an ID that resolves to no task at all — fails the activity on the first call with a `task.dependencies.unsatisfiable:` error naming each blocked task, its offending dependency, that dependency's status, and the remedy. Both branches publish `waiting_on_deps` (empty on the lock path) so the pipeline can reference `steps.reserve.output.waiting_on_deps` unconditionally, and the gate's starvation step now reports it alongside `conflicting_files` — a dependency-starved bundle previously timed out naming no blocker on either axis. What counts as *satisfied* is `done`, plus an `archived` target whose status history reached `done` and never reopened before the archive: archive is a soft delete reachable from any status, and archiving finished work must not strand its dependents. Every surface that computes satisfaction — dispatch, readiness and promotion, task-pilot evidence, the `resolved_dependencies` projection (which labels such a target `[done]`), and the dependency-delivery gate — applies that one rule (`satisfy_completed_archived_dependencies` / `archived_task_completed_before_archive` in `orbit-types`).

A backlog task whose final-recovery requeue preserved its publication ([`app::run::published_resume`](../../../crates/orbit-core/src/app/run/resume/source_repair/published_owner/requeue.rs), judged from durable records alone) resumes a delivery rather than starting one: its next run adopts the existing branch and pull request before it edits. Admission therefore does not hold it behind other tasks' context locks in a PR-mode workspace. The backlog snapshot, surface reservation, the admission wave and the admission section all pass it, and readiness reports it eligible with `published_delivery` `{source_run_id, pull_request}`. The gate passes `delivery_job` to `reserve_locks`. When the ordinary reservation is refused for such a task and the delivery is `task_pr_pipeline`, it grants a reservation that holds no files, with `footprint_deferred: true` and the `deferred_conflicts` it did not wait on. The gate forwards `footprint_deferred`, `footprint_wait_seconds` and `footprint_poll_seconds` to the child. Re-applying the unchanged published patch onto the base is not an edit. Before the leaf dispatches an agent that may edit (any profile other than `reviewer`, and not `final_recovery`), `RuntimeHost::acquire_deferred_footprint` reserves the task's footprint, owned by the leaf run. It polls while other tasks hold it, and when the wait runs out refuses the dispatch with `footprint_unavailable`, naming the holders. An operator's explicit ship (`operator_readiness_override`) is the exception: the gate un-defers the footprint to `footprint_deferred: false` and records a `readiness_overridden` event naming the holders it overrode, so `acquire_deferred_footprint` returns immediately and the leaf's editing agents work beside them with no footprint wait and no `footprint_unavailable` hold. Runs without that mark still wait as above. That wait-expired refusal is typed end to end (`OrbitError::FootprintUnavailable`, `DispatchError::FootprintUnavailable`, `StepFailureCode::FootprintUnavailable`): no editor started and the adopted candidate is exactly as published, so the executor skips retry, step and final recovery and the failure handoff, run finalization ends the run `held` (`HeldFailure::FootprintUnavailable`), and terminal task cleanup returns the task to the backlog (`footprint_unavailable_requeued`) for a later admission once the locks clear. The task stays bound to the held run, which skipped final recovery and so preserved nothing under its own id. `published_resume` and the next run's adoption (`owner_published_candidate`) therefore see through such a run to the publication it adopted: a stopped run held on `footprint_unavailable` whose own adoption still authenticates and that recorded no push or PR checkpoint of its own. Admission defers the footprint again, and the next run adopts the same branch and pull request without an operator source repair. A held run that pushed or opened a pull request itself is not seen through, and its task keeps the ordinary refusal. The classification keys on the typed code alone; a run that stops while it waits refuses with the same message prefix but no code, and still fails. Another running leaf that deferred its footprint and has taken no file is not a holder, so overlapping resumed leaves acquire in turn: the first reservation the store grants excludes the others until its terminal cleanup releases it. Once the leaf starts, the task is `in-progress` and holds its surface by status, so no new overlapping work is admitted beside it. Adoption authenticates the published head. A later head is adopted only when an Orbit-written `pr_auto_fix_pushed` record of the same source run and pull request advanced the branch from the published head (following each such step), or when an incomplete before-landing review's failure handoff pushed its reviewer commit as a host-attested fast-forward of that head (following the push receipt). The adopting run's push and PR authority set aside only that run's own system selector widenings when comparing the task digest, so committing files an auto-fix repair changed beyond the declared context does not void the adoption. Published identity is distinguished from certified local tips: the remote branch and the pull request must still equal that authenticated published head P exactly, while the retained local branch may sit past P at an unpublished tip T when the source run's own host-certified clean base chases (`certify_chase` checkpoints the recovery authority still vouches for) chain P to T without a gap (the first link starts at P, each later link starts at the previous link's tip, the last ends at T, and T still contains that link's target base). When such a tip exists, the binding carries two heads: the remote branch and pull request remain bound to P, while the successor adopts certified local tip T as its candidate (`candidate_head_sha`), renames the retained branch aside rather than replacing it, and the ordinary push step publishes T with `force_with_lease` against P. The `base_chase_exhausted` stop writes no checkpoint, so it certifies nothing. A footprint-held run that adopted the same source may instead have recommitted the unchanged published patch, leaving the retained branch at a different commit with the identical tree; that tip is accepted, and the successor keeps P as its candidate, only when that held run's own `commit` checkpoint names it [ORB-24993]. A footprint-held run that needed an editor has already renamed its own unedited run branch onto the retained branch, so before any commit that branch sits at the run's worktree base. That tip is accepted too, recorded on the binding as `held_resume_tip` for adoption, only when a held run proves it: its adoption of the same source, branch and head P still authenticates with P as its candidate, it recorded no commit, push or PR checkpoint, and the tip is the base its authenticated `worktree_setup` checkpoint names [ORB-42769]. A publication whose candidate is an unpublished tip is not covered and keeps the refusal. Any other branch move — an unexplained remote move, or a local change that neither a certified chase nor such a record explains — is refused as drift (`retained local branch moved` or `published branch lease drifted or disappeared`). Ordinary published-PR reconciliation uses this walk both when `published_resume` checks durable eligibility and when `owner_published_candidate` adopts the candidate. It compares the task digest while accounting for admission's crew write-backs recorded since the preserved identity was bound; explicit source repair uses its separate window beginning at authorization. Accepted entries are rewound in memory only, newest first, without editing history. Each entry's after crew and source must match the state reached while walking backward, or reconciliation refuses; the walk then restores its before values. It accepts source-preserving system `crew_redrawn` entries (usage-pressure redraws), which restore the crew, and typed system `crew_assigned` entries whose source is `Pool`, `ProviderHold`, `ProviderLimit`, `Allowlist`, `UsagePressure` or `Experiment`. Such an assignment must have no assignment cause and known before values for both `crew` and `crew_source`; its after crew and source must match the state being reconciled before both before values are restored. A provider-limit write-back (`redraw:provider_limit`) is undone for the preserved-publication digest and ordinary owner-PR adoption [ORB-36048]. Explicit source repair still undoes only this repair run's own admission write-back: a system `crew_assigned` with any `redraw:*` source that names the crew the run's `crew_selection` admitted, recorded no earlier than the repair's authorization and run creation and no later than its `source_repair_linked` entry [ORB-36024]. A provider-limit write-back outside that window is not undone for explicit repair. A changed title, description, acceptance criteria, required tools or complexity, an operator or agent crew change, a caused reassignment, a write-back with an unknown before field, and any other redraw or write-back that moved the source still changes the digest and refuses adoption.

The HTTP epic pipeline layer — the `task_epic_pipeline` job, its `epic_orchestrator` activity, and the deterministic `pipeline_wait` join — was removed as unused in [ORB-10332]. The live gate/auto/PR/workspace-ship pipelines retain `invoke_and_wait` and the `orbit.pipeline.invoke` / `orbit.pipeline.wait` tools for child dispatch and joining.

Reserve conflict checking also performs bounded, opportunistic stale-owned-reservation reconciliation before reporting reservation conflicts. It inspects only overlapping owned reservations under current reserve pressure; it is not a background sweeper. Existing job-run list/show reconciliation remains in place, and both paths release run-owned reservations with `release_reason: stale_run_reconciled` when they prove the owner is already terminal or stale. Release audit rows use the task-lock audit surface and include `reservation_id`, `owner_run_id` when present, and `release_reason` (`explicit`, `run_terminal`, `stale_run_reconciled`, or TTL expiration).

---

## 5. Retired Agent Backend Selection

Orbit dispatches every `agent_loop` through the CLI agent path. The
`backend: http | cli | auto` selector, its precedence chain
(`--backend` → backend environment override → `[runtime] backend` → `cli`), the per-crew
`backend` field, and the engine-driven HTTP agent loop were removed in
[ORB-10801]. The `config.toml` and environment compatibility shims were later
purged in Wave 1 (`ORB-44887`), leaving only activity YAML `backend:` checks.
`AgentLoopSpec::max_iterations` is likewise inert — it bounded only that loop.

`openai_compat` has no CLI runtime, so selecting it fails structurally rather
than falling back to another provider.

The prescriptive contract for this area lives in [specs/backend-resolution.md](./specs/backend-resolution.md).

---

## 6. Engine-Core Boundary

Activity / Job is where orbit-core hands work to orbit-engine without depending on `orbit-agent` types.

Job execution crosses the engine's host boundary through the capability traits implemented by Core's `EngineHost`. The `RuntimeHost` supertrait composes them for whole-job execution and dispatch. Each capability method is required in production. A test fixture implements the individual traits required by its entry point and can use the shared test-only defaults for those traits.

- run a core-owned deterministic action by name
- resolve a provider's CLI executor command plus static args
- build `ToolContext` for an activity, including policy, filesystem audit hooks, and trusted reservation-owner context from the active run id
- persist invocation traces for completed agent-loop work

The boundary remains primitive — strings, `Value`, and `ToolContext`, not `orbit-agent` transport objects.

`dispatch_v2_activity(...)` is the central per-activity entry. It emits `ActivityStarted` / `ActivityFinished` envelope events, then delegates by spec kind:

- `agent_loop` → the CLI agent path
- `deterministic` → parse the shared typed action once; core-owned actions cross `RuntimeHost`, while engine-owned actions enter their engine implementation directly

For example, `git_commit` now follows dispatcher → `execute_engine_action` → the engine's commit implementation, whose runtime needs cross `RuntimeHost` once. It no longer follows dispatcher → core registry → engine forwarding → the former second host family. Task workflow-admission policy likewise has one owner in orbit-core: the read-only gate and mutating admission share the same status predicate, and worktree setup makes one mutating admission call per task.

---

## 7. Agent Loop Dispatch

`agent_loop` has one execution path [ORB-10801]. The effective tool set is
recorded as an advisory (`tool_allowlist.harness_delegated`). Orbit enforces
the activity tool policy only where an agent reaches an Orbit tool: the managed
MCP server and `orbit tool run` read the policy from the managed envelope and
refuse a call outside it (§7.0). Provider-native tools stay with the provider
harness.

[ORB-11069] makes the activity `tools` list a baseline for task-backed
allowlist-mode dispatch. Before provider construction or launch, orbit-core
loads every task selected by the agent activity. In allowlist mode it computes
`effective_tools = deduplicate(activity.tools union
selected_tasks.required_tools)`; deny mode computes the registered tool set
minus `tool_disallow_list` (§7.0). Required
tools are immutable creation-time task authority; task update paths cannot
alter the stored list. Required
names are exact canonical registered tools;
wildcards, malformed or unknown names, disabled tools, and registered tools not
on the agent-facing surface fail with `RequiredToolAdmission` naming the task
and tool. An empty requirement list returns the `tools` baseline byte-for-byte
in allowlist mode and the registered-minus-disallowed set in deny mode. Task
requirements are normalized in the task store and freeze once the task enters
`in-progress`, including later blocked retries.

### 7.0 Tool policy modes

[ORB-13315] gives an `agent_loop` activity one of two tool policies.

The seeded agent loops (`agent_implement`,
`agent_review_repair`, `final_recovery`, `pr_conflict_recovery`,
`review_reconciliation_review`, `step_failure_recovery` and `task_pilot`)
declare `tool_disallow_list` (`verify_finding` did too until [ORB-22844] removed it). They refuse registered
control-plane mutations. Task writes (`orbit.task.add`,
`orbit.task.update` and `orbit.task.artifact` action `put`) are refused by
`final_recovery`,
`review_reconciliation_review` and `task_pilot`. Friction
writes (`orbit.friction` action `add` and `orbit.friction` action `update`) are refused by
`review_reconciliation_review` and `task_pilot`; `final_recovery` does not refuse them. Their
`proc.spawn` program lists now use `proc_disallowed_programs`. The tool registry currently has
no tool for run cancellation, plugin administration, config mutation, or
crew/workspace mutation; those operations retain their separate governance.
The disallow lists contain only registered tool names, so an activity asset
continues to pass registry validation when loaded.

- **Allowlist mode** (`tools`). Declaring no `tool_disallow_list` selects it.
  This is every activity written before deny mode existed. It is also the mode
  a custom or workspace-override activity keeps. Its semantics are unchanged:
  the effective list is `tools` ∪ task `required_tools`. Dispatch stamps it as
  `ORBIT_ACTIVITY_TOOLS` and nothing else, and a call outside it is refused
  with `tool '<name>' is not in the activity allowlist`.
- Existing custom activities and workspace additions that declare `tools:`
  retain that exact allowlist, including `proc_allowed_programs`. A previously
  seeded YAML can restore its former tool policy when installed in an explicit
  `ORBIT_ACTIVITY_DIR` override or the global managed activity directory.
  Workspace-local assets with a shipped name are still ignored by the execution
  catalog's existing precedence rule; they cannot replace a shipped activity
  through that path. A workspace-local activity with its own name remains
  supported. `orbit init` and `update-orbit.sh` reseeding replace the managed
  copies of the ten shipped YAMLs with the deny-mode versions.
- **Deny mode** (`tool_disallow_list`). Declaring the key, even as `[]`,
  selects it. Every registered agent-facing tool is callable except the
  entries the list covers. Existing governance still applies first, so an
  operator-only tool such as `orbit.workflow` action `ship` stays refused to an agent
  session whatever the list says. A non-empty `tools` next to the list is a
  load error naming the activity. Entries follow the allowlist's rules: exact
  registered names, and wildcards only on `V2_TOOL_WILDCARD_ROOTS`. The
  [ORB-10959] pairing rule also carries over. Deny mode grants `proc.spawn`
  unless the list covers it, so an activity that leaves it callable must
  declare exactly one of `proc_allowed_programs` or `proc_disallowed_programs`.

**Program policy.** `proc_allowed_programs` retains its legacy exact-match
semantics for custom and persisted activities, including `[]` denying every
program. The optional `proc_disallowed_programs` selects deny mode: programs
outside that list may run, subject to the filesystem sandbox and plugin
grants. Declaring both lists is a load error. The disallow gate compares the
requested program's basename and an available canonical path or canonical
basename, so spelling a listed executable as an absolute path or symlink does
not bypass it. This list is defense in depth; the OS sandbox remains the
containment boundary. Managed CLI agents stamp `ORBIT_PROC_PROGRAM_POLICY=deny`
and `ORBIT_PROC_DISALLOWED_PROGRAMS` (including an empty value) for nested
Orbit CLI and MCP calls. Without a complete marker and list, the nested
server applies `ORBIT_PROC_ALLOWED_PROGRAMS` exactly as before.
Every managed CLI agent also receives `ORBIT_ACTIVITY_DEADLINE_UNIX_MS`, the
provider's wall-clock deadline. A nested `proc.spawn` may then run up to the
smaller of the time left and 45 minutes (fixed since [ORB-22808]) instead of the 60-second ceiling an interactive call keeps. The
nested call honors it only behind the managed-run marker, and dispatch strips
an outer run's value before stamping its own.
For the six shipped activities, a deny-mode run also stamps each activity's
last shipped program allowlist as a fallback for an older MCP server. That
server therefore preserves the pre-migration permissions during a deploy;
the new server applies the disallow list. A custom deny-mode activity has no
legacy program contract and supplies an empty fallback list to old servers.

A task's `required_tools` cannot override a disallow entry. Admission checks
each requirement as in allowlist mode: wildcards, malformed names, unknown
tools, inactive tools and tools that are not agent-facing fail
`RequiredToolAdmission` before launch, naming the task and the tool.

`required_tools` are the contract of the implementing activity,
`agent_implement`. That activity, and any activity that is not one of the
shipped non-implementers, still fails `RequiredToolAdmission` when the
disallow list covers a requirement. The failure names the tool and the
activity. The shipped non-implementers are
`agent_review_repair`, `final_recovery`, `pr_conflict_recovery`,
`review_reconciliation_review`, `step_failure_recovery`, `task_pilot` and
`triage_escalation`. For those, a
covered requirement is dropped from `requested_tools` and recorded as a note
on the resolution and on `ToolAllowlistHarnessDelegated`
(`omitted_requirement_notes`). It stays out of `effective_tools`. A custom
activity keeps the fail-closed denial, so an implementer that is not
`agent_implement` cannot start without a tool its task requires and its list
withholds. [ORB-15162]

Filing refuses an unliftable covered requirement up front, using the same
classification admission uses, so a task cannot be stored and then fail at
dispatch. A read/repeat-safe exact denial can still be required, because a
grant could lift it before the run. Task-pilot reports a stored requirement
that would fail admission as a blocking `validation_tool_warnings` finding
before dispatch. A missing or allow-mode catalog does not invent a refusal.

**Managed envelope.** A deny-mode run stamps:

| Variable | Value |
|---|---|
| `ORBIT_ACTIVITY_TOOL_POLICY` | `deny` |
| `ORBIT_ACTIVITY_TOOLS_DENY` | the disallow list, comma-separated (stamped even when empty) |
| `ORBIT_ACTIVITY_NAME` | the catalog activity name (not the pipeline step id that targets it) |
| `ORBIT_ACTIVITY_TOOLS` | the concrete callable set: registered agent-facing tools minus the list |

The concrete `ORBIT_ACTIVITY_TOOLS` set is there for mixed-version safety. An
MCP server that predates deny mode ignores the new names and enforces that set
as an exact allowlist. It does not read an empty list as unrestricted. If the
list covers every registered tool, the set is a reserved entry that names no
tool. The child environment forwards `ORBIT_ACTIVITY_*` from an outer process,
so dispatch strips the three deny-mode names before it stamps its own. An
allowlist-mode run nested under a deny-mode process therefore keeps its own
allowlist. Codex receives the new names through the same
`mcp_servers.orbit.env_vars` forwarding list as the rest of the envelope.

**Enforcement.** The tool-call boundary selects deny mode only when it sees
both the `deny` marker and `ORBIT_ACTIVITY_TOOLS_DENY`. Any other shape keeps
legacy allowlist mode with exactly its historical semantics: no marker (an
allowlist activity, or a run from an older orchestrator), an unknown marker,
or a marker without its list. That includes an empty or unset
`ORBIT_ACTIVITY_TOOLS`, which has always meant unrestricted at this boundary.
A disallowed call is refused with `tool '<name>' is in the activity disallow
list (<activity>)`, audited as `Denied` like an allowlist refusal. The same
policy bounds a plugin callback's ceiling. `on_denial` is unchanged.

**Empty `tools:`.** The schema reads an empty allowlist as "no tools", but the
tool-call boundary reads it as unrestricted. This change does not flip that. An
`agent_loop` activity with an empty `tools:` and no `tool_disallow_list` loads
with a deprecation warning, and the author should declare explicit `tools` or a
`tool_disallow_list`. The planned change is recorded in
[Shipped activities move from tool allowlists to disallow lists](./4_decisions.md#shipped-activities-move-from-tool-allowlists-to-disallow-lists-allowlists-stay-for-custom-jobs).

### 7.1 CLI agent path

The path is driven by `cli_runner/mod.rs`, added in [T20260419-0104]. The flow is:

1. Ask the host for the concrete CLI executor and resolve every selected task's requested tools and the effective list (in deny mode, the concrete callable set; §7.0).
2. Emit the advisory `ToolAllowlistHarnessDelegated` event with the selected task ids, requested list, effective list, policy mode (`tool_policy`), a deny-mode `tool_disallow_list`, and any `omitted_requirement_notes` for requirements a non-implementer dropped (§7.0). The policy fields are optional, so events recorded before deny mode existed still read. An empty notes list is omitted, so events recorded before [ORB-15162] still read.
3. Resolve the subprocess cwd from runtime-owned workspace context.
4. Build an `Agent` and its provider-specific `AgentInvocationSpec`.
5. Emit `CliInvocationStarted` with redacted argv, stdin blob ref, and resolved cwd.
6. Spawn the subprocess in that cwd with a wall-clock timeout.
7. Emit `CliInvocationFinished` with stdout/stderr blob refs and timeout state.
8. Parse the captured provider output with the existing Orbit response parser and persist its `InvocationTrace` through the host. After [ORB-10231] / [CLI response envelopes are optional for artifact-backed activities](./4_decisions.md#cli-response-envelopes-are-optional-for-artifact-backed-activities), envelope parsing is best-effort by default: provider exit status and timeout determine transport success while durable task/review/git artifacts remain authoritative. A valid envelope still projects its result fields, and an invalid or absent envelope is retained as bounded/redacted diagnostic metadata. Activities whose downstream templates require response fields set `require_response_envelope: true`, preserving fail-closed validation for that explicit contract.
9. Apply the step-completion protocol check ([ORB-10449]) — see §7.6a.

### 7.6a Step-completion protocol vs. response content

`require_response_envelope: false` means "nothing downstream *consumes* this activity's response", not "this activity's response does not matter". Whether the invocation ran its contract to the end is a separate question.

[ORB-10449] splits them:

| Flag | Question | Default | Reads |
|---|---|---|---|
| `require_completion_envelope` | Did the invocation finish with an accepted outcome? | `true` | envelope frame, then status token |
| `require_response_envelope` | Can downstream templates trust the fields? | `false` | full envelope incl. `result` |

The frame check (`response_envelope_protocol_check` in `orbit-agent`) asks only
whether stdout carried a well-formed Orbit response envelope: present,
`schemaVersion: 1`, and one of the three protocol status tokens. It never reads
`result` or `error`, so all three tokens prove protocol termination. After
[ORB-10733], the CLI runner then gives the token its narrow control-plane meaning:
under a required completion contract, `success` may checkpoint the step while
explicit `failed` and `timeout` fail it at that step. The `result` and `error`
payloads remain advisory and durable task, Git, review, and deterministic
validation state remain authoritative. **This preserves the doctrine's actual
boundary**: protocol termination and status outcome are control flow; agent prose
and payload content are not evidence that can satisfy durable workflow guards.

Status and failure diagnostics use the same selected terminal envelope. A valid
success stops discovery before a failed example nested in its `result`;
`structured_output` takes precedence over a secondary `result`, and the latest
JSONL envelope takes precedence over earlier ones. A selected `failed` or
`timeout` still fails the invocation when its `error` is missing or malformed;
valid error details are retained for the diagnostic.

Every agent invocation is prompted with the response-envelope contract
(`render_prompt_with_embedded_envelope`), so exiting 0 without one is a protocol
violation, not a stylistic choice.

Completion, response parsing and status peeking share bounded envelope discovery.
When the document stream will not parse — a wrapped tool writing to the same
stdout, a stray warning line, prose before the final JSON answer — they scan
the raw answer for a complete JSON envelope. Its structured fields alone supply
the response result; no field is inferred from surrounding prose. When discovery
finds no valid envelope and no abnormal provider ending, but a candidate begins
as an Orbit response envelope with invalid JSON, the refusal keeps the
`stdout does not contain an Orbit response envelope` prefix and appends the
JSON syntax/EOF error and its line/column position from a closed static set
without quoting agent text; the malformed text is never repaired or accepted,
and truncated captures surface the same detail from a retained terminal
assistant message unless a retained terminal `result` superseded it. Content
validation still checks exit alignment and the response result separately from
the completion frame, and the raw provider capture stays retained.

`agent_implement` keeps the best-effort response default. At the implement step
boundary, a claimed provider invocation that leaves its pinned base unchanged must return
a non-empty `no_diff_artifacts` array, unless the authoritative task is terminal
or tagged `no-diff-expected`, or it returns admitted `already_resolved` selectors
[ORB-22407]. Selectors satisfy the check without a report: the commit step settles
them as `verified_already_resolved` when neither clean-tree report artifact exists,
and `claim_validate` replays them. A summary alone does not satisfy it. Missing references fail that step with
`response_envelope_error`, before `git_commit` can run. Owner invocations attach
their `no-diff.json` or `already-landed.json` and validation logs directly to
durable task state. Both the implement and commit steps refuse owner
`already_resolved` selectors: only claimed pipelines have the claim-host replay
that can verify them. Artifact-backed owner no-ops still finish without a commit
or PR. Edited or already-committed candidates do not need these response fields.
The check only requires the references; the deterministic commit verifier still imports and validates their
contents before delivery.

**Failure semantics.** A missing or malformed frame, or a completed frame that
declares `failed` or `timeout`, fails the step exactly as an opted-in envelope
failure does: `DispatchOutcome { success: false }` with a message naming the step
and the protocol violation or declared status. Concretely, for `implement_one`
in `task_pr_pipeline`:

- **Not retried.** The step has no `retry:` block, and a repeat invocation of a
  stalled agent has no new information to work with.
- **Bounded implementation continuation** ([ORB-21837]). One declared failure
  is not final inside the dispatch: the typed unfinished-work signal. It is
  `status: "failed"` with `error.code` exactly `implementation_incomplete`, an
  object `result` with no non-null `blocker`, and a non-empty `result.remaining_work`
  of at most 32 non-empty strings (`orbit_agent::IncompleteContinuationRequest`).
  Any other shape, including that code with a missing or malformed
  `remaining_work`, is an ordinary declared failure, and no prose is read. The
  projection records the signal only when the declared token is the
  invocation's sole failure (clean exit, complete frame, no provider
  authentication, refusal, limit or print-budget failure) and the activity
  declares `incomplete_continuation`. The step entry
  (`cli_runner/orchestrator/continuation/run.rs`) then starts a fresh invocation of
  the same step in the same worktree, through the ordinary per-invocation
  dispatch (same crew, tool grant, sandbox, worktree boundary and task
  authority), with `input.implementation_continuation` carrying the round,
  `remaining_work`, the original error and the remaining budget. It refuses,
  in order, once `max_rounds` continuations have run and either the request
  now asking made no observable progress since the one before it — neither
  strictly fewer `remaining_work` items nor a new or modified task artifact
  (the first request has no predecessor, so it counts as no progress; artifact
  snapshots are best-effort by path, byte length and SHA-256 digest when
  `input` carries a singular task ID, falling back to `remaining_work` length
  if unavailable) — or `max_rounds` is already at least six (`rounds_exhausted`;
  a progressing round earns another only while `max_rounds` is below six, so an
  exhaustive audit that clears its list in steps or persists partial artifacts
  is not cut off while its budget is unspent [ORB-37267]; a policy of six or
  more reports even a still-progressing chain at its own bound as
  `rounds_exhausted` because the progress ceiling equals `max_rounds`), once
  `max(max_rounds, 6)` continuations have run for a still-progressing chain
  under a smaller policy (`round_ceiling`; only a policy below six can reach
  it, under its own name),
  when less than
  `min_remaining_seconds` of the activity's original wall-clock budget is
  unspent (each continuation's timeout is that remainder; build-admission
  waits never refill it), and when the live task record is terminal or
  unreadable. Orbit commits nothing between rounds and persists each
  superseded invocation's trace. The step succeeds only when a continuation
  itself completes; otherwise it returns the latest declared failure with
  `after N implementation continuation(s)`, any refusal and the original
  error appended, and the worktree keeps the candidate. The step output
  records `incomplete_continuation: {rounds, max_rounds, max_progress_rounds,
  refusal}`, where `max_progress_rounds` is `max(max_rounds, 6)`. This is
  not recovery: `step_failure_recovery` still repairs only completed delivery
  candidates.
- **A contradictory reply can be corrected inside the budget.** A reply that says
  `status: "success"` and carries an `error` object stays a parser refusal: neither
  the parser nor the provider schema changes, and the error is never dropped.
  An activity that declares `response_correction` may replace that reply, or a
  clean turn that ended in prose or a malformed response envelope with no valid
  envelope; neither supplies a result. The
  projection records the request only when that exact refusal is the invocation's
  sole failure (clean exit, no failure frame from the provider, recognized or not,
  and no print-budget failure), so explicit `failed`/`timeout` replies and other malformed
  replies never start one. A missing envelope (matching either the generic
  refusal or the closed malformed-envelope diagnostic, never an abnormal wrapper
  ending or quoted agent text) also needs a non-empty assistant
  message, and starts nothing when the parser named an abnormal wrapper ending, the
  capture was truncated, a sandbox write was denied, or the provider's stderr or
  terminal reports authentication, a usage limit, capacity, a refusal or a background
  task still running. Claude's exact `error_max_structured_output_retries`
  terminal with `is_error: true` and
  `terminal_reason: structured_output_retry_exhausted` is a separate, narrow correction route for
  exit 1. It requires a complete, untruncated JSON stream ending in that terminal,
  with no earlier provider failure or result, and no timeout, stall, sandbox write
  denial, authentication, usage limit, capacity, refusal or API/schema rejection.
  Its `stop_reason` must be absent or `null`, or exactly `tool_use`; a `tool_use`
  stop reason also needs an earlier assistant `tool_use` attempt in the same stream,
  which is the evidence that the formatting retry budget was spent. Any other non-null
  stop reason stays closed.
  The process still fails, with the redacted terminal cause ahead of unrelated
  stderr warnings. Only that diagnostic enters the correction input; prior
  StructuredOutput tool arguments never supply an answer. Missing, truncated or
  quoted terminal markers and other nonzero failures stay closed. The step entry
  (`cli_runner/orchestrator/response_correction.rs`) then starts a fresh invocation
  through the ordinary per-invocation dispatch (same crew, tool grant and sandbox),
  with `input.response_correction` carrying the round, the remaining budget, the
  failure diagnostic, the `rejection` kind and the redacted reply, bounded to 64 KiB. It refuses once
  `max_rounds` corrections have run or when less than `min_remaining_seconds` of the
  original wall-clock budget is unspent; each correction's timeout is that remainder.
  Only a reply that itself parses succeeds. Otherwise the step returns the latest
  failure with `after N response correction(s)`, any refusal and the original error
  appended. The step output records `response_correction: {rounds, max_rounds,
  refusal, original_error, original_stdout_blob_ref}`, and each superseded
  invocation's trace is persisted. A correction repeats a whole invocation, and only
  its prompt asks it to change nothing but the reply, so asset load
  (`validate_response_correction_activity`) admits the policy only with
  `require_response_envelope`, `fsProfile: reviewer` and no allowlist grant of a
  built-in Orbit mutation tool from its admission table (`MUTATING_TOOLS`). This
  includes task/artifact/triage writes, decisions, drain claims, leases (including
  the show/list operations that reconcile lease state), fleet notices, evolutions,
  resident control/grants/checkpoints/relays, experiments, automation/dispatch and
  visual capture. A disallow-list activity is admitted whatever its list names:
  dispatch (`drop_mutating_tools_for_response_correction`) denies every table entry
  on top of the list, so a mutating tool a release adds later cannot make an
  existing workspace copy invalid [ORB-24639]. Registry completeness is guarded by
  a test that every registered mutating tool is in the table. The shipped
  correction activity, `task_pilot`, also names every table entry in its disallow
  list. File and process access remains separately confined by the filesystem
  profile. Admission never permits
  `incomplete_continuation` or `trustedHostExecution` with correction. A
  task's `required_tools` cannot add a mutating tool either: asset load sees
  only the activity's own list, so at run time the grant path
  (`resolve_activity_tool_grant`) drops a requirement naming a tool from the
  same admission table, records it as an omitted requirement, and strips it
  from the effective grant of both the first invocation and any correction.
  Non-mutating requirements remain grantable, activities without
  `response_correction` keep the ordinary `required_tools` grant, and
  deny-mode correction activities keep their existing refusal/drop
  behaviour for covered requirements.
- **One recovery attempt, then one re-attempt.** After [DANI-10438], a step
  whose `recovery_activity` resolves dispatches it for a `success: false`
  outcome exactly as it does for an `Err` — once retries are exhausted, if the
  step has any — with the outcome's message as the bounded `error_message`,
  then re-runs the step body once and audits `step.recovery_attempted`
  followed by `step.post_recovery_attempt`. Before that task, `recovery_activity`
  fired only on `Err`, so an agent that finished and declared `status: "failed"`
  (a red gate, transient tooling, a flaky test — the case the leaf exists for)
  was the one failure that bypassed it: on-call runs went straight from the
  declared failure to `pr_failure_handoff` and `blocked` with no recovery event.
  The executor keys recovery on `StepFailure` (`recovery/retry.rs`), which carries
  either shape; `pr_conflict_recovery` keeps its restriction to
  `RecoverableVcsConflict`, so a declared failure on `sync_base` never
  dispatches the conflict leaf. Recovery that fails, or is refused, hands the
  original outcome back unchanged; a failed re-attempt returns an error whose
  text carries both the re-attempt's diagnostic and the original one
  ([ORB-10449]). A step without a resolved recovery activity behaves as before.
- **Run terminalizes at that step** when nothing recovers it. No later step
  runs, the step is audited as `failed`, and the job-level `failure_activity`
  (`pr_failure_handoff`,
  [Terminal PR shipment uses a job-level failure handoff](./4_decisions.md#terminal-pr-shipment-uses-a-job-level-failure-handoff)) still fires to preserve recoverable work.
- **Task and worktree.** The worktree is retained with whatever the agent wrote
  before it stopped; tasks coupled to the run move to `blocked` under the normal
  terminal-run rules. Re-dispatch is an orchestrator decision, not an automatic
  one.

The durable `execution_summary` delivery gate ([ORB-10313] / [Fail delivery before Git mutation when execution outcome is not success](./4_decisions.md#fail-delivery-before-git-mutation-when-execution-outcome-is-not-success)) is
unchanged and remains the last line. Nothing here weakens it or bypasses it —
this check simply means a stalled implementer no longer reaches it.

After [ORB-10603] / [Derive the delivery execution summary from the change, not from the agent](./4_decisions.md#derive-the-delivery-execution-summary-from-the-change-not-from-the-agent), the gate is also no longer reachable in the
ordinary case, because the commit step fills the field it reads. When — and only
when — durable state carries no meaningful summary, `commit_batch_changes`
fills it before the unchanged gate, in this order
([ORB-15584] / [Persist the implementer's returned execution summary before deriving one](./4_decisions.md#persist-the-implementers-returned-execution-summary-before-deriving-one)):

1. The account the implementer returned without writing it: its output's
   `execution_summary`, else its `summary`, the precedence a claimed handoff
   uses. The step reads the `implementation` input a claimed pipeline passes,
   else the `implement_one` output the run checkpointed. Orbit writes it with
   `implemented_by` set to the run's resolved crew and an
   `execution_summary_persisted` history event naming the run. A placeholder
   does not count.
2. A summary derived from `git status` in the delivery worktree (the same file
   set `git_commit` will validate), recorded with an `execution_summary_derived`
   event.
3. For a clean delivery automation review, a summary restating its accepted
   coverage evidence, under the same derived event.

An agent-authored summary already on the task is always preserved, including
one that reports `Outcome: failed`. A task whose implementer returned nothing
meaningful, whose worktree has nothing to describe and that has no accepted
coverage evidence still yields no summary and is still refused.

**Agent-changed paths.** Implementers, recovery agents and the before-PR
reviewer may change any path the work requires ([ORB-13990]); a task's
selectors are a starting point and its footprint locks a scheduling hint, not a
delivery gate. Every tracked modification, deletion or rename and every new
untracked path is a delivery candidate, except untracked scratch under
`.orbit/tmp/` and gitignored output, which are never delivered. Paths the
task's selectors do not cover widen them with exact `file:` selectors, and each
widening appends one `context_files_widened` history entry naming the run, the
step that introduced the paths (`implement`, `recovery` or `review`) and the
activity that observed them:

- as `agent_implement`, `step_failure_recovery` or `final_recovery` exits, the
  worktree boundary records the paths that agent changed;
- `pr_conflict_recovery` stages the resolved conflict set together with every
  companion edit, and the host's rebase continuation records the companions;
- review settlement widens over every repaired path, declared in a finding or
  not, and `candidate_validate` over a reviewer commit attributes the rest;
- `git_commit` widens anything still uncovered, as a fallback.

Cache-shaped paths such as `__pycache__/` entries and `*.pyc` fixtures
follow the same Git rules as other files. Clean-tree checks report visible
untracked files, including in the owner's checkout before a local landing.
Required validation commands and provider invocations default automatic Python
cache writes to their own private temporary scratch when bytecode is enabled.
Orbit removes that scratch at the end of the invocation without using Trash.
Explicit cache prefixes and files written directly into the checkout retain
ordinary Git treatment.

A per-task bundle assigns each path to exactly one task instead of refusing an
ambiguous path: the task whose agent's widening history names it, else the
task with the exact `file:` selector, else the first owner; a path no selector
covers goes to the first task. A claimed leaf writes no owner selectors; it
refuses only protected new paths (Git or `.orbit` metadata, environment files,
including `.envrc`), matching protected names and environment patterns without
regard to ASCII case on every host before changing the index, and the owner accepts the rest as footprint widening
at handoff (distributed-drain design §3). Handoff and owner acceptance inspect
the candidate's Git tree modes for additions and tracked type changes, refusing
symlinks and gitlinks even when the owner's checkout still holds the base.
Only added paths outside the original footprint request widening. What stays
enforced is the sandbox, Git-metadata ownership, host-owned staging, rebase,
commit and push, the owner's `candidate_validate` on the resulting head, and
run, task and branch identity. Accepted candidates are staged by explicit path, so an
already-populated index cannot leak a sibling candidate.

Failure-candidate preservation uses the same task-candidate boundary. The
before-PR reviewer is deliberately different: it starts from a committed,
pinned candidate, is forbidden to run staging commands, and its activity
contract makes every path it leaves changed an intended reviewer repair.
Reviewer scratch, logs, and attachment staging files must live under
`.orbit/tmp/` (`$ORBIT_SCRATCH_DIR`; gitignored), not as untracked worktree
paths; the host may therefore stage that reviewer's entire repair delta
without heuristically forcing implementer task selectors onto it.

**Declared exceptions.** No shipped `agent_loop` activity opts out of
`require_completion_envelope`. The schema defaults it to `true`; an exception
requires an explicit `false` with a stated reason in the activity asset.

### 7.6b Structured output is the Claude prevention layer

§7.6a is a *detector*. Before [ORB-10746] nothing prevented a Claude run from finishing its work and then answering in prose with exit 0 and no envelope; the guard refused to checkpoint it and the task blocked.

The installed Claude CLI exposes `--json-schema`, so the frame can be a
constraint rather than a request. `crates/orbit-agent/src/types/response/protocol_schema.rs`
is the single protocol definition: the Rust parser and the schema handed to the
provider are generated from the same constants, so they cannot disagree about
what `schemaVersion: 1` or the status token set means.
`ClaudeCliTransport::args` emits the flag per request rather than adding it to
the two `claude.yaml` copies — the packaged asset and the installed workspace
resource are edited independently, and a per-request flag has no second copy to
drift from. The prompt contract
(`render_prompt_with_embedded_envelope`) stays as human-readable guidance; it is
no longer the enforcement mechanism.

**Background tasks are disabled.** Structured output forces the envelope as
soon as the agent ends its turn. So a validation gate started with Bash
`run_in_background` and awaited through `Monitor` is still running when the
agent must report, and the run fails `validation_incomplete` with finished code
[ORB-13664]. The claude runtime therefore pins
`CLAUDE_CODE_DISABLE_BACKGROUND_TASKS=1` through `AgentInvocationSpec::fixed_env`.
The orchestrator applies it over the `[execution.env]` allowlist, so an outer
process cannot re-enable it. It is emitted in code, not in `claude.yaml`, for
the same no-second-copy reason as `--json-schema`; a `direct_agent` executor's
`env:` is not applied to the provider child either.

**Scheduled wake-ups are disabled.** A worker that arms a `/loop` wake-up with
`ScheduleWakeup` while it waits on gates gets a second `result` turn after the
envelope turn, and that prose result displaces the envelope [ORB-14815]. The
claude runtime therefore also pins `CLAUDE_CODE_DISABLE_CRON=1` in
`CLAUDE_CLI_FIXED_ENV`. Claude Code 2.1.294 reads it in its cron gate: the
`CronCreate`, `CronDelete` and `CronList` tools are disabled, and the scheduler
that fires queued wake-ups is killed. `ScheduleWakeup` has no gate of its own,
but a wake-up it arms is never fired, so it never starts a turn. Checked against
the installed binary, not a live loop. Envelope validation is unchanged, so exit
0 without an envelope still fails.

**The output is a message stream.** Claude reports its usage windows only as
`rate_limit_event` messages, which `--output-format json` drops [ORB-14696].
`ClaudeCliTransport::args` therefore appends `--output-format stream-json
--verbose --include-partial-messages`, which wins over the executor's static
`--output-format json` (the later flag wins), so neither `claude.yaml` copy
needs an edit. Not `json --verbose`: that prints the whole session as one line,
so a run longer than the 1 MiB stdout capture would lose its terminal `result`;
the stream's JSONL keeps it in the capture's tail. Partial messages supply final
request usage. Their `content_block_start`, `content_block_delta` and
`content_block_stop` events carry partial content that the later assistant
frames repeat, so the runner drops these redundant content-block events before
the bounded capture, discarding only complete, recognized ones; usage events and
the terminal `result` stay intact. Oversized or malformed lines pass through
unchanged. `project_cli_response` reduces the stream to its last `result` frame, the
document `--output-format json` printed, for answer projection.
`normalize_cli_stdout` (via `normalize_claude_stdout`) keeps every `result`
frame when multiple `result` frames appear and at least one carries
`model_usage_since_last_result`, so usage and trace projection sum each
result's delta; otherwise it also keeps only the last `result` frame so
cumulative `modelUsage` is read once. Assistant messages carry their own
`usage`, and the `StructuredOutput` call quotes the envelope, so neither
reaches the answer or the token totals; a stream with no `result` has no
answer.

**Status/error correlation.** The provider schema stays within Anthropic's
structured-output subset: it has no top-level conditional and no per-status
branches, because the subset rejects top-level `oneOf`, `allOf` and `anyOf`.
The schema therefore does not associate `error` with `status`;
`parse_json_envelope` alone enforces that correlation. It allows `error` to be
absent or JSON null for `success` and requires an error object for `failed`
and `timeout`. The schema still describes the error object's `code` and
`message` as strings with the `\S` pattern to reject blank values, because the
provider subset rejects string-length constraints.

The earlier untyped property plus a description that said "null when status
is success" made Claude's constrained decoder emit the JSON *string*
`"null"`. The parser accepts that token — and the
empty string — as absent `error`, the same as JSON `null` or a missing
field. A `status=failed` envelope with missing, JSON-null, or
string-`"null"` `error` is still a protocol violation (`failed status
requires error object`), not a synthesized success.

**Two capability failures, two places.** A CLI that *lacks* `--json-schema`
fails at argument parsing, before any agent work and any cost; the evidence is
`error: unknown option '--json-schema'` on stderr. A CLI that *rejects* the
schema fails mid-run, after the request reaches the API; the evidence is in the
response wrapper (exit 1, `is_error: true`, `structured_output: null`, and a
prose `result` of `API Error: 400 tools.0.custom.input_schema: ...`). Note that
`subtype` still reads `"success"` in that second shape, so no classification
logic may key on it. `provider_invocation_diagnostic` reports each specifically;
neither falls back to an unconstrained invocation.

**What structured output does not fix.** It removes the prose cause of an
exit-0 ending without an envelope, not the category. A turn-limit ending still
exits 0 with `is_error: true`, `subtype: "error_max_turns"`,
`terminal_reason: "max_turns"`, and both `result` and `structured_output` null.
Those endings now map to a synthesized `failed` envelope naming the provider's
own reason, instead of collapsing into the generic [ORB-10449] missing-envelope
text after a full-cost run.

**The backstops stay provider-neutral and fail-closed.** Every addition here can
only improve a failure *message*; none can change a failure *decision*. Success
is never synthesized from exit code, `is_error`, `subtype`, `terminal_reason`,
persisted `execution_summary`, no-diff tags, task state, worktree state, or
provider prose — a pinned test enumerates the wrapper-signal matrix and asserts
no combination yields anything but `failed`. §7.6a's frame check and the
[ORB-10733] status handling remain authoritative for every provider, including
those with no structured-output mechanism at all; Codex, Gemini, Grok, and mock
fixtures parse unchanged. Extraction now reads the wrapper's top-level
`structured_output` object ahead of the `result` string, because Claude emits
the validated envelope in both places and `result` is null on several terminal
paths where `structured_output` is not.

After [T20260426-2313], stdout/stderr readers emit line-level `tracing::info!` events while the child runs, carrying `provider`, `stream`, `job_run_id`, `task_id`, and `line`. After [T20260508-8], those events also carry `cwd` when the CLI subprocess has a resolved cwd. After [T20260426-2349], the default tracing subscriber redacts formatted output. The readers still retain original bytes for the existing audit/blob path, so run logs follow blob refs rather than the live feed.

Executor args are prepended before provider runtime args. For seeded Codex, the subprocess starts as `codex exec --json ...`, not the interactive TUI. [T20260423-0114] exposed the earlier command-only boundary.

After [T20260427-48], provider runtime args receive provider config through `RuntimeHost`. Static executor definitions keep command-shape flags (`exec --json`); dynamic Codex settings such as sandbox mode, side-write roots, and approval policy stay in the retained provider runtime. Codex approval policy is an exec-compatible config override, not the interactive-only `--ask-for-approval` flag.

After [T20260427-51], macOS CLI invocations declaring `sandbox: macos-sandbox-exec` run under `/usr/bin/sandbox-exec -p <profile> -- <provider> ...`; [T20260509-30] made that wrapper resolution trusted and absolute instead of `PATH`-based. The compiled text is passed inline so a confined process cannot rewrite a cached profile file before a retry. Audit argv records `<profile>` in place of the SBPL text. Orbit treats that SBPL profile as filesystem authority and neutralizes provider-native sandbox flags. After [T20260428-10], the profile grants Codex state (`$CODEX_HOME` or `$HOME/.codex`) plus, for an `fsProfile` that grants some write, side-write roots from provider config so inherited Orbit subprocesses can persist workflow state while project writes remain governed by `fsProfile`; a read-only profile such as `reviewer` receives none of them [ORB-13458]. After [T20260505-22], dispatch also runs `apply_provider_static_arg_fixups` before spawn, separately from sandbox neutralization. Today this only rewrites Claude's `--debug-file` value to `<claude_state_dir>/<basename>` so the log lands inside the already-writable state dir instead of `.orbit/**`, which the default policy denies.

After [T20260509-40], bare Unix CLI subprocesses enter their own process group, matching the macOS sandbox wrapper's kill boundary. The supervisor kills that process group on timeout, also kills any remaining group members after the main child exits before joining output readers, and bounds timeout-path reader joins so a leaked pipe writer cannot hang the activity supervisor. Non-Unix platforms keep the immediate-child kill fallback until Orbit has an equivalent process-tree primitive there.

A descendant of a provider child that stops itself (state `T`) would hold the child's wait until the wall clock ends, while the child reads as alive. Both supervisors — the CLI runner's and `orbit-exec`'s — therefore sample the child's process tree through `orbit_common::process::stopped_descendants` and `SIGKILL` a descendant only after it has stayed stopped across the whole threshold and been re-read stopped at least twice (`DEFAULT_STOPPED_DESCENDANT_THRESHOLD`, 10 minutes; `ORBIT_STOPPED_DESCENDANT_THRESHOLD_MS` overrides it). The descendant is named by pid and start time and signalled through a pidfd, so a reused pid is never signalled. The child itself is never a candidate, and nothing is ended while the child is stopped too. The CLI runner records each one as `cli.invocation.stopped_descendant`; `orbit-exec` appends a `supervisor: stopped descendant ...` note to the child's stderr. The deadline, cancellation and signal paths are unchanged. The watch reads `/proc` and is Linux only; on other hosts it never reports.

After [ORB-10456], every bare provider launcher is resolved before audit and
spawn at the shared `orbit-engine` CLI boundary ([Provider launchers resolve at the shared CLI spawn boundary](./4_decisions.md#provider-launchers-resolve-at-the-shared-cli-spawn-boundary)). Lookup preserves
configured paths verbatim; bare names search the process `PATH` first, then
portable user-local directories derived from `HOME` (`.local/bin`,
`.orbit/bin`, `.cargo/bin`, and `bin`), then portable supported system
prefixes (`/opt/homebrew/bin`, `/usr/local/bin`) so a launchd-minimal Mac
`PATH` still finds Homebrew-installed provider CLIs ([ORB-11808]). Searched
candidates must be regular files with execute permission on Unix; explicit
overrides skip that search. Dashboard Ship, routine sweep, `orbit run ship`,
and direct job execution all converge on this boundary, so none depends solely
on the environment inherited by its entry process. A missing launcher remains
a permanent failure, but the diagnostic names the provider and every path
Orbit searched.

After [T20260430-15], the CLI stdin envelope carries rendered activity input and durable `run_id` beside instruction, prompt, tools, and model. [ORB-11069] defines `tools` there as the computed effective list and adds the task's requested `required_tools`; the child also receives the effective list in `ORBIT_ACTIVITY_TOOLS`. When input identifies one task, orbit-core embeds a canonical task snapshot with `input.workspace_path` / `input.repo_root` taking precedence over stored paths. After [T20260508-8], agent dispatch also uses a shared workspace resolver for subprocess cwd: `input.workspace_path`, then `task.workspace_path`, then best-effort `ToolContext.workspace_root`. Declared input/task paths must already be directories; stale worktrees fail as `CliInvocationFailed` before `CliInvocationStarted` is emitted. After [T20260505-10], Orbit-managed CLI subprocesses receive `ORBIT_RUN_ID` plus an Orbit-managed run-context marker; `orbit tool run` requires both before it populates `ToolContext` reservation ownership. Direct manual CLI tool calls, including calls with only `ORBIT_RUN_ID`, remain unowned.

The older `AgentRuntime` trait and `providers/*_cli.rs` files are not deprecated leftovers; they are the shipped CLI agent implementation.

---

## 8. Job Execution Semantics

The executor implementation lives under `crates/orbit-engine/src/activity_job/job_executor/` after [T20260509-2]. `mod.rs` owns the public exports and run entrypoint, while responsibility-focused child modules own audit projection, execution context, templating, step retry/recovery, target dispatch, parallel/fan-out/loop constructs, validation, and the small fan-out semaphore. The outward `activity_job::job_executor::{JobOutcome, execute_job_with_resume, resolve_job_catalog_refs_for_execution, validate_job}` surface is the supported execution API.

### 8.1 Template rendering and pipeline context

The executor exposes outputs as `{{ steps.<id>.output.* }}`. Initial context follows the §3 merge contract: object caller input overlays object `job.default_input`, while `null` and non-object inputs keep their special cases. Step `default_input` is rendered recursively. An exact step-output reference preserves its source JSON type; other template-bearing strings are rendered and parsed back into `Value` when the result is valid JSON. Literal strings without templates stay strings. The exact whole-input forwarding exception is described in §3.

`fan_out` workers see `{{ item }}` / `{{ input.item }}`. Loop bodies see `{{ input.iteration }}`.

#### Durable agent-step state

Direct agent responses are advisory audit/diagnostic data. Workflows gate on durable records: task fields and artifacts written through the task surface, deterministic action checkpoints persisted by the executor, or purpose-built durable operations. No generic agent-callable pipeline-state read/write tools are registered. `orbit.task.update` remains the task persistence boundary for `execution_summary`, comments, and lifecycle fields; deterministic step output is persisted by the engine rather than trusted from an agent response. The generic state-tool surface was removed in [ORB-10738].

### 8.2 `when` and `retry`

`when` is evaluated once, before retry. A skipped step is a successful no-op and does not retry. It records no output, so a later `steps.<id>.output` reference fails as described below. Its top-level checkpoint is still `success` with a null output, the shape every reader of completed steps relies on, plus a `PipelineState.skipped_steps` marker: a resumed run skips the step again and leaves its output absent, exactly as the uninterrupted run did, while an executed step's genuine `null` output is restored (ORB-21581). Checkpoints written before the marker existed restore the null.

The shipped auto-task CEL `wait_until` and `expire_when` fields in §8.14 are distinct from
this guard. They must not change existing `when` grammar, skip behavior or the
output-reference rules below.

After [T20260509-11], the shipped condition grammar remains equality-only (`==` / `!=`, combined with `&&` / `||`); skip-on-empty guards express emptiness as `!= 0` or `!= []` rather than numeric comparisons, preserving the `orbit run ship` auto-mode empty-backlog no-op behavior.

**A step output read by any `when:` / `break_when:` condition must belong to a step that cannot be skipped independently of the reader** (ORB-11325): either a step that always runs, or a step whose every skip guard is also a guard the reader sits under (the shared-guard exemption below). Two facts combine to make this a hard requirement rather than a style preference: `condition::evaluate_bool_expr` (`crates/orbit-engine/src/condition.rs`) splits the expression on `||` up front, then splits each group on `&&` and identifies each atom's comparison operator only as it evaluates it, rendering each visited operand on its own through the template engine (a rendered value is compared, never parsed). Splitting is not rendering: `&&` short-circuits within every group — after a false atom, later atoms in that group never render, including in a group visited after an earlier true `||` group (`true || false && <missing>` is true) — while `||` does not short-circuit across groups, so an earlier true group does not stop later groups from being visited, and a lone later atom renders even after a true group (`true || <missing>` and `true && <missing>` error, while `false && <missing>` is false). The first evaluation error stops all remaining evaluation, including later operands in the same group and later `||` groups: `true || <first_missing> || <second_missing>` fails on `first_missing` and never renders `second_missing`. And a step skipped by `when:` records no output at all, so any reference to it resolves to `template.rs`'s `no data recorded for step '{step_id}'` error. Together, a condition that reads `steps.<id>.output` for a step that itself carries a `when:` renders that reference whenever every preceding atom in its group is true and no earlier operand has already failed — including when it is the first or only atom of a later `||` group — and so fails at runtime on exactly the branch where the referenced step would have been skipped, the branch an author is least likely to exercise first, since the happy path usually runs it. `validate_job` therefore stays deliberately conservative: it scans every `steps.<id>.output` reference in every `when:` / `break_when:` syntactically, up front (see below), and rejects a referenced step that can be skipped independently of the reader, regardless of its position behind `&&`, so short-circuiting cannot bypass the guard on the branches where the preceding atoms are true and the reference does render.

The working alternatives are to end the run on the stranding branch instead of skipping past the reader — give the branch that would leave the reference unresolved its own unconditional failure — or to make the referenced step always run and say which branch it is on in its output. `task_gate_pipeline` does the latter (ORB-15514): `starvation_check` carries no `when:` and returns `deferred: false` when the wait reserved and the deferral otherwise, so `dispatch_child` and `release_reservation` read `steps.starvation_check.output` on every run. Three plausible-looking workarounds do not help, and are not worth retrying:

- `A == x && B != true` — `&&` short-circuits within the group, so `B` renders only when `A == x` is true; that is exactly a branch where a skipped `B` fails, and `validate_job` rejects the `B` reference syntactically regardless of its position behind `&&`, so placement there cannot bypass the guard (see the conservative-validation paragraph above).
- Gating the reading step with the same `when:` as the referenced step — the reading step's own `when:` is still evaluated (and rendered) for every run, so the reference inside it still renders and still fails when the referenced step was skipped.
- A single-iteration `loop:` wrapping just the referenced step as a grouping construct — this only renames which id is skippable. If the loop step itself carries the `when:` that used to guard the body step, then when that condition is false the *loop* is skipped, the body step never runs, and a reader outside the loop still finds no data recorded for the body step's id. Wrapping the referenced step *and every reader of its output* together in the same guarded block does work (nothing outside the block needs the skipped id), but wrapping only the referenced step does not.

Catalog load enforces this: `validate_job` (`crates/orbit-engine/src/activity_job/job_executor/validate.rs`) walks every step's `when:` and every loop's `break_when:` for `steps.<id>.output` references and rejects the job, naming both the reading and the referenced step, when the referenced step may be skipped independently of the reader. Skippability is inherited (ORB-11346): `run_step` returns before running any body when a guard is false, so a step nested in a `parallel:`, `fan_out:`, or `loop:` block under a `when:`-carrying ancestor is skipped with that ancestor and records nothing, however unguarded the nested step looks on its own. The validator therefore compares guard *chains* rather than a per-step flag: a guard the reading step itself sits under skips both steps together and can never strand the reader, which is exactly what keeps the admissible shapes above valid — wrapping the referenced step and every reader of its output in the same guarded block, and a guarded loop's `break_when:` reading its own body step.

That shared-guard exemption is relative to execution order, not mere set membership (ORB-11361). `when:` is evaluated before the step body, so a step does not sit under its own guard when its condition is rendered: a container `when:` that reads a nested body or worker output, and a step `when:` that reads that same step's output, are rejected even though the referenced step's recorded chain includes the reader id. `break_when` is the opposite — it is evaluated after the loop body — so a guarded loop may still read an earlier body step. A later sibling `when:` that shares an enclosing guard with the referenced step remains valid.

Fan-in `collect` aliases carry the producing fan-out step's guard chain too. A condition reading `steps.<collect>.output` is rejected if the fan-out can be skipped independently of the reader; the diagnostic names the reader, the producing step, and the alias. A guarded worker does not make the collected output skippable: a fan-out that runs still records the collection, including an empty collection when there are no items. If several steps write the same output key, validation conservatively checks every producer's guards so a later writer cannot hide an unsafe reference.

Step IDs must be unique throughout a job, including parallel branches, fan-out worker templates, and loop bodies. `validate_job` rejects a duplicate and names the ID before checking conditions. A fan-in `collect` alias may equal its own fan-out step's ID; it is another name for that output, not another step.

The retry wrapper re-runs the whole step body up to `max_attempts`, with full jitter under an exponentially or linearly growing backoff cap. Some errors bypass retry:

- tool denial
- unknown deterministic action
- host-required structural errors
- job validation errors

That rule comes straight from `DispatchError::is_non_retryable()`.

### 8.3 `parallel`

Parallel branches run under `std::thread::scope`. Join policy is:

- `all`
- `any`
- `quorum { n }`

Before any step runs, `validate_job` rejects a parallel quorum unless `1 <= n <= branches.len()`, naming the owning step. An empty parallel block therefore cannot use a quorum join.

The executor emits `StepJoin` with per-branch outcomes. If the join policy fails and any branch produced a structural error, the first error is surfaced instead of only `success: false`.

### 8.4 `fan_out` / `fan_in`

`fan_out.items` is template-rendered into an array of at most 256 entries (each item gets its own scoped thread, so a larger list fails the step rather than exhausting OS threads; a `fan_out` nested anywhere under another's worker, directly or through `parallel:` branches or `loop:` steps, is refused at validation because the per-block bound would multiply). Rendered text that parses as a JSON array is that list. Valid JSON of any other kind — `null`, an object, a number, a bool, or a string — fails the step with `JobExecution` naming `fan_out.items` before any worker runs; splitting that text on commas would dispatch fragments such as `{"a":1` and `"b":2}`. Text that is not JSON, such as a bare `A, B` list, still splits on commas and whitespace into string items. Workers run concurrently behind a counting semaphore, so `max_workers` is a true concurrency bound, not just metadata. `fan_in.collect` can persist the ordered worker outputs under a separate pipeline key in addition to the step id itself.

An optional `fan_in.errors` key publishes a separate position-aligned array:
null for successful workers and an error string for failures, including
unsuccessful outcome messages and panic diagnostics. Output collection keeps
null slots for failed workers. A successful `any` or `quorum` join retains
both arrays, and compound checkpoints restore the errors on resume. Empty
blocks publish empty arrays. The errors key must be nonempty and distinct
from the fan-out's own id and collect alias; it carries the same guard chain
as the collect alias and is cleared when final recovery reruns the step.

A join that fails without a worker error keeps the first unsuccessful
worker message in item order, preferring a provider-classified message over
an ordinary failure message. Among provider messages, the first in item
order wins. The run therefore retains a provider marker such as
`[provider_unavailable] provider=<name>` even when an earlier worker failed
on the work. Workers without messages do not displace a later diagnostic;
with no worker message the generic `completed with success=false` fallback
stays.

Collection does not itself interpret a successful activity call whose payload
reports a failed child run. A parent that waits on child workflows must pass
the collected wait entries to `pipeline_success_guard` after fan-in. The CI
failure sweep does this only when its filer reports a nonzero pilot-candidate
count: independent successful pilots finish and apply before the guard makes a
failed, stale, cancelled, interrupted, or timed-out pilot visible as a failed
sweep, while a genuinely empty candidate list remains a successful no-op.

Workers use isolated pipeline maps initialized from the parent at dispatch.

`validate_job` also rejects a `fan_in` quorum with `n == 0`, naming the owning fan-out step. Positive fan-in quorums are accepted at validation because the item count is rendered at runtime; `max_workers` limits concurrency, not the total number of workers.

### 8.5 `loop`

A loop runs either:

- once per rendered `items` entry
- or up to `max_iterations` when `items` is absent

`loop.items` uses the same rendering rules as `fan_out.items`. Non-array JSON fails the step with `JobExecution` naming `loop.items` before the first iteration.

The body runs before `break_when`, so steps can populate fields the break expression reads. If `items` exceeds `max_iterations`, execution fails structurally instead of truncating. Exhausting the planned iterations without satisfying `break_when` emits `LoopDidNotConverge` but returns a successful loop outcome with `broke: false`; a workflow that requires convergence must check that output, or set the optional `fail_when_exhausted: true` (default false, omitted from serialized jobs when false). With it set, exhausting the planned iterations while `break_when` is set and never held keeps the `LoopDidNotConverge` event but fails the step with failure code `loop_exhausted` and a message naming the loop step, its iteration count and `max_iterations`; the failed outcome still carries the usual loop output. A loop ended by its `timeout_seconds` budget keeps its successful outcome. The shipped `workspace_pull_pipeline` `drain` loop sets it.

Optional `timeout_seconds` and `interval_seconds` are templated non-negative,
finite seconds, rendered once at loop entry. The timeout uses monotonic elapsed
time, including body execution. Zero runs no body. Expiry is checked before
each iteration; an in-flight body is not preempted. After a body that did not
break, the interval delays the next iteration, capped at the remaining budget;
there is no delay after the last structural iteration. `max_iterations` remains
an independent backstop. The successful loop output includes `timed_out` and
`last_output` (the last completed body step's output, or null when none ran),
alongside `iterations` and `broke`. Readers after a possibly empty loop must use
that output rather than reference a body step that may never have run.

The shipped admission gate binds these fields to `max_wait_seconds` and
`poll_interval_seconds`. Its starvation step consumes `last_output`; with no
attempt, it reads current blockers without acquiring a reservation. Expiry
therefore still produces an audited successful deferral, without a delivery
child or a task status change. A body step already in flight may finish after
expiry: `timed_out` can therefore be true even when `broke` is true. The gate
releases any such late reservation before deferring. Successful reservations
within the budget retain normal child
supervision and terminal reservation cleanup.

### 8.6 Persisted state for v2 job runs

Every job run is a persisted pipeline run. `orbit run ship`, `orbit.pipeline.invoke` + `orbit.pipeline.wait`, and — after [ORB-10801] — `orbit run job` all submit through the same path in `app/run/pipeline/submit/pipeline_run.rs`: the run is persisted, a detached worker is spawned, and the caller returns. `orbit run history -j <job_id>` and `orbit run show <run_id>` inspect the returned ID. `--wait` blocks on the submitted run and maps a non-success terminal state onto a nonzero exit.

Named `ci_failure_sweep_pipeline` submission resolves and persists one
`integration_branch` before inserting the run. Precedence is non-empty run
`integration_branch` (then its supported `base_branch` alias), non-empty trusted
job `default_input.integration_branch`, registered workspace `base_branch`, then
explicit `[workflow] base_branch` config for an unbound workspace. An empty or
null run field requests the default. Whitespace and an `origin/` prefix are
normalized once before persistence, matching pilot branch resolution. Missing
authority, a non-string override,
or an invalid Git branch name refuses admission. The built-in config default
and GitHub's default branch do not establish integration authority. Both
`collect.integration_branch` and every pilot child's `base_branch` use this
persisted input; GitHub's default remains the release branch, scanned separately
when it differs. Replay/resume with a resolved input retain that branch.

This preserves the shipped-job trust boundary: named execution searches explicit
job directories and the global catalog, excluding workspace copies of shipped
jobs even though catalog listing can display them. Editing the workspace CI job
therefore cannot configure a scheduled named sweep. Set the registered base,
explicit config for standalone use, or supported run/trusted-catalog input.
Direct YAML execution retains its explicit-definition/input contract.

A direct YAML path names an unmanaged file, so its exact validated definition is snapshotted to `state/job-runs/<run_id>.job.yaml` before submission returns; the worker prefers that snapshot over catalog resolution, and an edit or deletion of the source afterwards cannot change the submitted run. Catalog ids keep name resolution as their contract ([Job catalog discovery honors layer precedence](./4_decisions.md)).

Snapshot reads validate the run ID as a filename stem, resolve the owning directory, and open the leaf without following symlinks. The reader checks the opened descriptor is a regular file and reads that same descriptor. Only an absent snapshot permits catalog resolution; a symlink, directory, unreadable file, or malformed definition refuses execution and resume.

So early v2 failures never leave `steps: []` without a surfaced `error_message` [T20260423-0445]:

- if a persisted v2 pipeline fails and no recorded step already carries error detail, the pipeline worker writes a synthetic failed `JobRunStep`
- if a foreground run (`orbit job replay`) succeeds, its wrapper writes a synthetic successful `JobRunStep` containing the final pipeline snapshot
- that synthetic step uses `target_type: job` and `target_id: <job_id>`
- the step's `error_message` carries the concrete executor error (or a fallback `success=false` summary for message-carrying non-success results)

This operator-surface repair keeps `orbit run ship --json`, direct `orbit run job`, `orbit run history`, and `orbit run show` actionable without adding a second run-level error channel.

After [ORB-00075], `orbit run ship` is the single public shipment command: omitted task IDs run auto mode, provided task IDs seed explicit singleton bundles, and both forms submit `task_auto_pipeline` asynchronously. Dispatch output is workflow/job/run identity plus pointers to `orbit run history -j task_auto_pipeline` and `orbit run show <RUN_ID>`; waiting reasons and terminal details live on those durable inspection surfaces.

PR delivery and the shipped `task_local_pipeline` support one distinct task per leaf run. The shared submission boundary
loads the submitted definition and rejects multiple tasks in any leaf using
`git_commit scope: all` before worktree reclamation, admission-policy capture or
run insertion.
This applies to catalog jobs, direct YAML snapshots and parent-authorized children,
including renamed copies of PR and local leaves. The public foreground YAML API checks
the same contract before inserting its run. The gate's delivery resolver rejects the
same unsupported bundle before reserving any footprint. Duplicate task IDs normalize
to a singleton. Existing retained runs and checkpoints are not rewritten by a refusal.
`task_auto_pipeline` and `orbit run ship` may carry multiple task IDs because they
dispatch separate singleton leaves. The shipped local leaf is not a bundled-delivery alternative to the PR leaf.
A custom local pipeline may accept multiple tasks when its commit steps explicitly use
`git_commit scope: per_task` and it supplies compatible per-task validation, no-diff
and recovery handling. That scope keeps multi-task commit ownership and attribution. The
commit singleton guard and its summary, validation, review, publication, auto-fix
and no-diff contracts remain unchanged.

After [T20260505-8], active job runs can be cancelled through the same durable run surface. `pending`, `running` and `retrying` runs transition to `cancelled`; terminal runs remain immutable. Pending cancellation only rewrites the run bundle and pipeline snapshot, so a later pipeline worker observes `cancelled` and exits without claiming the run. Running cancellation first validates the stored owner PID start-time token, then signals the owner process group on Unix with a bounded graceful period and `SIGKILL` escalation. It then stops, the same way, the provider processes and the shell and script step processes that the run's audit trail still has open: each runs in a process group of its own, which the owner signal does not reach. A process that cannot be confirmed stopped fails the cancellation. `JobRunCancelled` legacy audit payloads include run id, previous/final state, actor/source, whether signaling was attempted, and the signal outcome. A `run.cancelled` v2 event records the actor, source, optional reason, and prior/final state for `orbit run events`. Operator cancellation records its task disposition and reason durably before signaling: the default returns coupled tasks to `backlog` with the candidate preserved, while `orbit run cancel --block` keeps the prior blocked transition. Dashboard cancellation uses the backlog default.

Admissions stop and graceful pull-drain cancellation preserve a worker's first checkpoint even when the run is already `running` but has no pipeline state yet. On `NoState`, each control inserts an empty base state only if absent, then retries its transactional update against the current run status. A worker checkpoint or child lineage written in that window survives; a run that terminalized receives no new effective control [ORB-15611].

After [T20260505-21], whole-run replay creates a fresh durable `JobRun` from an existing run's persisted input and the current catalog job definition. Replay never mutates the source run bundle or source audit envelope; lineage lives on the new run as `retry_source_run_id` and in the new v2 `run.started` audit envelope. This is intentionally whole-run only: every step executes from step 0, and changed or deleted job YAML is resolved at replay time rather than read from a source-run snapshot.

Replay takes the shared workspace-claim and drain-entry admission gates before creating a run: a replica checkout or a task held by a live execution claim cannot replay delivery. `orbit job replay` remains foreground and accepts `--claim-token` (or `ORBIT_WORKSPACE_CLAIM_TOKEN`) for the workspace claim holder. Historical trusted-host admission is stripped and review admission is captured from current policy. Both foreground and detached replay discard automatic crew selections and captured pools for the delivery pipelines, then select under current pool policy and standing provider-failure holds. A crew whose recorded selection source was `explicit` is retained; caller-supplied pool overrides and crew allowlists remain in the replay input. The dashboard's `POST /api/runs/:id/replay?workspace=…` instead persists and submits a detached worker, returning `{run_id, state}` with `state: submitted | queued` immediately; its body optionally carries `claim_token`. It requires the `job.run` operator capability and additionally checks the completion capability when the recorded input carries `completion: done`.

After [ORB-10002], the executor also persists per-step recovery checkpoints, and interrupted runs are resumable. After each completed *top-level* step, `execute_job_with_resume` calls `RuntimeHost::checkpoint_step`, which orbit-core records into the run's existing persisted `PipelineState` (`step_states`, `step_outputs`, `next_step_index`, and the step's output merged into `pipeline[step_id]`; the checkpoint payload is the completing step's output alone, so per-step persistence cost does not grow with the run) — no new table; the checkpoint store is the `pipeline_state_json` column that already backs run state (since schema v38 it lives in the 1:1 `job_run_states` table, so run listings never read it). Checkpoint failures are non-fatal (a `tracing` warning; the run continues without durability). Orphan reconciliation — which already probed `pid` + `pid_start_time` owner identity on run list/show/exec and now also runs best-effort at workspace open (`composition::from_resolved_roots`) — finalizes conclusively-dead-owner `running` runs to a new terminal `interrupted` state (`RunEvent::Interrupt`) instead of `failed`, with an `interrupted` diagnostic step carrying the liveness reason; inconclusive probes still leave the run alone. `orbit job resume <run_id>` accepts `interrupted` / `failed` / `timeout` runs, plus `held` runs carrying a forge hold, and creates a fresh linked run (`retry_source_run_id`, `attempt + 1`) whose seeded `PipelineState` comes from the source's checkpoints: top-level steps recorded `success` are skipped (audited as `step.skipped` with a resume reason) and their outputs are fed back into the pipeline for later steps' templates. Checkpoint granularity is intentionally the top-level step — `parallel:` / `fan_out:` / `loop:` blocks re-run as a whole if incomplete — and in-memory agent sessions are not restored across processes. A completed compound step also checkpoints every other pipeline entry it exposed (nested step outputs, nested fan-in `collect` aliases) into `PipelineState.compound_outputs[step_index]` in the same write [ORB-13420], so a resumed run's later steps render the same `steps.*` values as an uninterrupted run; a top-level fan-in alias is derived from the step's own checkpointed output rather than stored twice. Entries written by a failed branch tolerated by a successful `any` / `quorum` parallel join are kept as the uninterrupted run exposed them. Checkpoints recorded before `compound_outputs` existed restore the step's output and top-level fan-in alias only; nested outputs they never recorded stay absent, so a template reading one fails with the usual "no data recorded" error. A source run with no successful checkpoint degrades to whole-run replay semantics. A run that ends `success` or `cancelled` can never resume, so the terminal write compacts its state in the same transaction [ORB-14587]: `pipeline_patches` and `compound_outputs` are dropped, and each step output the `pipeline` already holds (every checkpointed one) leaves `step_outputs` for a JSON pointer into `pipeline` in `step_output_pointers`. Readers go through `PipelineState::step_output`, which reads either form; `failed`, `timeout`, `interrupted` and `held` runs keep their full checkpoints.

Resume planning also refuses generic resume for claimed execution, operator source-repair runs, review-reconciliation invocations, and trusted-host invocations: those admissions cover one attempt. An `interrupted` run whose recorded owner is confirmed alive is refused; an inconclusive liveness probe alone does not refuse it. These checks precede checkpoint reuse in `app/run/resume/plan/planning.rs`.

After [ORB-10470] / [Resume is a durable submission scoped by explicit retry lineage](./4_decisions.md#resume-is-a-durable-submission-scoped-by-explicit-retry-lineage), resume is a durable *submission* scoped by explicit retry lineage. [`app::run::submit_resume_run`](../../../crates/orbit-core/src/app/run/resume/submit.rs) persists the resumed run seeded with the source's checkpoints and hands it to the same detached pipeline worker `submit_ship_run` uses, so `POST /job-runs/:id/resume` and `orbit job resume` return the new run ID as soon as it is durable. CLI `--wait` joins that detached run and maps its terminal outcome to the exit code; the resumed pipeline never occupies the caller process. The pipeline worker takes its resume cursor from the run's *own* persisted `PipelineState`, which makes checkpoint reuse a property of the run record rather than of the caller and makes a worker restart idempotent — steps already recorded `success` are skipped, never re-dispatched. Before the first step runs, resume reconciles the tasks its lineage owns (the source run, its `retry_source_run_id` ancestors, and their descendants, narrowed by the run input's `task_ids` when present): a task blocked by that lineage's own failure is re-admitted to `in_progress`, and its `job_run_id` is realigned to the batch id the reused checkpoints carry (`steps.<worktree>.output.job_run_id`). This closes both halves of the F2026-07-122 catch-22 — checkpoint resume skips `worktree_setup`, so nothing else would re-claim the task — while leaving `load_handoff_context`'s ownership equality check untouched: a task owned by a run outside the lineage is never re-admitted or re-stamped. Planning compares each targeted task's `job_run_id` and `job_run_machine` with that lineage before a resumed run is inserted. A binding on another run or another machine refuses the resume, names that binding, and tells the operator to continue it on its machine or admit a new attempt after an authorized rebind. Resume does not copy checkpoints or render validation input for that binding, and it does not overwrite the claim. A lineage resume re-keys only the pipeline document's run id; `job_run_id` and `batch_id` inside the copied checkpoints and input stay the batch that created the worktree, which is the id lineage reconcile restamps the task onto. The attach guard that rejects validation evidence from a run that does not own the task stays in place (F2026-07-121).

After [ORB-12966], a retry lineage has at most one live run. Every run in a lineage reuses the same checkpointed worktree and task claims, so [`app::run::submit_resume_run`](../../../crates/orbit-core/src/app/run/resume/submit.rs) admits through `JobRuns::insert_resume_job_run`, which probes the lineage (the source's `retry_source_run_id` ancestors and every run descended from any of them) for a `pending`, `running`, or `retrying` run and inserts in the same SQLite `IMMEDIATE` transaction. A live member refuses the resume with the typed `OrbitError::ResumeRunInFlight` naming it — HTTP 409 and MCP/CLI code `resume_run_in_flight`, each carrying `run_id` — so concurrent resumes from any surface or process yield exactly one run. Stale owners are reconciled first, so a run orphaned by a reboot does not block the resume that recovers it. Once the live run is terminal, resuming is allowed again and chains from the run the caller names (its checkpoints, `attempt + 1`), not from the lineage's latest attempt.

After [ORB-10631], all four ship surfaces — interactive `orbit run ship`, the dashboard endpoint, the MCP `orbit.workflow` action `ship` tool, and the deterministic routine action — enter `app::run::submit_ship_run` before run insertion. Surface adapters still resolve their own request syntax and attribution, but the runtime owns canonical input construction, the in-flight explicit-task guard, pipeline audit emission, and durable job-run insertion. This keeps the CLI's output projection behavior while making the guard and every other submission check impossible to bypass by choosing a different front door.

After [ORB-10070], orphan reconciliation also covers `pending` runs. Pipeline workers claim their queued run at startup (`claim_pending_job_run_owner` records `pid` + start-time token while the run is still `pending`), so a queued run polling for its admission slot carries a probeable owner exactly like a running run. Reconcile finalizes a pending run as `interrupted` (`Pending + Interrupt` is now a legal transition) in two conclusive cases: its claimed owner is `Mismatch`/`Missing`, or it was never claimed and is older than a 30-minute grace window (covering workers that died before claiming and queued runs written by pre-claim binaries, e.g. stranded by a host reboot after their parent run was interrupted). Inconclusive probes and fresh unclaimed runs stay `pending`. `orbit doctor`'s `job-runs` check reports both orphan classes read-only, and `orbit run cancel <run_id>` gives operators a direct terminalization path.

After [ORB-12969], a run finalized `interrupted` blocks its coupled tasks the same way `failed` / `timeout` do, with the same protected statuses. Cancellation blocks only when the operator explicitly requests `--block`; its default instead records a cancellation event and returns the task to backlog. Left `in-progress`, a task stranded by a host reboot looked identical to healthy in-flight work. The interruption block records a distinct `workflow_run_interrupted` status event whose note carries the run id, the reconciliation error code (`process_not_found`, `token_mismatch`, `never_claimed`, …), and the `orbit job resume <run_id>` command, so an operator can tell "resume it" apart from "diagnose it". Orphan reconciliation hands its diagnostic to finalization because it records its diagnostic step only after the interrupted write wins. Resume's lineage reconciliation re-admits these tasks exactly as it does failure-blocked ones.

After [ORB-21876], reconciliation leaves a run with an unfinished cancellation request to its canceller. A cancel's own signal makes the owner read as gone before the canceller reads the run again, and the worker's supervisor already defers to the request, so the dead owner in that window is the cancellation working, not worker loss. Without this, any `orbit` process reconciling in the window wrote `interrupted`: the task was blocked for recovery and `run show` named an unexplained SIGTERM, while the operator's cancellation ended `already_terminal`. A request stops holding the run once it reports `failed`, or 120 seconds after it was made, so a canceller that died cannot strand the run; reconciliation then finalizes it `interrupted` as usual.

The public `orbit.task.show` delivery field authenticates inherited commit evidence through at most 64 host-stored `retry_source_run_id` parent links. Every link must exist in the answering workspace, hold the same delivery job and submitted task, and resolve the same deterministic commit step and logical index. The copied checkpoint through its producer must match the producer's checkpoint and named pipeline entry exactly; compacted output pointers must still name that step. The producer must have a successful activity execution record for the step. V2 runs can retain those records only in the host audit trail: the reader inspects at most 256 same-workspace/run step lifecycle events, checks their host identity and stored metadata, and pairs step start/finish by identity. Host audit metadata supplies execution identity and time, never commit or landing bytes; response envelopes remain unusable as evidence. Missing, cyclic, over-depth, foreign or inconsistent evidence is unavailable; siblings, input claims, provider envelopes, task status and forge history supply no fallback. The reader never rewrites retained checkpoints.

`commit.provenance.source_run_id` names the producing run and `commit.observed_at` retains its step timestamp. `commit.head_sha` remains the actual host-created commit even when a later authenticated rebase refreshed the candidate. A resumed landing requires the current run's own deterministic checkpoint and successful execution record; its provenance names that run. Logical checkpoint indices come from the resolved definition, while execution records after resume use tail-local indices; step identity binds them, never a positional lookup into the resumed records. Existing observation fields and schema version remain compatible; the optional source-run provenance is additive.

Resume readmission records the resumed run as the cleanup owner in task history while preserving the checkpoint batch's `job_run_id` for delivery handoff. Terminal cleanup checks the latest readmission and its batch binding under the task lock, so a failed or interrupted resumed run blocks the tasks it readmitted even if its worker never started. A newer resume or a changed task binding supersedes that coupling; replaying an older run's cleanup cannot block the newer attempt. The ordinary protected statuses, final-recovery requeues, and validation/provider holds remain authoritative, including preserving tasks already in review.

After [ORB-10461], every detached pipeline worker appends stdout and stderr to the private run-addressable path `.orbit/state/logs/<run_id>.worker.log`. The parent-side startup observer records that path in claimed/failure audit events. If the child exits before setting its pending-run owner, the observer terminalizes the same run as `interrupted` and copies a redacted, bounded tail of the worker output into the synthetic diagnostic step; startup and action-registration errors are therefore inspectable by run id without waiting for the stale-run grace window. Normal claimed-worker execution and admission polling are unchanged.

A pipeline wait (`--wait`, `orbit.pipeline.wait`, agent-invocation waits) rereads durable run state once per poll interval. When the waiting process also launched the worker (the usual `--wait` case), its startup observer wakes the wait as soon as it has reaped the worker and settled any run the exit left non-terminal. The wait does not have to sleep out the rest of its interval. The wake is a process-local counter and condition variable. A wait reads the counter before each snapshot, so an exit between the snapshot and the sleep is not lost. The wake only triggers a reread: durable state decides the outcome, and any worker exit in the process wakes every wait in it. A run whose worker another process launched, a worker the waiting process does not reap, and a cancellation the canceller terminalizes all fall back to the poll interval. The caller's deadline, its poll input and the poll defaults are unchanged. Nothing is registered per run, so there is nothing to clean up.


### 8.7 Invocation metrics

The dashboard metrics endpoints read knowledge usage from job-run state (`/api/metrics/knowledge`) and agent, tool, task, and invocation usage from the SQLite invocation store (`/api/metrics/activity`, `/api/metrics/tools`, `/api/metrics/task/:id`, `/api/metrics/invocations`). They do not scrape `.orbit/state/audit/v2_loop/` or diagnostics JSONL. Each invocation row records the workspace whose run produced it, taken from the recording runtime's job-run partition rather than from the ingested payload. Historical run ids can collide across workspaces, so listings filtered by `job_run_id`, the reliability counts, and the activity/tool aggregates match on that workspace; legacy rows the store could not attribute to exactly one workspace match neither. The provider ledger stays host-wide by contract. `/api/metrics/activity` answers a bare array, so what its rows cover, including the invocations left out for recording no model, travels as JSON in the `x-figure-coverage` response header; `/api/metrics/knowledge` carries `coverage` in its body.

Activity and task metric token totals normalize each invocation using its provider,
model, and recording date, including cache reads and both cache creation buckets.
Activity averages, percentiles, and ordering use those per-invocation totals.
When the model's basis is unknown or its counters cannot be reconciled, these
metrics retain the reported input plus output as a fallback; cost accounting
instead marks that invocation as uncovered. The individual input and cache fields
remain the provider-reported counters.

Reliability's count-only reads use a covering SQLite index on workspace, timestamp, run and activity, installed by the additive `invocation_reliability_window_index` migration. Because the store collects no planner statistics, SQLite also favours that covering index for lookups that bind only the workspace; the implement_one succeeded-candidate selection therefore pins its later-invocation probe to the workspace/run index, so each candidate reads its own run rather than the whole workspace [ORB-21827]. Catalog role projection reuses parsed roles only while all definition bytes and their precedence order remain unchanged; catalogs with diagnostics are parsed again so their diagnostics remain visible. Each request takes a fresh snapshot of definition bytes. The fleet endpoint shares one request-scoped read set across workspaces, so its initial snapshot walks and reads shared global and plugin definitions once per request. On a warm role-memo hit, that snapshot confirms the cached roles still match and avoids parsing each workspace's catalog again. On a cold or invalidated memo miss, each workspace's catalog is loaded and parsed independently. When the initial snapshot is readable and parsing returns no diagnostics, a fresh definition snapshot is read after parsing to check for edits before memoizing. Catalogs with diagnostics are not memoized, so their per-workspace parsing repeats on later requests. No read set is kept between requests [ORB-22422]. Each workspace's read and phase timings are logged at debug level. Latest-run reads and decoding still run on every request, including cache hits, so their errors remain visible. The memo holds at most 128 workspace entries; eviction only causes another parse.

V2 jobs persist invocation traces explicitly after [T20260426-0526]. `DispatchOutcome` carries optional trace data; the executor attaches run and step IDs; orbit-core stores canonical agent/model names plus task IDs from rendered input and refreshes the token scoreboard.

The trace comes from the provider's structured stdout, using the same parser that validates Orbit response envelopes.

### 8.8 Run trace inspection

`orbit run show`, `logs`, `events`, and `trace` inspect already-scheduled runs and resolve an omitted run ID to the most recent run.

After [T20260426-0709], `orbit run show <run> -s <id>` treats the v2 envelope's activity DAG `step.id` as primary. This matters because durable v2 runs may store a synthetic job-level `JobRunStep`, while the envelope records actual YAML step IDs. `JobRunStep.target_id` and numeric `step_index` remain fallbacks.

After [T20260426-0705], `orbit run events <run>` reads the v2 envelope chronologically and filters by step ID or event type. `orbit run trace <run>` renders the parent/child tree from `event_id` and `parent_event_id`. JSON mode is deterministic.

The CLI does not own envelope storage. `orbit-core` exposes accessors for v2 audit events and CLI invocation records, including derived step IDs and blob-backed stdout/stderr, keeping storage knowledge with the runtime layer.

### 8.9 Workflow worktree base synchronization

Task-shipping workflows that create worktrees (`task_pr_pipeline`, `task_local_pipeline`, and callers such as `task_auto_pipeline`) default `base_sync` to `remote` after [T20260427-45]. Remote mode fetches `origin/<base_branch>` and creates or resets task worktrees at that remote-tracking ref, so every candidate starts from published history rather than a stale local base.

Direct callers can set `base_sync: local` for local-only repos or unpublished base branches. That mode starts from the local base ref unless a configured `origin` can be fetched and safely advances it [ORB-28152]. With no origin or a failed fetch, setup falls back to the local base; a failed fetch is logged. After a successful fetch, an owner checkout equal to or ahead of `origin/<base>` also uses its local commit. If origin is ahead, a clean owner starts from the fetched commit without moving the owner's branch, index or working tree, while tracked changes in that behind owner refuse admission as `delivery_stale_branch` (untracked files do not count). A diverged owner is refused separately as `delivery_stale_branch`, regardless of tracked changes. In local-landing mode, a separate readiness check can refuse tracked changes in the landing checkout even when no owner-base freshness hold applies. The owner-base hold is distinct from the retained-branch hold, where the operator inspects a candidate branch.

The workspace auto drain resolves the workspace's ship mode once and forwards its `base_sync` choice to every detached `task_auto_pipeline` child. A local drain uses the selected, pinned admission commit for worktree setup and dependency delivery checks: this is the local base unless a successful fetch safely advances a clean owner to `origin/<base_branch>`. The local merge target remains the live local base and is resolved when the merge runs. A PR drain forwards `remote`, so setup fetches `origin/<base_branch>`. Direct PR ship input still omits `base_sync` and inherits the remote default.

The local pipeline deliberately separates those two moments after [ORB-10604]: worktree setup still honors the caller's sync mode, but its merge checkpoint always uses `base_sync: local`. A previous bundle can advance the shared local base and then fail during bookkeeping or publication; treating that in-session commit as the next merge's rebase target prevents one post-merge failure from turning every later bundle into the remote-mode "local base is ahead" refusal. Each retry re-resolves the current local base and rebases only its own worktree, so concurrent disjoint bundles converge through the existing fast-forward/rebase loop. Exhausted contention can still fail one bundle, but it does not poison the base for later local merges.

The remote-mode refusal remains part of `git_merge`: a caller that requests remote synchronization still fails when the local base carries commits absent from the fetched remote. Local mode is safe here by construction because the local pipeline owns the in-session base history. Publishing before bookkeeping was rejected as the general repair because local pipelines may intentionally run with `auto_push: false`; making publication unconditional would change the workflow's external-side-effect contract, while leaving it conditional would preserve the cascade for those sessions.

Publication is conditional on the invocation's authority [ORB-25144]. `task_local_pipeline`'s `push` step runs when `auto_push` is true and also, whatever `auto_push` says, under `completion: done`: the drain never sets `auto_push`, so a completed task could otherwise reach `done` with its merge only on the local base, contradicting the rule that local completion follows a successful push. A run that ends in `review` without `auto_push` still publishes nothing. The step passes `integrate_remote` to `git_push`: when the remote base moved past the local one (remote-only or diverged history, as when other hosts pushed meanwhile), `git_push` first merges the observed remote head into the local base in the checkout that holds it, then fast-forwards. The merge only adds history, so the merge shas the run recorded stay reachable from the pushed base, and the rewrite checkpoint (a force-with-lease path for rewritten PR branches) is never involved. A merge that conflicts is aborted, leaving the local base as it was, and fails the step as `push_integration_failed`; the run fails with the tasks in `review` (`mark_review` runs before `push`) and the error as the stated reason. Without `integrate_remote`, remote-only history is still refused.

### 8.10 Workflow task admission

After [T20260428-8], task-starting workflows own explicit admission instead of relying on generic task updates. After [ORB-11305] the admissible set is exactly `backlog` and `in-progress`: `backlog` is fresh authorized work, and `in-progress` is either this run's own idempotent retry or work a human explicitly restarted through `orbit.task.update`. `worktree_setup` moves the former into `in-progress` and leaves the latter alone.

Everything else is refused, because every other status is somebody's decision that the task should not be running: `proposed` and `someday` are unapproved or withdrawn, `archived` and `rejected` are closed, `review` and `done` are already handed off or completed, and `blocked` is a failed or interrupted run nobody has looked at yet. The set previously included `proposed`, `rejected`, and `archived`, which let a gate dispatching on a stale snapshot move a withdrawn, archived task to `in-progress` [ORB-11305].

The repair is that eligibility is re-asked at the boundaries where it is consequential, not just where dispatch was first decided, and that the answer cannot go stale between the check and the write:

- `invoke_and_wait` re-checks live admission for `admission_task_ids` immediately before submitting the child run. Already-shipped tasks (`review`/`done`) return the pre-existing succeeded no-op; a withdrawn task returns a non-success synthetic child result carrying the reason, so the gate's `release_reservation` step still frees the reservation before `require_child_success` fails the run. A task a live distributed execution claim holds returns a succeeded no-op as well: the claim is its one execution, so the gate neither runs it a second time nor fails over work in flight [ORB-13918]. A task that keeps an admissible status (`backlog`/`in-progress`) but is refused anyway — a pilot hold, a native-OS wait or an unreadable pilot receipt — returns the same non-success synthetic child result with the admission error as the reason, not a claim that its status changed. All four are audited (`gate.stale_noop`, `gate.withdrawn`, `gate.admission_refused`, `gate.claimed_elsewhere`). A task id that resolves to no task at all remains a hard activity failure — that is a malformed bundle, not a lifecycle decision.
- `admit_task_for_workflow_as_system` writes its `in-progress` transition under a store-level compare-and-set (`TaskHistoryUpdateParams::expected_status`), evaluated inside the per-task exclusive file lock after the bundle is re-read. A withdrawal landing between the predicate and the write loses the write rather than being overwritten.
- Symmetrically, failure/interruption cleanup and explicitly blocked cancellation in `block_on_run_failure` no longer block a task that is `proposed` or `someday`, joining `done`/`review`/`blocked`/`rejected`/`archived`. A withdrawal is routinely what *causes* the cancellation, and cleanup that ran after it would replace the owner's newer decision with `blocked`. The default operator-cancel path writes a reasoned backlog transition instead.

Recovery paths are unchanged: `orbit.task.update` with `status: in_progress` accepts `blocked` and leaves the task `in-progress`, which admission accepts, and a resumed run's `reclaim_task_for_resumed_run` restoration is a separate lineage-proven path that does not go through this predicate.

After [ORB-19214] ([scheduled tasks](../scheduled-tasks/2_design.md)), a status-admissible task can still be waiting for its time. A `backlog` task whose `not_before` is later than now is refused by the same workflow-entry predicate (`ensure_task_can_enter_workflow_honouring_schedule`), so explicit ship, the gate's dispatch re-check in `invoke_and_wait` and `admit_task_for_workflow_as_system` all refuse it with a typed `task_scheduled` error naming the time. The gate's re-check returns it as the non-success synthetic child result above. The backlog snapshot excludes it as `scheduled` and the owner's pull admission holds it, so neither a local drain nor a follower claims it. The hold is computed on each admission read, with no timer, so it lifts on the first pass after `not_before`. The only override is an operator's explicit ship (`orbit run ship <ids>` or the dashboard's Ship; ORB-25082), which overrides the drain's readiness gates and context-lock waits for the named tasks. It writes a `schedule_overridden` history event for that scheduled time before the run is submitted, and every route above reads the event as lifting the hold for that instant only. A future `not_before` with no matching recorded event is held, so changing it to a new instant reinstates the hold, while restoring an instant that already has an event keeps it overridden, because task updates leave earlier history in place. An `in-progress` task is not held: its start was already admitted. Resume restoration (`reclaim_task_for_resumed_run`) readmits only a task its own lineage had started.

Workflow admission stays separate from operator lifecycle updates and generic deterministic metadata stamping. An authorized `orbit.task.update` transition to `in-progress` records the guarded pickup semantics, while a transition to `backlog` approves proposed work; neither transition dispatches, cancels, merges, or completes a workflow. The actual workflow admission boundary still accepts only `backlog` and `in-progress`, still checks plan/dependency/delivery prerequisites, and records system-actor lifecycle history. Moving a task to `backlog` can make it eligible for a later configured sweep, but the edit itself does not dispatch anything.

Activity-authored status writes carry the status the worker observed and compare it again under the task lock. If an operator reclassifies, archives, restores, or reopens the task before the delayed worker writes, the activity loses without applying its status or accompanying execution evidence. Completion authorization and delivery checks remain at their own boundaries rather than being inferred from a task's status label.

After [ORB-10464] / [Workflow admission verifies dependency delivery into the pinned base, not just lifecycle completion](./4_decisions.md#workflow-admission-verifies-dependency-delivery-into-the-pinned-base-not-just-lifecycle-completion), status is only half of readiness. `worktree_setup` also checks marked commit history for each completed dependency outside the admitted batch; a dependency shipping in the same run is skipped because that run delivers it. An archived dependency counts as completed when its history shows that it reached `done` before it was archived. A missing dependency target is skipped at this boundary and handled by the lifecycle gate. The check runs after `base_sha` is resolved and before the worktree, the branch, or the `in-progress` transition exist, so a refusal leaves nothing behind. Delivery is decided by the `[ORB-NNNNN]` marker or `Orbit-Task: ORB-NNNNN` trailer every Orbit commit message carries (an older `[ORB-1, ORB-2]` subject list also matches), since squash and rebase merges rewrite the sha but preserve the message: a dependency is refused only when the repository holds marked commits for it (`git log --all`, remote-tracking refs included) and none is reachable from `base_sha`. Only the commit's own subject, body markers and `Orbit-Task` trailers establish delivery; quoted subjects on `Fixes:` lines do not. History searches filter those quotes before limiting accepted matches, so a newer repair quote cannot hide an older genuine delivery. A dependency with no marked commit anywhere is not refused. The refusal is built as the typed `OrbitError::DependencyNotDelivered`, naming the task, the dependency, the base ref and sha, and the commits found elsewhere. Its outcome depends on the status of the admitted tasks. When every task is still in `backlog`, `setup_worktree` converts it to `DeliveryRefusal::DependencyNotDelivered` (`delivery_dependency_not_delivered`), a held run that leaves those tasks in `backlog` unchanged; backlog selection also withholds such a task before dispatch as `dependency_not_delivered`, so the held run is the fallback rather than the usual path. When any admitted task is already `in-progress`, the refusal stays `OrbitError::DependencyNotDelivered` and is an ordinary run failure. `input.dependency_delivery: 'ignore'` disables the gate for work delivered under a different commit message. The refusal names the operator command, `orbit run ship <task> --ignore-dependency-delivery`: the flag sets the input on the ship run, and `task_auto_pipeline`, `task_gate_pipeline` and each delivery leaf forward it unchanged to `worktree_setup`, so it reaches the check from either entry point. The flag needs named tasks, and the `orbit.workflow.ship` tool and the dashboard do not offer it. Nothing in the check reads GitHub, so PR-backed and local-only dependencies verify identically.


### 8.11 Task PR handoff summaries

`task_pr_pipeline` sends the selected task IDs to `pr_open` as `completed_task_ids`. Before `pr_open` looks up or creates the pull request, the deterministic action reloads each task record, checks that the task still belongs to the batch, confirms it can enter review, and requires a meaningful persisted `execution_summary` for every completed task. Empty, whitespace-only, and explicit placeholder summaries fail the PR step with an error naming the task id; generated default PR bodies also omit placeholder summary details blocks. When callers pass a non-empty `body`, `pr_open` uses it in place of the generated task body after the same durable-summary guard passes; validation and review-fix sections can still be appended, and the final body is bounded to the GitHub byte limit. [T20260430-31]

After [T20260508-3], generated one-task PR bodies render the task contract first: `## Task`, optional collapsed `## Execution Summary`, `## Validation`, then `## Branch Freshness`. The task section includes the task link, description, and plain-bullet acceptance criteria so reviewers can see the requested work beside the implementation summary. Multi-task callers keep the legacy `## Tasks` plus files-changed layout until those paths are retired.

After [ORB-10644] / [Delivery fails closed against a base branch that can no longer carry work to the landing branch](./4_decisions.md#delivery-fails-closed-against-a-base-branch-that-can-no-longer-carry-work-to-the-landing-branch), `pr_open` and `pr_promote` also ask whether the base itself can still carry the work. The base name flows from `input.base_branch` through `prepare_branch` and `sync_base` untouched, and `resolve_worktree_start_point` is satisfied by any `origin/<base>` that resolves, so a base that merged and was deleted — or was restored to its pre-merge tip — still passed every check while the merge never reached the branch work lands on. A base is refused when either (a) the repository has an `origin` remote and the base branch is gone from it, or (b) an `input.landing_branch` is declared, differs from the base, and the base carries nothing that branch does not already have: the pinned `base_sha` is a strict ancestor of the landing tip, or the base has at most 25 unique commits and every one is already delivered there under its task marker. The marker probe keeps a base with more than 25 unique commits live rather than scanning an unbounded history. Distinct base and landing branches at the same SHA stay live: a freshly created stacked base has no work of its own to have landed yet, so it must accept its first delivery. Test (b) reuses the same `[ORB-NNNNN]` marker rule as §8.10, lifted into `vcs::commit::delivery_marker` so the dependency gate and the base gate share one definition; the pinned `base_sha` is the subject and only the landing branch is resolved live. The refusal is recorded as the `obsolete-base` handoff phase and names the stale base, the landing branch, the marker that already landed, and a recovery path. Ordinary non-stacked delivery is unaffected — with no `landing_branch`, or with it equal to the base, only the remote-existence probe runs — and `input.base_obsolescence: 'ignore'` disables the gate for a base deliberately kept off `origin` or one whose commits repeat an already-landed task id.

Clean-tree completion bypasses `pr_open`: the commit checkpoint verifies the applicable `no-diff-expected`, `no-diff.json`, or `already-landed.json` route described in §4.1.1, and the seeded pipeline takes `promote_no_diff` (`pr_promote` with `no_diff_expected: true`) without creating a PR or stamping a GitHub PR ref. A verified `finding-invalid.json` report (`verified_finding_invalid`) also sets `skipped_no_diff_expected`, but its task was already rejected at `commit`, so `promote_no_diff`, `complete_no_diff` and the local pipeline's `mark_review` and `complete_tasks` skip it [ORB-19635]. `pr_open` itself refuses a prepared branch with zero commits ahead of the pinned base, or any commits behind it. For a candidate with commits, the preceding `git_push` checkpoint publishes the branch, `pr_open` creates or reuses the PR, and `pr_promote` records its ref and moves participating tasks to `review`. `pr_created: false` on a normal `pr_open` output means it reused a PR.

After [ORB-10313], the VCS handoff seam uses one shared durable predicate (`reject_failed_delivery`) to block a task whose first nonblank execution-summary line is exactly `Outcome: failed`; other meaningful summary shapes remain deliverable, while empty and placeholder summaries keep their existing rejection. The predicate is enforced at two points so both fresh and resumed delivery stop against an explicit durable failure. First, `commit_batch_changes` invokes it immediately after loading the single coupled task and before it resolves the delivery checkout, stages files, mutates the index, or creates a commit — covering both the PR and local task pipelines. Second, `load_handoff_context` invokes the same predicate, so every direct or resumed `pr_prepare`, rebase, push, `pr_open`, `pr_promote`, and no-diff promotion revalidates durable state and cannot deliver a task that now reports failure. This reads the durable task record only; it does not make the advisory agent response envelope authoritative and does not teach `pipeline_success_guard` to parse task prose. See [Fail delivery before Git mutation when execution outcome is not success](./4_decisions.md#fail-delivery-before-git-mutation-when-execution-outcome-is-not-success).

### 8.12 Test surfaces guarding executor invariants

Executor invariants are tested at the crate boundary, following
[the test strategy](../../design-patterns/test_strategy.md).
`crates/orbit-engine/tests/engine/v2_runtime.rs` runs job assets with `parallel:`,
`fan_out:` and `loop:` blocks through `execute_job_with_resume`. It pins the
`JoinMode` decision for branches and fan-in workers, spawn-index output
ordering under the `max_workers` cap, loop exit on break, failure or an
exhausted iteration budget, and rejection of non-array JSON in `fan_out.items`
and `loop.items` while a bare comma-separated list and a JSON array still run.

The remaining module-local test is in
`crates/orbit-engine/src/activity_job/job_executor/tests/step.rs`; it checks
retry backoff arithmetic. Checkpoint/resume coverage formerly in that module
now lives in `crates/orbit-engine/tests/engine/admission_audit/resume.rs`,
where it exercises the public `execute_job_with_resume` boundary. The module's
`tests/mod.rs` only declares the `step` test. New executor behavior is covered
first through the public workflow boundary, following the test strategy.

### 8.13 Automatic recovery

Recovery is scoped to delivery workflows. Configured step-failure recovery can repair a failed
step and resume from it, including the conflict-only PR base-sync repair above. After step recovery
is spent, `final_recovery_activity` can propose a typed decision for an eligible task;
the engine and deterministic host applier admit and apply it. The owner's blocked-task recovery pipeline can process eligible blocked tasks outside an active
delivery run. Higher-level shipment parents, including workspace auto, still fail when a required
child run fails.

A final-recovery resume into implementation can encounter a candidate the host
already committed, rebased, pushed and published. The host retains the successful
`commit`, `prepare_branch`, `sync_base`, `push` and `pr_open` checkpoints as
history provenance when they authenticate that exact checkout, run, task,
branch and candidate. It drops validation, review and compound phase checkpoints.
These retained successes do not skip replay: an interrupted replay runs again
from its admitted phase, and all delivery actions and gates run afterward.
Once the resumed implementation has checkpointed every step through publication
and reached PR completion, a completion retry reuses those checkpoints and
runs the completion round for the published head. The recovery receipt stays
in the retry lineage and still spends final recovery for that run. The
completion round rechecks the task, pull request and pinned head before any
completion mutation.

At the commit boundary, the applied same-run recovery receipt plus the retained
host chain authorize continuation of that exact published candidate. The chain
links the original host commit to preparation, the rebase's before/after heads
and pinned base, and the published branch. An unchanged candidate returns
`already_committed` without staging or a new commit. File edits go through the
existing host recovery-commit guards and become a new candidate for validation
and review. This replay's successful commit checkpoint records
`final_recovery_replay` and `candidate_branch` with its `commit_sha`, so
interruption between this boundary and preparation retains an exact host
candidate. The original pre-rebase commit cannot use that shortcut; it requires
the complete synchronization/publication chain. Delivery observation recognizes
that bound `already_committed` receipt's exact SHA while continuing to refuse a
bare SHA on a legacy `already_committed` output. Unknown commits,
branch moves and stale evidence still reach the immutable setup-checkpoint
refusal; no provider history is adopted or rewritten. The existing final-recovery
repair-commit receipt and generic-resume/source-repair rules remain separate.

An implementer response that fails only its output contract is corrected inside the
implement step before any of that (ORB-24143). When an agent-loop `agent_implement` step succeeds
but a response field has the wrong shape (a bare file name in `task_artifacts` or
`no_diff_artifacts`, malformed `unfiled_findings`, `regression_from`,
`unmet_criteria` or `owed_criteria`) and carries no
blocker, the engine dispatches the same activity once more with `input.contract_correction`
(`field`, the refusal text and the bounded `refused_value`) and audits
`step.contract_correction` with the field. The activity's instruction tells that invocation the
work, filed tasks and attachments stand and asks only for the corrected envelope, so nothing is
implemented or filed twice and no step recovery, final recovery or second `implement_one` run
starts. The correction's fields overlay the original response. A correction dispatch that
fails, or a response still malformed after it, falls back to the ordinary refusal and failure
path, so the correction is asked once. A completed correction whose response is not successful
keeps the original refusal as the step outcome, and its invocation trace is still persisted once,
after the original's (ORB-24154).

An `agent_loop` `final_recovery_activity` reply that the strict decision parser refuses gets
the same single correction turn before escalating, unless it explicitly declares a non-resume
and carries `repair_evidence`, which is refused immediately. When an eligible successful dispatch
returns a reply that `FinalRecoveryDecision::parse_attributed` refuses,
the engine audits `step.contract_correction` with the activity name, offending field (or
`decision`), bounded redacted refusal and `outcome: "requested"`, then dispatches the activity
once more with `input.contract_correction` (`field`, the bounded redacted `refusal`, and the
bounded `refused_value`, with `repair_evidence` held outside `refused_value` so a large
summary does not crowd out the decision fields). On that correction turn, the engine replaces
the activity's instruction with its own response-only `Contract correction` instruction
(carrying `allowed_resume_step_ids` and clearing steering, notice, and provider-denial
guidance), telling the turn its repair work stands and asking only for the complete corrected
decision — so custom agent catalog assets receive a response-only correction turn too. A
deterministic `final_recovery_activity` is never re-dispatched: it executes once and
escalates directly with its original parse refusal. Each dispatch persists its invocation
trace once. The corrected reply passes through the same strict parser: unknown fields, missing
`fault` and missing `fault_evidence` are never filled in by Orbit, and `repair_evidence` on
any reply other than `resume` is refused (both on the first reply without correction and on
the corrected reply). Evidence on a first reply explicitly declaring a non-resume is refused even if that reply is malformed. A first reply's held `repair_evidence` is kept only when it declared `resume` and the corrected
reply is a valid `resume` that supplies none of its own, and is still persisted only after
resume step admission and any repair commit succeed. A failed, cancelled or timed-out dispatch
is never corrected; a run that turned terminal during the first dispatch skips the
correction; a resume step outside `allowed_resume_step_ids` and a task that changed or became
terminal keep their existing refusals; and a correction dispatch that fails, stays malformed, or attaches evidence to a non-resume escalates with both refusals.

A typed stop keeps its type when the retry after step recovery reaches it, as
it does when the first attempt does (ORB-21581). A settled review awaiting
external evidence holds the run, and a cancelled child cancels it; neither
attempts the step again, runs final recovery or the failure handoff, or
reaches a later publication step. The cancellation message keeps the original
error before recovery, and the `step.post_recovery_attempt` audit event records
the retry's outcome as `held` or `cancelled`. Delivery refusals, forge holds and
absorbed candidates keep their existing post-recovery handling.


---

### 8.14 Auto-task targets and durable conditional waiting

The [auto-task step specification](./specs/auto-task-step.md) extends the existing
job grammar. Phase 1 ([ORB-20157], done) added typed targets, wait fields, CEL checks
and read-only explain; [ORB-20237] requires `schemaVersion: 3` so older loaders refuse
unsupported fields. Phase 2 ([ORB-20158], done) enabled keyed compatible bind/mint,
durable parked waits, start-time admission rechecks and partial-parallel checkpoints.
Mint success is not step success: the step waits for its bound task's accepted completion.
Conditions use a routine's existing `job:<name>` target; there is no separate
auto-sequence directory, loader, command family or lifecycle.

Sequential lists and parallel joins retain their existing ordering/failure
semantics. New CEL `wait_until` waits on false or unknown; `expire_when` makes
expiry explicit, including an outer finite job bound. Existing `when` still
skips. A job/step timeout retains children and evidence instead of cancelling
workers or treating missing prerequisites as satisfied.

The evaluator is `job_executor/auto_task.rs`; the owner adapter is
`crates/orbit-core/src/app/auto_task/job/step.rs`. A wait releases execution
resources while the same run stays active; the owner sweep wakes it, and replay
restores bindings and succeeded siblings. Pending checkpoints fail closed before
external effects. Layout migration 7 (`auto-task-job-checkpoints`) fences older writers.
Auto-task targets inside loops/fan-out remain refused, and foreground `orbit run job`
refuses auto-task jobs; detached submission is required.

A step with `require_result` is accepted only on a receipt validated against owner
records and a granted workspace adapter, revalidated for exact source and age before
a later step mints ([auto-task steps](./specs/auto-task-step.md#phase-3-as-built)).
Raw task `done` never supplies it. `reuse_when` judges the definition's latest accepted
result, which settles the step only after the same revalidation ([ORB-22649]). [ORB-20397] (shipped) consumes accepted-result history for condition facts (`self.last_succeeded_at`);
[ORB-20166] (disabled example) ships the disabled, nonseeded release-readiness job/routine composition examples, installed only after owner prerequisites. No live
readiness configuration, provider work or release is authorized by these primitives.

### 8.15 Base-inherited delivery refresh

[ORB-26860] An `--auto-fix` delivery whose required check fails on a test or
advisory the base branch has since fixed refreshes its own pull request to the
base tip, reruns the required checks on the new head and lands, with no operator
and no new implementation. `pull_request` CI tests the PR head, so no rerun of
the old head can pass; before this, such a delivery held as
`delivery_repair_dispatched` until an operator updated the branch by hand
(PRs #10592 and #10601 on 2026-11-22). The rule is recorded in
[Held deliveries refresh to the base tip when the failure is base-inherited](./4_decisions.md#held-deliveries-refresh-to-the-base-tip-when-the-failure-is-base-inherited).

**Order.** The refresh is the step after [ORB-26854]'s single no-edit rerun, never
instead of it: it runs only in `complete_pr`'s check recovery, when the admitted
check repair made no edit, its one rerun on the unchanged head was sent, and a
later authenticated attempt of that rerun failed again
(`CiRerunStep::NoEditRerunFailed`). Every earlier outcome (rerun not yet sent,
still observing, budget spent with no rerun result, a red rerun outside the
no-edit route) keeps its existing behavior.

**Trigger: what counts as base-inherited.** All of these must hold on the failed
head, or the run holds exactly as before with the reason extended by why no
refresh ran:

- Every required failure is red-then-fixed on the base branch since the PR's base:
  `base_tip_check_evidence` reads, along the base branch's first-parent history
  from its current tip, the newest commit whose same job ran to success or failure
  (at most eight commits where the job is not running, including the starting commit
  and the decisive result, and at most 20 commits total including commits where the
  same job is still running), and classes the set as `base_refresh`. A newer commit
  still running the job does not hide a green result behind it when that green commit
  contains every base commit recorded red for the head and the fork point's red commit
  when known, at least one of those red commits is known, and the head lacks that green
  commit. A red result behind a still-running job is no evidence yet. That means each
  failed job passed on that newer base commit, no required sibling fails on the base
  the same way (`known_red_base`), and the base tip is not already in the head. The
  `base_refresh` class alone does not need the fork point to have failed; this trigger
  does. The head's fork point must have conclusively failed each failed job
  (`fork_point_failed`): using the same bounds (at most eight non-running commits
  including the fork point and the decisive result, and at most 20 commits total
  including commits whose job is still running), reading past silent commits (missing,
  cancelled, skipped or neutral) and running commits, and rejecting any decisive result
  behind a newer running job. If the search finds no decisive result within those
  bounds, or the newest decisive result is behind a newer running job, ambiguous or
  unreadable, the refresh is held.
- No failure is the candidate's: no failed required job's log cites a path the
  candidate changed against its fork point (`cites_changed_candidate`, the same
  attribution check landing recovery uses). An unreadable log or a stopped job
  with no log is not proof, and holds.
- An advisory fixed by a base lockfile change is the same case at check level:
  the dependency check (for example `cargo-deny`) fails at the fork point and
  passes on the base commit that changed the lockfile. A candidate that itself
  changed the cited lockfile fails the citation check and holds.

**Evidence recorded.** Before the write, the run reserves the PR's one provider
base update in the shared `pr_base_update_reserved` ledger on the owning task as
`TaskDecision::PrBaseUpdateReserved(PrBaseUpdateReservation)` beside the JSON
note (`evidence.cause = "base_inherited_refresh"`), with the rerun's failure
reason, the fork point and the per-check base evidence (failed job, passing base
job and base commit); readers prefer the typed decision, fall back to the JSON
note only for legacy decisionless entries, and refuse mismatched or unreadable
reservations. Workflow infrastructure recovery persists its one-rerun
`pr_infrastructure_reserved` reservation under the same owner task lock as
`TaskDecision::PrInfrastructureReserved(Box<PrInfrastructureReservation>)` beside its
JSON note with the same precedence and fail-closed read rules. The refresh
operation itself records its `pr_refresh` audit rows (`requested`, then
`updated`, `already_up_to_date`, `refused` or `failed`), naming the run as
actor.

**Reuse: one implementation.** The engine asks the host through
`RuntimeHost::refresh_delivery_pull_request`. Core answers it with the same
operation [ORB-26834] built for `orbit.workflow` action `refresh`
(`app::task::external_merge::refresh_open_delivery_head` behind
`app::task::refresh_task_pull_request`): a read-only `git merge-tree`
conflict inspection, then GitHub's `update-branch` with the exact expected head,
which merges the base tip into the head as one merge commit. Only the authority
gate differs: the resident tool refuses a PR owned by a live run, while the
pipeline call is accepted only from the live run that owns the task, on the
owning host, for the open delivery PR whose head, head branch and base branch
still match its pin.

**Candidate identity.** The refreshed head carries only base commits: it is a
first-parent chain of conflict-free two-parent merges onto the candidate, each
merging a commit the base branch contains, with a tree equal to the clean merge
of its parents. On every poll, before any delivery-identity check, the run adopts
a moved head only when its PR has a `base_inherited_refresh` reservation for the
pinned candidate and `verify_refreshed_head_from_base` accepts the move. It then
pins the refreshed head as the candidate (`DeliveryPin::adopt_refreshed_candidate`,
the previous head kept as provenance) and treats the reviewed-head check as
satisfied, the same way it treats an adopted provider base update. So `complete_pr`
conditions the merge on the refreshed head and records delivery evidence for it,
with no `delivery_evidence_stale`. A head that moved any other way is not adopted
and still refuses. The review recorded for the pre-refresh head still covers it,
per [ORB-26834]'s decision that base-only merge commits need no re-review, so no
`reconcile_review` is owed. After a merge, `orbit task settle-merged` accepts an
eligible non-backlog native landing at the exact published head, at the
authenticated final candidate of an accepted complete review, or at a verified
clean base refresh of either starting point. `verify_merged_base_refresh` accepts
that refresh when the merged head reaches the starting head through clean base
merges and the merge commit's tree is that head merged onto the landing tip. A
preserved backlog owner publication settles only at its exact published head. A
merged head carrying any other commit does not settle.

A held delivery can also resume after `orbit.workflow` refreshes its PR.
The owner drain recognizes successful `pr_refresh` rows for the task, PR and
branches when checking a held run's publication. Before moving the delivery pin,
`pr_complete` verifies that every first-parent commit since the publication is a
clean base merge and matches a link in the audit trail. It then checks and merges
the refreshed SHA under the delivery's existing completion authority. An
unrelated or unaudited head still fails the delivery identity check.

**Bounds.**

- Conflict-free only. A refresh that would conflict changes nothing and is
  refused with the conflicting paths. The delivery then holds as
  `delivery_repair_dispatched`, and the hold reason names the rerun, the refused
  refresh and those paths. Unrelated history, a moved head and a forge refusal
  hold the same way.
- A base that lands a conflicting edit beside the fix does not change this. When
  the forge reports the head `DIRTY` after the rerun was sent while it was
  `BLOCKED`, the rerun's recorded failed, authenticated result still takes this
  refresh-or-hold step, read back without sending or reserving another rerun. A
  `DIRTY` pull request without that result keeps the ordinary conflict handling.
- At most one refresh per head. The reservation shares the cumulative per-PR
  provider base-update budget, so a head is never refreshed twice. A refreshed
  head that fails again takes the ordinary repair path and never a second
  refresh. A reservation that exists without a moved head (for example, a lost
  reply) is observed, not sent again, and holds.
- It never edits candidate code: the only new content is the base branch's
  commits, merged by the forge. It never rebases, rewrites or force-pushes.
- It never skips, retries in a loop or weakens a check: the forge reruns the
  required checks on the new head, and `complete_pr` merges only when branch
  protection reports them passing. Branch protection is unchanged.

The claimed handoff landing keeps its own inherited-failure update, and the
review-time CI watch keeps holding on a failed no-edit rerun. Neither calls this
refresh.

## 9. Filesystem Policy and `fsProfile`

Both `ActivityV2` and `TargetStep` can attach an `fsProfile`. orbit-core uses `tool_context_for_activity(...)` to build the policy-aware `ToolContext`, and `V2AuditWriter` can attach filesystem audit logging so read/write denials appear in the envelope.

Runtime/CLI enforcement landed in [T20260419-0503]. `fsProfile` is therefore part of the activity/job contract, not a CLI presentation detail.

One subtlety: profile attachment happens at two layers.

- An activity asset may declare its own `fsProfile`.
- A target step may override or supply one around an inlined activity spec.

Readers must distinguish "profile on the reusable activity" from "profile on this call site."

Host-owned state is denied after both layers resolve, so no profile or provider
convenience grant can reopen it: Git metadata (see [ORB-11506]) and the recovery
authority root described under [Recovery authority is host-only](#recovery-authority-is-host-only)
are appended as subtree denies at the end of the resolved modify list.

---

## 10. Legacy Surfaces and Retention Boundaries

This feature spans a migration, so the retained surfaces are explicit.

### 10.1 Retention Table

| Surface | Current status | Rationale |
|---------|----------------|-----------|
| `schemaVersion: 1` activity/job assets | Retired | Load-time hard error after [T20260419-2156]. |
| v2 `agent_loop` HTTP path | Removed | Retired with backend selection in [ORB-10801]; see §5. |
| v2 `agent_loop` CLI path | Kept | Implemented by the retained `AgentRuntime` trait and `providers/*_cli.rs` after [T20260419-0104]. |
| `TargetRef` authoring form | Kept at authoring/load time only | Human-friendly YAML surface; resolved away before execution since [T20260418-2019]. |
| v1 `crate::job_runner` | Module removed; condition grammar kept in orbit-engine's `condition` module | The older sequential/DAG runtime was removed in [ORB-10390]. The surviving `condition::evaluate_bool_expr` (`crates/orbit-engine/src/condition.rs`) is consumed by the v2 executor's `when` and `break_when` evaluation (`job_executor/step.rs`, `job_executor/loop_block.rs`). |
| v1 executor stack (`ActivityExecutor`, `ActivityExecutorRegistry`, `direct_agent` / `external` / `cli_command` executors, v1 `ExecutionContext`, v1 `Activity`) | Removed | Deleted in [ORB-10395]. v2 dispatch consults no executor registry; executor defs are read only for provider CLI/sandbox resolution and for the `local_shell` deterministic action ([ORB-11294], see [executors/specs/local-shell.md](../executors/specs/local-shell.md)). |
| External Executor Protocol v1 (`executor_type: external`) | Removed | Never a supported surface; retired with the v1 stack in ORB-10395. `ExecutorType::External` still parses so pre-existing defs load, but nothing spawns them; see the External Executor Protocol retirement decision in `docs/design/executors/4_decisions.md` (ORB-10395). |
| Legacy `run_parallel_task_pipeline` | Removed | The legacy parallel-batch executor was removed as unused in [ORB-10332]; the live pipelines still dispatch and join children through `orbit.pipeline.invoke` / `orbit.pipeline.wait`. |
| Seeded reference activities and jobs | Kept | They act as runnable contracts and examples, and were moved into init seeding in [T20260419-2347]. |

### 10.2 Seeded Assets in Practice

Seeded assets are part of the design. Today they include:

- operational activities such as `agent_implement` and `worktree_setup`
- control-plane jobs such as `task_gate_pipeline`
- higher-level dispatch workflows such as `task_auto_pipeline`

The seeded catalog is defined by `DEFAULT_ACTIVITY_FILES` and
`DEFAULT_JOB_FILES` in `crates/orbit-runtime/src/host/exec/assets.rs`. Reference
activities such as `agent_loop_reference` and `agent_loop_cli_reference` live
under `crates/orbit-core/assets/activities/examples/` and are not seeded.

The gate/auto assets from [T20260419-0622-3] and [T20260419-0623] exercise real v2 constructs:

- `loop + break_when`
- `fan_out + fan_in`
- deterministic child-job dispatch

That seeded corpus is Activity / Job's executable reference documentation.

---

## 11. Concerns & Honest Limitations

### 11.1 Provider typing is broader than provider wiring

The `Provider` enum names `claude`, `codex`, `gemini`, `grok`, `copilot`, `ollama`, `openai_compat`, `antigravity`, and `muse` (plus the retired `cursor`, `pi` and `opencode` variants, which only deserialise from persisted records), but `openai_compat` has no CLI runtime and therefore cannot be executed. The CLI entry point refuses it as HTTP-only. The schema is broader than the runtime.

### 11.2 Tool policy is advisory at dispatch

Agent loops emit an advisory event. The tool policy (§7.0) is enforced only at
Orbit's own tool-call boundary, and only when the provider forwards the managed
envelope into its nested MCP server. Provider-native tools stay with the
harness. Composition is not an authorization bypass: nested tool execution
still applies caller role, host capability, tool-specific policy, filesystem
profile, subprocess allowlist, and external authentication checks
independently. An empty allowlist is still read as unrestricted at that
boundary. That inconsistency is deprecated and warned about, not fixed yet.

### 11.3 Some structural controls are still literals

`LoopBlock.max_iterations` and `FanOutBlock.max_workers` are structural `u32`s, not templated expressions, so workflows must fork YAML to change them dynamically.

### 11.4 Validation is split across phases

Some bad shapes fail at load time, some at job preflight, and some during dispatch. The "where will this fail?" answer is not yet uniform.

### 11.5 The audit story is powerful but split

The v2 envelope and loop-event rows live in the `v2_audit_events` table of the host-global SQLite store, beside the command-audit `audit_events` table. Payload blobs live in `.orbit/state/audit/blobs/`. `.orbit/state/audit/v2_loop/` is no longer written; the one-shot legacy import is its only reader. Reviewers still need to know the split between table rows and blob files [T20260426-0519].

### 11.6 The substrate still leaks into the public product story

README emphasizes coding agents and gated delivery. The CLI's `orbit job` / `orbit run` surfaces and the seeded job/activity assets still expose the underlying execution layer.

### 11.7 Nearby comments still carry migration-era drift

Some module prose still reflects earlier phase names or pass ordering. orbit-core entrypoints and executor behavior are authoritative.

### 11.8 Historical run inspection belongs to the run surface

Read-only history does not need the same dependencies as live execution: retired workflow runs stay observable without live assets [T20260423-0447]. Inspection belongs to `orbit run history -j <job_id>` and `orbit run show <run_id>`; `orbit job` is for catalog browsing and direct execution.

---

## Task References

- **[ORB-20237]** — Require schemaVersion 3 for auto-task jobs and fence older clients.
- **[ORB-19635]** — Reject an invalid review finding from verified implementer evidence before promotion.
- **[ORB-14247]** — Exclude no-diff-expected tasks from context locks while retaining diff synchronization.
- **[ORB-11606]** — bound heavyweight Git operations and recover only owned interrupted mutations.
- **[ORB-11281]** — Route only typed task-PR rebase conflicts to one system-crew leaf, retry the same checkpoint once, preserve stale-base races, and retain normal review or authorized verified-completion gates.
- **[ORB-11488]** — Reuse that bounded pinned-rebase recovery when an already-published PR becomes `DIRTY` during authorized completion, with exact branch/PR leases and no protection or auth bypass.
- **[ORB-14332]** — Keep a recovered multi-commit rebase that stops again on a later commit, and re-dispatch the conflict leaf per stop within a fixed round bound instead of refusing the continuation.
- **[ORB-11982]** — Require fresh, candidate-pinned pull-request delivery evidence before the automatic `review -> done` transition, and report whether a refused candidate is behind its current base.
- **[ORB-11493]** — Refresh one authenticated stale `prepare_branch` checkpoint on preserved-candidate resume, retain source/descendant provenance, and reuse the bounded conflict-recovery and same-PR delivery tail.
- **[ORB-10746]** — Enforce the Orbit response envelope through Claude CLI structured output (`--json-schema`), read `structured_output` as the authoritative extraction source, and map abnormal exit-0 endings to a specific failed-envelope diagnostic (see [§7.6b](#76b-structured-output-is-the-claude-prevention-layer)).
- **[ORB-10519]** — restore one workflow-owned shipment commit, reject every provider-side HEAD change, and preserve dirty-work recovery plus process-scoped attribution.
- **[T20260413-0141]** — Support step default inputs in jobs.
- **[T20260418-2010]** — Add the first v2 activity runtime scaffolding.
- **[T20260418-2018]** — Add `JobV2` DAG constructs (`parallel`, `fan_out`, `loop`, `retry`, `when`).
- **[T20260418-2019]** — Add v2 activity name resolution and pipeline skeleton assets.
- **[T20260419-0104]** — Add `backend: cli` dispatch for v2 `agent_loop`.
- **[T20260419-0339]** — Add v2 job kinds to the job catalog.
- **[T20260419-0503]** — Enforce `fsProfile` rules across runtime and CLI surfaces.
- **[T20260419-0622-3]** — Add `task_gate_pipeline`.
- **[T20260419-0623]** — Add `task_auto_pipeline`.
- **[T20260419-2156]** — Retire v1 assets and drop the transitional v2 naming.
- **[T20260419-2347]** — Seed activities and workflows on `orbit init`.
- **[T20260421-0542-2]** — add structured `list_backlog_tasks` output for context-lock exclusions.
- **[T20260423-0114]** — expose the `backend: cli` executor-args gap during a local task ship run.
- **[T20260423-0445]** — merge object-valued job defaults over explicit run input and persist synthetic failed job steps for early v2 pipeline failures.
- **[T20260425-0204]** — make v2 job catalog discovery honor workspace-over-global `MergeByKey` precedence.
- **[T20260426-0047]** — make v2 activity catalog discovery honor workspace-over-global `MergeByKey` precedence and remove the public `orbit activity run` command.
- **[T20260426-0526]** — restore v2 job invocation trace persistence so dashboard metrics surfaces can report agent and tool usage.
- **[T20260426-0519]** — move file-backed activity/job audit traces under `.orbit/state/audit`.
- **[T20260426-0705]** — expose v2 run audit events through `orbit run events` and `orbit run trace`.
- **[T20260426-0709]** — align run step selectors on activity `step.id` and move CLI invocation log reading behind orbit-core runtime accessors.
- **[T20260426-2313]** — stream CLI subprocess stdout/stderr through structured tracing events while retaining the existing audit/blob path.
- **[T20260426-2349]** — move CLI tracing output redaction from `cli_runner` call sites into the default tracing formatter layer.
- **[T20260427-34]** — add seeded pipeline success guards so non-succeeded child runs fail parent shipment workflows.
- **[T20260427-36]** — align task-gate reservation TTL with the child dispatch wait budget.
- **[T20260427-45]** — use freshly fetched remote base refs for default task-shipping worktrees.
- **[T20260427-48]** — thread provider config into the v2 CLI backend and keep Codex dynamic flags exec-compatible.
- **[T20260427-51]** — Wrap cli-backend agent invocations in `sandbox-exec` on macOS.
- **[T20260428-8]** — add workflow-specific task admission for task-starting workflows.
- **[T20260428-10]** — Allow Codex CLI state writes under the macOS sandbox.
- **[T20260430-15]** — embed task-aware input and run context in backend: cli agent envelopes.
- **[T20260430-26]** — release task-gate reservations after terminal child shipment runs and expose active reservations through the lock view.
- **[T20260430-31]** — require populated execution summaries before opening task PRs.
- **[T20260505-8]** — add dashboard/runtime controls to cancel active job runs.
- **[T20260505-10]** — release run-owned task lock reservations through engine-owned terminal cleanup and reserve-pressure reconciliation.
- **[T20260505-21]** — Add whole-run replay with `retry_source_run_id` lineage and current-definition semantics.
- **[T20260508-8]** — resolve backend: cli subprocess cwd from workspace context and record it in audit/tracing.
- **[T20260509-2]** — split the v2 job executor into responsibility-focused modules without changing runtime behavior.
- **[T20260509-11]** — keep condition guards on equality-only grammar and repair the `ship-auto` empty-backlog guard.
- **[ORB-00075]** — unify ship aliases into async `orbit run ship`.
- **[ORB-10002]** — Persist job checkpoints, reconcile interrupted runs and expose resume.
- **[ORB-10470]** — make resume submit a detached run that starts at the failed checkpoint, and reconcile blocked/re-stamped tasks against the run's retry lineage.
- **[ORB-12966]** — Refuse a resume while any run in the source's retry lineage is live, atomically at the store insert, so concurrent resumes from any surface create exactly one run.
- **[ORB-10471]** — scope the worktree boundary guard's primary dirt check to paths the run touched, so unrelated primary dirt no longer defeats a benign fast-forward.
- **[ORB-12443]** — keep local primary dirt outside candidate integration and defer conflict authority to the fetched remote target.
- **[ORB-13933]** — Fail the worktree boundary on stationary primary source edits and on record-store dirt that intersects the run, while still accepting disjoint `.orbit/` record-store dirt ([Stationary primary source edits stay a worktree-boundary failure](./4_decisions.md#stationary-primary-source-edits-stay-a-worktree-boundary-failure)).
- **[ORB-13315]** — add deny mode (`tool_disallow_list`) beside the tool allowlist with an explicit policy envelope; allowlists stay for custom jobs.
- **[ORB-12467]** — Bound the recovery input's `error_message` and `failed_step_input`, and move the boundary guard's full checkout fingerprints out of the integrity error string into the run's audit blob store, so a large diagnostic can no longer push the recovery turn past the provider's input ceiling.
- **[T20260509-30]** — Resolve the macOS `sandbox-exec` wrapper from a trusted absolute path before CLI spawn.
- **[T20260509-40]** — run CLI subprocesses in killable process groups and bound timeout-path output reader joins.
- **[ORB-00374]** — Remove the Shell activity variant and run_shell dispatch from the v2 orchestrator.
- **[ORB-10232]** — model recoverable PR handoff as checkpointed job activities with exact-SHA force-push provenance.
- **[ORB-10332]** — Remove the unused Groundhog activity kind and the epic/parallel pipeline layer.
- **[ORB-10456]** — resolve provider launchers at the shared CLI spawn boundary and add provider-aware missing-launcher diagnostics.
- **[ORB-11808]** — search `/opt/homebrew/bin` and `/usr/local/bin` after `PATH` and `$HOME` bins so launchd-minimal Mac drains resolve Homebrew provider CLIs at the same seam.
- **[ORB-10461]** — Persist detached pipeline-worker output by run id and terminalize pre-claim exits with the captured startup diagnostic.
- **[ORB-10464]** — refuse workflow admission when a done dependency's work is not in the base the worktree would be cut from.
- **[ORB-10499]** — confirm the duplicate implement invocation as the executor's bounded post-recovery attempt, and let the re-dispatched attempt exit on a write-gated task (resolving [F2026-07-174]).
- **[ORB-10593]** — fail dispatch immediately when a `blocked_by` target is archived, rejected, or dangling, naming the blocker.
- **[ORB-10603]** — derive the durable `execution_summary` from the delivered change when the implementing agent persisted none.
- **[ORB-10644]** — refuse to open or promote a PR against a base branch that is gone from `origin` or has already landed on the declared landing branch.
- **[ORB-10604]** — Reconcile local-pipeline merges against the current in-session base while retaining the remote-mode divergence refusal.
- **[ORB-13907]** — Run the job-level `final_recovery_activity` once per run after step recovery is spent and before `failure_activity`: engine-owned phase-bounded `resume`, applier-owned settlement, and claimed decisions carried by the failure settlement to the owner.
- **[ORB-13990]** — Let implementer, recovery and review agents change any path the work requires: delivery widens task selectors with per-step provenance instead of refusing, and footprint locks become a scheduling hint.
- **[ORB-14152]** — Gate step recovery's single post-recovery attempt on a host-allocated, nonce-bound decision file the recovery activity writes, verified without following links; the final response's `recovered` field stays diagnostic.
- **[ORB-14268]** — An absent step-recovery decision admits the post-recovery attempt only on an engine-observed worktree, base or validation-environment change (or the narrow check-repair exception of [ORB-26854]), and an `external_blocker` decision fails the step as a typed agent blocker that final recovery skips.
- **[ORB-26854]** — Let a clean, admitted `--auto-fix` check repair that made no edit and wrote no scope record rerun its failed checks once on the unchanged head: its no-edit rerun is recorded in the per-PR ledger, which admits the post-recovery attempt for an absent or verified `not_recovered` decision.
- **[ORB-26860]** — After that no-edit rerun fails again, refresh a delivery whose failure is base-inherited to its base tip through [ORB-26834]'s refresh operation, at most once per head and only conflict-free, adopting the verified base-only head as the candidate ([§8.15](#815-base-inherited-delivery-refresh)).
- **[ORB-14822]** — Commit a step recovery's working-tree repair on the host before the post-recovery attempt of a step after `commit`, refusing protected, non-regular, no-diff-route and post-review repairs with a typed `recovery_commit_refused` reason; recovery agents stay read-only on Git metadata.
- **[ORB-15584]** — persist the execution summary an implementer returned but did not write, attributed to the run's crew, before deriving one.
- [DANI-10438] — Run configured step recovery for unsuccessful dispatch outcomes as well as errors.
- [DANI-10439] — Keep conflict recovery bound to its authenticated base pin while shared refs advance.
- [ORB-00356] — Address malicious workspace .orbit/resources/{jobs,activities}/ override trusted global named workflows and run unsandboxed commands.
- [ORB-10070] — Reconcile orphaned pending job runs so they don't permanently defer orbit-web-upgrade.
- [ORB-10231] — Make artifact-backed CLI activities tolerate non-envelope responses.
- [ORB-10306] — Allow recovery hooks for WorktreeIntegrity failures.
- [ORB-10313] — fail delivery before Git mutation when the durable execution outcome is not `Outcome: success`.
- [ORB-10363] — rebase task candidates after concurrent base advances and publish blocked PRs instead of stranding failed work.
- [ORB-10380] — pin `base_sha` from `worktree_setup` through `git_commit`; split the commit step's failure diagnostics.
- [ORB-10382] — Keep recovery response fields advisory while dispatch and durable decisions gate retry.
- [ORB-10385] — gate job admission on the runtime's deterministic-action registry; register `pr_failure_handoff` and `worktree_gc`.
- [ORB-10390] — Remove dead v1 runtime-host stubs and result types.
- [ORB-10395] — Delete the v1 executor stack and external executor protocol.
- [ORB-10449] — split step-completion protocol from response content so a stalled agent-loop step fails where it happened.
- [ORB-10622] — Retire AgentRole and role-based crew resolution.
- [ORB-10630] — derive deterministic action advertisement, forwarding, and engine dispatch from one typed common declaration.
- [ORB-10631] — Make ship submission a single entry point across all surfaces.
- [ORB-10684] — reconcile retired managed activity and job assets by content provenance while preserving modified and ambiguous legacy files.
- [ORB-10733] — Refuse success checkpoints for explicit failed or timeout agent envelopes.
- [ORB-10738] — Remove unused agent tools and privatize PR pipeline operations.
- [ORB-10800] — extend managed provenance to skills, auto-tasks, and routines, and add the `orbit doctor` definition-artifact check plus `--fix-stale-artifacts`.
- [ORB-10801] — Make job runs asynchronous by default and retire agent backend selection.
- [ORB-10840] — Continue read-only operation when managed-asset maintenance cannot write its manifest.
- [ORB-10959] — Refuse incomplete proc.spawn program policies.
- [ORB-11069] — Add task-scoped required tools to activity baselines.
- [ORB-11242] — Allow an auto-drain to exclude unavailable crews for its run window.
- [ORB-11294] — Restore local-shell as a supported v2 executor.
- [ORB-11305] — Revalidate task eligibility after gate waits before starting work.
- [ORB-11325] — Document that a step output read by a job condition must belong to an always-run step.
- [ORB-11346] — Propagate ancestor guards through output-readiness validation.
- [ORB-11361] — Reject a parent guard that reads its own nested output.
- [ORB-11456] — preserve terminal failure-activity evidence and admit only its exact Orbit-created candidate across resume.
- [ORB-11506] — Keep leaf agents from rewriting or copying protected Git metadata.
- [ORB-11639] — validate reused worktree branch provenance before publishing setup checkpoints.
- [ORB-12683] — Preserve changed-HEAD candidates even on no-diff-expected tasks.
- [ORB-12690] — Apply the changed-HEAD provenance guard before no-diff settlement.
- [ORB-12969] — Reconcile tasks coupled to interrupted runs through the terminal cleanup policy.
- [ORB-13145] — Settle verified no-diff implementations without inventing commits.
- [ORB-13420] — Restore compound-step outputs and fan-in aliases when resuming jobs.
- [ORB-13455] — Preserve foreign rebase state through terminal PR failure handoff.
- [ORB-13458] — Preserve read-only activity profiles when adding macOS runtime grants.
- [ORB-13664] — Disable background validation tasks in the headless Claude runtime.
- [ORB-13915] — Run required validation deterministically on owner delivery candidates.
- [ORB-13918] — Fence owner and pull-drain admission against duplicate task execution.
- [ORB-13987] — Resolve the toolchain environment for owner-side validation.
- [ORB-14084] — Fingerprint untracked nested Git repositories without treating them as ordinary files.
- [ORB-14149] — Keep model-capacity failures out of automatic same-model recovery.
- [ORB-14258] — Distinguish candidate failures from red bases and network-inconclusive validation.
- [ORB-14262] — Exclude affected provider crews after authentication failures without invoking final recovery.
- [ORB-14266] — Release provider failures with backoff and crew exclusion rather than blocking tasks.
- [ORB-14269] — Honor an implementer-declared blocker at the step boundary instead of letting agents write task status blocked mid-run.
- [ORB-14393] — Chase advancing PR bases through authenticated bounded rebase recovery.
- [ORB-14587] — Compact terminal run checkpoints and bound child-run wait summaries.
- [ORB-14634] — Preserve a durable claimed candidate across a follower forge-unavailable hold.
- [ORB-14644] — Keep clean doc-duties runs on the no-diff-expected handoff route.
- [ORB-14661] — Read owner-routed review and delivery evidence during claimed final recovery.
- [ORB-14668] — Route absorbed candidates through authenticated no-diff settlement.
- [ORB-14696] — Record Codex and Claude usage-window readings (used %, window, reset) after every run from the providers own telemetry.
- [ORB-14697] — Exclude crews near provider usage limits and re-admit them after reset.
- [ORB-14699] — Apply operator-declared rolling provider budgets from invocation-ledger spend.
- [ORB-14791] — Accept no-diff-expected claimed review handoffs without already-landed evidence.
- [ORB-14815] — Disable Claude scheduled wake-ups that displace completion envelopes.
- [ORB-14824] — Bind absorbed-candidate certification to the delivered change rather than path overlap.
- [ORB-14905] — Persist held candidates durably for adoption on another host.
- [ORB-15162] — Omit inapplicable implementing-task tool requirements from shipped non-implementer activities.
- [ORB-15202] — Keep held and cancelled outcomes distinct from failed run incidents.
- [ORB-15374] — Report red-base signatures and file deduplicated repair tasks.
- [ORB-15514] — Reserve admitted owner work and defer starved gates.
- [ORB-15611] — Preserve worker checkpoints during drain-control initialization.
- [ORB-15643] — cancel a blocking child whose parent's wait expired, keep its candidate for the task's next run, and report `child_timeout`.
- [ORB-15663] — Retire workflow.system_crew in favor of complexity and purpose pools.
- [ORB-15792] — Draw inspection work only from inspection-capable crews.
- [ORB-16339] — Wait for required checks a fresh PR head has not reported yet.
- [ORB-16379] — Scope provider-unavailable holds to the host whose login failed.
- [ORB-16784] — Regenerate derived files and scope conflict-repair validation to changed paths.
- [ORB-17710] — Preserve failure-handoff diagnostics when worktree setup failed.
- [ORB-19177] — Derive the primary-checkout baseline from the configured integration branch.
- [ORB-19214] — Add scheduled task not_before admission holds.
- [ORB-19983] — Define script manifests, target parsing and the operator grant store.
- [ORB-19985] — Execute granted Linux script steps under linux-bwrap-script-v1.
- [ORB-20157] — Define, validate and explain disabled auto-task job steps (phase 1).
- [ORB-20158] — Execute keyed auto-task bind/mint, parked waits and partial-branch checkpoints (phase 2).
- [ORB-20165] — Validate readiness evidence contracts and provide accepted-result history.
- [ORB-20166] — Compose and validate disabled release-readiness job/routine examples (disabled example).
- [ORB-20397] — Expose accepted-result history through condition success facts (shipped).
- [ORB-21441] — Resume held PR candidates after bounded base-chase exhaustion.
- [ORB-21458] — Wait for policy-required pending checks before owner landing.
- [ORB-21581] — Preserve job resume outputs and typed recovery stops.
- [ORB-21827] — Bound succeeded-candidate invocation query latency.
- [ORB-21837] — Continue typed incomplete implementations within the original activity budget.
- [ORB-21876] — Leave a run with an unfinished cancellation request to its canceller during reconciliation.
- [ORB-22422] — Bound repeated fleet reliability query latency.
- [ORB-22649] — Add historical result reuse to auto-task job steps.
- [T20260420-0510-2] — add the Groundhog v1 activity runner.
- [T20260423-0447] — restore usable `orbit run duel` read-only surfaces after duel workflow retirement.
- [T20260505-22] — rewrite Claude's `--debug-file` static arg at dispatch time so the log lands at a sandbox-allowed absolute path.
- [T20260508-3] — revise generated task PR bodies around the one-task-per-PR workflow.
- [ORB-22350] — Re-poll mergeable state on a BLOCKED head with passed checks; never bypass it.
- [ORB-22407] — Let claimed clean-base runs satisfy the no-diff check with admitted `already_resolved` selectors; the commit step settles them as `verified_already_resolved` and claim validation replays them.
- [ORB-22486] — Stop non-auto-fix pr_complete at once on a `BLOCKED` head whose readable policy names nothing missing, pending, or failed and whose only running check is not policy-required; an unreported policy-required check still keeps completion waiting, the rollup-only wait belongs to owner landing, and auto-fix keeps its bounded four-poll wait.
- [ORB-22808] — Fix the run timeout ceiling at the smaller of time left and 45 minutes.
- [ORB-22844] — Retire the `verify_finding` agent activity and its finding-verification pipeline.
- [ORB-23301] — Carry fault and fault_evidence on final-recovery decisions.
- [ORB-24328] — Admit a moved HEAD on a published review settlement for the exact final candidate.
- [ORB-24639] — Keep older disallow-list response-correction activity copies loading: asset load admits a disallow list that omits a later mutating tool, and dispatch denies every mutating tool the list lacks.
- [ORB-24993] — Resume a delivery on requeue when publication was preserved.
- [ORB-25144] — Condition publication on the invocation's authority.
- [ORB-25393] — Normalize an exit-0 failed envelope naming a well-formed kind to a blocker.
- [ORB-25668] — Hold unresolved policy-decision envelopes under the unresolved_policy_decision blocker code.
- [ORB-28152] — Advance the local base ref from origin when safe in local-only base_sync.
- [ORB-29907] — Hold claimed runs on disjoint primary commit moves.
- [ORB-30362] — Wait for checks on a null status rollup instead of stopping pr_complete.
- [ORB-32026] — Bound automatic owner readmission with a per-task no-progress circuit breaker.
- [ORB-33115] — Use the published head as the auto-fix push lease.
- [ORB-34199] — Compile the workspace after sync_base before a recovery run pushes.
- [ORB-34291] — Keep post-sync checks when unlocked-path validation narrows the required list.
- [ORB-23736] — Ignore generation records when judging primary drift.
- [ORB-24143] — Correct a malformed implementer envelope with one contract-correction invocation.
- [ORB-24154] — Persist the contract-correction invocation trace after the original's.
- [ORB-25082] — Let an explicit operator ship override drain readiness gates.
- [ORB-27816] — Demote pilot-block-patterns, run-failure-patterns and recovery-fault-audit from default auto-tasks.
- [ORB-35410] — Admit review-only `--auto-fix` completion conflict recovery under the run's recorded conflict repair.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

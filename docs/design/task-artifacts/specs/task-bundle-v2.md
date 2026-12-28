---
type: design
summary: "Spec: Task Bundle V2"
tags: ["task-artifacts"]
last_validated: 2026-11-29
created_date: 2026-05-10
---

# Spec: Task Bundle V2

Task Bundle V2 defines the canonical on-disk contract for Orbit tasks after the schema reset. The contract is source-of-truth storage, not merely a rendering preference: implementations should expose the bundle shape below rather than maintaining long-lived compatibility with the previous task schema.

## Why This Exists

The current task bundle is easy to inspect but hard to sync and evolve. Long prose, append-heavy audit arrays, status directory moves, and workspace-local IDs all interact badly with shared registries and long-lived agent workflows. This spec pins the reset target so cutover work and new code converge on one artifact shape.

## Normative Language

`must` marks required behavior for conforming v2 readers and writers. `should` marks a recommended default that improves authoring or UX but is not a storage-level validity rule unless a transition policy explicitly enforces it.

## Bundle Path

Every canonical task bundle lives at:

```text
~/.orbit/tasks/workspaces/<workspace-id>/<task-id>/
```

`<task-id>` must be the canonical ID inside the current allocation authority. The canonical task ID grammar is `<prefix>-<digits>`: `<prefix>` is 2 to 5 uppercase ASCII letters (excluding reserved artifact namespaces `ADR`, `L`, and `F`) configured for the allocating authority (such as `ORB`, `DANI`, or `SHR`), and `<digits>` is a non-empty sequence of ASCII decimal digits. Minted IDs format the suffix with at least five digits (for example, `ORB-00000` or `DANI-00001`); validation accepts shorter and wider suffixes, without a numeric upper bound. Numeric parsing and allocation are separately bounded by `u32::MAX`. `ORB` remains valid for migrated machines but is reserved when configuring a new machine. `<workspace-id>` is assigned once per workspace and stored in `.orbit/config.yaml`: `orbit workspace init` assigns the canonical `ws_<name>` form, and legacy standalone bindings keep a generated `<slug>-<6char>` ID. Old `T<YYYYMMDD>-<N>` IDs are not valid v2 identifiers or lookup aliases.

Required files:

```text
task.yaml
description.md
acceptance.md
plan.md
execution-summary.md
events.jsonl
comments.jsonl
```

Required directories:

```text
artifacts/
```

`artifacts/manifest.yaml` is required when `artifacts/files/` contains any files.
Legacy `review-threads/` directories are inert sidecars: readers ignore them
when present and do not require, create, remove, or quarantine them when absent.

New bundles must be assembled and validated in a unique sibling staging
directory, including all manifest-referenced artifact blobs, then published by
an atomic directory rename. An interrupted create must leave the canonical task
path absent rather than expose a partial bundle.

## Local Store and Canonical Lookup

The home-directory bundle is the active source of truth for task content. Local-first Orbit must keep allocation and local operational metadata under:

```text
~/.orbit/tasks/index.sqlite
```

Canonical workspace bundles live under:

```text
~/.orbit/tasks/workspaces/<workspace-id>/<task-id>/
```

The index must record allocation authority state, canonical IDs, workspace bindings, materialized bundle paths, local execution bindings such as `workspace_path` and `repo_root`, generated status/relation/tag index rows, and task-lock reservation bindings or pointers.

Each workspace must have `.orbit/config.yaml` with at least:

```yaml
schema_version: 1
workspace_id: orbit-a3f9c2
```

Task and artifact tools must resolve bundles from the workspace binding and canonical registry path. Task mutations must make the canonical bundle and registry metadata durable before reporting success. They must not create a checkout-local task-bundle projection. If `.orbit/config.yaml` is missing, Orbit reuses an existing checkout binding. Otherwise, a non-write-free open searches `index.sqlite` by local repo root, workspace path, or `.orbit` path: one candidate is reused, no candidate creates a binding, and multiple candidates cause an error requesting config restoration or explicit selection. The config is reconciled when writable. A write-free unbound read does not search or create a binding; it refuses with registration or explicit workspace/root selection guidance. There is no automatic prompt or remote-fingerprint matching.

Delete publishes a canonical-bundle tombstone, unregisters the task binding and generated index rows, then removes the tombstone. Legacy checkout task links are handled only by the guarded workspace-layout upgrade, which must never follow them or remove ambiguous entries.

## Envelope

`task.yaml` must contain only structured metadata:

```yaml
schema_version: 1
id: ORB-00000
title: Short title
status: proposed
type: chore
priority: medium
complexity: null   # legacy unlabeled only; new creates always persist a value
job_run_id: null
crew: implementer-crew
orchestrator: orchestration-crew
orchestrator_model: claude-opus-5-5
orchestrator_model_source: crew_config
relations:
  - type: resolves
    target: F2026-05-007
tags: []
context_files: []
external_refs: []
created_by: codex:gpt-5.5
created_by_model: gpt-5.5   # when creation attribution resolves to a full model
planned_by: null
implemented_by: null
created_at: 2026-05-11T00:00:00Z
updated_at: 2026-05-11T00:00:00Z
```

The envelope must not contain `description`, `acceptance_criteria`, `plan`, `execution_summary`, `history`, `comments`, or `review_threads`.
The envelope must not contain local-only `workspace_path` or `repo_root`; those live in the local registry workspace binding.
The envelope must not contain the old `batch_id` name or internal execution-routing fields such as `agent` and `model`; job-run membership is stored as `job_run_id`, while durable task attribution uses `created_by`, `planned_by`, `implemented_by`, and the explicit `orchestrator` named-crew alias. `crew` is execution selection only; `orchestrator` is read-only orchestration attribution, never a model/provider selector. It is mutable only in `proposed` and `backlog`, and a missing field in a schema-v1 bundle reads as `null`. `orchestrator_model` is the orchestrator's model, written once when the task is created with an orchestrator and never updated: an explicit `orchestrator_model` create input (`orchestrator_model_source: explicit`), else that crew's configured model at creation (`crew_config`). Both are absent on a task created without an orchestrator and read as `null` on older bundles; nothing backfills them. `created_by_model` is likewise write-once: it records the valid full model resolved from creation attribution, while `created_by` records the family. Managed CLI and MCP calls use trusted session attribution ahead of self-reported input; MCP has no per-tool `model` field. The CLI supports an explicit `--model` override on `orbit tool run` and human task commands that accept it. The field is absent for family-only and system creates and on older bundles, and is never updated or backfilled. A legacy writer can omit this additive field, so schema-v1 compatibility guarantees readability rather than preservation across legacy writes.
Task-only relation types must target valid task IDs matching the configured-prefix grammar (including non-ORB task IDs, such as `DANI-00001` or `SHR-00001`). `produces` and `resolves` may target task IDs or friction (`FYYYY-MM-NNN`) and ADR (`ADR-NNNN+`) IDs. `covered_by` targets a task ID or GitHub PR external key.

## Documents

Document sidecars are UTF-8 Markdown:

- `description.md` may be empty only for machine-generated placeholder tasks.
- `acceptance.md` should have at least one bullet or checkbox before a task enters `in-progress`; storage does not define a waiver list.
- `plan.md` must be non-empty before entering `in-progress` when the transition policy requires a plan.
- `execution-summary.md` must be non-empty before entering `review`.

Convenience reads:

- `description` returns `description.md` as a string.
- `acceptance` returns `acceptance.md` as a string; UI code may parse checkboxes for display.
- `plan` returns `plan.md` as a string.
- `execution-summary` returns `execution-summary.md` as a string.

## Events

`events.jsonl` is append-only. Each line is a JSON object with:

- `schema_version`: event row schema version, initially `1`.
- `event_id`: stable per-task event ID.
- `at`: RFC 3339 timestamp.
- `by`: actor label.
- `type`: event type.
- `note`: optional string.
- `from_status`: optional status.
- `to_status`: optional status.
- `operation_id`: optional idempotency key of the atomic task mutation (task-pilot apply) that wrote the event; that mutation replays when a same-type event carries the key.
- `decision`: optional typed decision the transition applied, such as a recovery verdict.
- `surface`: optional operator write surface, `cli`, `mcp` or `web` [ORB-26919].
- `caller`: optional caller label recorded with `surface` [ORB-26919].

Writers must not rewrite prior event lines except during explicit cutover or repair commands. Appends must write one JSON object plus newline, flush and sync the file before success, and preserve a valid prefix if the process crashes. Readers tolerate an unterminated final suffix, including split UTF-8, or a final UTF-8 row with invalid JSON syntax, even if newline-terminated. Repair may truncate only that corrupt tail. Newline-terminated invalid UTF-8, blank rows, syntactically valid rows that fail typed parsing, and invalid JSON before the final row fail the read.

### Notes must not inline bulk

`note` is a human-readable summary, not a payload channel. A writer must not
inline a machine-generated blob — a serialized structure, a path list, a
captured stream — into it. Because `events.jsonl` is append-only, an oversized
note is permanent: it dilutes every downstream reader of that task (history
scanning, memory distillation, triage, and the agent task context assembled in
`crates/orbit-core/src/adapter/engine_host/actions/task_context.rs`)
for the life of the record.

A writer whose note would carry such a payload must instead keep a leading
excerpt and name, **inside the note itself**, the command that reads the full
text back. Eliding is only permitted where the full value is independently
durable: the note carries a copy, and the copy is what gets dropped. Discarding
a value that exists nowhere else is not permitted at write time — the note is a
durable record and a lossy write cannot be undone later.

The one such elision today is the `workflow_run_failed` note (and the
`workflow_run_interrupted` note built by the same helper), whose
`error_message` is retained in full by `job_run_steps.error_message` and read
back with `orbit run show <run_id> --json` (field `.run.steps[].error_message`).
Its size threshold is declared exactly once, in `orbit-engine`'s
`context::outcome`, and `scripts/history/check-history-note-size.sh` fails the build if
a second threshold or a second `workflow_run_failed` note producer appears.
Re-measure the surface with `scripts/history/measure-history-signal.py "$HOME/.orbit/tasks/workspaces/ws_example"`.
Replace `ws_example` with the task-store partition ID, the final directory name;
it can differ from the workspace-registry ID. [ORB-10343]

## Comments

`comments.jsonl` is append-only. Each line is a JSON object with:

- `schema_version`: comment row schema version, initially `1`.
- `comment_id`
- `at`
- `by`
- `body`
- `operation_id`: optional; the atomic task mutation's key, on the audit comment that event wrote.

The key is written only to `operation_id`, never into `note` or `body`. Rows written before the field carried it as text: a ` (operation_id=<key>)` note suffix or an `operation_id=<key>` first line ahead of the comment body. `orbit-types`' task `receipt` module is the one reader of that legacy text, behind the typed field.

Comment bodies are Markdown strings. Multi-line bodies must be JSON escaped inside one JSONL row, not spread across lines.
Comment appends follow the same atomicity and tail-repair rules as `events.jsonl`.

## Retired Review-Thread Sidecars

The `orbit.task.review_thread.*` surface was retired in [ORB-10332]. Existing
`review-threads/` directories may remain for forensic inspection, but they are
not part of bundle validity. Recovery is non-destructive: ordinary reads,
lists, searches, and creates neither delete nor silently recreate those
sidecars.

## Relations

Relations are directed entries stored in the task envelope. The initial relation type set is:

- `blocked_by`: source task is blocked by target task.
- `child_of`: source task is a child/subtask of target task.
- `spawned_from`: source task was created from target task.
- `regression_from`: source task tracks a regression introduced by target task.
- `supersedes`: source task replaces target task.
- `related_to`: source task is associated with target task without stronger semantics.
- `produces`: source task created a task, friction, or ADR artifact.
- `resolves`: source task closed or superseded a task, friction, or ADR artifact.
- `covered_by`: an operator-named task or GitHub PR covers this task's failure (see [Operator coverage relations](#operator-coverage-relations)).

Writers must validate the relation type set, reject self-edges, reject duplicate `(type, target)` entries on one source task, and reject cycles for hierarchy and blocking relation families. Relation types are source-implied: create-subtask writes only `child_of -> parent` on the child, and create-dependent-task writes only `blocked_by -> dependency` on the blocked task. Inverse lookup is generated from indexes, not stored as peer records.

Local indexes should materialize `(source_task_id, relation_type, target_task_id)` and inverse lookup rows so lineage queries do not scan every task bundle.

### Regression classification

A `regression_from` entry may carry an optional `regression` payload that
records what kind of regression it is and why the delivery gates missed it.
No other relation type accepts it.

```yaml
relations:
  - type: regression_from
    target: ORB-00042
    regression:
      nature: defect_in_new
      escape: test_not_selected
      severity: high
      severity_source: filer
```

`nature` and `escape` are required inside the payload and take one value from
a closed set:

- `nature`
  - `broke_existing`: the culprit broke behavior that worked before it landed.
  - `defect_in_new`: the defect is in code the culprit itself introduced.
  - `incomplete`: the culprit shipped without part of what its task required.
  - `merge_reintroduced`: a merge restored code or assets an earlier change had removed.
  - `contract_drift`: docs, schemas or a contract drifted from the behavior the culprit shipped.
  - `unclassified`: the filer could not tell which nature applies.
- `escape`
  - `no_test`: no test covered the broken behavior.
  - `test_not_selected`: a covering test existed but the delivery's gates did not run it.
  - `platform_only`: the defect shows only on a platform or host the gates did not exercise.
  - `review_missed`: the defect was visible in the diff and review did not flag it.
  - `spec_ambiguous`: the task or spec left the expected behavior open to the shipped reading.
  - `nondeterministic`: the failure depends on timing, ordering or environment and passed when gated.
  - `unclassified`: the filer could not tell how the defect escaped.

`severity` and `severity_source` say how much the defect matters, on the scale
review findings share (`critical`, `high`, `medium`, `low`, `nit`), and who
rated it (`filer`, `verified`, `operator`, `backfill`, `default`). The screened
`orbit.task.add` and `orbit.task.update` writes require `severity` on a new
classified link; a link the task already holds may be re-sent without one and
keeps its recorded rating. A severity given alone records source `filer`, and
only finding verification recorded `verified`, when it confirmed the finding
that carries the link (that job was removed in [ORB-22844]; older links keep it). A classified link stored before severity existed reads
as `medium` with source `default`, and is written back that way. Binaries
before this field refuse a payload that carries it (the payload is
`deny_unknown_fields`), so hosts sharing a store upgrade together.

`sites` optionally names where the defect lives: canonical `symbol:` or `file:`
selectors of the wrong code, or a `dir:` selector when no narrower site can be
named, at most `MAX_REGRESSION_SITES`. It is always recorded when given
[ORB-19276] and is absent on links filed without it.

The payload is additive. An entry written without it, including every link
stored before the field existed, reads back with no `regression` key, which is
distinct from an explicit `unclassified`. `orbit.task.add`, `orbit.task.update`
and the task API refuse an unknown value and name the allowed ones. Task show,
the API and MCP return the payload on the relation. The registry relation index
does not store it; the envelope stays canonical. Layer and detected-by are
derived by analytics and are not stored on the relation.

## Generated Views

The local registry must maintain generated status and terminal-month views or rebuild them from bundles/events on demand. These views replace the current `review/` and `done/<yyyy-mm>/` directory browsing affordances without making lifecycle state part of the path.

The initial registry projections are:

- `task_bundle_index(task_id, workspace_id, status, priority, job_run_id, created_at, updated_at, terminal_month, complexity, task_type)`. `complexity` is `low`/`medium`/`hard`/`xhard`/`unassessed`, or empty when the envelope left it unset. `task_type` is `feature`/`bug`/`refactor`/`chore`. SQL `NULL` means a binary that knows the column has not rewritten the row. An older writer's upsert preserves the previous `task_type`, which can disagree with the canonical envelope; freshness treats that disagreement as stale the same way it treats `NULL`. `complexity` `NULL` still means that column has not been rewritten.
- `task_bundle_tags(task_id, workspace_id, tag)`.
- `task_bundle_relations(source_task_id, workspace_id, relation_type, target_task_id)`. The physical column name is historical; `produces` and `resolves` rows may store non-task artifact IDs in `target_task_id`, and `covered_by` may store a GitHub PR external key.

Indexes are generated data. The bundle envelope is canonical, and repair/rebuild paths may delete and regenerate index rows from bundles. The `task_bundle_index.updated_at` value is the envelope version stamp. Query paths should treat a missing row, incomplete index, `updated_at` mismatch, or a `task_type` that disagrees with the envelope (including when `updated_at` still matches) as a cache miss: rebuild from registered bundles when possible, otherwise fall back to bundle reads rather than treating the index as proof that tasks do not exist. Defect reads keep the rebuild best-effort, so a refused repair can still serve the projection it already holds.

## Local Locks

Task lock reservations are not task artifacts. They remain local operational state in SQLite, keyed by workspace binding and canonical task IDs, with TTL/release semantics and audit events. File-overlap checks remain the conflict mechanism for actual work exclusion. During cutover, v2 reservations carry `workspace_id` alongside the legacy `.orbit` path so cleanup can still find older path-scoped rows; a later old-store removal can make `workspace_id` mandatory. In v2 mode, a missing `.orbit/config.yaml` workspace binding is an error at reservation write time.

## Crash Consistency

The file bundle does not provide all-or-nothing transactions across Markdown sidecars, JSONL logs, artifacts, envelope metadata, and generated SQLite indexes. The supported failure model is detect-and-repair:

- `task.yaml` remains canonical for structured metadata.
- JSONL tail repair is limited to the recoverable final suffix or final JSON syntax failure described above; completed invalid UTF-8, blank or typed-invalid rows and earlier corruption fail reads.
- The last event with `to_status` must match `task.yaml.status`; a mismatch on a *settled* bundle is corruption and must fail reads. A mismatch observed while a writer is mid-publication is not corruption and must not be observable at all — see [Concurrent reads and lifecycle writes](#concurrent-reads-and-lifecycle-writes).
- Generated indexes are invalid when the row count, `updated_at`, `task_type`, or any indexed listing field (status, priority, job run, `created_at`, tags) differs from registered bundle envelopes and must be rebuilt from bundles.
- Artifact manifest entries must reference existing relative files with matching size and SHA-256; unmanifested files are ignored until a future compaction/prune command removes them.

Malformed registered bundles surface as a typed `task_bundle_corrupt`
diagnostic containing the task ID, canonical path, and reason. Direct lookup of
another ID and allocation/publication of a new task must not scan the malformed
bundle. List and search remain fail-loud and return that diagnostic. None of
these query paths may delete, move, repair, or quarantine bundle bytes.

Long-lived readers of writable registries reuse the rows and envelope-proof fingerprints
between commits. A dedicated read-only SQLite connection samples
`PRAGMA data_version` before loading a snapshot; commits from any registry
writer invalidate it on the next read. The version is compared only on that
same connection, and a commit during loading forces another refresh rather
than labelling older rows with a newer version. Each registry handle retains
at most one partition snapshot, shared by its clones.
The snapshot aligns bindings, index fields, fingerprints and recorded proofs
once at refresh, so warm scans traverse one row vector without rebuilding
lookup maps or formatting unchanged proof stamps.
A read-only registry also reuses one selected partition snapshot, sampling
`data_version` on its own connection before loading. If live WAL observation is
unavailable, its existing immutable-main-file fallback retains that connection
and its observation limits; it does not open a second live connection.
Change-stamp reads for the dashboard stream use the same version gate on
their own query-only connection: one partition's stamps are kept and handed
back until a commit on another connection changes `data_version`, which is
sampled before the index load. A failed sample or load leaves the previous
snapshot in place. Read-only registries keep reading `task_bundle_index`
directly.

Within a process, a successful comparison of a parsed envelope with an
immutable index row is also reused while that exact row and the envelope's
file stamp remain unchanged. A refreshed registry snapshot supplies new row
identities, and a replaced envelope retires its comparison, so this avoids
rebuilding scalar/tag/parent projections on warm polls without relaxing their
validation.
Pending proofs remain attached to their immutable row and are retried when a
busy registry writer prevented recording them; reuse never suppresses that
later recording attempt.

This reuse does not cache filesystem freshness. Every listing still probes
every registered `task.yaml` for file identity, size and modification time.
A persisted proof is accepted only when both that file stamp and the current
index-row fingerprint match; a cached parse of an older file is discarded.
Missing or changed envelopes still take the strict read and detect-and-repair
path, so neither an external envelope replacement nor an index-only change
waits for a timer or a process restart to become visible.

### Concurrent reads and lifecycle writes

A lifecycle write publishes across more than one file — a status transition
appends to `events.jsonl` and then republishes `task.yaml` — so between those
two steps the bundle on disk has an event log the envelope does not yet agree
with. That intermediate state is indistinguishable on inspection from the
settled mismatch the rule above calls corruption.

Readers must therefore observe the writer's coordination rather than infer
intent from bytes:

- A writer holds that task's exclusive bundle lock (the `<task-id>.bundle` file
  beside the bundle directory, never unlinked) for the whole multi-file
  publication.
- A reader that assembles a **complete** bundle must hold the same lock in
  shared mode. It then observes only settled bundles, so a genuine mismatch
  still fails the read (`task_bundle_corrupt`) with no tolerance widened.
- The lock is per bundle: one task's transition must never block or fail a
  read of any other task. A listing that scans the partition is the one bounded
  exception: see the freshness probe below.
- Reads of the **envelope alone** need no lock. `task.yaml` is renamed into
  place atomically, so a single file is always self-consistent. Listing
  freshness scans read envelopes lock-free. An aggregate task board request
  can use one freshness scan per workspace for its indexed status sections.
- The read lock is not the create/delete sentinel, which keys on the bundle
  directory. Readers never block a task's creation or removal, and those
  transient states stay governed by the existing skip tolerance
  (missing directory or sentinel held).
- Acquisition is re-entrant per thread, so a writer that reads the bundle it
  is about to modify from inside its own critical section does not deadlock,
  and it is best effort, so a store on a read-only mount still serves reads.

This is coordination between live processes, not a file-format transaction: it
adds no on-disk state and changes nothing about post-crash recovery, which
remains detect-and-repair. [ORB-11349]

## Artifacts

Artifacts are stored under `artifacts/files/` and listed in `artifacts/manifest.yaml`:

```yaml
schema_version: 1
files:
  - path: reports/result.json
    blob: files/reports/result.json
    media_type: application/json
    sha256: "<64 lowercase hex chars>"
    size_bytes: 1234
    created_by: codex:gpt-5.5
    created_at: 2026-05-11T00:00:00Z
```

Artifact paths must be relative, UTF-8, slash-separated, canonical paths and must not contain `.`, `..`, or leading `./` components. Writers that ingest hand-authored manifests should normalize leading `./` before validation. `sha256` must be a 64-character lowercase hex SHA-256 digest; writer code should format digest bytes with lowercase hex (`{:x}`), not uppercase.

An optional `writer` records the trusted class of the latest put: `system` for Orbit's own deterministic machinery, `operator` for a human operator surface with no agent identity outside a managed run. Orbit stamps it from the write path; tool input cannot set it, and it is absent for agent tool calls, claimed-worker evidence and entries written before it existed. Review evidence counts only from accepted classes ([review gate design §4](../../review-gate/2_design.md)).

An optional `origin` records the authenticated or trusted put-time execution location. It is never inferred from an actor label and is absent on entries written without it.

`path` is the logical artifact name; readers must open the separate `blob` path from the manifest. Existing manifests may use `files/<path>`. Replacement writes use immutable, content-addressed files under `artifacts/files/`, then atomically publish the complete updated manifest. A failure before manifest publication leaves the previous artifact set and hashes intact. Unreferenced blobs from interrupted or superseded writes may remain and are ignored by readers.

The bundle format does not guarantee cross-file transactions *across a crash*. Writers must keep single-file updates atomic and keep post-crash partial multi-file states readable; generated repair/indexing commands reconcile cases such as appended events before envelope status rewrite. Artifact replacement relies on immutable blobs and atomic manifest publication, so an interrupted replacement needs no repair to remain readable.

A *live* writer is a different case, and readers must not be exposed to its intermediate states. See [Concurrent reads and lifecycle writes](#concurrent-reads-and-lifecycle-writes).

## Cutover

Cutover from the current pre-reset task schema must:

1. Create or reuse `.orbit/config.yaml` with a stable `workspace_id`.
2. Allocate a canonical task ID under the configured allocation authority (for example, `ORB-00000`).
3. Record allocation and workspace binding metadata in `~/.orbit/tasks/index.sqlite`.
4. Materialize the canonical bundle under `~/.orbit/tasks/workspaces/<workspace-id>/<task-id>/`.
5. Move YAML `description` to `description.md`.
6. Render YAML `acceptance_criteria` into `acceptance.md`.
7. Preserve existing `plan.md`.
8. Preserve existing `execution-summary.md`.
9. Convert YAML `history` to `events.jsonl`.
10. Convert YAML `comments` to `comments.jsonl`.
11. Preserve any legacy review-thread files as inert sidecars.
12. Rewrite `task.yaml` with schema version 1 and no old ID aliases.
13. Rewrite or release active task-lock reservations.
14. Record generated status, terminal-month, relation, tag, and lexical-index rebuild inputs.

Cutover must be idempotent for interrupted local runs. A partially converted task must either repair cleanly on rerun or fail with a diagnostic that names the task ID and incomplete step. The command may emit an old-ID-to-new-ID report for humans, but that report is not a persisted lookup contract.

## Agent Signature

Last revised by `claude` on 2026-08-09 for [ORB-10343].

## Bounded list reads

ORB-11205: bounded task queries validate the generated index against every
registered, settled envelope, then select from the index: SQL answers the
status, priority, job-run, tag and continuation predicates, newest-first
ordering (task ID ascending for ties), the limit and the total, so only the
selected envelopes leave the parse cache and only the selected bundles load.
A parent predicate narrows selection through indexed `child_of` relation
rows. The freshness scan compares every envelope's complete parent-target set
with those rows, and proof fingerprints include it, so a relation-only restore
cannot hide a child behind a stale parent index [ORB-15856]. Predicates the
index does not project (search, type, external references) narrow the indexed
candidates in memory before the limit. Exact
totals count metadata matches; they do not certify off-page body, event, or
artifact integrity. A selected bundle with envelope, body, or event-log damage fails
the request and is never replaced with another row. Listing and search
materialization use a locked lightweight bundle read: they still apply the
canonical bundle lock and event/envelope status consistency, but they do not
open or hash `artifacts/files/**` payload bytes. Direct `get` reads, bulk
artifact retrieval, explicit reindex, import, and publication restore remain
strict full-bundle verification. Local single-artifact reads instead parse
the manifest and verify only the named blob's containment, size, and SHA-256,
so a healthy requested artifact stays readable when an unrelated payload on
the same task is unreadable.

Status, type, priority, parent, job run, tags and external-reference predicates
use metadata. Readiness and context-path predicates currently use an explicit
residual fallback, hydrating metadata matches before filtering and limiting.
The default status-aware listing (`orbit task list`, MCP `task.list`) is one
such query with terminal statuses ordered last, not two queries: the index
orders non-terminal tasks before done, archived and rejected ones, each
partition newest first, and the limit spans both.
Missing/stale indexes require a lightweight bundle scan (task fields only) and
best-effort index repair from the same scan; task-field errors encountered
reading that scan propagate. A registry opened read-only never takes a repair
ticket or writes freshness proofs: its fallback logs only at debug and leaves
the writer's repair gate untouched. Writable readers still attempt repair.
Index fields and tags are loaded in one SQLite snapshot; freshness probes
retry incomplete snapshots. A strict coordinated probe may wait up to two
seconds for a mismatching bundle writer and re-probe ([ORB-22425]); strict
callers receive an unusable index if the mismatch remains. Tolerant list and
filter probes instead accept up to 256 combined unsettled, stale and in-flight
rows: they exclude those rows from SQL selection, reuse cached envelopes for
in-flight writers without waiting, and merge settled stale bundle reads.
Coordinated reads may best-effort repair those stale rows individually;
read-only observation does not repair. An incomplete snapshot or excess
exclusions falls back to a bundle scan, with a gated best-effort rebuild only
on coordinated paths. Before the bundle scan, the rebuild snapshots the
workspace's index, tag and relation rows from SQLite; inside the registry write
transaction, it leaves alone any task whose stored rows changed since that
snapshot, so a concurrent writer's index row survives without per-task
filesystem probes under the write lock. Completed task creation and update
publish the generated row before returning, including history-only updates.
A refused writable repair is recorded per process,
registry and workspace against the envelope stamps of every registered task
(ORB-14181). While that evidence holds, reads serve from the scan without
retrying the rebuild, and at most one read attempts a repair at a time; a
supported write, a created or deleted task, or a retry interval re-admits one
attempt. A rebuild refuses a relation cycle. It accepts a relation to a missing
task under any prefix and indexes it as written [ORB-40854]. Task writes,
import and publication restore refuse a relation to a missing task only under a
known prefix: one this registry has issued (its active prefix, or the prefix of
a task it holds), or, for import and restore, the prefix of a task the operation
lands. A target under a foreign prefix, which this registry has never issued and
the operation does not land, may dangle and is indexed as written. Publication
restore's preflight runs before it moves or registers anything and covers only
the bundles it adds: none when it adds none, and never a bundle already in the
destination, so a missing target on one is not refused. `orbit doctor` lists
unresolved task relation targets already on disk only under a known prefix (the
registry's active prefix, or the prefix of a task it holds), and reports any
bundle a live writer held unchecked. An update racing selected-row hydration
causes one rescan with filter-before-limit semantics. In-flight
creation/deletion retains the existing list-read tolerance.

Each page carries the dependency-status projection its rows need: every task
in the listed workspace plus each relation target the selected envelopes name,
resolved wherever it is registered (plus one indexed task per otherwise
unrepresented foreign prefix, so a missing target under a known prefix keeps
its `missing` label). Nothing else from other workspaces is projected.

Dashboard list and detail projections retain comments, history and the sorted
artifact manifest from each validated bundle. The aggregate selects the global
newest 50 from workspace metadata before hydration and shares one request-scoped
global dependency-status projection. Storage and rendering run on the blocking
pool, including cold workspace selection and runtime construction in the
shared workspace extractor. Envelope validation remains linear in the
workspace's corpus size. Persisted envelope stamps can spare a parse while the
file identity, modification time and index-row fingerprint still agree;
read-only processes consume those proofs and writable scans record new ones.
Recording is opportunistic: a scan runs inside a task read's boundary
section, so it skips the stamps rather than wait while another thread or
process holds the registry's write lock, and commits them without an fsync.
A skipped or lost stamp costs the next scan one parse.
They do not audit off-page bodies, event logs or artifacts.

### Reproducing the bounded-read measurements

The ORB-11205 measurements came from an ignored `task_list_io_benchmark`
store test and the dashboard's ignored `task_response_benchmark` harness. The
store harness was retired with the store unit tests (`bb22f499b`), and the
dashboard harness with the orbit-web unit tests (`85726a56e`). To reproduce the
measurements, check out `630bc95d241c1441de9c31f980bc016948b84f5d`, a commit
that still has the historical source
`630bc95d241c1441de9c31f980bc016948b84f5d:crates/orbit-store/src/repository/task/v2/tests/listing_bench.rs`,
and follow that file's module docs. It generated three temporary workspaces of
`ORBIT_TASK_BENCH_SIZE` tasks (100, 1000 or 10000), with
`ORBIT_TASK_BENCH_MODE=baseline` running the frozen settled-index read
algorithm from `424529c518d59631bb55e1df579454ff5e10307a` and `candidate` the
bounded store query.

Both harnesses warm each operation before eleven timed samples, reporting the
median and nearest-rank p95 (the maximum with eleven samples). Linux `VmHWM`
reports process peak RSS including fixture/runtime setup and earlier cases;
it is not a per-request allocation measurement. The recorded ORB-11205 run
used unoptimized test binaries with debug information disabled and temporary
corpora on Linux tmpfs. These are warm-cache measurements, not controlled
cold-cache or production-release latency claims. Small-corpus pool/metadata
overhead and concurrent-request RSS must be reported alongside improvements.

### Operator coverage relations

`covered_by` is associative metadata targeting a task ID or a GitHub PR
external reference (`github-pr:NUMBER` or `github-pr:https://github.com/OWNER/REPO/pull/NUMBER`).
It does not create a dependency or enter cycle reachability. Numeric PR
references resolve in the checkout's repository. The CI-failure filer uses it
on archived/rejected exact-key sweep tasks to retain operator coverage;
[CI recovery guidance](../../../../plugin/skills/orbit-orchestrate/references/recovery-ci-findings.md)
describes open, landed, unavailable and abandoned cover handling.

## Task References

- [ORB-10332] — Retire review-thread task surfaces and leave their legacy sidecars inert.
- [ORB-22844] — Removed the job that produced earlier regression links.
- [ORB-10343] — Bound failure-history notes while retaining a command to retrieve the full durable error.
- [ORB-11205] — Bound task-list hydration and eliminate repeated dashboard bundle reads.
- [ORB-11349] — Coordinate full-bundle readers with concurrent lifecycle writers through the per-task lock.
- [ORB-14181] — Report canonical dangling relations and bound failed task-index repair attempts.
- [ORB-40854] — Index a relation to a missing task as written instead of refusing the rebuild.
- [ORB-22425] — A freshness probe waits for a mismatching bundle's writer before it falls back to a workspace scan and rebuild.
- [ORB-15856] — Validate child-of index freshness against canonical parent-target sets.
- [ORB-26919] — Attributed operator task writes by surface and caller on event rows.
- [ORB-19276] — Made `regression.sites` always recorded when given.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

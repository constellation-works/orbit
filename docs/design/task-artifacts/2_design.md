---
summary: "Task Artifacts — Design"
type: design
title: "Task Artifacts — Design"
owner: codex
created_date: 2026-05-10
updated_date: 2026-12-31
last_validated: 2026-11-29
status: Draft
feature: task-artifacts
doc_role: design
tags: ["task-artifacts"]
---

# Task Artifacts — Design

This document describes the v2 task artifact implementation. The v2 store is the only task backend; the legacy status-directory store and its `[task] artifact_store` config gate were removed once Phase 6 began (`e9582eba`), and a leftover `[task] artifact_store` key is now warned about and ignored like other retired `[task]` keys [ORB-25761]. Atomic creation is complete [ORB-10466], and live full-bundle readers coordinate with lifecycle writers [ORB-11349]. Sections below are prescriptive about invariants the live store maintains rather than aspirational about a target.

---

The [proposed SQLite migration](../task-store-sqlite/2_design.md) covers future storage for task events and comments.

## 1. Bundle Layout

The v2 task bundle is status-neutral. The canonical bundle lives in the user's local Orbit home, partitioned by workspace identity:

```text
~/.orbit/tasks/
  index.sqlite
  workspaces/
    orbit-a3f9c2/
      ORB-00000/
        task.yaml
        description.md
        acceptance.md
        plan.md
        execution-summary.md
        events.jsonl
        comments.jsonl
        artifacts/
          manifest.yaml
          files/
```

Each checkout has only the workspace identity binding needed for canonical lookup:

```text
.orbit/
  config.yaml
```

Status lives in `task.yaml`. Directory moves are not part of lifecycle transitions. Read-side indexes or generated views present status groupings, terminal-month views, and dashboard counts for humans.

The canonical task directory is outside the checkout. Task and artifact reads and writes resolve it through `index.sqlite`; no task bundle is projected into `.orbit/`. ADRs and design docs remain committed project memory.

## 2. Envelope Schema

`task.yaml` should be small and structured:

```yaml
schema_version: 1
id: ORB-00001
title: Reset task artifact schema
status: proposed
type: feature
priority: high
complexity: hard
job_run_id: null
crew: implementer-crew
orchestrator: orchestration-crew
orchestrator_model: claude-opus-5-5
orchestrator_model_source: crew_config
relations:
  - type: supersedes
    target: ORB-00000
  - type: resolves
    target: F2026-05-007
context_files:
  - file:crates/orbit-store/src/task/crud.rs
external_refs: []
created_by: codex:gpt-5.5
created_by_model: gpt-5.5   # when creation attribution resolves to a full model
planned_by: null
implemented_by: null
created_at: 2026-05-11T00:00:00Z
updated_at: 2026-05-11T00:00:00Z
```

The envelope should not include prose bodies, comments, review message bodies, execution summaries, `workspace_path`, `repo_root`, `agent`, `model`, or the old `batch_id` name. Local execution bindings live in the local task registry, keyed by task ID and workspace binding. Execution fan-out membership is `job_run_id`, a foreign reference to the job-run store rather than a task relation. `crew` selects the named execution crew; `orchestrator` is separate, explicit attribution for the named crew responsible for orchestrating the task. It never selects a model/provider and is never inferred from actor attribution or `crew`. A non-empty orchestrator must name a configured crew and may be set, changed, or cleared only while the task is `proposed` or `backlog`; stored aliases remain readable if configuration later removes them. `orchestrator_model` and `orchestrator_model_source` snapshot the orchestrator's model once, at creation: an explicit create input (`explicit`), else the orchestrator crew's configured model (`crew_config`). They are never updated, so a later crew-config change or orchestrator change leaves them as recorded, and a task created without an orchestrator has neither. `created_by_model` records the creator's valid full model id once at creation, while `created_by` records the family. Managed CLI and MCP calls use trusted session attribution, which takes precedence over self-reported input; MCP has no per-tool `model` field. The CLI supports an explicit `--model` override on `orbit tool run` and human task commands that accept it. Family-only and system creates have no full model; the field is never updated or backfilled. `relations` can also carry cross-artifact provenance via `produces` and `resolves` targets (valid task IDs under any configured prefix, `FYYYY-MM-NNN`, or `ADR-` IDs); `covered_by` targets a task or GitHub PR external key (`github-pr:NUMBER` or `github-pr:https://github.com/OWNER/REPO/pull/NUMBER`) for exact-key CI operator coverage. Task-only relation types target valid task IDs under any configured prefix (for example, `ORB-00000` or `DANI-00001`). `schema_version` remains `1`: readers default a missing `orchestrator` to `null`, but older writers may drop the new field, so forward compatibility is limited to tolerant reads rather than preservation through legacy rewrites.

## 3. Prose Documents

The v2 store treats these sidecars as first-class documents:

| File | Document name | Writer |
|------|---------------|--------|
| `description.md` | `description` | Task author or planning agent |
| `acceptance.md` | `acceptance` | Task author, planning agent, reviewer |
| `plan.md` | `plan` | Planner or executing agent |
| `execution-summary.md` | `execution-summary` | Implementing agent |

`acceptance.md` should prefer Markdown task list syntax:

```markdown
- [ ] Behavior X is implemented.
- [ ] Regression Y is covered.
- [ ] `make ci` passes.
```

APIs should treat the Markdown file as the source of truth. They may offer parsed checkbox views for UI convenience, but v2 storage should not preserve the old YAML array as a compatibility contract.

## 4. Append-only Logs

`events.jsonl` records lifecycle and metadata events. Each row includes at least:

```json
{"schema_version":1,"event_id":"EV-0001","at":"2026-05-11T00:00:00Z","by":"codex:gpt-5.5","type":"created","from_status":null,"to_status":"proposed","note":null}
```

`comments.jsonl` records task comments:

```json
{"schema_version":1,"comment_id":"C-0001","at":"2026-05-11T00:00:00Z","by":"owner","body":"Start over from the schema reset."}
```

JSONL appends use a single-line JSON record, append mode, flush, and file sync before success. Readers tolerate an unterminated final suffix, including split UTF-8, or a final UTF-8 row with invalid JSON syntax, even if newline-terminated. Valid preceding rows remain readable, and repair may truncate only that corrupt tail. Newline-terminated invalid UTF-8, blank rows, syntactically valid rows that fail typed parsing, and invalid JSON before the final row fail the read. Sidecar rewrites use write-temp-in-same-directory, file sync, atomic rename, and parent-directory sync.

V2 does not provide cross-file transactions for later mutations. A crash can leave an appended event before the envelope status update or artifact files before the manifest update. Live full-bundle readers hold the same per-task bundle lock as writers and therefore do not observe an in-flight lifecycle mismatch [ORB-11349]. New-bundle creation is stricter: Orbit assembles and validates the entire bundle in a sibling staging directory, fsyncs it, and atomically renames the directory into its canonical path. A failed or interrupted create therefore leaves the final task path absent rather than exposing a partial bundle.

## 5. Artifact Manifest

Artifacts support text and binary files. The public `TaskArtifact` DTO carries `path`, raw byte `content`, and `media_type`; the bundle persists those bytes under `artifacts/files/` and indexes them with `artifacts/manifest.yaml`:

```yaml
schema_version: 1
files:
  - path: reports/result.json
    blob: files/reports/result.json
    media_type: application/json
    sha256: "<64 lowercase hex chars>"
    created_by: codex:gpt-5.5
```

Manifest paths are stored in canonical relative form: slash-separated, no absolute paths, no `..`, no `.`, and no leading `./`. Writers that ingest hand-authored manifests should normalize a leading `./` before validation. SHA-256 values are lowercase hex; writer code should format digest bytes with lowercase hex (`{:x}`).

Manifest-based reads verify blob size and digest under the shared bundle lock and refuse an interrupted commit; [ORB-24604] unified this path.

Task artifact discovery surfaces (`orbit.task.show` with `field: "artifacts"`, `orbit task show <ID> --fields artifacts`) emit bounded metadata only (path, media type, size, attribution); storage and API DTOs must not require UTF-8, and artifact payload bytes are retrieved on demand through `orbit.task.artifact` action `get` or the dashboard download route.

## 5a. Image Artifacts, Presentation, and Retrieval

Binary storage has always worked; what this section fixes is *consumption* — an attached image that no surface could show you again [ORB-11365].

### Discovery and retrieval are separate calls

Metadata listing stays compact and payloads are fetched on demand:

| step | surface | call |
| --- | --- | --- |
| attach | MCP | `orbit.task.artifact` action `put` with `id`, `source_path`, optional `path` |
| attach | CLI | `orbit task artifact put <ID> <SOURCE> --path <ARTIFACT_PATH>` |
| list | MCP | `orbit.task.show` with `field: "artifacts"` — `path`, `media_type`, `size`, `created_by` |
| list | CLI | `orbit task show <ID> --fields artifacts` |
| view | MCP | `orbit.task.artifact` action `get` with `id` and `path` |
| view | CLI | `orbit task artifact get <ID> <PATH> [--out FILE]` |
| view | dashboard | task detail → click the artifact row |

The listing never carries artifact payloads, so a task with a large screenshot or log stays cheap to inspect. `orbit.task.artifact` action `get` reads through the same owning task bundle the dashboard route uses — there is no second artifact store, and no way to reach an artifact except through the task that owns it.

### Supported formats and the presentation classes

Every artifact is classified into exactly one presentation, and both non-opaque classes are *byte-checked* rather than trusted:

| presentation | media types | payload field |
| --- | --- | --- |
| `image` | `image/png`, `image/jpeg`, `image/gif`, `image/webp` — and only when the bytes carry that format's signature | `content_base64` |
| `text` | `text/*` except `text/html`, plus JSON/TOML/YAML — and only when the bytes are valid UTF-8 | `content` |
| `opaque` | everything else, including `image/svg+xml`, `text/html`, `application/octet-stream`, and any payload whose bytes contradict its declared media type | `content_base64` |

Media type is derived from the artifact path's extension, so a caller can store arbitrary bytes as `diagram.png`. The signature check is what stops a mislabeled — possibly active — payload from being handed to a renderer that would trust the declared type. `opaque` withholds *interpretation*, never access: the complete bytes are always returned.

SVG is deliberately opaque. It is an image format that is also a script host, so it downloads rather than renders; the same is true of `text/html`. Do not "fix" this by treating `image/*` as safe.

Two related but distinct policies live together in `orbit_types::task`:

- `inline_safe_artifact_media_type` — may a *browser* render these bytes from an artifact URL? Enforced with `nosniff` by the HTTP route, and the closed allowlist the dashboard mirrors.
- `artifact_presentation` — how should a *retrieval payload* be shaped? Broader for text, because handing a caller `text/markdown` as a UTF-8 string renders nothing.

### Size limit

`MAX_TASK_ARTIFACT_CONTENT_BYTES` (1 MiB) bounds both directions: `orbit.task.artifact` action `put` refuses to read a larger source, and `orbit.task.artifact` action `get` refuses to return a larger stored payload rather than truncating it — a partial image is indistinguishable from a corrupt one. An oversize artifact remains fully reachable through the dashboard download route (`/api/tasks/<ID>/artifacts/<PATH>`), which has no such bound and buffers the complete artifact bytes before constructing the response body.

### Attachment result profiles

Core owns the default `orbit.task.artifact` action `put` result projection used by
`orbit tool run`, including `--host` and federated routing. It keeps the
compact task fields plus the write sidecars: `stored_artifacts`, `warnings`,
`warning`, `cycle_routine_disabled`, `cycle_routine_name`, `audit_warning`,
`context_files_unverified`, `redactions_applied` and `redactions`. In
particular, attaching a resident mandate while its cycle routine is disabled
returns both the warning and the routine signals. `stored_artifacts` lists
each artifact the put stored, as stored (canonical `path`, `size` in bytes and
`media_type`), so one call confirms the attach. MCP keeps its existing
complete tool response, which carries `stored_artifacts` too, and CLI `--json`
reports the same field. CLI `--full` keeps that complete response, while
`--fields` remains an explicit field filter that also retains `audit_warning`.

### Transport: what a multimodal client actually receives

`orbit.task.artifact` action `get` always returns the structured record. When the payload classifies as `image`, the MCP adapter *also* emits a protocol `image` content block carrying the base64 and its MIME type. This matters because base64 inside a JSON string field is only ever text to a model — a protocol image block is what reaches its vision input. The decision is made on the payload's shape, not the tool name, so the transport cannot disagree with the classification the artifact owner already made.

To avoid spending the payload twice, the JSON text mirror is replaced with a one-line summary for image reads; the bytes appear in the image block and in `structuredContent` (for a text-only client), and nowhere else.

### `source_path` is caller-local, and paths do not travel

`source_path` on `orbit.task.artifact` action `put` is resolved **on the machine that makes the call**, relative to that caller's cwd when not absolute, then confined to that machine's workspace checkout after symlink resolution. A relative path missing under that cwd is never read from the checkout root; when the same relative path names a confined file at the checkout root, the call is refused naming that file's absolute path, so a scratch-folder caller that repeats the checkout-relative prefix gets a clear remedy instead of a bare missing-file read. A source that does not exist at all, inside the checkout, is refused as `invalid_input` naming its absolute path and the `.orbit/tmp/` recovery (write the file first, then put it); a read failure other than a missing file stays an `io` error. Absolute paths within the checkout are accepted; paths and in-workspace symlinks that resolve outside it are rejected as `invalid_input`. Write evidence under `.orbit/tmp/` (`$ORBIT_SCRATCH_DIR` in a managed worker; gitignored, run-scoped in a job worktree). Sources under `/tmp` are outside the workspace and are refused. The path is consumed locally and never crosses the coordination boundary: the spoke broker reads the bytes first and sends a path-free payload, which the hub accepts only over the authenticated `ssh-mcp` connector.

CLI attachment preserves the supplied source filename, including leading
or trailing whitespace, before filesystem resolution and bounded reads. MCP
attachment retains its existing trimming of the source string. Remote
preparation carries the trusted caller transport (or the nested broker
bridge's entry point), so owner location does not change source selection.
Deterministic claim attachments select exact filenames. Artifact names
are normalized independently on both surfaces; whitespace in a source filename
does not select a sibling file with a trimmed name on the CLI.

Attachment accepts only task `id`, `source_path`, optional artifact `path`, `model` attribution, and the transport `workspace` / `_meta` wrappers. The local path and artifact path have compatibility aliases. The authenticated spoke payload replaces the source and path fields with `artifacts`; it accepts the same identity and transport fields. Other task update fields, including `title`, `status`, and `plan`, are rejected before the task host is called. Task metadata changes belong on `orbit.task.update`.

The consequence is the lesson from [ORB-11364]: **an operator-host path is not a portable worker reference.** An image attached from the operator checkout is stored successfully and confirmed by `task_show`, and a worker on another host still cannot open the original local path — the worker never had it. A worker should discover and retrieve an authorized artifact by **owning workspace, task ID, and artifact path**, through `orbit.task.artifact` action `get`, rather than by assuming operator filesystem visibility. That is the whole point of the read surface, and it removes the need for ad hoc `scp` between hosts wherever the configured connector supports the workspace.

Retrieval routes to the authoritative workspace explicitly. `orbit.task.artifact` action `get` classifies as `control_plane`, so a federated call is delivered to the workspace's owning host using the host-qualified selector the caller copied from federated `orbit.workspace.list`. An unknown selector is refused, never guessed; workspace scoping stays fail-closed and no implicit cross-workspace access is introduced.

Attachment is not injection: storing an artifact on a task does not push it into an already-running worker's context. A worker picks it up on its next read.

### Evidence contracts

Ordinary artifacts accept any content up to 1 MiB; unknown extensions use
`application/octet-stream`. Artifact paths are relative to the task's artifact
directory and default to the source filename. Source confinement, destination
path normalization, size limits and presentation rules are described above.
Attaching an ordinary artifact never advances automation coverage.

Two evidence filenames have additional contracts. Use the versioned template
assigned to the task or review rather than deriving a payload from the tool's
chooser description:

- **`automation-coverage.json`:** preserve the supplied schema version and exact
  frozen batch, input and revisions. Complete the examined commit and delivery
  lists, concrete checks and findings, and one `delivery_examinations` entry per
  frozen delivery. Its examined and skipped paths must together match that
  delivery's diff; include a verdict and a delivery-specific rationale. Set
  `examination_complete` only after all obligations are examined. Batch/action
  IDs, `consumer`, `epoch` and `input_digest` are strings; elements of
  `examined_commits`, `examined_deliveries` and `findings` are strings, not frozen
  objects. Each `checks` entry is an object with string `subject`, `method` and
  `observation`. Coverage acceptance requires the assigned executor run context;
  stale, unauthorized or path-mismatched evidence is rejected during evaluation.
  A schema refusal identifies the field/index and parse error, including the
  expected type for a type mismatch. Correct that field using the assigned
  template, preserve its version and frozen identity, and re-put the corrected
  file inside the assigned run. The
  [delivery code review template](../../../crates/orbit-core/assets/auto_tasks/delivery-code-review.yaml)
  contains the examination instructions and examples; the task's supplied
  evidence template provides its frozen identity and versioned shape.
- **`review-report.json`:** attachment validates the before-PR review report
  contract and refuses a mismatch with the field named. Follow the complete
  report schema and validation instructions in the
  [review repair activity](../../../crates/orbit-core/assets/activities/agent_review_repair.yaml).
  For a counterfactual control, `mutation_target` lists repository-relative
  paths temporarily changed by the control; `sources` names the checks that
  rejected the mutation. Restore mutation targets byte for byte. When the
  review's own repair changed a target, hash its repaired state with
  `git hash-object <path>` **before** the control runs, record that target-to-blob
  mapping in `repaired_blob`, and restore those repaired bytes afterward. A
  repaired finding must list that file in `paths`; settlement refuses missing
  declarations or a final candidate whose bytes differ from the declared blob.

## 6. Local Task Store and Canonical Lookup

Local-first Orbit uses `~/.orbit/tasks/` as the canonical store for task artifacts. `index.sqlite` owns allocation and local operational metadata; `workspaces/<workspace-id>/` owns the actual bundles:

```text
~/.orbit/tasks/
  index.sqlite
  workspaces/
    orbit-a3f9c2/
      ORB-00000/
    my-app-b7e1d8/
      ORB-00023/
```

`index.sqlite` tracks:

- the machine-local allocation authority and its next available numeric suffix;
- workspace bindings, including `workspace_id`, slug, repo root, workspace path, `.orbit` path, and optional fingerprint metadata;
- task-to-workspace bindings for resolving local operations such as `orbit task show`;
- generated status, terminal-month, relation, and tag indexes for fast list/filter/relation surfaces;
- task-lock reservations or pointers to the existing `task_reservations` SQLite store, keyed by workspace binding and canonical task IDs while preserving file-overlap conflict checks.

`.orbit/config.yaml` stores the checkout binding:

```yaml
schema_version: 1
workspace_id: orbit-a3f9c2
```

`workspace_id` is assigned once in canonical `ws_<name>` form; legacy installations may use `<slug>-<6char>`. It survives repo renames and moves because Orbit reads it from `.orbit/config.yaml`, not from the directory name, remote URL, or path hash.

Task tools resolve the workspace binding through `.orbit/config.yaml` and `index.sqlite`, then read or mutate the canonical bundle directly. If `.orbit/config.yaml` is lost, Orbit reuses an existing checkout binding. Otherwise, a non-write-free open searches `index.sqlite` for candidates matching the local repo root, workspace path, or `.orbit` path: one match is reused, no match creates a binding, and multiple matches return an error asking for config restoration or explicit selection. The config is reconciled when writable. A write-free unbound read does not search or create a binding; it refuses with registration or explicit workspace/root selection guidance. No automatic prompt or remote-fingerprint matching is involved.

Task delete publishes a canonical-bundle tombstone, unregisters the binding from `index.sqlite`, and removes the tombstone. Generated index rows and relation edges involving the deleted task are removed with the binding. If deletion is interrupted after unregistering, reindex detects the tombstone and finishes cleanup.

## 7. Generated Local Indexes

The bundle remains canonical. The registry maintains generated projections from each task envelope:

- `task_bundle_index`: one row per registered task with workspace, status, priority, `job_run_id`, timestamps, terminal month, complexity (empty string for unset; SQL `NULL` only until the first rebuild after the column was added), and task type (SQL `NULL` only until the defect trend's first rebuild after registry v2 added it).
- `task_bundle_tags`: normalized tag rows with AND-style filtering semantics.
- `task_bundle_relations`: directed `(source_task_id, relation_type, target_id)` rows plus an inverse lookup index for task targets.

Task mutations rewrite the generated rows after the envelope write. The index row `updated_at` is a version stamp for the canonical envelope. Coordinated V2 list and filter paths (`task_candidates_bare`, `query_task_rows_bare`, and `query_task_row_pages_bare` via `validate_index_tolerating_stale()`, and their `observe_*` counterparts via `observe_index_tolerating_stale()`) can use an index with up to `MAX_TOLERATED_INDEX_EXCLUSIONS` (256) combined `unsettled + stale + in_flight` rows. They exclude those task IDs from SQL selection; lock-held in-flight mismatches reuse their cached decided envelope without waiting for the bundle writer, while unlocked stale mismatches are read from their bundles and merged in memory. Coordinated reads may best-effort repair the stale rows they read; observational reads never repair. More than 256 exclusions makes the index unusable immediately, without a writer wait. An incomplete snapshot (`IndexFreshness::Incomplete`) is re-probed, also without a writer wait. When either remains unusable, coordinated list and filter callers scan bundles and may attempt a gated, best-effort rebuild; observational callers scan bundles without publishing a repair.

That rebuild compares the workspace and validates its relations on a reader. It holds the registry's write lock only to write the rows that differ, at most 64 tasks per transaction, and leaves the lock free between two transactions for as long as the last one took, up to 100 ms, so waiting task writes get in. Each transaction checks again that its tasks are still registered and their rows have not changed since the scan. A rebuild that stops partway leaves the remaining rows stale, and the next freshness scan finds them [ORB-43637].

A listing that asks only for open tasks can check freshness for the open scope alone: it compares only the index rows whose status is not terminal with their envelopes, so its cost does not grow with finished tasks. The scheduler's state routines and blocked recovery read this way. It cannot see a finished task that was reopened without its index row being published; the next listing over all registrations finds and repairs that row [ORB-42507].

Strict freshness callers (`validate_index`, `validate_index_with_snapshot`, `task_candidate_keys_bare`, and `indexed_tasks`) do not tolerate a confirmed row mismatch. A coordinated strict check may wait up to 2 s for the writer of the mismatching task, then re-probes; a still-unusable index is returned to the caller. Incomplete snapshots and more than 256 exclusions do not enter that wait path. Strict freshness can accept the complete index while excluding unsettled task IDs from selection. Strict candidate-key readers can return `None` when the index is unusable, leaving fallback selection to their caller. Other callers that perform a bundle fallback may attempt a gated rebuild; a refused rebuild is not retried until a bundle or registration changes (or a retry interval passes) [ORB-22425]. Task search uses the optional workspace lexical index for BM25 over title, description, plan, execution summary, acceptance criteria, and external refs, and over comment bodies and artifact paths for tasks with recorded sidecar coverage. In the selected-index path, indexed substring matching supplements BM25 for tasks with recorded sidecar coverage, catching raw-text matches that BM25's token matching misses, including covered comment and artifact-path text. Tasks whose chunks predate recorded sidecar coverage, or that have no indexed chunks, still go through the bundle matcher. When no suitable lexical or status selection is available, search falls back to bundle matching across eligible tasks. Neither source opens artifact payloads. The bundle matcher judges the caller's status, tag, and path filters from the index-validated envelopes before reading anything, prunes each remaining task from its envelope, its four documents, its comments, and its manifest (never its event log), reads whole only the tasks that can match, and stops as soon as the candidate budget fills. A damaged event log that a search did not need therefore does not fail it; a damaged document still does.

That comparison also supplies the metadata candidate selection filters and orders by, so it runs against every registered envelope. To keep it from re-parsing unchanged files, each process holds the parsed envelopes in memory and re-proves one against its file's stamp — filesystem identity, length, and modification time — before reusing it; anything the stamp cannot vouch for is read and parsed again. A stamp is evidence that a file was not rewritten rather than proof that its bytes are unchanged, so it never stands alone: the `updated_at` comparison above still runs on every reused envelope, and explicit reindex re-reads and re-validates every bundle from disk.

## 8. Crash Consistency

Ordinary task updates persist artifacts before document and history changes [ORB-14345]. An
artifact store rejection therefore leaves the task's status, document and history
unchanged. Accepted artifacts are not rolled back if a later document or history
write fails; this ordering does not make the combined update transactional.

The v2 bundle is local and file-backed, so multi-file mutations are not fully transactional. The implementation keeps the envelope canonical and makes generated data rebuildable, but the following interrupted states are expected repair cases:

- A pending write may have published documents or appended history before `task.yaml`. Its read view reconstructs the committed document values and log prefixes before bundle validation; recovery can persist that rollback. An abandoned coordinated commit instead remains awaiting replay.
- A genuine settled mismatch between the last status event and `task.yaml` is corruption and fails the read.
- Artifact updates may write files before `manifest.yaml`; unreferenced files under `artifacts/files/` are ignored. The canonical full bundle read (`read_bundle`) used by get, bulk artifact retrieval, reindex, import, and publication restore treats unacknowledged absence, size or hash drift, and containment violations as corruption, but accepts an absent payload when its manifest entry carries an operator loss acknowledgment. Staged bundle copying (`copy_artifact_blobs`) used by import, publication restore, and bundle replacement skips that absent blob while preserving its manifest entry and provenance; it still verifies any present blob. Bulk artifact retrieval (`get_task_artifacts`) and explicit single-artifact reads report acknowledged loss when the requested bytes are absent. If bytes reappear, they must still pass the same containment, size, and digest checks. Local single-artifact reads instead parse the manifest and verify only the requested blob's containment, size, and SHA-256, so a healthy requested artifact stays readable when an unrelated payload on the same task is unreadable. Listing and search materialization parse the manifest but defer those payload-byte checks.
- Generated index writes may fail after the envelope changes. A coordinated strict freshness check can wait up to 2 s for a mismatching task's writer and re-probe; incomplete snapshots and more than 256 exclusions do not wait. Coordinated list and filter fallbacks scan bundles and may attempt a gated rebuild, while observational list fallbacks scan without repairing. Strict candidate-key readers can return `None` when the index is unusable and exclude unsettled task IDs from otherwise usable results.

Malformed registered bundles produce a typed `task_bundle_corrupt` diagnostic naming the affected task and canonical path. Direct reads and task creation do not scan unrelated bundles. List and search remain fail-loud for envelope, body, and event-log damage, including a settled event/envelope status mismatch; they do not hash artifact payloads on the lightweight materialization path. Diagnosis never deletes, moves, or repairs the malformed directory; operators can inspect or quarantine it explicitly. Legacy `review-threads/` sidecars were retired in [ORB-10332], so either their presence or absence is ignored non-destructively.

Task lock reservations in v2 mode require `.orbit/config.yaml` to provide the workspace binding. If that file disappears while a runtime is active, lock writes fail instead of silently creating legacy `NULL`-workspace reservations.

---

## 9. ID Allocation

### 9.1 Format

The target canonical ID format follows the grammar:

```text
<prefix>-<digits>
```

For example:

```text
ORB-00000
```

`<prefix>` is 2 to 5 uppercase ASCII letters excluding reserved artifact namespaces (`ADR`, `L`, and `F`). `ORB` is the canonical example and historical single-machine default prefix; it remains valid for migrated machines but is reserved for new machine identities. Under the shipped multi-host model, each new host configures its own distinct task prefix (e.g. `DANI`, `SHR`) in `[machine].task_prefix` in `~/.orbit/config.toml`, projected into the local allocator before any runtime opens.

The suffix is a non-empty sequence of ASCII decimal digits. Minted IDs are zero-padded to at least five digits (for example, `ORB-00000` through `ORB-99999` or `DANI-00001`). Five digits is a formatting minimum width: ID validation accepts shorter and wider suffixes without a numeric upper bound, while numeric parsing and allocation are bounded by `u32::MAX`. The string is the task identity inside one allocation authority. Consumers may parse the numeric suffix only for validation and ordering.

The local OSS authority is one `~/.orbit/tasks/index.sqlite` allocator shared across all local workspaces, minting under the host's configured prefix. Two hosts with distinct prefixes (such as `ORB-` and `DANI-`) cannot collide regardless of counter values, establishing disjoint per-host ID namespaces. Cross-registry references carry the owner's prefix; tasks and relations referencing foreign host prefixes remain valid and portable across registries.

### 9.2 Flat storage

Canonical task bundles live under `~/.orbit/tasks/workspaces/<workspace-id>/<task-id>/`. The initial design deliberately avoids numeric partition directories. Expected local and small-team task counts do not justify the extra path complexity; fanout can be added with a migration if a real corpus hits filesystem limits.

### 9.3 Allocation authority

Uniqueness requires an authority:

- Local OSS allocates from one machine-local registry under `~/.orbit/tasks/index.sqlite`, guarded by a process/file lock, under the host's configured task prefix.
- The host whose prefix a task carries is its sole mutating authority (owner authority). Tasks copied elsewhere remain read-only foreign mirrors.
- Synced workspaces allocate against the owning task registry before materializing a bundle.
- Hosted team mode allocates through the hosted API.

The implementation should not claim authority-scoped uniqueness by scanning filesystem directories. Allocation reserves an ID. Workspace binding, canonical materialization, sync upload, and hosted publication are separate APIs.

### 9.4 No legacy aliases

V2 task bundles do not carry `legacy_ids`, and lookup surfaces should not resolve old `T<YYYYMMDD>-<N>` values. During a one-time cutover, Orbit may print a local report that maps old IDs to new IDs, but that report is an operator aid rather than part of the task schema. New commits and docs should cite task IDs under the configured prefix (using `ORB-00000` as the standard example).

---

## 10. API Contract

The public task API should expose the v2 bundle model directly:

- envelope metadata from `task.yaml`;
- Markdown documents by document name (`description`, `acceptance`, `plan`, `execution-summary`);
- append-only streams for events and comments;
- artifact manifest entries.

CLI and tool selectors may keep friendly names such as `description`, `plan`, and `execution-summary`, but they should be implemented as first-class document reads and writes. New internal code should operate on a bundle abstraction with explicit envelope, document, log, and artifact fields.

The public `Task` DTO should not embed legacy relation fields (`parent_id`, `dependencies`, `source_task_id`), local workspace bindings (`workspace_path`, `repo_root`), append-heavy streams (`comments`, `history`), or internal execution-routing fields (`agent`, `model`). It carries typed `relations`, `job_run_id`, envelope metadata, and durable attribution fields. Consumers that need comments, history, or workspace binding metadata should call the dedicated bundle/registry APIs.

`orbit.task.locks.*` remains a local operational surface, not a task artifact. Lock reservations live in SQLite keyed by workspace binding and canonical task IDs (e.g. `ORB-*`, `DANI-*`), and expire by TTL.

---

## 11. Search and Indexing

Task search is lexical-only. The optional workspace lexical index stores task chunks for each non-empty `title`, `description`, `plan`, `execution_summary`, `acceptance`, and `external_refs` field, plus `comments` and `artifact_paths` in chunks written with sidecar text. FTS5/BM25 ranks those chunks. Substring matching uses the trigram index (`corpus_substring_fts`) only for ASCII queries of at least three characters when that table exists; short and non-ASCII queries scan the chunks in Rust. ASCII queries of at least three characters also scan chunks when the table is missing, as can happen when a read-only legacy index opens without migration. For a task with current sidecar coverage, an index substring match supplements BM25 without running the bundle matcher; older sidecar coverage that does not meet the current coverage version is handled by the bundle matcher. Matching an indexed task still hydrates its result through lightweight task listing, whose cache miss reads bundle documents; this local listing path does not open artifact payloads. Thus comment bodies, `external_refs`, and artifact manifest paths are searchable from the index for tasks with current sidecar coverage. The bundle matcher handles tasks whose chunks lack current sidecar coverage (including older chunks or no indexed chunks), and every eligible task when no lexical task index or status selection is available. Neither search path opens artifact payloads. `orbit_core::app::search::search_reindex` rebuilds task chunks from the task collection, recording sidecar coverage where each task's row can be read. The MCP search tool rejects the retired semantic and embedding-model parameters.

Relations need their own generated index. The bundle stores directed relation entries; local indexes materialize `(source_task_id, relation_type, target_task_id)` and optional inverse views for efficient lineage queries. The current relation type set is `blocked_by`, `child_of`, `spawned_from`, `regression_from`, `supersedes`, `related_to`, `covered_by`, `produces`, and `resolves`. `covered_by` can point to a task or GitHub PR reference; `produces` and `resolves` can point to task, friction, or ADR IDs. The remaining relation types target tasks. Types are source-implied: a task that depends on another stores `blocked_by -> dependency`, and a subtask stores `child_of -> parent`. Writers validate relation types, reject self-edges and duplicates, and reject cycles for hierarchy and blocking relation families.

Status and retention views are generated indexes. CLI/list surfaces can group terminal tasks by month using status-transition events. Compaction is out of scope for the reset, but the index must preserve the old ergonomic affordance of listing active tasks and closed tasks separately.

---

## 12. Cutover Path

The reset should be a one-time cutover rather than a long-lived compatibility layer:

1. Create or reuse a `workspace_id` in `.orbit/config.yaml`.
2. Allocate or derive a canonical task ID (for example, `ORB-00000`) for every existing task.
3. Record the authority allocation and workspace binding in `~/.orbit/tasks/index.sqlite`.
4. Materialize each task into `~/.orbit/tasks/workspaces/<workspace-id>/<canonical-id>/`.
5. Register and index the canonical bundle for authoritative task and artifact lookup.
6. Move `description` from `task.yaml` to `description.md`.
7. Render `acceptance_criteria` into `acceptance.md`.
8. Keep existing `plan.md` and `execution-summary.md`.
9. Move `history` into `events.jsonl`.
10. Move `comments` into `comments.jsonl`.
11. Leave any legacy review-thread sidecars outside the active v2 model.
12. Rewrite `task.yaml` as the v2 envelope without old IDs or embedded prose.
13. Rewrite task-lock reservations from old IDs to canonical IDs or release stale reservations with an audit event.
14. Rebuild task tag, lexical-search, status, terminal-month, and relation indexes from disk.

The cutover command may emit a human-readable mapping from old IDs to new IDs, but Orbit should not persist that mapping as a lookup surface.

---

## 13. Concerns & Honest Limitations

Task IDs (such as `ORB-00000`) look universal but are unique inside an allocation authority. In the multi-host model, disjoint configured prefixes (such as `ORB-` and `DANI-`) prevent cross-host ID collisions, and the host that minted a task is its sole writer.

Markdown acceptance criteria are friendlier to authors but weaker than typed checks. Automation gates that require structured checks should add a future `checks.yaml` instead of keeping the old YAML array alive.

Status-neutral directories simplify sync but make filesystem browsing less convenient. CLI and dashboard indexes provide active/status and terminal-month grouping because lifecycle state belongs in the record.

Append-only logs improve merge behavior but add more files per task. Small tasks become slightly noisier on disk. The benefit is that high-traffic tasks stop rewriting one large YAML file for every comment or event.

Binary artifacts increase storage flexibility and require stronger validation. Checksums, media type inference, size limits, and redaction rules become part of the artifact contract instead of being avoided by UTF-8-only writes.

`.orbit/config.yaml` is load-bearing for binding a checkout to its canonical task store. If it is lost, Orbit can reuse a binding or search local checkout paths as described above; ambiguous matches require explicit resolution.

---

## Task References

- [ORB-10332] — Retire review-thread task surfaces and leave their legacy sidecars inert.
- [ORB-10466] — Publish new bundles atomically and isolate unrelated reads from malformed bundles.
- [ORB-11349] — Coordinate full-bundle readers with concurrent lifecycle writers through the per-task lock.
- [ORB-11364] — Expose the worker/operator image-path portability problem that artifact retrieval addresses.
- [ORB-11365] — Added the bounded artifact read surface, image presentation classification, and the dashboard image preview.
- [ORB-14345] — Persist artifacts before task documents and history so an artifact refusal leaves metadata unchanged.
- [ORB-22425] — Bound tracked landing action lock wait tails by waiting on an in-flight bundle writer before index repair.
- [ORB-24604] — Unified verified manifest blob reads and their locking and corruption handling.
- [ORB-25761] — Retired the load refusal for a leftover `[task] artifact_store` key.
- [ORB-42507] — Check index freshness for the open tasks alone when a listing asks only for them.
- [ORB-43637] — Bound how long an automatic index rebuild holds the task index's write lock.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

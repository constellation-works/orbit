---
type: design
summary: "Spec: Redaction and Retention Boundaries"
last_validated: 2026-10-29
created_date: 2026-04-25
---

# Spec: Redaction and Retention Boundaries

Audit storage must preserve enough detail to reconstruct agent behavior while redacting known secret shapes before durable persistence.

## Why This Exists

Auditability and secrecy pull in opposite directions. Orbit needs faithful records, but it must not make provider keys, bearer tokens, or sensitive environment values durable by accident.

## Redaction Invariants

- BlobStore redacts bytes before computing the stored hash.
- CLI output captures above the capture limit (1 MiB by default) redact the
  diagnostic prefix with the surrounding captured bytes before cutting it to
  half the limit. Only complete redacted prefix lines are retained, so a
  long token cannot leave a fragment at that cut. The newest complete-line
  tail remains raw for provider protocol parsing and is redacted by BlobStore
  before storage. Captures at or below the limit retain their original bytes.
- Command audit error messages are scrubbed for sensitive live environment values before insertion.
- Completed provider result strings, including nested objects and arrays, are
  scrubbed for sensitive live environment values and known secret patterns before
  they become downstream step input or persisted pipeline state. JSON keys and
  non-string values retain their types.
- Lease audit payload string values, including nested selectors and intake errors, are scrubbed with the shared redactor before persistence; lease target IDs and returned intake errors are scrubbed too. Non-secret principal, public token ID, client address, operation and outcome remain available for attribution. Minted token secrets remain available only in the one-time mint response.
- HTTP-shaped payload redaction covers authorization headers, x-api-key headers, JSON API-key fields, and bearer tokens.
- Shared pattern redaction covers high-confidence provider token shapes embedded in prose; exact whole-token artifact fields are rejected instead of persisted.
- Shared pattern redaction covers structural OpenSSH fingerprints, public-key comments, and connection hosts without applying a general hostname or high-entropy-string heuristic.
- CLI argv redaction uses HTTP defaults plus bare `sk-...` token scrubbing when argv-shaped data is being persisted.
- Orbit artifact write tools use the action-keyed field policy in [artifact-redaction.md](./artifact-redaction.md) before YAML/markdown/JSON persistence.
- Default tracing output redacts string field values, `Debug`-formatted field values, and unstructured `message` fields before writing stderr or either global JSONL feed.
- Sensitive environment values are matched as live text and, when different, as the JSON-string body and the Rust `Debug` body of that text. A multi-line private key or a value containing quotes or backslashes therefore does not survive serialization into an audit blob or a tracing `?` field.
- Readers should not need to apply the standard redactor again for normal stored blobs.

## Retention Boundaries

Command audit rows:

- Live in the configured SQLite audit database.
- Are queryable, exportable, and prunable through `orbit audit`.
- Are also pruned past `retention.audit_days` by `orbit gc audit --apply`, host-wide, in the same batches as the run audit.
- Prunes keep rows whose call still has an open `prepared` step (for an effect, until the owner's finding is on the row) and the one row that a standing plugin load refusal began with; once a refusal has ended, its audit row goes under the usual retention and the refusal record goes once its end time is before the cutoff.
- Should remain compact and should not embed transcript bodies.
- Store schema v109 drops unused indexes on task IDs, trace IDs, actors, self-reported actors, and plugin names. SQLite can reuse the freed pages for later writes.
- Past the audit cutoff, Health > Events, Incidents, Denials, `orbit audit` and the
  diagnostics friction view lose raw history by design, with no rollups. Lock contention
  instead reads `task_lock_denials`: durable workspace-scoped requester identities,
  conflicting paths and timestamps. A transactional migration backfills existing
  denials once; subsequent inserts capture the same facts independently of audit GC.
  Unscoped legacy rows are not attributed to a workspace.

Activity/job traces and historical loop rows:

- V2 envelope events are persisted through the SQLite-backed v2 audit store; historical `source: loop_event` rows remain opaque payloads in the same table and share its retention policy.
- Payload blobs live under `.orbit/state/audit/` for workspace-local run reconstruction.
- New payload blobs use gzip compression. The filename is the SHA-256 of the redacted, uncompressed content. Existing plain-text blobs stay readable at the same references and age out through normal retention. Workspace layout v11 requires a reader that understands both formats.
- Are bounded by `orbit gc audit`: it plans by default and, with `--apply`, deletes this workspace's v2 audit rows, and rows whose workspace id is no longer registered, older than `retention.audit_days` (default 60) in batches of 1,000 rows, each its own write transaction, then sweeps the blobs under `.orbit/state/audit/blobs/` that no remaining run audit row, run step or pipeline state names. Another registered workspace keeps its own window. The opt-in `store-gc` routine runs it daily. `VACUUM` stays an operator action; each report shows the freed pages.
- A blob is protected from the sweep while it is being published. The writer records `.orbit/state/audit/pending/<hash>` before it writes or reuses a blob and retires the marker after the row naming it commits; writing content that is already stored refreshes the blob's mtime. The sweep moves a candidate to `.orbit/state/audit/sweep/`, then rechecks the marker and the mtime (24-hour grace) and moves it back if either is fresh. A marker older than the audit cutoff belongs to a write that never published and is reclaimed with its blob.

Run pipeline state:

- Success and cancelled runs store their pipeline payload compressed; readers restore it before display, delivery observation and blob-reference collection. Older binaries are fenced from stores using this representation.

- Lives in `job_run_states`, beside the `job_runs` row.
- Is dropped by `orbit gc runs --apply` for success, failed, timeout, cancelled and interrupted runs older than `retention.runs_days`, which also stamps `job_runs.archived_at`. Run rows, steps and summaries stay; held and non-terminal runs are never selected.
- `retention.runs_days` and the command's `--older-than-days` override require at least
  30 days. Reliability > Pipeline echo dedupe and forecast-accuracy per-drain limiter
  shares still need `job_run_states` throughout their 30-day windows.
- Commit decision and committed flag are projected onto `job_runs` on each checkpoint
  write, in the same SQLite transaction, and backfilled once from existing state during
  upgrade. The implement_one succeeded-candidate duration filter reads that retained
  outcome and the retained successful step, so archival loses raw checkpoints without
  changing duration analytics. State already pruned before upgrade cannot be backfilled.


Per-minute resource history:

- Lives in the host-wide `run_resource_minutes` (per run, with task id, work class and complexity; no payloads) and `host_resource_minutes` tables.
- Is pruned by the same `orbit gc runs --apply` pass when older than 30 days, independent of `retention.runs_days`, except the newest 200 deliveries per workspace, work class and complexity, which stay at any age.

Admission forecasts:

- Live in the host-wide `admission_forecasts` table (drain workspace and run, forecast time and mode, host size, forecast values, and the task ids the pass admitted and gap fit judged, or the pull request sent/no-headroom decisions; no payloads).
- Are pruned with the per-minute resource history by `orbit gc runs --apply` when older than 30 days, except the newest 10,000 forecasts and the host minutes from the oldest kept forecast onward, which stay at any age.

Admission reservations:

- Live in the host-wide `admission_reservations` table (workspace, task id, work class, complexity and time; no payloads).
- Are deleted by the next admission once older than five minutes.

Applied task commit journal:

- A fixed 14-day window ([ORB-22808]) removes older applied rows only, preserving each
  task's newest applied row plus all prepared, committed and aborted rows. Published
  task history and recovery inputs stay; older raw transition diagnostics are lost.
- The fixed 1 GiB store-size warning deletes nothing.
- Cost, task-store Codebase rankings and friction stats keep working
  across audit, run and journal pruning. Auto-concurrency profiles and forecast accuracy
  keep working on the rows the count exceptions keep at any age; raw samples outside
  those counts are lost.

Invocation metrics:

- Live in SQLite as usage records.
- May be recomputed or summarized into scoreboards.
- Are not a transcript retention mechanism.

Global process tracing:

- Uses `~/.orbit/state/logs/orbit.jsonl` for operational events (redacted, including span attributes, and bounded to 2 KiB per line with `"truncated": true` when cut) and separately budgeted `orbit-agent.jsonl` beside it for `orbit run logs --follow`. Operational readers (`orbit log`, `/api/log`, `/api/log/stream`, the Log tab and status bar) read `orbit.jsonl` only; both feeds share the same redactor and 7-day archive age limit.
- Is append-only within the active file; oversized files are renamed to dated archives and old archives are pruned from long-lived processes and when the active file exceeds its size budget.
- Is an operational log stream, not the canonical workflow envelope.
- Carries policy-denial path/resource strings, so default tracing redaction is part of its durability boundary.

## Failure Modes

- If a redactor misses an unknown secret shape, the audit layer may persist that value. Reviewers should treat new provider payload shapes as redaction-sensitive changes.
- If redaction changes payload bytes, the stored hash identifies the redacted payload, not the raw provider payload.
- If v2 audit-store writes fail, the run continues with a degraded audit trail: the writer counts and logs each failed envelope and keeps no in-memory copy. A failed event is absent from sink-backed snapshots and cannot be reconstructed from memory, so its durable evidence is missing.
- `orbit audit prune` deletes command audit rows only; run audit rows and blobs are pruned by `orbit gc audit`.
- A blob whose write crashed before its row committed keeps its pending marker and survives until the marker is older than `retention.audit_days`.
- A blob named by pipeline state survives its audit row until `orbit gc runs` drops that state. A blob named by a step response or error is kept for as long as the step row exists, since run retention keeps steps.

## Migration Path

Redaction changes are forward-only. Orbit does not automatically sweep existing authored records, because masking without an author review can destroy their meaning. Git history rewriting is outside the artifact-write boundary and requires a separate, explicit operator incident-response decision. [ORB-10591]

Future retention work should add:

- JSONL and invocation-metric figures in the `orbit doctor` `store-retention` row, which already reports reclaimable audit, run-state and blob bytes
- optional hash manifests for file-backed audit bundles
- audit records for export and prune operations
- a documented legacy handling policy for pre-`.orbit/state/audit/` run traces

## Agent Signature

Last revised by codex / gpt-5.5 for [T20260427-0023].

## Task References

- **[ORB-10591]** — Document the artifact-write redaction boundary, add structural SSH identifier coverage, and return field-level redaction details.
- [ORB-22808] — Hardcoded unset tuning keys as named constants, fixing the applied task-commit journal window at 14 days.
- [T20260427-0023] — project policy denials and friction task submissions into the global tracing feed.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

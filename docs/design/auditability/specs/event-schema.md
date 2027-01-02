---
type: design
summary: "Spec: Audit Event Schema"
last_validated: 2026-11-03
created_date: 2026-04-25
---

# Spec: Audit Event Schema

Audit events in Orbit are split by operational level, but every channel must preserve enough stable identity, timing, status, and join keys for incident reconstruction.

## Why This Exists

Orbit has more than one audit storage mechanism. This spec prevents "audit event" from becoming an ambiguous term and defines the minimum contract each channel must keep.

## Channel Contracts

### Command Audit Event

Command audit events are SQLite rows represented by `AuditEvent`.

Required invariants:

- `execution_id` is non-empty and unique within the command audit table.
- Producer-generated `execution_id` values use the shared prefix + timestamp + process id + per-process sequence helper; new producers must not roll timestamp-only ids.
- `timestamp`, `command`, `role`, `status`, `exit_code`, `duration_ms`, `working_directory`, and `pid` are always present.
- `status` is one of `success`, `failure`, or `denied`.
- A denied command uses `status: denied` and a non-zero exit code.
- CLI command rows are finalized after dispatch and output rendering, including
  stream execution. Their duration includes that work; a rendering or stream
  error records failure with exit code 1. Successfully rendered payloads retain
  their declared exit code and audit message. Closing stdout is a successful
  rendering outcome.
- A following CLI stream has no completed command row while it is running.
  Tool-owned audit rows retain their runtime dispatch scope; the CLI guard
  suppresses its own row when tool dispatch already recorded one.
- Error messages are redacted before insertion.
- Command rows do not embed full provider request/response bodies.
- Legacy `host`, `session_id`, and `job_run_id` retain their meanings: executing-process hostname, legacy session correlation, and canonical run correlation respectively.
- MCP rows may add `workspace_id`, caller/process machine and display-host IDs, transport, the complete effective capability set, `origin_session_id`, per-call `trace_id`, best-effort `caller_ip`, the untrusted `self_reported_actor`, and, on federated routed calls only, the compatibility `mcp_call_id`. V1 MCP sessions carry no execution leases, so `lease_id` stays null on their rows.
- Host-authorized application calls add an optional `application` object containing the non-secret consent record, the active scope index and callback flag. Consent v2 also records `scope_name`, `match` (`exact` or `constrained`; a missing `match` means exact, including every row written before v2), `bindings` (identity and digest values only), `text_digests` (sha256 and length, never the text), `predicate` (the task state admission read) and, on a callback row, `entry_execution_id` (the entry row's `execution_id`). `orbit audit show` of an entry lists the callback rows whose `entry_execution_id` matches, the newest 100 at most; past that it marks the list incomplete. A constrained refusal adds `refused` (`scope_name`, `field`, `constraint`) and no values from the call. A constrained, named or rate-limited consent expires no later than 30 days after consent. An optional per-scope `rate_limit` is off unless the operator sets one. The credential secret is not included.
- Rows written while a dashboard request runs carry that request's `trace_id` (`tr_` and 24 lowercase hexadecimal digits), on the forwarding host and on the host that did the work, including the rows of calls an approved act ran.
- A row keeps a name that the dashboard page sent only once Orbit has matched it: an answer that the request offers, the ID of a decision it found, a registered doctor check or attention kind, and a tool that the looked-up step, item, check or plugin calls. An answer that does not match is left out; any other such name is recorded as `unknown`. This covers decision answers, next-step runs from a task, from **For you** and from **Doctor**, and plugin page actions.
- An ID in the address of those requests (a task, a **For you** item, a plugin and its page) is checked for its form, not for its existence: ASCII letters, digits, `-` and `_`. A denied task request whose address has another form records `unknown` as its target.
- The press's own row of those requests, and of a dashboard comment, holds no error message: it records the stable refusal code, the operation and one fixed sentence, such as `invalid_input: task.next_step_run was refused: invalid input`, while the person who pressed reads the full message in the answer.
- The row of a dashboard comment or decision answer has the role `human`. An `author` that the request names is kept on the comment or the decision, not in the row.
- These presses keep two kinds of sent text on purpose: an address ID that passes the form check above, and the operator's own record text, such as the reason of a notice closed from **For you**, which stays in the notice's row. The rows of the tools that a press runs follow the rules for tool rows.
- The accepting MCP server currently mints a `trace_id` per `tools/call` and carries it through the call's audit rows for correlation. Use the tool row's `execution_id` to identify the call. A linked authorization row carries that same ID as `dispatch_execution_id` in its arguments. A federated routed call may also carry the compatibility `mcp_call_id`.
- MCP capability authorization and filters use set membership. There is no authorizing member, ordinal, ceiling, or max-capability field.
- External MCP JSON may populate only the legacy workspace address selector. Trusted audit identity and correlation come from the adapter/runtime and authenticated managed envelope; standalone MCP role is `unverified`.
- A trusted managed-run ID fills an empty `job_run_id` or must match it. Managed-run correlation adds no lease column for v1 MCP sessions, which carry no execution leases.
- MCP `initialize` may supply `self_reported_actor`: an unverified client claim kept in its own column. It never changes `role`, the canonical `actor_*` projection, or any authorization decision.

Failure modes:

- If the command exits through an early return, the RAII guard still writes one row.
- The CLI explicitly drops the finalized guard before a process exit, which
  would otherwise bypass destructors. Closed stdout during rendering unwinds
  to the rendering boundary so the success row can be persisted first.
- If audit insertion fails during `Drop`, the CLI prints a warning and does not mask the command result.
- If a successful tool call's runtime audit insertion is lock-busy, it is retried once. If the insertion still fails, a read-only call returns its result unchanged with a warning, and a mutating call returns success with `audit_warning` (`code: audit_row_unpersisted`, naming the committed `tool` and `id`), because the mutation is already committed. A failed tool call keeps its own error. The non-fatal `Drop` rule applies only to guard-side RAII persistence.
- A mutating tool call the recording process runs reserves its record in `audit_reservations` (execution id, creation time, tool, entry point, role, workspace, task, run and activity ids, pid and start identity, brokered peer pid, host, and the destination workspace of a resident's write to another covered workspace; no input, output or free text) before it runs. A reservation that cannot be written after one lock-busy retry refuses the call before the tool runs. The row insert and the reservation delete share one transaction; a failed completion leaves the reservation.
- No row is ever written for a leftover reservation. `orbit gc audit --confirm` deletes one whose own call already has a row (same `execution_id`, tool, entry point, pid and host), and otherwise, once its process has ended on this host, sets its nullable `unresolved_at` once and keeps it. Retention never deletes a reservation.
- A run's caller's reports are not audit events. The host keeps them in `caller_reports` (v118; agent-call-broker §4.3): the same observed fields as an audit row (command, subcommand, tool, target, status, exit code, duration, working directory, arguments and error, bounded and redacted again), the host's identity fields (execution id, time, role, pid, host, the caller's peer pid, workspace, task, run, activity), and `report_scope` with `report_key`, unique together: the run's id and the caller's key for the invocation. Audit retention prunes them by `timestamp`, as it does audit events.
- If runtime initialization fails before the guard exists, no command audit row is written.

### V2 Activity/Job Audit Event

Activity/job audit events are represented by `V2AuditEvent` and persisted by the v2 audit store.

Required invariants:

- `schemaVersion`, `event_type`, `event_id`, `ts`, `run_id`, and `agent_identity` are always present.
- `event_id` is unique within a `run_id`.
- Child events set `parent_event_id` when emitted under a parent context.
- `workspace_path` remains optional; CLI/library callers with a real workspace should attach it, while smoke and stub hosts may omit it.
- Body variants use the `body_kind` discriminator.
- `cli.invocation.started` includes optional `cwd` when Activity/Job resolved a subprocess working directory.
- A run starts with a run-start event and finishes with a run-finished event whenever execution reaches the dispatch wrapper.

Failure modes:

- If v2 audit-store persistence fails, the writer counts and logs the failure and the run continues. No in-memory copy of the event is kept, so sink-backed snapshots omit it and the durable trail is incomplete for that event.
- If a worker thread emits events, it must install the parent stack snapshot before emission.
- If an activity/job run fails before writer construction, no v2 audit event is expected.

### Historical Loop Audit Rows

The retired HTTP agent loop wrote `source: loop_event` rows to `v2_audit_events`.
Their payloads remain opaque JSON and are neither rewritten nor emitted by current
runtime code. Generic audit-row handling and retention still apply.

### Audit Blobs

`AuditSink::write_blob` stores payload bytes separately from envelope events.
Blob bytes are redacted before hashing and writing.

Failure modes:

- If a blob write fails, the sink returns an `error:<message>` sentinel. `V2AuditWriter` counts and logs the audit failure and returns no blob reference, so the sentinel never reaches an envelope as a reference.
- `NullSink` intentionally drops blobs and returns an empty reference. Production activity/job callers should use a durable sink.

### Invocation Trace

Invocation traces are metric records, not transcript records.

Required invariants:

- Records identify `job_run_id`, `activity_id`, agent, optional model, task ids, duration, token usage, and tool-call summaries.
- Invocation traces must not be treated as proof that transcript-level audit exists.
- A missing invocation trace is a metrics gap; a missing audit event is an audit gap.

## Migration Rules

- New audit event body variants must be added to the relevant enum and documented here or in a linked feature spec.
- Existing body variants are append-only unless an ADR records a breaking migration.
- If a channel moves storage roots, readers should either support the previous root explicitly or document that historical files are manual-only.

## Agent Signature

Last revised by codex / gpt-5.5 for [T20260508-8].

## Task References

- **[T20260508-8]** — Record backend: cli subprocess cwd in v2 audit and live tracing.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

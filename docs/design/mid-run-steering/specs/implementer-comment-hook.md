---
type: design
status: Draft
summary: "Include pending human and operator guidance in the implementing agent's next Orbit tool result."
last_validated: 2026-12-20
created_date: 2026-12-03
---

# Task comments in Orbit tool results

## Why this exists

During ORB-31416 a human asked the implementing agent to wrap up. The
comment was durable on the task, but the implementation step could run for
hours before Orbit built another prompt. An Orbit tool call already has a
return path to the agent. Use that response to carry pending guidance. This
works across agent providers and costs no extra Orbit process per call.

## Operator control and timing

Register the `pending_task_comments` built-in under the proposed
[Orbit hooks configuration](../../_archived/orbit-hook/2_design.md#1-configure-a-hook).
(Status note, 2026-12-20: `orbit-hook` was archived 2026-12-19 as not planned;
follow-up tasks [ORB-31611]–[ORB-31614] remain `backlog`, blocked by
[ORB-28173], `someday`, after [ORB-31620] completed.)
The registry and its rule must be enabled alongside the existing
`workflow.mid_run_steering.enabled` policy. The rule's own switch is the
comment-delivery toggle. Disabling the response path leaves pending comments
available to ordinary checkpoint steering. Re-enabling resumes from the authoritative watermark.

Deliver on the next registered Orbit tool result returned to the bound
implementer after the comment commits, even when the tool is unrelated to
task comments. Take the pending snapshot when finalizing the response so
comments written during a long call can be included. An append racing after
that snapshot rides on the next response. If the agent only runs shell
commands or other services, the comment waits for an Orbit call or the
existing prompt checkpoint. No provider hook, helper invocation, background
poller or extra agent tool call is needed.

## Binding and response format

Use the managed execution binding to identify the owner, workspace, task,
run, step, attempt and any active follower claim. The tool's input task ID
may refer to another task and must never select the comment stream. Fence
stopped runs, superseded attempts and stale claims. Read only eligible
human/operator comments from the owner using trusted author provenance;
agent and system bookkeeping cannot become steering by imitating an author
label. Comment text has the same authority as task text. It cannot grant
permissions, change lifecycle or execute a command.

Append an attributed, bounded text block after the original MCP result
content. Keep the tool's structuredContent, original text/image blocks,
field projections and error status intact. A normal authorized tool error
can carry guidance when its result is visible to the same bound agent.
Transport/authentication failures that cannot establish the binding return
their ordinary error. Federated calls attach guidance once at the
agent-facing return boundary. The remote target cannot contribute comments
from the workspace being queried.

For a managed `orbit tool run` invocation, use the existing invocation and
a result channel the agent actually receives. Preserve raw JSON, bare-field
stdout and exit codes. For example, a managed caller that captures both
streams can include attributed guidance from stderr alongside stdout.
Unbound scripts get the ordinary CLI contract. A client that discards extra
content or offers only machine-readable stdout must leave guidance pending
until a compatible call or checkpoint. Implementations must verify the
agent-facing transport before enabling receipt advancement for that path.

## Cost, receipts and failure

Read comments through the authoritative task store API. The current
[task bundle design](../../task-artifacts/2_design.md) stores comments in
`comments.jsonl`. ORB-28173 proposes moving comments and events to SQLite.
Preserve append order and existing delivery watermarks across that cutover.
The handler must never open a sidecar or SQLite database directly.

Maintain a cheap pending high-water mark on eligible append. Reuse owner
steering marks and existing recovery/claim fences. The disabled path exits
before any steering lookup; the enabled idle path needs at most a bounded
generation check. Across processes or hosts use an authoritative generation
or invalidation-aware cache. Recover missed signals after reconnect. Avoid
a full comment-log scan, full task load or process launch on idle calls.

Serialize selection against simultaneous results and prompt checkpoints for
the same attempt. Render pending marks in append order with the existing
size and truncation rules. Advance the watermark only for marks carried in
full on a successfully emitted agent-facing response; record the delivery
path, run, step and marks. A receipt proves emission to the agent channel.
It makes no claim about model compliance. If the response write or receipt
is uncertain, keep the marks replayable. Duplicate guidance after a crash
is preferable to silently skipping a comment. Never retry the underlying
tool operation to recover a steering receipt, especially for writes.

A slow or unavailable steering owner must not lose or replace a completed
tool result. Bound the side lookup, leave guidance pending and let the
existing checkpoint and promotion gate handle outstanding marks. Keep
comment bodies out of telemetry.

## Acceptance

- Append a human comment during an unrelated Orbit call and an operator
  comment before the next one. Inspect the actual MCP result delivered to
  the agent, verify order and attribution, then verify a later successful
  call omits acknowledged marks. Repeat on the supported managed CLI path.
- Cover scalar, projected JSON, text, image and error results. Compare the
  original payload and exit/error semantics with the feature disabled.
  Validate that federation delivers once and that a call naming task B
  carries only the guidance authorized for the implementer bound to task A.
- Race two responses, append at the snapshot boundary, truncate a block,
  disconnect a follower, fail a flush and fail a receipt write after emission.
  Verify replay, terminal fences, fallback and the existing promotion gate.
- Toggle the setting both ways during a run. Measure idle calls with a small
  deterministic fixture and assert zero spawned helpers, zero full-log scans
  on the idle path and zero steering reads when disabled.

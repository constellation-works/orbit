---
type: design
status: Draft
summary: "Deliver new human and operator task comments at the next model-context hook of a running implementation step."
last_validated: 2026-12-03
---

# Task comments inside a running implementation step

## Why this exists

A human told Neon on ORB-31416 to wrap up a readiness optimization while its
implementation step was still running. Orbit had the comment on the task. Its
existing steering mechanism can deliver guidance when building another step
prompt, and asks the agent to reread at expensive checkpoints. Neither gives
the operator a receipt that the comment entered the current provider session.
The proposed hook shortens that gap to the next supported model turn.

## What the implementer sees

After an eligible comment is committed, the next hook that can supply model
context in the bound implementation session carries the author, time, task ID
and comment text. For example, after a long build returns, the agent receives
the guidance alongside the tool result and can change its next action before
starting another benchmark. A running shell command can finish normally.
Actual cancellation continues through the existing run-cancel operation.

Use the workspace's resolved mid-run steering setting and the existing owner
comment log. Include comments attributed by the owner to a human or an
authorized operator, including an operator acting through a service whose
write records that role. Evaluate authenticated write provenance at append
time. A display name, message prefix or tool-supplied author string cannot
establish operator authority. Ordinary worker, pilot and system bookkeeping
stay outside the feed. For historical rows use the existing prompt-steering
rules; a row of uncertain provenance cannot gain live delivery privileges.
Guidance has the same standing as task text. Permissions, acceptance criteria,
placement, locks, cancellation and deadlines change through their existing
governed operations.

## Hook and owner contract

1. At dispatch, bind the provider session to the owner, workspace, task, run,
   step, implementation attempt and any live follower claim. Install the hook
   through the managed runner. Its narrow capability reads pending guidance
   and acknowledges delivery only for that binding. Workspace files and
   comment text cannot select a different destination or execute hook code.
2. A committed eligible append signals that task's active binding. Coalesce
   notifications into a pending bit or high-water mark. A tool-return or
   before-next-turn hook checks this cheap signal. Startup, reconnect and
   handoff reconcile from the owner log to recover missed signals. An idle
   hook performs no full task scan, subprocess launch or per-token polling.
3. Recheck task state, attempt and claim, then read outstanding marks in
   append order from the existing steering watermark. Render the bounded
   steering block as attributed, quoted content. Use the existing truncation
   and outstanding-mark rules so two simultaneous comments, or a long comment,
   cannot hide an earlier undelivered one. A terminal task or superseded
   attempt stops receiving new blocks.
4. The provider adapter supplies the block through a documented context hook.
   Before enabling a lane, demonstrate with its pinned headless executor that
   the next model input actually includes the hook result. A notification in a
   tool log or text written to a subprocess pipe is insufficient evidence.
   For a lane without a verifiable insertion point, the existing prompt
   checkpoint and promotion gate deliver the outstanding guidance.
5. Record delivery only after host-observable confirmation of context
   insertion. Extend the existing steering receipt with its delivery path
   and attempt. Merge confirmed comment marks idempotently on the owner under
   the existing claim fences. Serialize delivery with a simultaneous prompt
   checkpoint for the same attempt. If insertion succeeds but receipt storage
   fails, allow replay with the same marks. The agent may see a duplicate;
   the gate must never certify a comment that was lost.

## Failure and operator visibility

While the provider is waiting on a long command or cannot accept context,
keep the comment pending. Surface the last confirmed delivery by task, run and
step, plus the pending reason when available (waiting for next hook, checkpoint
fallback, or owner unavailable). A confirmed receipt means the text entered
model context. Review determines whether the implementation followed it.
Do not copy comment bodies into telemetry. A hook failure leaves the current
command alone and the existing promotion check authoritative. A disconnected
follower cannot acknowledge against a replica.

## Acceptance before enabling a provider

- Start an implementation step, append a human comment while its first tool
  is blocked, release that tool and inspect the next model input. Repeat for
  an authenticated operator. Verify order, attribution and one owner receipt
  per delivered mark without restarting the step.
- Exercise a second task on the same worker, an old claim and a forged author
  label. None receives or advances the first task's guidance. Repeat with
  steering disabled and verify no live-hook work occurs.
- Exercise coalesced appends, equal timestamps, oversize comments, a lost
  notification, a failed receipt write, and a simultaneous stop or resume.
  Verify safe replay, bounded context and the existing promotion-gate result.
- Run a provider integration check per enabled lane and a fallback replay for
  an unsupported lane. Measure the idle hook cost and append-to-next-input
  latency on a small deterministic fixture.

---
type: design
summary: "Spec: the resident.checkpoint, resident.request and resident.answer comment shapes, the stale-cycle rule, the synthesized incomplete checkpoint, and brief reconstruction on resume"
last_validated: 2026-11-27
title: Spec — Checkpoint and resume contract
owner: claude
status: Draft
feature: resident-orchestrator
tags: [resident-orchestrator, spec]
related_features: [resident-orchestrator, activity-job, mid-run-steering]
related_artifacts: [ORB-21229, ORB-21243, ORB-21246]
last_updated: 2026-12-11
---

# Spec: Checkpoint and resume contract

Every resident cycle ends with exactly one `resident.checkpoint` record on its mandate's
assignment task, written by the agent through `orbit.resident.checkpoint` or, failing that,
synthesized by the cycle's finalize step. The next cycle builds its brief from the latest full checkpoint, bounded earlier summaries
and Orbit state, both skipping heartbeat `unchanged` records ([Resume](#resume)); it never reads
the previous agent's final message. Questions the
resident escalates and words the manager relays use two more shapes, `resident.request` and
`resident.answer`. All three are task comments whose message is one JSON object, validated by core
on write.

## Why This Exists

The checkpoint is the resident's whole memory between cycles. If its shape were free prose, every
cycle would re-interpret the last one, metrics could not count decisions or reversals, and a crash
would leave no trace of what was half done. A validated record with action keys makes recovery
mechanical and the metrics possible. The keys here are the cycle's
`resident:<mandate>:<cycle>:<n>` keys. Core assigns them ([ORB-21244]): the cycle's tool guard
numbers each admitted write under the assignment's write lock and returns the key as
`resident_action_key`. No tool takes a caller-supplied resident key.

Successful object replies carry `resident_action_key` at the top level. A ledgered write that
projects one field with the `field` alias answers that field's bare value, which has no object to
carry the key, so the cycle's guard refuses it as `resident_projection_refused` before the ledger
opens; a `fields` list answers an object and keeps the key. An admitted write that fails as `OrbitError::RemoteTool` carries the same stored key in
`payload.detail.resident_action_key` [ORB-25279]; the broker forwards that detail as
`error.detail.resident_action_key`. The error's code, message and retryability stay unchanged.
Existing object detail fields are retained, with `resident_action_key` reserved for the local
ledger key. Absent or null detail becomes an object containing the key; other detail values
are retained as `remote_detail` inside that object.

Every other post-admission failure or refusal of a ledgered write carries the same stored
key in the broker error envelope's optional top-level `action_key` field (mirrored inside
`error`), set for `PolicyDenied` refusals (`plugin_broker_refused`), `Execution` and other
non-`RemoteTool` failures (`plugin_broker_call_failed`) alike ([ORB-25284]). Daniel chose this
field, option (a), on 2026-11-16 ("Yes, field (a)"): a top-level envelope field is additive —
omitted when there is no key, so clients that ignore unknown fields keep working — and needs
no new `OrbitError` variant, detail reshaping or ledger change, while leaving error code,
status and retryability unchanged. `RemoteTool` replies may carry the key in both places.
The broker client keeps the key on the reconstructed error's payload as `action_key`. A local
`orbit tool run` JSON error likewise carries the recorded key as `action_key`, including when
writing the terminal action ledger row itself fails after admission and leaves only the
`started` row.
Pre-admission denials have no ledger key and carry no `action_key`; no key is minted for
them. A production `gh` merge failure with HTTP 502 is `Execution` when the resident action
closes, so the envelope now carries its key as `plugin_broker_call_failed` with `action_key`.
A failed reply does not prove a merge was refused or completed: read the forge before
deciding what happened.

### Action ledger

Each key has `resident_action` history rows on the assignment: a `started` row before the call and
an `ok`, `failed` or `refused` row after it, each with `{key, cycle, tool, input_digest, subject,
phase, ref}` (`input_digest` a sha256 over the tool name and its input, `subject` the task or run it names,
`ref` the created or affected id). The checkpoint write itself is not ledgered. In a recovery cycle
(`recovery_of` set), a call whose tool and input digest match a dead-cycle row with phase `ok`
returns `{"resident_action": "already_done", "key", "ref", "subject"}` without running or adding
a row (the dead cycle's key stays the action's key); a match still `started` (the cycle died mid-call) is
refused as `resident_action_in_doubt`, and the agent checks the subject's state by reading.

## `resident.checkpoint` v1

```json
{
  "kind": "resident.checkpoint",
  "schema": 1,
  "mandate": "ORB-21300",
  "cycle": "rcy-20261102-1010-ab12",
  "run_id": "jrun-…",
  "crew": "opus",
  "recovery_of": null,
  "wake": {"reasons": ["task_changed:ORB-21180", "decision_answered:DR-…"], "digest": "sha256:…"},
  "authority": {"rights": ["dispatch", "promote"], "observe_only": false, "narrowed_by": null},
  "actions": [
    {"key": "resident:ORB-21300:rcy-…:1", "kind": "dispatch", "subject": "ORB-21181", "result": "ok", "ref": "jrun-…"}
  ],
  "decisions": [
    {"id": "d1", "summary": "Promoted ORB-21182 before ORB-21183: no file overlap", "class": "routine", "reversible": true, "p_wrong": "low", "rework_units": 2, "precedent": null}
  ],
  "requests": [{"id": "q1", "decision_request": "DR-…", "task": "ORB-21190", "blocking": false}],
  "notes": "ORB-21183 waits on DR-…; recheck CI on ORB-21181 next cycle.",
  "next_wake": {"reason": "heartbeat", "not_before": "2026-11-02T12:10:00Z"},
  "continuity": "resumed",
  "conversation_ref": "conv-…",
  "outcome": "progress",
  "probe": false
}
```

| Field | Rule |
|---|---|
| `cycle` | The live cycle id issued by `resident_observe`. A checkpoint for any other id is refused (`resident_cycle_stale`) |
| `recovery_of` | The dead cycle's id when this is a recovery cycle |
| `wake.digest` | The digest observe computed; the next due check compares against it |
| `actions[]` | Every mutating action, with its action key. `result`: `ok`, `refused`, `failed`, `already_done` |
| `decisions[]` | Choices the resident made itself. `class` is one of the escalation classes or `routine`/`reversible`; a non-escalating class with `reversible: true` is listed in the digest for veto |
| `requests[]` | Escalations raised this cycle or still open |
| `notes` | ≤ 600 characters on new writes: only what changed this cycle and what is next. Standing state stays in structured fields such as `requests[]` and `decisions[]`; operator asks go in `requests[]`/notices, not notes |
| `continuity` | `resumed`, `rebuilt` (conversation expired or absent) or `off` |
| `continuity_reason` | Set by core when a `prefer` cycle is `rebuilt`: `no_saved_conversation`, `crew_changed`, `provider_cannot_resume` or `resume_failed`. Omitted otherwise |
| `conversation_ref` | Optional provider conversation reference for the next cycle. The cycle copies `brief.conversation_ref` verbatim (`null`/omitted when the brief carries none) [ORB-27730]; core forces `continuity` to `rebuilt` when a claimed `resumed` has no live prior reference |
| `outcome` | `progress`, `idle` (woke, nothing to do), `unchanged` (heartbeat alone, or heartbeat with a coincident sweep whose complete qualifying-attention read matches the last complete digest, with unchanged wake items and the other skip guards held; core writes it, no model cycle, and the brief skips it, see [Resume](#resume); checkpoint admission refuses it from an agent; a failed or incomplete sweep read — degraded, truncated, missing a covered workspace, or unreadable — starts a model even with identical visible items and leaves the last complete digest in place), `waiting` (only open requests), `incomplete` (synthesized), `handoff`, `ended` |

Limits: 64 KiB per record, 50 actions, 20 decisions. A cycle that reaches a limit does
not write a second checkpoint; it stops and leaves the rest to the next cycle. Bounded cycles are
the point.

Historical checkpoints retain the former 2,000-character read limit. Their notes
remain intact in the latest full checkpoint and are shortened only in earlier brief
summaries; lowering the write cap does not invalidate stored memory.

### Implemented write and read boundary

`orbit.resident.checkpoint` takes `{task_id, record}`. `record` is the complete checkpoint
object above, including `kind` and `schema`; the CLI equivalent is
`orbit resident checkpoint <task> --record '<json>'`. It returns `{task_id, checkpoint}`.
The operation is a governed write available in the opt-in `resident` toolset. Its caller must
be identified as an agent, operator or runner; identification alone cannot bypass validation.

Core applies the same admission to `orbit.task.update` comments whose JSON `kind` is one of
these three shapes, including guarded (`request_id`) desktop writes, which admit the record under
the task lock before the comment or its receipt persists. Write `resident.request` and
`resident.answer` using that comment surface; the manager can also write an answer through `orbit.resident.relay` (slice 4). A relay answer must include `source` and
`relayed_by`; only a human operator write without agent attribution may omit relay attribution. The quote's whitespace is
preserved. A fresh record containing sensitive text that requires redaction is refused before any
comment or receipt is written, so redaction cannot silently change a verbatim quote. This includes
secrets, sensitive environment values and the caller's home directory, checked in decoded JSON
strings on both write surfaces and in direct core writes. Unknown fields, including nested fields,
are refused. A guarded retry of a comment that a pre-upgrade build committed after redacting it is
reconciled, not refused: when the digest of the sanitized request matches the stored receipt, the
call is a replay. A matching receipt acknowledges the original mutation without repeating it: the
retry writes no second comment and returns the task's current snapshot with `replayed: true` [ORB-27798]. That
snapshot is read when the retry runs, so after an intervening edit it carries the task's current
revision, not the one the original write produced. A guarded retry whose sanitized digest differs
from its receipt, and a fresh guarded write of sensitive text, are refused with
`mutation_applied: false`.
Records cannot be initial task-creation comments: they need an existing, usable mandate.
Dedicated start/approval/rejection transitions require a separate comment-only update for resident
records, so their specialized lifecycle writers cannot bypass resident admission.

`orbit resident show <task> --json` includes `latest_checkpoint` as the complete parsed object
(or null), alongside `live_cycle` and top-level `latest_checkpoint_at`: the persisted comment time
of that checkpoint, or null when the mandate has no checkpoint. The parsed object has no time field
(`ResidentCheckpoint` denies unknown fields), so its `cycle` names the cycle it records, not the
write time. The dashboard's GET reads move the time into `latest_checkpoint.at` and drop the
top-level field ([2_design.md §6.1](../2_design.md#61-the-dashboard-path)). Ordinary comments and
request/answer records do not obscure the latest checkpoint. The text output includes its cycle,
outcome and notes. This `latest_checkpoint` is the latest persisted record, so it can be an `unchanged` heartbeat record; the brief's full checkpoint skips those ([Resume](#resume)), so the two can differ.
Recovery checkpoints may also list action keys from `recovery_of`, since retrying a dead cycle's
action must reuse its original key. Other cycles' action keys are refused.

The live-cycle integration is `app::resident::cycle::publish_resident_live_cycle` and `app::resident::cycle::clear_resident_live_cycle` (the `test-support` fixture entry `app::resident::set_resident_live_cycle` shares the same lock). There is no tool or CLI for publishing or clearing cycle state. Its callers are:

- **Publish:** observe only, after it acquires its cycle lease. It publishes `{cycle, run_id, expires_at}` in a `resident_cycle_changed` history entry (`ResidentCycleChange::Started` / `Cleared`, typed in [ORB-28711]) and supplies the previous cycle id as a compare-and-set precondition (null when none).
- **Clear from the cycle job:** observe, when it settles a handoff whose cycle died or skips an unchanged heartbeat, and finalize ([ORB-21244]). Finalize clears with its own id as the precondition.
- **Clear from the stop recovery:** `hand_off_stopped_resident_at` in `app::resident::control`. It runs when a manager stop (`orbit.resident.control` `stop`) ends a mandate, when the deadline sweep expires one, when the automation tick evaluates an ended mandate, and when an observe or finalize meets a stopped mandate. It acts only on a dead cycle (`resident_cycle_dead`: lease expired, run terminal with a stopped owner, or run gone). A live cycle returns `cycle_live` and is left to its finalizer. For a dead cycle it writes the synthesized checkpoint ([Synthesized checkpoint](#synthesized-checkpoint)), then clears the cycle with the dead cycle's id as the precondition.

Every clear is a compare-and-set on the cycle id its caller read, so a stale finalizer or recovery cannot erase a newer cycle; the stale clear is refused as `resident_cycle_stale`. Cycle ids cannot be reused.
Until observe publishes a live cycle, checkpoint and request writes fail closed.

The assignment write lock covers the live-cycle read, validation, duplicate check and append.
A missing, expired or different cycle, or a checkpoint with a different `run_id`, is refused as
`resident_cycle_stale` without changing task state. A second checkpoint for the same cycle is
refused as `resident_checkpoint_exists`. The same stale-cycle rule covers requests; answers
can arrive between cycles. The reported checkpoint authority never changes actual authority.

### Synthesized checkpoint

When the agent wrote no valid checkpoint, `resident_finalize` writes one with `outcome:
incomplete`, `actions[]` rebuilt from the cycle's action ledger rows (the last phase of each key gives its
`result`), empty `decisions` and `notes`, and an
`error` field naming why (agent failed, budget exhausted, invalid record refused [ORB-28027]). Live checkpoint validation and redaction refusals carry a typed `ResidentCheckpointRefusalCode` (`resident_record_invalid`, `resident_record_redaction_refused`, `resident_checkpoint_invalid`) and structured offending field metadata from `ResidentCommentError` through `OrbitError::ResidentCheckpointRefused` into `PipelineState.resident_checkpoint_refusal` without prose parsing; the legacy audit-log text fallback applies only to pre-existing historical runs recorded without a typed refusal [ORB-35373]. If finalize
itself never ran (process killed), the next observe treats the cycle as dead, writes the same
synthesized checkpoint for it, and starts a recovery cycle whose grant and checkpoint carry
`recovery_of`. A stop, deadline or automation tick that finds a stopped mandate's cycle dead writes the same synthesized checkpoint, unless the cycle already has one, and clears the cycle. The mandate has ended, so it starts no recovery cycle; the assignment goes to review.

## `resident.request` v1

Written by the resident beside the decision request it raises, so the assignment's thread shows the
question without opening the human-crew task:

```json
{"kind": "resident.request", "schema": 1, "mandate": "ORB-21300", "cycle": "rcy-…", "id": "q1",
 "decision_request": "DR-…", "task": "ORB-21190", "class": "architecture",
 "question": "…", "recommended": "a", "blocking": false, "blocks": ["ORB-21183"]}
```

The decision request is the authority for the answer; this comment is an index entry.

## `resident.answer` v1

Written by `orbit.resident.relay` (the manager), or by the human directly:

```json
{"kind": "resident.answer", "schema": 1, "mandate": "ORB-21300",
 "request_id": null, "reverses": null,
 "quote": "hold off on ORB-21183 until Monday, I want to look at the schema",
 "source": {"human": "daniel", "via": "manager-session", "session": "…", "said_at": "2026-11-02T09:58:00Z"},
 "relayed_by": {"crew": "opus", "model": "claude-opus-5-5"}}
```

`quote` is verbatim: the manager may add nothing to it. `request_id` links an answer to a
`resident.request` (an answer that also exists as a decision record is read from the decision
record). `reverses` names a checkpoint decision the human is undoing; the metrics count it. The
tool refuses any field naming rights or workspaces. A `resident.answer` is a wake event.

## Resume

The brief `resident_observe` builds, in order:

1. the mandate artifact and the effective authority, including `observe_only` and why;
2. `checkpoints`: the latest checkpoint whose `outcome` is not `unchanged`, in full — the most recent full record, which can be a synthesized `incomplete` record carrying no `warn`/`blocked` entries; `earlier_checkpoint_summaries`: up to four earlier records that are not `unchanged`, newest first, each with only `cycle`, `outcome` and the first 600 characters of `notes`. There is no older-notes tail. Heartbeat `unchanged` records hold scheduling state, not an observation, so the brief leaves them out of both: after a skipped heartbeat, the full checkpoint is the last real observation, not the skip record [ORB-27731]. The full checkpoint is one record; `standing_warns` below walks the observation history instead (item 6);
3. open `resident.request` entries with their decision state and answers;
4. `resident.answer` and other non-resident comments since the last checkpoint;
5. the wake reasons with the facts behind them (task status, run outcome, PR/CI state);
6. notices in scope, quoted as untrusted data ([notice-delivery](../../fleet-notices/specs/notice-delivery.md)): open ones first, then closed or expired, at most 20, each body cut to 600 characters (`body_truncated`); `notices_total` counts every scoped row and `notices_omitted` the rows outside the quote, which have no id in the brief. Before relying on a notice's absence, the resident finds omitted rows with a targeted `orbit.notice.list` (`status` `closed`, `expired` or `all`; the default is open) and reads a cut body with `orbit.notice.show` in the row's home workspace. The full scoped listing still feeds the authority, maintenance and standing-warn reads; `standing_warns` lists each warn or blocked reason the newest observed checkpoint restates, with the count of consecutive observed checkpoints that carried the same wording and whether it has escalated or an open landing-stop request covers it [ORB-34181]. The walk skips synthesized `incomplete` checkpoints and escalation-only `warn-escalation` checkpoints for the same subject — neither counts nor ends the streak; only a `warn-escalation` result of `ok` or `already_done` marks its ask `escalated`, while `failed` or `refused` leaves the ask to escalate. An escalation-only checkpoint has no `warn`/`blocked` entry, so the immediate next brief omits the ask from `standing_warns`; after a failed or refused attempt, restating the warn with the same wording in that cycle's checkpoint makes it appear again as `escalate` in the following brief. Thus after a crash the entry can outlive the most recent full checkpoint, and an older escalation stays linked across an unchanged restatement. Only an ordinary observed gap restarts the count: an observed checkpoint with neither the `warn`/`blocked` entry nor a `warn-escalation` entry for the same subject. A reworded ask is a new ask and counts from one. `open_warns` lists every warn the mandate's cycles posted in its own workspace that is still open, with its key, title and evidence; a `task` evidence carries that task's current `task_status`. Each cycle re-reads the condition behind each entry, through the host-credentialed `github.*` reads for forge state, and closes the warn once the condition no longer holds instead of restating it [ORB-34696]; `shortfall_holds` lists each eligible landed partial-criteria hold (`unmet_criteria_held`) when the cycle holds `accept_shortfall`, with its consecutive deferral count and threshold (`resident.shortfall_deferral_warn_cycles`, default 3); checkpoints that neither settle nor record a `shortfall-deferral` action with a reason are refused (`resident_record_invalid`), and reaching the threshold posts one warn on the task without re-posting each cycle;
7. for a recovery cycle, the dead cycle's audit rows;
8. the workspace's standing goals and the resident-cycle skill reference;
9. on a seat's first cycle, `shift_handoff` carries the previous shift's summary, notes, open requests, planned wake and inherited watched tasks. Later briefs include inherited requests and their answers in `open_requests`.

**What an expired provider conversation reconstructs:** everything above. Nothing else is
reconstructed, because nothing else is authoritative. A conversation the adapter can resume
(with `continuity: prefer`, one a run recorded: Orbit reads the provider's session id from the finished run and keeps it as a `resident_conversation_ref` history entry; a previous checkpoint's `conversation_ref` is the fallback) receives the same brief
as its next message. The checkpoint records `resumed` or `rebuilt`, and a resumed cycle must not
act on anything the brief contradicts. A cycle copies
`brief.conversation_ref` into its own checkpoint's `conversation_ref`, which keeps the fallback
reference alive; the recorded one does not depend on it.

## Agent Signature

Designed by claude (claude-opus-5-5) for [ORB-21229]; built by [ORB-21243] and [ORB-21246].

## Task References

- [ORB-21229] — designed the checkpoint and resume contract
- [ORB-21243] — implements the checkpoint tool and the request/answer shapes
- [ORB-21244] — core-assigned action keys and the action ledger (slice 3)
- [ORB-21246] — implements brief reconstruction and the continuity adapter
- [ORB-25279] — retains action keys in post-admission `RemoteTool` failure detail
- [ORB-25284] — carries action keys on failed and refused broker replies in the envelope `action_key`
- [ORB-27730] — preserved `conversation_ref` continuity on resumed cycles after a skipped heartbeat
- [ORB-27731] — documented which resident checkpoints enter a cycle brief after a heartbeat skip
- [ORB-27798] — clarified that guarded resident-comment retries return the task's current snapshot
- [ORB-28027] — preserved the cause of a rejected resident checkpoint in the synthesized `error` field
- [ORB-28711] — typed `ResidentCycleChange::Started` and `Cleared` in `resident_cycle_changed` history
- [ORB-31631] — separated `publish_resident_live_cycle` and `clear_resident_live_cycle` from the `test-support` setter
- [ORB-35373] — carried typed resident checkpoint refusal codes and fields through `OrbitError::ResidentCheckpointRefused` into `PipelineState`

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
type: design
title: Reject tasks on an operator’s answer
summary: "An agent can propose specific task rejections. The operator sees the targets and ordinary pull-request cleanup before choosing. Orbit applies each rejection through its existing transition."
status: Draft
feature: human-decision-channel
created_date: 2026-12-09
updated_date: 2026-12-09
---

# Reject tasks on an operator’s answer

Give an operator answering an agent-raised question one executable choice first: reject a named set of proposals or review tasks. Show exactly which tasks the choice affects. Apply it in the answering interaction, on the owner, even if the session that raised it has ended. The unit of consent is the option. The unit of mutation and recovery is one task.

## Evidence and scope

| Decision | Recorded answer → recorded act (UTC) | What this proposal covers |
|---|---|---|
| Scribe, `dr-1c35a3e37cdffca4` on ORB-34447 | Dashboard answer Dec 9 08:42:22 → four rejections Dec 10 02:41:31, **17 h 59 min**. Three targets were proposed. ORB-34360 was in review. Its history records Orbit closing draft #1043 at 02:41:34. | One selection can reject all four. Closing a qualifying delivery PR is already a consequence of rejection. |
| Orbit, `dr-25fc1f046c092c94` on ORB-33998 | Dashboard answer Dec 8 08:13:25 → operator requeued ORB-33680 Dec 9 03:28:37, **19 h 15 min**. The requeue note carried the selected price cutoff. | A policy answer with work instructions. A bare requeue could lose the cutoff. Keep this choice advisory until a requeue design binds the instruction and candidate disposition together. |

These intervals use the owner’s decision resolutions and target histories. The brief’s estimate of 17 hours for Orbit used different endpoints. Two incidents establish the delay and identify one repeated operation. They do not establish its fleet-wide frequency.

Start with same-owner, same-workspace rejection of one to four distinct tasks in `proposed` or `review`. Four is the observed batch size. Archive, landing, approval, review acceptance, requeue, rewrites, stand-alone PR closure, force, blocked-task rejection and mixed sequences stay with their current entry points. Existing landing-stop requests remain advisory. Nothing infers an act from a historical label, recommendation, note or consequence.

## What the operator chooses

Proposed addition to an agent’s option, alongside its existing label, consequence and recommendation:

```json
{
  "label": "Reject all four",
  "consequence": "Withdraw the four tasks covered by this decision.",
  "recommended": true,
  "act": {
    "kind": "reject_tasks",
    "task_ids": ["ORB-34357", "ORB-34359", "ORB-34360", "ORB-34361"],
    "reason": "Withdrawn after review of the expectations proposal."
  }
}
```

Core resolves the IDs on the holder’s owner at raise. Refuse missing, repeated, foreign, self or ineligible targets, an empty reason, unknown members and oversize input. Redact and bound the reason as a single line before presenting or storing it. Keep the two-to-four option contract and at least one advisory choice. Core binds the act to the final option ID after recommendation sorting. It stores the normalized reason, canonical target IDs, titles, status and revision bindings, including review candidate identity when available. For a review with no local candidate identity, resolve the linked PR and head on the owner or decline to offer the act. Bind the review PR/head in either case. Re-raising the same question returns the same request only for the same normalized choices and bindings. A changed set needs a fresh request and fresh consent.

The operator sees a core-rendered verb and count, workspace, every ID/title and present → requested status, the reason, and the normal effect on delivery PRs. For example:

**Reject 4 tasks in Scribe**

| Target | Change |
|---|---|
| ORB-34357 · Keep bare-reference cases distinct in the preference replay rubric | proposed → rejected |
| ORB-34359 · Reconcile the expectations brief cap with declared lines | proposed → rejected |
| ORB-34360 · Keep expectations derivation within group-only consent | review → rejected · draft #1043 (show current head) |
| ORB-34361 · Specify deterministic standing for mixed reactions to an expectation | proposed → rejected |

> Withdrawn after review of the expectations proposal.
>
> Orbit will try to close each rejected task’s qualifying open delivery PRs. Branches are kept. A refusal stops the remaining rejections.

The displayed reason becomes the rejection note. Any filer explanation is visually separate. Every advisory option in the same request says **Record answer only**. The operator selects **Reject 4 tasks** or the advisory choice. An option may never advertise execution on a client that only records a number.

Initially support the operator dashboard and local human CLI. Bind confirmation to the stored preview digest (request, final option ID, verb, reason, ordered bound targets and cleanup semantics). The dashboard sends that digest on its explicit action. CLI shows the same preview and confirms interactively, or accepts the digest copied from an explicit preview. Missing or stale confirmation refuses before recording a choice. Other surfaces, including email, can link to the owner preview. Core refuses executable choices over those routes. Recommendation, corpus precedent, resident grants, operator-capable agent tools and plugin callbacks cannot supply human confirmation. Disable precedent for the entire request if any option carries an act.

## One guarded rejection

[Landing stops §7 and §10](landing-stop.md#7-what-an-answer-does) object to a second route through each act’s guards. Admit an act here only when the ordinary operation can own both its freshness check and its mutation. The answer layer owns consent. It has no status writer for the target.

Code anchors below were read at `221eb822553d6473e0c42d386ca50a6c25fe5a73` on `agent-main`.

| Existing owner | Proposed change |
|---|---|
| [Agent options](../../../../crates/orbit-types/src/task/decision/agent_request.rs), `agent_decision_answers`; [raise](../../../../crates/orbit-core/src/app/task/decision/raise.rs), `raise_agent_decision_request` | Add the closed, typed option above. Persist the canonical bound option with the request. Keep the current human holder, filer caps and raise permission. Include actions in duplicate comparison. |
| [Human answer](../../../../crates/orbit-core/src/app/task/decision/answering/record.rs), `answer_decision_request_as_human_with_commit_hook`; [precedent](../../../../crates/orbit-core/src/app/task/decision/precedent.rs), `auto_answer_from_precedent` | Admit the actual human through the existing owner and surface checks. Record the verified answerer and transport with their exact selected act. Carry that attribution to each target. A string supplied by the filer cannot set the acting identity. |
| [Dashboard rejection](../../../../crates/orbit-core/src/app/task/web.rs), `DashboardAction::Reject`; [transition](../../../../crates/orbit-core/src/app/task/transition/reject.rs), `reject_task` → `reject_task_recording` | Extend the ordinary rejection command with an internal verified-human context, expected target binding and operation ID. The manual caller keeps its present defaults. Under the target lock, the same transition checks the expected binding, enforces ordinary rejection rules, and writes its normal status event and the receipt together. Keep `allow_blocked = false`. The special block-triage entry belongs to its own gate. |
| [Revision binding](../../../../crates/orbit-types/src/task/decision/request/binding.rs), `DecisionBinding::for_task`, `task_revision_changed_since`; [PR cleanup](../../../../crates/orbit-core/src/app/task/pr_closure.rs), `close_task_prs_after_transition` | An intervening status, spec or candidate change invalidates the offer even if later restored. Check the displayed title and linked review identity again. Read forge evidence outside task locks and revalidate its local binding inside. Reuse normal post-transition cleanup and its ownership tests. Surface its outcome separately. |

The authority covers rejection of the **task** and its ordinary terminal cleanup, which discovers qualifying PRs at cleanup time. A request to discard one exact remote head belongs to a different operation. A fresh forge observation can race a subsequent push. The preview must describe task-wide cleanup even when it can name the current PR. There is no arbitrary tool name, status-update payload, shell command, new resident capability or free-standing forge credential in the option.

## Refusal, interruption and receipts

1. **Before selection commits**, read every target and preflight its binding. Recheck the holder under its lock, including ownership, human crew, request eligibility, expiry and preview digest. A refusal leaves the holder open and all targets untouched. Show the task and the entry point’s reason. Refreshing the page cannot rebind an old option. A changed target needs a new offer.
2. **Accept once.** On the holder, atomically record the human resolution and the ordered pending target IDs. The request becomes answered and the holder stays unfinished until the selected work has an outcome. This prevents dependent work being released by consent alone. Release the holder lock before any target write or forge call. A racing different answer loses. A repeated identical answer reads the existing progress.
3. **Apply in displayed order.** Immediately invoke ordinary reject for each target. Its receipt key is `(request ID, option ID, target ID)`. Under the target lock, an existing receipt for this key proves the original write, including if the task subsequently reopened. Never reject it again. A pre-existing rejection without this receipt is a changed target. A newly stale target or ordinary refusal stops the batch. Keep completed targets, record the precise refusal on the holder, and mark the rest unattempted. Show that partial result to the operator. A new request may cover the remainder after a fresh read.
4. **Recover without guessing.** An interrupted or ambiguous write leaves the holder visible as unfinished in operator attention. Reconcile from target receipts. A confirmed selection may be continued by the human on the same preview, within the original expiry, with all remaining guards rechecked. Serialize continuations by operation and advance in order. The target receipt is authoritative if updating the holder afterwards failed. After expiry, recover committed receipts only and require a fresh choice for outstanding work. No automatic replay after a refusal, no rollback of another person’s changes and no resident waiting for another cycle.
5. **Report the two outcomes.** A committed rejection stands when a forge call fails. Record the task result and cleanup result separately: e.g. “4 rejected · #1043 closure unconfirmed.” After a crash or forge timeout, read existing closure history and current PR state before claiming a close. An unresolved cleanup or partial batch keeps the human holder and its linked attention item open for disposition. The operator may explicitly finish it with the recorded exceptions or issue a fresh request. All-success completes the holder once through the existing human completion path. Already recorded decisions with plain options keep their current completion semantics.

Read and answer clients must agree on this contract before a writer can raise it. Use a versioned executable-request discriminator that an older owner cannot process as a plain `agent_request`. Enable writing only after the owner and supported clients can enforce confirmation, including refusal on an old client or unknown version. Preserve old records byte-for-byte. A downgrade with an outstanding executable selection must fail closed until a compatible owner settles it.

## Proposed build tasks and acceptance

These are proposed work packages for operator review.

1. **Bind and display executable options.** Add the raise schema, validation, sorting, immutable bindings, preview representation and version gate. Test a legacy request, changed-target deduplication, an advisory option beside an executable one, and refusal by an unsupported answer surface. Keep executable raising disabled until the next two packages ship.
2. **Apply a confirmed rejection through the ordinary transition.** Add typed human attribution and an optional binding and receipt to the existing reject path. Verify identical ordinary refusal reasons for manual and decision-backed calls, a status that changed and changed back, a moved review head, simultaneous conflicting answers, and a crash between target commit and holder update. A direct resident reject must still refuse. A historical text answer must never acquire an effect.
3. **Finish, inspect and reconcile the selection.** Connect the explicit dashboard and CLI controls, holder completion and operator-attention readback. Exercise three proposals plus one review using a fixture forge. Check partial refusal at target two, an unknown PR-close result, a reopened target after a receipt, expired continuation, and a complete batch releasing its holder’s dependents exactly once. With all tests passing, enable the feature on the owner. Measure answer-to-last-rejection elapsed time and report refused, partial and unconfirmed-cleanup counts separately.

**Assumptions and unchecked work.** A bounded batch with explicit partial results is acceptable for withdrawing independent tasks. The operator’s selection of this draft would settle that product choice. The figures above were measured from stored timestamps, without replaying either incident. The design assumes target status and receipt can share the existing task-record update, as blocked triage already does. Multi-task atomicity is unnecessary. Implementation, failure injection, UI rendering, mixed-version deployment, live forge behavior and frequency beyond these two incidents remain unverified.

## Task References

- ORB-34709 requested this spec and the operator’s verdict.
- ORB-34447 recorded the four-task choice applied to ORB-34357, ORB-34359, ORB-34360 and ORB-34361.
- ORB-33998 recorded the policy choice later carried into the requeue of ORB-33680.

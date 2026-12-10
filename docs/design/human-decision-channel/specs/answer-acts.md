---
type: design
summary: "Spec: an agent-raised decision request may name the task acts each option authorises, core runs them through their existing entry points when the operator answers, and a merged task held in review for an unmet criterion raises its approval request without the mail digest"
last_validated: 2026-12-10
title: Spec — Answers that act
owner: claude
status: Draft
feature: human-decision-channel
tags: [human-decision-channel, resident-orchestrator, operator-attention, spec]
related_features: [resident-orchestrator, operator-attention, review-gate]
related_artifacts: [ORB-34709, ORB-34176, ORB-34192, ORB-33806, ORB-20629, ORB-34700, ORB-34701]
last_updated: 2026-12-10
---

# Spec: Answers that act

An agent that needs the operator's word for an act on a task raises a decision request. Today
the operator's answer to that request is recorded and nothing else happens. The act still has
to be done by hand, by someone who holds operator authority and happens to read the answer.
This spec lets the request name the act, and has core perform it when the operator answers.

**Status.** Draft, not approved ([ORB-34709]). Code and documents were read at `2f8eaab512`
(agent-main, 2026-12-10). Figures are measured unless marked as an estimate.

## Why This Exists

**An answer to an agent's request applies nothing.** A request an agent raises has the gate
`agent_request`. Its options are a label, a consequence and a declared tier
(`AgentDecisionOptionInput`, `crates/orbit-types/src/task/decision/agent_request.rs`). It must
sit on a task assigned to a human crew (`crates/orbit-core/src/app/task/decision/raise.rs`).
Answering it writes a comment and completes that holder task
(`DecisionGate::AgentRequest`, `crates/orbit-core/src/app/task/decision/answering/record.rs`).

**The asker cannot do the act either.** A resident cycle's writes pass one guard
(`task_update_class`, `crates/orbit-core/src/adapter/tool_host/resident_guard.rs`). It refuses
`approve`, `force` and the statuses `rejected`, `archived`, `blocked`, `someday` and `proposed`
whatever rights the mandate holds. Those acts are the operator's by design
([decision routing](./decision-routing.md#1-the-rule), kinds `irreversible` and `exception`).
The answer is read by the next cycle (`open_requests` in the brief,
`crates/orbit-core/src/app/resident/step.rs`) and gives it no authority.

So the operator's answer is the authority for the act, and nothing carries it to the act.

**Two nights, the same wait.** Times are UTC.

| Night | Request | Answered | Act done | Waited |
|---|---|---|---|---|
| 2026-12-08, one workspace | The decision on ORB-33680, raised by a resident | about 09:00 | Next day, by an operator session | 17 h, as recorded on [ORB-34176] |
| 2026-12-09, another workspace | `dr-1c35a3e37cdffca4`: reject four tasks of a withdrawn design | 08:42, 57 minutes after the raise | 02:45 next day, by an operator session | 18 h |

On the second night the resident's 09:42 cycle read the answer and tried the first rejection.
The guard refused it (`resident_tool_refused`). The cycle posted a notice asking the operator to
do the four rejections, and restated it for sixteen more cycles.

**Asks with no request at all.** Where a resident judged that no option list fit, it posted a
notice asking for the act. On 2026-12-09, in one workspace:

| Notice asks | Tasks | What happened |
|---|---|---|
| Accept a merged task held in review for an unmet criterion | 4 | Open 12 h, until an operator session approved them |
| Requeue a blocked task | 2 | Open 7 and 8 h, until an operator requeued them |
| Archive tasks the base branch had already fixed | 3 | Not acted on; an operator session settled them another way |

A notice has no answer, so there was nothing for the operator to click. In a second workspace
the same night, two more merged tasks sat in review the same way.

**The review hold has a gate and no request.** A merged task whose implementer reported a
criterion unmet is held in `review` for a person to accept the shortfall
(`unmet_criteria_hold`, `crates/orbit-core/src/app/task/external_merge/candidate.rs`). The
gate for that acceptance is `review_approval`, and its `approve` answer already completes the
task (`record.rs`). The request is raised in one place only: the mail digest
(`crates/orbit-core/src/app/task/decision_channel/digest.rs`), which refuses when the decision
channel is not enabled. On the owner host it is not. So the hold reached nobody.

**What already works this way.** A `block_triage` request carries options with a typed action
from a closed list: `requeue`, `land`, `re_pilot`, `change_crew`, `split`, `reject`, `archive`
(`DecisionAction`, `crates/orbit-types/src/task/decision/request/options.rs`). Answering one is
a single human-attributed operation that runs the action
(`apply_option_answer`, `crates/orbit-core/src/app/task/decision/answering/option.rs`,
[ORB-20629]). `proposed_approval` uses the same executor. This spec extends that to the third
gate.

## 1. The rule

| Who asks | What the request carries | What an answer does |
|---|---|---|
| An agent, for an act on one or more tasks | Each option lists its acts (§2) | Core runs the option's acts as the answering operator (§4) |
| An agent, for a choice with no act | As today | As today: the holder completes |
| Core, holding a merged task in review for an unmet criterion | A `review_approval` request on that task (§6) | As today: `approve` completes it |

An ask for an operator's act is a request that names the act. A notice may point at the
request. It never carries the ask by itself, and a cycle does not restate it.

## 2. Acts

An option of an agent request gains `acts`: a list of one to eight entries, each a task id and
one action.

| Action | Effect | Target must be | Entry point it runs |
|---|---|---|---|
| `reject` | The task is rejected | `proposed` or `backlog` | `reject_task`, `crates/orbit-core/src/app/task/transition/reject.rs` |
| `archive` | The task is archived | Any status that is not terminal, with no live run | `update_task_as_human` with status `archived`, as the triage option does |
| `approve` | A `review` task completes | `review` | `approve_task_guarded_deferring_effects`, `crates/orbit-core/src/app/task/transition/approve.rs` |
| `requeue` | A `blocked` task returns to `backlog` | `blocked`, its run conclusively stopped | The operator requeue, `crates/orbit-core/src/app/task/requeue/operator.rs` |

Each of the four was asked for on the two nights above. `land`, `split`, `change_crew`,
`re_pilot` and field rewrites stay out: no agent request asked for one, and `land` is already
barred from any option an agent proposes
([design §2.1](../2_design.md#21-fields)).

The actions are a subset of `DecisionAction` plus `approve`. The stored option reuses
`DecisionOption` with the target task beside it, so one closed enum still refuses an unknown tag.

**Targets.** Every target is a task in the request's own workspace, so the act runs on the host
that owns the request
([recorded decision](../4_decisions.md#a-decision-effect-runs-on-the-host-that-owns-its-request)).
A target may be the holder's subject or any other task. The holder task itself is never a
target.

**Checked at raise.** The raise is refused, naming the entry, when a target does not exist, is
outside the workspace, is in a status its action does not accept, or appears twice in one
option. The asker learns at once that the ask cannot be applied as written.

## 3. What the operator sees

The card and the mail render each act in core's words, built from the typed entry and the
target's current title and status: "Rejects ORB-1234 (proposed): the task's title". They sit
above the asker's label and consequence. An asker cannot label an option "Keep all four" and
attach four rejections without the card saying so.

**The kind comes from the acts, not the asker.** An option with any `reject`, `archive` or
`approve` is `irreversible`. An option whose acts are all `requeue` is `reversible`. This is the
"option's action" row of [decision routing §2](./decision-routing.md#2-where-a-kind-comes-from),
applied to one more gate. A declared tier on such an option is ignored. An `irreversible` option
is answered by the operator only: no seat, precedent or model answer applies it, by the guards
those paths already have.

## 4. What an answer does

Under the request's lock, in order:

1. **Bind.** Each target is read fresh. If its status or revision differs from the raise, the
   answer is refused as `request_superseded`, naming the task and what changed. Nothing is
   applied and the request stays open. This is the `agent_request` stale guard
   ([design §5](../2_design.md#5-stale-guard-and-refusals)), applied to each target as well as
   the holder.
2. **Apply.** Each act runs through the entry point in §2, with the answering operator as the
   writer and the request id in its provenance, exactly as a triage option's action does. Each
   target is written under its own task lock.
3. **Record.** The resolution gains one row per act: the task, the action, `applied` or
   `refused`, and the refusal's code and message.
4. **Complete.** When every act applied, the holder completes with the answer, as today. When
   any was refused, the request is `answered`, the holder stays open with a comment listing the
   acts that did not apply, and the answer's reply shows the same list.

**No second path.** [Landing stop requests](./landing-stop.md#7-what-an-answer-does) set this
route aside for landing stops, because an answer that applied an act "would be a second path
through each of those guards". Here the act calls the same function the dashboard and the CLI
call. Every guard that function has still runs and can still refuse: the live-run check on a
reject, the review certificate and candidate identity on an approval, the publication
authentication on a requeue. What the answer supplies is the caller. The refusal reaches the
person who can act on it while they are looking at the card. That is the property the two
nights lacked.

Landing stops stay as they are. Their acts are a source repair, a discard and a hand merge.
None is in §2, and the evidence that spec waits for is its own.

**Partial application is possible.** Step 2 is not one transaction across tasks. If the second
of four rejections is refused, the first stands. The alternative, checking all four and then
writing all four under four locks, narrows the window and does not close it. The record in step
3 says exactly which acts landed.

## 5. The asker

- A resident cycle raises a request with acts through the same `orbit.decision` `raise` it uses
  today. No right is added, and none is needed to ask.
- The asker never applies its own request. `consensus_self_answer` and the cycle guard are
  unchanged.
- The cycle reads the result where it reads answers today. An applied act needs nothing more
  from it. A refused act is the operator's to retry, and the cycle does not restate it.
- The cycle reference (`resident-cycle-escalate.md`) gains one rule: an ask for an act in §2 is
  a request with acts, raised once. The per-filer cap of five open requests and the workspace
  cap of twenty (`raise.rs`) bound it; one request may carry several tasks, which is how
  "reject all four" fits in one.

A resident gains no authority from any of this. Every act in §2 remains refused to it.

## 6. A review hold asks

When completion or landing holds a merged task in `review` for an unmet criterion, core raises
the task's `review_approval` request in the same pass, whether or not the decision channel is
enabled. It reuses `raise_approval_decision_request` (`digest.rs`), which is idempotent per task
and binding. The card shows the criterion and the implementer's note from the
`unmet_criteria_reported` entry.

This is the
[standing rule](../4_decisions.md#a-stop-orbit-assigns-to-the-operator-is-raised-not-only-recorded)
that a pass which writes an operator-owned
follow-up raises one request for it, applied to one more pass. It is here and not in
[landing stops](./landing-stop.md) because the pull request is already merged: there is no stop,
no head to wait on and nothing for the owner pass to retry.

[ORB-34700] and [ORB-34701] remove most of these holds at the source: a criterion only the
pipeline can prove stops counting as unmet, and the pilot flags criteria nobody can meet before
handoff. What remains after them is a real shortfall. Accepting one is the kind `exception`,
which is the operator's ([decision routing §1](./decision-routing.md#1-the-rule)). So no
resident right to accept a review hold is proposed.

## 7. What this leaves alone

- Every resident right and every guard on a cycle.
- `block_triage`, `proposed_approval` and landing stop requests.
- Seat readers and the routing lists ([decision routing](./decision-routing.md)). An option
  with acts routes by its kind like any other.
- Whether the decision channel is enabled on a host. That is the operator's setting. With it
  off, a request waits in the queue for the dashboard, as today.

## 8. Delivery

Four tasks, tagged `human-decision-channel`, filed after this spec is accepted.

1. **Types and raise.** `acts` on an agent option, the closed action list, the raise checks in
   §2 and the kind in §3.
2. **Apply and record.** The answer path in §4, the per-act resolution rows, and the card,
   mail and CLI rendering in §3.
3. **Review hold request.** §6.
4. **Guidance.** The cycle reference, the raise guidance in the Orbit skill and the runbook.

**Verification.** Through the public runtime API:

- an option with four `reject` acts, answered, rejects four tasks, completes the holder and
  records four `applied` rows;
- a target edited after the raise refuses the answer with nothing applied;
- an act its entry point refuses leaves the others applied, the holder open and the row
  `refused` with the code;
- an agent caller answering such a request is refused;
- a raise naming a task in another workspace, a `done` task for `reject`, or `land` is refused;
- a merged task held for an unmet criterion has one open `review_approval` request with the
  channel disabled, and `approve` completes it.

**Judging it.** Each request leaves its acts and their results in the record. After the first
twenty answered requests with acts: the time from answer to the last act, which was hours on
both nights and should be seconds; how many acts were refused at apply and why; and how many
notices still ask for an act in §2.

## 9. Alternatives rejected

| Alternative | Why not |
|---|---|
| Give a resident rights to reject, archive and accept a review hold | It moves an operator's act to the asker. The operator answered within the hour on the night measured; authority was not what was missing |
| Let the asking cycle perform the act once, on the strength of the answer | The act would wait for the next cycle and for the mandate to be alive, and an agent would write under the operator's decision. The channel already refuses to write an agent's effect under a human's label ([recorded decision](../4_decisions.md#a-plugins-effect-is-never-written-under-the-humans-label)) |
| Raise one gate request per target task (`proposed_approval` to reject, `block_triage` to requeue) | Four tasks become four cards for one decision, and those gates are raised by their own passes with their own bindings. An agent raising them would collide with the pass that owns each |
| Keep answers inert and add a "do it" button beside each answer | The same act with a second click, and a second surface that must know each entry point |
| All acts in one transaction | Tasks lock one at a time. A cross-task transaction is a new storage primitive for a case that has occurred zero times |

## 10. Concerns & Honest Limitations

- **It does not add a reader.** With the operator away, a request waits as a notice did. Of the
  four requests residents raised on 2026-12-09, one was answered in 57 minutes and two waited
  16.7 h and 8.6 h; the fourth was not timed. This spec
  shortens the time after the answer, not before it.
- **A wrong act is one click away.** A cycle can ask for the wrong rejection. The card states
  each act in core's words and the kind is forced to `irreversible`, but the operator is the
  only check.
- **`reject` and `archive` are not undone by a button.** An archived or rejected task is
  restored by hand.
- **A delivery pull request is not closed.** Rejecting a task leaves its open pull request
  open. On 2026-12-09 one of the four tasks had a draft pull request, closed by hand.
- **`approve` on an agent request overlaps §6.** Once §6 is built, a cycle rarely needs it. It
  stays for a `review` task held for a reason §6 does not raise on.
- **One more thing on a holder task.** The holder now stays open when an act is refused, so a
  half-applied answer is a task someone must close.

**Not checked.**

- Which gate the 2026-12-08 request on ORB-33680 had. The row is taken from [ORB-34176].
- Whether `reject_task` accepts a `review` task; §2 lists `proposed` and `backlog` only.
- Whether an open `review_approval` request on a merged task changes what any sweep does with
  it. The owner pass skips a task with an open request; that task is already merged.
- The operator requeue's function name and its exact preconditions: read from one report of
  `requeue/operator.rs` and `requeue/authentication.rs`, not traced.
- How the dashboard renders options today. §3 is designed here.
- No test was run.

## Task References

- [ORB-34709] — asked for this design after two answered requests waited 17 and 18 hours.
- [ORB-34176] — recorded the first of those waits and fixed the refusal text beside it.
- [ORB-20629] — added decision options with a typed action for `block_triage`.
- [ORB-34192] — the landing stop design, which set an applying answer aside for its own acts.
- [ORB-33806] — designed decision routing and the kinds an answer carries.
- [ORB-34700] — lets completion accept a criterion the pipeline itself proved.
- [ORB-34701] — has the pilot flag criteria nobody can meet before handoff.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

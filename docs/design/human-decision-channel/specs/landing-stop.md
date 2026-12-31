---
type: design
summary: "Spec: when the owner landing leaves a review pull request unmerged and the stop still stands thirty minutes later, core raises one decision request per pull request and head on a human-crew task, the operator receives it, and core closes it when the stop ends"
last_validated: 2026-12-20
title: Spec — Landing stop requests
owner: claude
status: Accepted
feature: human-decision-channel
tags: [human-decision-channel, owner-landing, operator-attention, spec]
related_features: [operator-attention, distributed-drain, resident-orchestrator]
related_artifacts: [ORB-34192, ORB-34235, ORB-34936, ORB-25966, ORB-25510, ORB-33806, ORB-38938, ORB-38939]
created_date: 2026-12-08
---

# Spec: Landing stop requests

When the owner landing leaves a review pull request unmerged, it writes the reason into the
task's history and names the operator as owner of the next step. This spec makes that stop ask.
Once the stop has stood thirty minutes on one head, core raises one decision request for that
pull request and head. The operator receives it. Core closes it when the stop ends. No
resident, drain or session has to be present.

**Status.** The operator approved this design on 2026-12-09 ([ORB-34192]). It is built
([ORB-34235]) with one narrowing: a stop reads the task's base holds alone (§2). It is the one part the operator took from a wider proposal; the part set aside is recorded
[with the resident's recovery rights](../../resident-orchestrator/4_decisions.md#recover-does-not-repair-a-review-delivery-whose-required-checks-fail).
Code and documents were read at `63f2c4aeda` (agent-main, 2026-12-08). Figures are measured
unless marked as an estimate.

## Why This Exists

**The stop today.** A delivery run that may complete can end with its pull request open and its
task in `review`. The owner sweep then tries to merge that pull request on every pass
(`land_completion_authorized_tasks`,
`crates/orbit-core/src/app/task/external_merge/auto_land.rs`). When it cannot, it appends one
`landing_follow_up` entry to the task's history: a typed `code`, `owner: operator`, the pull
request and its head, once per code and head ([ORB-25966]). The
[runbook](../../../runbooks/RB-33-settle-merged-delivery-prs.md#a-delivered-pull-request-whose-checks-passed-and-nobody-is-left-to-merge-it)
gives each code its next step.

Nothing carries that entry to the person it names.

| Where the stop is recorded | Who reads it |
|---|---|
| The `landing_follow_up` entry in task history | Whoever opens that task |
| `orbit attention`, item `review_delivery_stalled`, for a conflict or failed checks that have stood thirty minutes | Whoever asks for the list. It is computed on each call and nothing is sent |
| The decision queue | Nobody: no request is raised |

**The incident.** Pull request #13627 failed its required checks from 08:46Z on 2026-12-08
until the next day. Times are UTC, read from the task history of the delivery and from run
`jrun-20261208-0737-t1`.

| Time | Event |
|---|---|
| 06:35, 07:18, 07:44 | Automatic repairs 1, 2 and 3 of 3 are admitted for failed checks; each pushes a new head |
| 08:16 to 08:43 | A further recovery pass in the same run edits, validates and pushes head `c9f97721` |
| 08:43 | The run's completion step holds: its completion deadline has expired |
| 08:45 | The owner landing records `publication_identity_changed` for `c9f97721`, owner `operator`, in task history |
| 08:46 | Required checks fail on `c9f97721` |
| 09:12 to 02:23 | A resident's cycle reads the failure sixteen times and posts a notice each time |

No repair was open to anyone. The three repairs of that pull request were spent, and the run's
own recovery push left a head no repair route authenticates ([ORB-34198]). The stop was the
operator's from 08:45Z, by Orbit's own record, and nothing asked. Under this spec the first owner
pass after 09:15Z raises the request, recommending that the candidate be discarded.

**What a request adds.** It puts the stop in the queue the operator already answers, with what
was read, the acts that remain and one recommendation. Where the decision channel is enabled,
it is sent. The answer is recorded. It does not add a reader: with the operator away, a request
waits as the notice did.

**How often.** Read from the owner host for one workspace, runs created 2026-11-24 to
2026-12-09:

| Measure | Count |
|---|---|
| Delivery runs (`task_pr_pipeline`) | 4,249 |
| Started with automatic repair and completion | 4,162 |
| Ended `held` | 285 |
| Held on an expired completion deadline, the hold #13627 ended on | 53 |

How many of those runs left a `landing_follow_up`, and how many follow-ups stood thirty
minutes, was not measured: the task histories that hold them were out of reach of the read.

## 1. The rule

A stop asks when every row holds.

| Condition | Read from |
|---|---|
| The owner pass judges a stop for the task now, with a code that asks (§2) | The pass's own forge read |
| The pass first recorded a stop for the same pull request and head at least thirty minutes ago | The earliest `landing_follow_up` entry for that pull request and head |
| The stop is not a wait (§2) | The task's base holds and the base branch's state |
| No request was raised for that pull request and head before (§5) | The delivery task's history |

The pass's own conditions come first and are unchanged. The task is in `review`. No run or claim
of its own is live. No decision request is open on it. Its newest delivery run carried
completion authority and ended `success`, or `held` on a hold a fresh forge read can clear.

**Thirty minutes.** It is the threshold at which `review_delivery_stalled` reports a conflict or
failed checks (`STALLED_REVIEW_AFTER`,
`crates/orbit-core/src/app/task/external_merge/landing_stop.rs`). One definition of a
stalled review delivery serves both. It is also how core reads that no repair will be admitted.
An admitted repair makes the delivery live, which hides the task from the pass, and then pushes
a new head, which starts the clock again. A stop that has stood thirty minutes on one head is
one no automatic repair took: the budget is spent, the head is not one Orbit authenticates, or
no repairer is running.

## 2. Which stops ask

| `code` | Asks | Reason |
|---|---|---|
| `required_checks_failed` | Yes, unless it is a wait | A repair or a discard is an act |
| `pull_request_conflicting` | Yes | A conflict never clears by waiting |
| `publication_identity_changed` | Yes | No repair route admits the head |
| `review_not_settled` | Yes | The review that covers the head has to be run |
| `merge_refused` | Yes | The forge's reason needs a person |
| `ambiguous_delivery_pull_requests` | Yes | Choosing between pull requests is the operator's |
| `completion_not_authorized` | No | The checks passed and the merge was always the operator's. That is an approval, and `review_approval` is its gate |

**A wait raises no request.** A `required_checks_failed` stop does not ask while the task holds
a base hold for that head (`pr_auto_fix_base_red`, `ci_base_suspect`) or the base branch's
required checks are red. The repair belongs to the base, and the
[standing rule](../4_decisions.md#a-wait-raises-no-request) gives a wait no request. Base state
is the read [decision routing](./decision-routing.md#4-a-wait-raises-no-request) uses for its
`base_green` wait. Pending checks are already a wait in the pass: it records no stop for them.

*As built* ([ORB-34235]): the pass reads no base state. That read needs a forge call, and the
base-check cache records only a green base. A `required_checks_failed` stop waits on the task's
base holds alone: `pr_auto_fix_base_red` for the head, or a `ci_base_suspect` for the head that
no later `ci_base_suspect_reclassified` withdrew.

## 3. The request

The shape is the one system-raised request Orbit has today: the owner decision that admission
raises for a circular base-repair wait (`raise_decision_once`,
`crates/orbit-core/src/unit/admission/backlog_exclusion/shared_base_repair.rs`, [ORB-25510]).

- **A holder task.** The pass files one human-crew task for the stop, tagged
  `landing-stop-decision` and related to the delivery task. Its description carries what was
  read: the code and its detail, the pull request and head, when the stop was first recorded,
  the delivery run and how it ended, the repairs spent of three, and the runbook's next step for
  the code. Its last line is the stop's identity (§5).
- **One request on the holder**, an `act_request`: the discard option always carries an act, so core assigns that gate at raise whenever any option carries an act (§7), raised as `owner-landing`. It carries no topic, so it is
  never answered from precedent.
- **A record on the delivery task.** One `landing_stop_asked` history entry names the identity
  and the holder.

The request sits on a holder because an open request on the delivery task would hold the acts
that end the stop. The owner pass skips a task with an open decision, so a pull request that
turned green would not merge. A resident's conflict repair refuses a task with an open decision.

**Options.** Two to four, one recommended, as `agent_request` requires.

| Option | Offered when | Recommended when |
|---|---|---|
| Repair it in place | The code is `required_checks_failed` or `pull_request_conflicting`, the pull request has a repair left of its three, the delivery run is the owner's own (held or succeeded), not a claimed follower's, and the task has an execution plan (below) | Whenever it is offered |
| Discard the candidate and run the task again | Always | `publication_identity_changed`; a conflict or failed checks on an owner-local delivery with no repair left, or whose repair is withheld for want of a plan |
| Finish it by hand | Always | `review_not_settled`, `merge_refused`, `ambiguous_delivery_pull_requests`; a conflict or failed checks on a claimed follower's delivery |
| Leave it | Always | Never |

The pass judges publication identity before it judges a conflict or failed checks, so the two
codes that offer a repair are reached only on a head the pass accepts.

**The plan condition.** `resume_delivery` refuses a review task whose plan is blank or the
unauthored placeholder (`ensure_task_has_execution_plan`). A repair the owner's run could take
is therefore withheld for such a task, and the pass reads the same predicate
(`has_execution_plan`, applied when the task's status requires a plan, as admission does). The
request's question then says that repair in place needs an execution plan and the task has none.
The discard is recommended, as it is for a spent budget: the next run implements fresh and
publishes a new pull request. A task with a plan keeps the repair as before.

## 4. Who receives it

The operator. The request is in the decision queue and on the dashboard, `orbit attention`
lists it as an open decision, and the decision channel sends its notice where the operator has
enabled the channel.

The live route is operator-owned by default, not a seat route. [Decision routing](./decision-routing.md)
([ORB-33806]) marks its former resident-consensus routing table historical: resident consensus
([ORB-38938]) and the `[consensus]` configuration table ([ORB-38939]) were removed in v0.62.0, and
nothing routes requests to a resident seat anymore. A landing-stop request therefore reaches the
operator directly unless an act council is enabled under `[acts]`. These options declare no kind,
so they read as `unknown`. That is deliberate, and it is not what routes the request any more: the
discard option always carries an act, so core assigns the `act_request` gate at raise (§3, §7).
Operator-only approval is the default because `acts.machine_approval` defaults to `"off"`:
then the answer is the operator's press, and each act an answer names is the operator's —
source repair of failed checks, discarding a published candidate, and a merge by hand.
(`acts.orbit` accepts only the council thresholds `"single"`, `"quorum"`, or `"all"`,
defaulting to `"single"`.) When `acts.machine_approval` is `"shadow"` or `"on"` (with
`acts.council` configured and the workspace `act-council` routine enabled), an enabled act
council can sit on a landing-stop `act_request` (under `shadow`) or approve it (under `on`)
when its recommended option carries a non-floor `orbit.task.recover` act, which the repair
and discard options carry (§7); under `on` the council's approval answers the request and
applies that act.

## 5. One per pull request and head

The stop's identity is the delivery task, the pull request and the head. For
`ambiguous_delivery_pull_requests` the sorted set of open pull requests stands in for the pull
request and head.

| Case | What the pass does |
|---|---|
| The delivery task has no `landing_stop_asked` entry for the identity | Files the holder, raises the request, records the entry |
| An open holder carries the identity and holds no open request | Raises the request on that holder. A raise the cap refused, a crash between filing and raising, and a request that expired after its 72 hours all replay to the same holder |
| The delivery task has the entry and no holder is open | Nothing. A stop that was answered or closed is not asked again on that head |
| The head moves | A new identity. It asks only after its own thirty minutes |
| The code changes on the same head | Nothing. The holder's description stays as read at filing |

A workspace lock serializes the filing and the raise, as it does for the base-repair decision.

**Bound.** The existing caps apply: five open agent-raised requests per filer and twenty per
workspace (`crates/orbit-core/src/app/task/decision/raise/agent.rs`). At most five stop requests are
open at once. A sixth stop keeps its holder and is raised when an answer frees a slot.

## 6. What clears it

| Event | Effect |
|---|---|
| The operator answers | The request is answered, and the holder completes immediately only when the chosen option carries no acts; when the chosen option carries acts, the holder completes only once every act applies, leaving it open if a guard refuses an act (the act row records `Failed`, §7) or while an async act is pending |
| The delivery task leaves `review`: merged and settled, requeued, discarded or blocked | The pass archives the holder with the reason |
| The pull request closes, or its head is no longer the head asked about | The pass archives the holder with the reason |

Each pass reads every open holder. A holder whose delivery task is still in `review` costs at
most one forge read. Archiving is a status move, and a status move supersedes a request bound to
the task's revision, so the request reads `superseded` with no new event.

A stop that clears on the same head needs no rule of its own. When a rerun passes, the pass
merges the pull request, the task leaves `review`, and the holder closes.

## 7. What an answer does

It records the choice and completes the holder as §6 states. The discard option always carries an act, and
the repair option carries a second act only when it is offered (§3: a repairable code, a repair
left, the owner's own delivery run, and an execution plan; [operator acts](../../operator-act/2_design.md);
[ORB-34936] gave the repair and the discard their acts). Because the discard act is always
present, core assigns the `act_request` gate at raise whenever any option carries an act, so a
landing-stop request is always an `act_request`, with one act when no repair is offered and two
when it is: by default one operator press on the command line or the operator's dashboard
answers it and runs the act (§4).

| Answer | The act |
|---|---|
| Repair it in place | `orbit.task.recover` `resume_delivery` on the delivery task and the run the stop was judged on: the operator's source repair. On a run that ended `success`, the operator's call is also the consent to rework that publication: its diagnosis, naming the stop, is the unmet-acceptance evidence, and the policy digest is the one inspected at the press. A claimed follower's delivery is never offered it, as source repair refuses claimed deliveries |
| Discard the candidate and run the task again | `orbit.task.recover` `requeue` with `discard_candidate`: the requeue that closes the pull request and implements fresh |
| Finish it by hand | None. The runbook's step for the code |
| Leave it | None. The stop stays listed in `orbit attention` |

An act calls its tool's own entry point, so every guard on that entry point still decides: the
repair budget and lineage checks, the live-run and candidate checks of the requeue, and the
approval's own binding to the delivery task's revision. A call a guard refuses fails its act
row with the guard's own words, applies nothing, and leaves the holder open to answer again.
Neither act merges anything: the merge keeps its own preconditions, taken by the owner pass or
by hand. By default an agent cannot approve; the approval is the operator's unless an act council is enabled under `[acts]` (§4). The holder's archiving (§6)
supersedes the request as before.

## 8. What this leaves alone

- The `landing_follow_up` entry, its codes and its once-per-code-and-head rule.
- The `review_delivery_stalled` item. A stop that qualifies for that item is
  listed independently of the request.
- The repair act uses the existing `resume_delivery` route and its guards. It is offered for a
  conflict or failed checks with a repair left on the owner's own delivery run (held or succeeded),
  not a claimed follower's, and the task has an execution plan (§3). If that run succeeded, the
  operator's answer is bounded consent to rework the publication as described in §7. The repair budget and tag rules do not change, and a
  resident holds exactly what it held.
- [ORB-34198] and [ORB-34199], which repair what Orbit records about its own recovery push. When
  they land, the head of an incident like #13627 is one the pass accepts, and the stop it raises
  is `required_checks_failed`, not `publication_identity_changed`.
- [ORB-34181], which escalates a warn a resident has restated for three cycles. It is the
  backstop for stops this spec does not reach (§11).

## 9. Delivery

One task, tagged `human-decision-channel`, filed after this spec is accepted. It covers the
rule in §1 and §2, the holder, request and record in §3, the dedup in §5, the close in §6, the
runbook's follow-up table and the attention spec's cross-reference.

**Verification.** Through the public runtime API, with a fixture forge:

- one stop per asking code raises exactly one request after thirty minutes and none before;
- `completion_not_authorized`, a red base and a base hold raise none;
- a second pass on the same head raises nothing, before and after an answer;
- a moved head, a closed pull request and a task that left `review` each archive the holder;
- an expired request is raised again on the same holder;
- one fixture has the shape of #13627 at 09:16Z and recommends the discard.

**Judging it.** Each request leaves its holder, its answer and the delivery task's entry, so the
outcome is read from task history with no new metric. After the first ten: how many were
answered, how many closed by themselves, and which answer was taken. Requests for
`required_checks_failed` with a repair left are the count the deferred resident route waits on.

## 10. Alternatives rejected

| Alternative | Why not |
|---|---|
| Raise the request on the delivery task, under a new gate | An open request there holds the owner pass and a resident's conflict repair (§3). It also needs a new gate, a new binding and a withdrawal path |
| Move the task to `blocked` and use the block request | A blocked task leaves the owner pass's list, so a pull request that turns green no longer merges. It would also admit a resident's source repair of failed checks through the blocked route, which the operator set aside |
| Have the answer apply the act through code of its own | A second path through each act's guards. Built as an act that calls the guarded entry point itself (§7), so no guard is skipped |
| Send `orbit attention` items as notices | Attention is a computed list with no record of what was sent or answered. A request has both |
| Ask at once, with no thirty minutes | A drain with automatic repair takes most red pull requests. Each would raise and close a request first |
| Let a resident repair failed checks | Set aside by the operator; see the [recorded decision](../../resident-orchestrator/4_decisions.md#recover-does-not-repair-a-review-delivery-whose-required-checks-fail) |

## 11. Concerns & Honest Limitations

- **It does not add a reader.** With the operator away and no channel enabled, the request
  waits in the queue.
- **Deliveries without completion authority do not ask.** The owner pass records a stop only for
  a run that could complete. A delivery started to stop at `review`, and every source-repair
  leaf, records nothing when its pull request goes red; it stays an attention item. 79 of the
  4,249 runs stopped at review.
- **Runs held on a hold completion cannot retry do not ask.** The pass leaves them to the hold's
  own next step and records no follow-up. Twelve of the 285 held runs ended on a changed head.
- **Thirty minutes is a proxy.** It reads "no repair was admitted", not "none can be". A drain
  that starts later may still repair the pull request. The request does not block it, and the
  moved head closes the holder.
- **The pass has no deadline of its own.** The owner sweep can skip a workspace for a tick, so a
  request can be later than thirty minutes.
- **It needs a human crew.** With none configured no holder can be filed. The pass logs it and
  the stop stays an attention item.
- **Five at once.** A burst of stops queues behind the filer cap.
- **A holder task per stop.** The task list gains one short-lived human-crew task for each.

**Not checked.**

- How many `landing_follow_up` entries exist, by code, and how long each stood.
- Whether the owner host has a human crew configured.
- The base-state read: taken from the decision routing spec, not from code. The build reads the
  task's base holds alone ([ORB-34235]).
- How the base-repair decision's holder closes when its wait ends unanswered. §6 is designed
  here, not copied.
- Statements about the pass, the caps and request supersession come from one read of the cited
  files. No test was run.

## Task References

- [ORB-34192] — asked for this design after pull request #13627 stayed red for seventeen hours.
- [ORB-34235] — built landing stop requests.
- [ORB-34936] — gave the repair and the discard their acts (§7).
- [ORB-25966] — added the owner landing and its `landing_follow_up` entry.
- [ORB-25510] — added the system-raised owner decision whose shape this reuses.
- [ORB-33806] — designed decision routing and the rule that a wait raises no request.
- [ORB-38938] — removed resident-consensus routing, leaving the operator-owned act route (§4).
- [ORB-38939] — removed the `[consensus]` configuration table (§4).
- [ORB-34198] — records a held run's own recovery push as its publication.
- [ORB-34199] — compiles the workspace after a recovery run's rebase, before it pushes.
- [ORB-34181] — escalates a warn a resident has restated for three cycles.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

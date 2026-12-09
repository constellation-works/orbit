---
type: design
summary: "Spec: a resident holding `recover` starts one diagnosed source-repair leaf for a review delivery whose required checks failed on the authenticated head — once per pull request, inside the shared repair budget — and a repair that fails or is refused goes to the operator as a request"
last_validated: 2026-12-09
title: Spec — Check repair
owner: claude
status: Draft
feature: resident-orchestrator
tags: [resident-orchestrator, review-gate, operator-attention, spec]
related_features: [standing-residents, human-decision-channel, operator-attention, review-gate]
related_artifacts: [ORB-34192, ORB-29981, ORB-26835]
last_updated: 2026-12-09
---

# Spec: Check repair

A resident holding `recover` may start one source-repair leaf for a task in `review` whose
published pull request has failed required checks, when the failure has stood for thirty minutes
on the head Orbit authenticates, the base is green and nothing else is repairing it. The repair
spends one slot of the pull request's shared repair budget. A resident repairs a pull request's
checks once. When that repair fails, or admission refuses it for a reason waiting cannot clear,
the stop goes to the operator as a request and no resident tries again.

**Status.** Draft. The operator has not approved this design and nothing in it is built
([ORB-34192]). Code and documents were read at `63f2c4aeda` (agent-main, 2026-12-08). Figures are
measured unless marked as an estimate. [§12](#12-open-points-for-the-operator) lists what the
operator decides.

## Why This Exists

**The stop today.** `resume_delivery` under `recover` admits a task in `review` only when its
pull request conflicts with its base (`require_resident_review_conflict`,
`crates/orbit-core/src/app/run/resume/source_repair/resident.rs`). The decision that added the
conflict case left every other review-state stop with the operator
([4_decisions.md](../4_decisions.md#recover-also-repairs-a-review-delivery-whose-pull-request-conflicts)).
A failed required check is the commonest such stop. The cycle's wake rule sends it to `refresh`
alone (`would_wake.rs`), and `refresh` changes no source, so a check that fails because of the
candidate has no resident route. The attention item for it, `review_delivery_stalled` with blocker
`failed_checks`, names its next act as "Inspect and repair" with `gh pr view`.

**The incident.** A resident with every right watched pull request #13627 fail its required
checks from 08:46Z on 2026-12-08 until its mandate was stopped at 03:23Z the next day. Times are
UTC, read from the task history of the delivery and from run `jrun-20261208-0737-t1`.

| Time | Event |
|---|---|
| 06:29 | A drain leaf opens #13627 with automatic repair granted |
| 06:35, 07:18, 07:44 | Automatic repairs 1, 2 and 3 of 3 are admitted for failed checks; each pushes a new head |
| 08:16 to 08:43 | A further recovery pass in the same run edits, validates and pushes head `c9f97721` |
| 08:43 | The run's completion step holds: its completion deadline has expired |
| 08:45 | The owner landing records `publication_identity_changed` for `c9f97721`, owner `operator`, in task history |
| 08:46 | Required checks fail on `c9f97721`: the candidate no longer compiles against its base |
| 09:12 | The resident's cycle reads the failure, sees no conflict and posts a notice. It makes no recovery call for this task |
| 10:13 to 02:23 | Fifteen more cycles restate the notice |

**This design would not have repaired #13627.** Two things put it out of reach, for the operator
as much as for a resident. All three repairs of that pull request were spent before the
resident's first cycle, and Orbit gives nobody a fourth (`docs/runbooks/RB-18-stuck-job-runs.md`,
in-place repair). And the run's own recovery push left a lineage source repair does not
authenticate: on 2026-12-09 every operator repair route was refused, and only discarding the
candidate remained ([ORB-34198]). What kept it red for seventeen hours was that the stop asked
nobody: the run ended held, the owner landing wrote a follow-up into task history that no
attention item or request carries, and the resident posted a notice.
[§5](#5-when-a-repair-fails-or-is-refused) and [§12](#12-open-points-for-the-operator) point 2
are the parts that address that.

**Where the widening does act.** A red review pull request with budget left and no repairer
exists wherever automatic repair is not running. Read from the owner host for one workspace,
runs created 2026-11-24 to 2026-12-09:

| Measure | Count |
|---|---|
| Delivery runs (`task_pr_pipeline`) | 4,249 |
| Started with automatic repair and completion | 4,162 |
| Started without automatic repair | 74 |
| Ended `held` | 285 |
| Held on `delivery_completion_budget_expired` | 53 |
| Held on `delivery_head_changed` | 12 |
| Held on `delivery_completion_conflict`, the case `recover` already covers | 7 |

Almost every delivery in that workspace ran under a drain with automatic repair. A keeper's
standing drain has none unless `workflow.standing_drain.auto_fix` is set, and its default is
`false` (`docs/config/03-workflow.md`). So the standing-resident arrangement, a keeper drain
beside a resident shift, is where this route carries weight. How many of the 285 held runs left
a red pull request with budget remaining was not measured: the task histories that hold the
repair ledger were out of reach of the read.

## 1. The rule

A review delivery's blocker is read from the forge at admission and is one of two kinds.

| Blocker | Since | Resident route |
|---|---|---|
| `conflict` | [ORB-29981] | `resume_delivery`, unchanged |
| `failed_checks` | this spec | `resume_delivery`, under the evidence in §2 and the limits in §4 |

Both use the same tool, the same leaf and the same reservation record. The differences are the
ones the blocker forces. A conflict never clears by waiting and each new one is a different
conflict, so it needs neither a stall nor a per-pull-request cap. A failed check can clear by a
rerun, a base fix or a refresh, and a check that fails again after a repair means the repair
failed.

## 2. Admission evidence

Core reads all of this under the task's write lock, before any reservation. A refusal writes
nothing. Rows marked *existing* are today's checks for the conflict case and are unchanged.

| Core reads | Refused when |
|---|---|
| Task status and tags (*existing*) | Not `review`; tagged `security` or `security-review` |
| Open decisions on the task (*existing*) | Any is open, except a final-recovery triage request that already permits recovery |
| The source run (*existing*) | Not the task's own stopped `failed` or `held` delivery run on this host |
| Review policy (*existing*) | Review does not gate merges |
| The pull request's head | Not the head Orbit authenticates for the run (below) |
| Required checks on that head | None failed; or any required check is still pending |
| How long the failure has stood | Less than 30 minutes since the head was last pushed and checked |
| The base branch's required checks | The base is red: the repair belongs to the base, and `refresh` brings its fix in |
| Delivery runs for the task (*existing*) | One is live, claimed or not conclusively stopped |
| The pull request's repair ledger | The shared budget of three is spent; or this head already holds a reservation |
| Resident reservations (§4) | The cycle, the task's 24 hours or the pull request's one check repair is used |

**The authenticated head.** It is the head the run published, advanced through the repair pushes
Orbit recorded for that run's lineage, as today. This spec adds one step: a clean base refresh
that Orbit itself made and audited (`audited_delivery_refreshes`,
`crates/orbit-core/src/app/task/external_merge/refresh.rs`) also continues the chain. Automatic
repair already accepts such a head. The resident route does not, so today a resident that
refreshes a pull request locks itself out of repairing it afterwards, the conflict case included.
The addition applies to both blockers.

**The stall.** Thirty minutes is the threshold at which `review_delivery_stalled` reports the same
failure (`STALLED_AFTER`). One definition serves both. It also orders the repairers: a drain with
automatic repair hands a red pull request back within minutes, so by the time a resident is
admitted the cheaper repair is either live, which refuses the resident, or has declined.

**Settled checks.** A pending required check may be a rerun in progress, and the leaf should be
handed the whole failure. A head with one failed and one pending required check is refused until
the pending one settles.

## 3. The leaf

The leaf is the one `resume_delivery` starts today. It continues the published candidate on the
current base, edits what it needs, runs validation and review where their gates apply, pushes to
the same branch and stops at `review`. It draws the task's own crew. Landing stays a separate
`land` under `merge`.

Two things change for this blocker.

- **Core hands the leaf the observed failure.** Today the leaf's only evidence is the cycle's
  `diagnosis` string. For `failed_checks` core adds the names of the failed required checks and
  the head they failed on, read at admission. The diagnosis stays required and says what the
  failing output shows and what source work remains.
- **The repaired head's result counts.** A leaf that ends at `review` already submits the review
  watch (`task_pr_watch_pipeline`) as its last step. The watch reruns transient infrastructure
  failures within its bound and records one `landing_checks_observed` entry on the task when the
  checks settle. A check repair is done when that entry says `passed`, and has failed when it
  says `failed` (§5).

## 4. Limits

| Limit | Value | Status |
|---|---|---|
| Recovery attempts per cycle | 1, refusals included | existing |
| Resident reservations per task | 1 per rolling 24 hours, across mandates and both blockers | existing |
| Agent time per reservation | 120 minutes, one shared deadline from admission | existing |
| Repairs per pull request, all repairers | 3, shared with automatic repair and operator source repair | existing |
| Resident check repairs per pull request | 1 | new |

The reservation records its blocker so the last row can be counted. The field is additive, and a
reservation written before it existed is read as `conflict`.

The shared budget is not raised for a resident. Three failed in-place repairs are the existing
signal that this pull request needs a different act: a requeue, a rewrite or a human. The
operator has no fourth repair either, and a resident does not hold more than the operator.

## 5. When a repair fails or is refused

**A failed repair.** A check repair has failed when its leaf ends `failed` or times out, or when
the review watch records `failed` on the head it pushed. Core then raises one request on the
task, through the escalation final recovery already writes for a stopped delivery: a summary,
the options and a recommendation. Today final recovery is skipped outright for a resident's
leaf (`crates/orbit-core/src/app/run/final_recovery.rs`), so a failed resident repair leaves a
blocked task or a red pull request and no request. That holds for conflict repairs too. The skip
keeps its meaning, no second recovery agent, and stops being silent. The one-per-pull-request cap
means no resident starts another check repair there.

**A refusal waiting cannot clear.** Three refusals mean the pull request is past what a resident
may do: the budget is spent, the head is not one Orbit authenticates, or the resident's one
check repair is used. Each names its reason and the act that remains. The cycle records the call
as `refused` and raises a request in the same cycle. This is the existing escalation class for
anything outside the grant ([2_design.md §8.1](../2_design.md#81-classes-that-always-escalate));
the cycle reference gains the three reasons by name so a notice is not mistaken for the
escalation.

**A refusal waiting can clear.** A stall not yet reached, a pending check, a red base, a live
repair and the 24-hour reservation all clear by themselves. The cycle records the refusal and
checks again on a later wake.

The requests raised here carry no route of their own. Who reads a request, and which kinds reach
the operator, is decided by
[decision routing](../../human-decision-channel/specs/decision-routing.md).

## 6. Other repairers

**A drain with automatic repair, and the dashboard's Fix PR.** These resume the stopped leaf with
the repair crew pool and the same ledger. The task's write lock orders every admission, a live
delivery run of either kind refuses the other, and the shared ledger bounds the total at three.
A resident does not start automatic repair: that route resumes the leaf with its own completion,
so a leaf started with completion would merge on green, and a resident's merge authority is the
separate `merge` right.

**Refresh.** `refresh` is the cheaper act and comes first when the pull request's head is behind
its base. It changes no source and spends no repair. §2 makes its result repairable.

**A session that pushes to the branch.** An interactive session that repairs a pull request by
hand moves its head outside the recorded chain. The next resident admission refuses it as a moved
head, so a resident does not edit on top of a session's work. Nothing stops the reverse: a
session can push while a resident's leaf is running, and the leaf's lease-guarded push then
fails. Running a resident and an attended unit on one workspace at once is an operating choice
this spec does not police.

## 7. A moved head

A pull request whose head Orbit cannot authenticate is refused, with nothing written. The
candidate on that head has no recorded origin, and a leaf started there would be repairing
changes Orbit never validated or reviewed. Three things move a head: a recorded repair push and
an audited refresh, which the chain follows, and any other push, which it does not.

On #13627 the head was moved by the delivery run itself. Its final recovery resumed from the
commit step, rebased, validated and pushed `c9f97721`, and two minutes later the owner landing
compared that head with an earlier one and recorded a changed identity. Source repair refused
the same lineage to the operator the next day. That is a defect in what Orbit records about its
own pushes, not a case for a wider resident rule. [ORB-34198] repairs the record, and [ORB-34199]
has a recovery run compile after its rebase before it pushes. When [ORB-34198] lands, such a head
is one the chain follows and this spec's admission reaches it with no further change.

## 8. What stays the operator's

| Stop | Why |
|---|---|
| A `security` or `security-review` task | Unchanged: source changes to it need the operator's authorization |
| A head Orbit cannot authenticate | The candidate's origin is unknown (§7) |
| A spent repair budget | In-place repair has failed three times; what remains changes the delivery (§4) |
| A second check repair of one pull request | A repeat after a failed repair is a loop (§5) |
| A delivery whose run succeeded at `review` | Reworking a successful publication needs the operator's rework consent; no observed need yet (§13) |
| An open decision on the task | Unchanged |
| Answering the request a failed repair raises | Unchanged, apart from what `answer_triage` already permits |
| Reconciling a reservation whose run never started | Unchanged |

`breaking-change` does not exclude a task. The tag records the release impact of a change that
was approved with it. A resident holding `dispatch` may already start the leaf that writes such a
change, and the repaired head passes the same review gate, whose reviewer confirms the breaking
line.

## 9. What this leaves to other tasks

- [ORB-34176] routes a cycle to `requeue` when `resume_delivery` refuses a blocked task that
  stopped before push. This spec touches review tasks only.
- [ORB-34181] escalates any warn a resident has restated for three cycles. §5 covers the stops
  core can name at the moment of refusal; [ORB-34181] is the backstop for the rest.
- [ORB-34177], [ORB-34178], [ORB-34179] and [ORB-34180] cut the cost of idle cycles, record
  cycle spend, restore continuity and fix the notice tool's schema. None changes authority.
- [ORB-34191] gives an operator session a tool to stop a mandate.

## 10. Delivery

Nothing is filed until the operator approves this spec. Each slice is one task tagged
`resident-orchestrator`.

1. **Admission.** The blocker read, the evidence in §2 with the refreshed-head step, the limits
   in §4 with the blocker on the reservation, the failed check names in the leaf's evidence, the
   wake rule (`failed_checks` wakes `recover` as well as `refresh`), the attention item's next
   act, and the cycle references, the authority spec and the runbook.
2. **Failure.** The request a failed resident repair raises: its leaf failed or timed out, or
   the review watch recorded `failed` on the head it pushed (§5).
3. **The stop asks.** Only if §12 point 2 is approved.

**Verification.** Slice 1 is checked by an admit-and-refuse matrix through the public runtime
API: one admitted case and one case per refusal row of §2 and §4, each refusal asserting that
nothing was written. One fixture has the shape of #13627 at 09:12Z (three admitted repairs, a
held run, a red head) and must be refused for the spent budget.

**Judging it.** Each check repair leaves a resident reservation with blocker `failed_checks` and
a `landing_checks_observed` entry for the head it pushed, so its outcome is read from task
history with no new metric. After the first ten, fewer than five ending `passed` is the signal to
bring the route back to the operator.

## 11. Alternatives rejected

- **Keep it operator-only and rely on escalation.** Escalation gets a human to start the repair a
  bounded leaf could have started hours earlier. It stays the route for everything §8 lists.
- **Repair only mechanical failures: build, lint, goldens.** Core cannot tell them apart. A
  repository's required check can bundle build, lint and tests in one job, and a failing test may
  be either kind. The review gate, not the failure's name, is what bounds a bad repair.
- **Admit it under `recover` with the conflict rule's guards alone.** A check can clear by itself
  and can fail again after a repair. Without the stall, the settled-check rule and the cap, a
  resident would repair flaky checks and retry failed repairs daily.
- **Let the resident start automatic repair instead.** It is cheaper per attempt. It was set
  aside for the completion mismatch in §6, and because a workspace that wants automatic repair
  turns it on for the drain; the resident's route is for what that leaves.
- **A separate right.** `recover` was widened in place twice before. A new right would split one
  blocker read across two grants.

## 12. Open points for the operator

1. **The budget.** This spec keeps a resident inside the shared budget of three, so it would not
   have repaired #13627. The alternative gives a resident one diagnosed repair after the three
   are spent, which would have. Recommended: keep the budget. The operator has no fourth repair
   today, and the acts that remain after three failures are a requeue or a rewrite.
2. **A stop that asks.** When the owner landing leaves a review pull request unmerged it already
   writes a `landing_follow_up` owned by `operator`, with a code for failed required checks, a
   conflict or a changed identity. It goes only into task history. Recommended: approve slice 3,
   in which that follow-up raises one request per pull request and head when no repair can be
   admitted. This is the change that addresses the seventeen hours, and it does not depend on a
   resident being present.
3. **The stall.** Thirty minutes, shared with the attention item. Recommended as is.
4. **The cap.** One resident check repair per pull request, for good. Recommended as is; the
   alternative is one per rolling 24 hours, which lets a standing shift retry daily.
5. **`breaking-change`.** Not excluded (§8). Recommended as is.
6. **Existing grants.** A mandate that holds `recover` gains this route when slice 1 lands, with
   no new grant, as it did for conflicts and claims. Recommended as is: both mandates that held
   `recover` on 2026-12-08 have ended.

## 13. Concerns & Honest Limitations

- **It does not fix the incident it came from.** See Why This Exists. Point 2 of §12 is the part
  that would have changed that night, and only by asking sooner: with the operator away, a
  request still waits for whoever may answer it.
- **Its frequency is not measured.** The count of red review pull requests with budget left and
  no repairer was out of reach. The route may be used rarely while drains carry automatic repair.
- **A flaky test costs one repair.** The watchers rerun transient infrastructure failures, but
  core cannot tell a flaky test from a real failure. The stall and the cap bound the waste at one
  leaf per pull request.
- **A resident's own dispatch is not covered.** A leaf that succeeded at `review` and whose pull
  request then went red has a `success` source, which the resident route does not admit. The
  review watch records the failure and repairs nothing. 79 of the 4,249 runs stopped at review.
  It is left out until the case is observed.
- **The leaf is the expensive repair.** It draws the task's crew and runs validation and review
  again. For a hard task that is a full review round to fix what may be one line.
- **Two unverified readings.** That a clean refresh head is refused on the resident route today
  was read from code, not reproduced. That the task's write lock closes every start race between
  a resident leaf and an automatic repair was not tested; the automatic repair re-checks for a
  live delivery at start outside that lock.
- **A failed start still costs a day.** A reservation whose run never starts keeps its slot and
  its 24 hours, and only the operator can reconcile it. Unchanged by this spec.

## Task References

- [ORB-34192] — asked for this design after a resident left pull request #13627 red
- [ORB-29981] — let `recover` repair a review delivery whose pull request conflicts with its base
- [ORB-26835] — added the `recover` right and its limits
- [ORB-34198] — records a held run's own recovery push as its publication, so the pull request stays repairable
- [ORB-34199] — compiles the workspace after a recovery run's rebase, before it pushes
- [ORB-34176] — routes a cycle to `requeue` for a blocked task that stopped before push
- [ORB-34177] — skips the model launch on an unchanged heartbeat
- [ORB-34178] — records tokens and cost on resident cycle runs
- [ORB-34179] — makes a mandate's continuity preference take effect
- [ORB-34180] — states the notice tool's limits in its schema
- [ORB-34181] — escalates a warn a resident has restated for three cycles
- [ORB-34191] — gives an operator session a tool to stop a mandate

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

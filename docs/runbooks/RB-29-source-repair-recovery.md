---
id: RB-29-source-repair-recovery
type: runbook
summary: Reconcile a source-repair reservation stranded before run admission and recover a cancelled, superseded, or footprint-held published source repair.
reader: "an operator whose source-repair reservation was stranded or whose published repair run was cancelled"
question: "how do I recover a stranded or cancelled source repair?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: [ORB-18166]
last_validated: 2027-01-01
created_date: 2026-12-10
---

# Recover a stranded or cancelled source repair

Inspect the run before recovering a stranded source-repair reservation or a published delivery or repair run that was cancelled, superseded, or held for its footprint. Use this when the source repair did not finish and no live run is still working on it.

```sh
orbit run show <run-id>
```

`<run-id>` is the publishing run. A reservation is the attempt the host records against the repair budget before a run starts. A footprint is the task's files, which other tasks can lock. [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run) covers the other `orbit run` views.

**On this page**

- [Choose your case](#choose-your-case)
- [A source-repair reservation stranded before run admission](#a-source-repair-reservation-stranded-before-run-admission)
- [A cancelled published source repair](#a-cancelled-published-source-repair)
- [A stopped repair attempt on the same published head](#a-stopped-repair-attempt-on-the-same-published-head)
- [When the host refuses](#when-the-host-refuses)
- [Related](#related)

## Choose your case

| If | Go to |
|---|---|
| A reservation was saved, but no run was admitted, because the plan was empty or a placeholder. | [A source-repair reservation stranded before run admission](#a-source-repair-reservation-stranded-before-run-admission) |
| A published delivery or repair run was cancelled, superseded, or held for its footprint. | [A cancelled published source repair](#a-cancelled-published-source-repair) |
| An explicit source repair held before its `pr_open` step succeeded, for example on GitHub quota. Inspection refuses it. | [An explicit source repair held before `pr_open` succeeded](../config/30-validation-holds.md#an-explicit-source-repair-held-before-pr_open-succeeded) |
| A repair attempt already linked to the published head stopped before it changed anything, for example because its crew could not start or `worktree_setup` failed on a stale pilot. | [A stopped repair attempt on the same published head](#a-stopped-repair-attempt-on-the-same-published-head) |

## A source-repair reservation stranded before run admission

Before you submit source repair, author the task's real execution plan through normal task updates. A blocked or review task cannot enter `in-progress` with an empty plan or the unauthored-plan placeholder. Source repair now checks these lifecycle prerequisites first, before it reserves an attempt, charges the repair budget, changes task state or submits a worker. Lifecycle guards remain in force.

An older binary may have saved `source_repair_reserved` before it refused that transition. An ordinary submit cannot reuse the old consent after the plan changes. A new key cannot spend another attempt on the same head.

On the owning host, an authenticated operator can reconcile this **unbound** reservation, one not yet bound to a run, explicitly:

1. Preserve the original request, reservation and receipts. Leave the original publishing run, stopped successors, PR and branch untouched.
2. Correct only the missing or placeholder plan, through a legitimate task update.
3. Inspect the original publishing run again:

   ```sh
   orbit tool run orbit.run --input '{"action":"resume","id":"<run-id>","source_repair":{"action":"inspect","task_id":"<task-id>"}}'
   ```

   Review its fresh `binding`, `review`, `policy_digest`, immutable `reservations` and `reservation_digests`. The last is a map from original request key to payload digest.
4. Submit `action: reconcile` through the same operator `orbit.run` action `resume` route. This is a new authorization of the corrected plan, not a retry of old consent.
5. Supply the **original** request key, its `reservation_digest`, the fresh binding, and the original diagnosis, unmet-acceptance evidence and policy digest, in this shape:

```json
{
  "action": "resume",
  "id": "<original-publishing-run>",
  "source_repair": {
    "action": "reconcile",
    "task_id": "<task>",
    "request_key": "<original-key>",
    "reservation_digest": "<reservation_digests[original-key] from inspect>",
    "binding": "<fresh binding object from inspect>",
    "policy_digest": "<unchanged current digest from inspect>",
    "diagnosis": "<original diagnosis>",
    "unmet_acceptance": "<original unmet-acceptance evidence>"
  }
}
```

Replace the binding placeholder with the object that inspect returned. For successful or kept inline publications, both rework fields remain mandatory. Those fields are `unmet_acceptance` and `policy_digest`. Include the original `diagnosis` as well.

The host accepts only a correction of an empty or placeholder plan. Every other meaning field must still match. So must the original source, head, PR and lease, the complete stopped lineage, the policy, the authenticated actor and the provenance. A reservation without its original full policy digest cannot show unchanged policy, so it refuses. A valid earlier plan cannot be replaced this way.

Changed or uncertain evidence refuses without starting work or altering the reservation.

### What reconciliation records

The `source_repair_reconciled` event is appended to history and never edited. It keeps the original reservation and the fresh authorization. It keeps the original key, payload, history and budget charge. Original completion deadlines and receipts are untouched.

The run uses the fresh binding and freshly captured review admission. It stays `completion: review` with `auto_fix: false`. It owes current native validation, review and hosted checks, and it reuses the same PR.

### After a lost reply

Replay the identical reconciliation payload. Do this even if inspection is no longer available, because the admitted worker rebound the task.

Concurrent requests and interrupted worker-start replies resolve the same run. They never launch another worker or add another reservation or charge.

If the original reservation already admitted a run, replay its original submit payload instead. Reconciliation does not restart a stopped attempt.

Missing, contradictory, ambiguous or truncated run-link evidence refuses safely.

### What this recovery never does

No raw store or receipt edit, plan rollback, candidate discard, replacement PR, merge or deploy is part of this recovery.

## A cancelled published source repair

A cancelled or superseded run is recovered by inspection and resubmission, described below. A footprint-held run needs no action unless its holders keep the locks, as described under that case.

Generic resume cannot restart an operator source-repair attempt. An operator source-repair admission authorizes one attempt.

### Recover by inspection and resubmission

> **Do not** reconstruct checkpoints, fabricate a cancellation, clear the newer run link, or restart the replacement. A change to any run in the chain invalidates the binding.

1. Stop any newer attempt before inspection. Inspection refuses while a live run in the chain remains.
2. Inspect the cancelled publishing run with the command below, using its `id`. For a publication requeued before preservation bindings, inspect the older publishing run instead.

   ```sh
   orbit tool run orbit.run --input '{"action":"resume","id":"<run-id>","source_repair":{"action":"inspect","task_id":"<task-id>"}}'
   ```

3. Review the returned original head, branch, PR and successor binding.
4. Submit that exact binding with a new `request_key` and a diagnosis of the remaining work. This authorizes another attempt.
5. If the submission reply is lost, replay the identical request key and payload.

### An older publication requeued before preservation bindings

Use explicit source repair against the original publishing run. Stop any newer attempt before inspection. Inspection also accepts an owner-local failed source with a durable applied final-recovery requeue.

A refusal that reports no publication evidence for the predecessor does not identify that predecessor as the publisher. Select the older publishing run from `orbit.run` action `list` and inspect it explicitly.

If the task now names a newer replacement, inspection records the stopped successor chain in `binding.superseded`: `run_id` is the current successor binding (the task's current run), and `digest` covers the complete stopped successor chain and its checkpoints. Every owner run that bound the task after the publishing run contributes to that digest. Each run in that chain is cancelled, failed before producing source, or held before producing source. A failed run that reached implementation is a resume candidate instead. [RB-51](./RB-51-source-repair-recovery-checks.md#superseded-chains) gives the conditions for each kind.

### A published repair cancelled after it published a new head

If a repair publishes a new head on the original PR and is then cancelled while its task is still in review, inspect the cancelled repair run with the command above, using its `id`. Then submit the fresh binding with a new `request_key` and a diagnosis of the remaining work. This authorizes another attempt.

Inspection needs the cancelled run's successful `pr_open` checkpoint. A cancelled repair run that pushed without one is refused with `source lacks pr_open evidence`.

Requests for an already reserved published head are refused. Cancelled attempts keep their charge against the shared per-PR repair budget.

### A requeue that kept its publication

A transient completion-observation failure can requeue an owner-local task whose candidate is already published. The next admission adopts that published branch and pull request when the checks in [RB-51](./RB-51-source-repair-recovery-checks.md#which-published-head-a-recovery-keeps) pass. It skips implementation when the candidate applies cleanly.

Current validation, review and completion policy still apply, and old successful checks confer no approval. Conflicts need repair. If the admission refuses, use the inspection steps above.

### A footprint-held run

A footprint-held run is a hold, not a failure. If the locks stay held past the gate's wait (`max_wait_seconds`, default one hour), the agent is refused with `footprint_unavailable`, naming the holders. No editor started.

The run ends `held` under that code. Its published branch and pull request are untouched. The task returns to the backlog (`footprint_unavailable_requeued`) for a later admission, once the holders release their files.

In a PR-mode workspace, `orbit run readiness` and the dashboard show the task as eligible. They show `resuming published delivery (PR #N)`, and `published_delivery` in JSON, even while another task holds one of its files.

An operator's explicit ship (`operator_readiness_override`) lets that run edit beside the holders. The gate then records a `readiness_overridden` event naming the holders it overrode. A shipped run skips the wait. [RB-51](./RB-51-source-repair-recovery-checks.md#footprint-holds) has the mechanics.

Nothing needs an operator unless the same holders keep the locks across admissions. The other exception is a held run that had already pushed or opened a pull request itself. In that case the next run refuses, as for any newer publishing attempt.

A run that stops while it waits is different. Its refusal (`run stopped while … waited`) carries no code and still fails.

A held run that adopted the publication may have recommitted the unchanged published patch. Automatic adoption accepts that tip only in the case [RB-51](./RB-51-source-repair-recovery-checks.md#a-recommitted-publication) describes. Green requeue and explicit source repair never accept it.

### A stopped, escalated publication with a blocked-publication receipt

A stopped, escalated owner publication can be inspected when its terminal hook recorded a blocked-publication receipt. Inspection checks the original PR, branch and remote lease. Submission needs fresh validation and configured review. It grants no merge approval, and source receipts stay unchanged.

A direct final-recovery requeue suppresses the terminal hook. Completion-preservation receipts cannot substitute for blocked-publication evidence.

A kept inline publication uses green requeue or fresh explicit repair, as [An escalated run that published its own pull request](./RB-27-requeue-published-candidate.md#an-escalated-run-that-published-its-own-pull-request) describes.

### A resumed run whose repair the terminal hook published

A generic resume can end this way. Its own final-recovery repair was refused at the commit boundary, then its terminal hook pushed that repair and opened or kept the PR. Inspect the stopped resumed run, not its checkpoint owner.

The returned `binding.checkpoint_owner` names the owner and digests its run, steps, checkpoints and definition. Submit that binding as usual. A changed owner invalidates it before admission, and the admitted run refuses before any source effect.

The new run adopts the same branch and PR and revalidates the candidate from scratch. Source and owner receipts stay unchanged.

### After a replacement push

After a confirmed source-repair replacement push, publication can wait for PR metadata that still names the previous head. The wait is bounded: three re-reads, five seconds apart, or 15 seconds in total. Settling only reads. It cannot push again or create a PR.

A later exact candidate read can reconcile an exhausted wait without repeating the push. Inspect the task history's `source_repair_publication_observed` entries to see the waits and convergence.

If GitHub quota refuses the read, the run waits for the reset and continues from the pushed head. Leave it running. See [waiting for GitHub quota](./RB-51-source-repair-recovery-checks.md#waiting-for-github-quota).

If publication refuses the PR identity after pushing, inspect the task history's `source_repair_publication_refused` entries. A diagnostic record does not authorize a retry, a replacement PR, a merge or a change in completion policy. Reconcile it against the reservation and the exact publication before any further operator action. The refusal still forbids creating or replacing the PR. [RB-51](./RB-51-source-repair-recovery-checks.md#refused-pr-identity) lists the fields each record holds.

### When admission stops

A missing task-meaning binding (the record tying the publication to the task), a changed task or head, an incomplete publication, a foreign source, or an ambiguous association stops admission. It never authorizes fresh replacement implementation for that known publication.

Reconcile a merged or closed PR, or an uncertain merge intent, explicitly before you try again.

### After a discard

An operator discard (`--discard-candidate`) of a publishing run keeps governing after attempts that stopped without publishing. No second discard is needed.

The next run implements fresh, reusing neither the discarded head nor its PR, only when the host records prove the whole chain. Otherwise the legacy refusal applies, and the candidate must be reconciled explicitly. [RB-51](./RB-51-source-repair-recovery-checks.md#discarded-candidates) lists the conditions. A new publication after the discard goes through the normal adoption checks.

## A stopped repair attempt on the same published head

A repair attempt is the reservation `source_repair_reserved`, its link `source_repair_linked` and the repair run they name. When that run stops without publishing a new head, for example because its crew's `[crews.<name>] env` source was unset where it launched or `worktree_setup` failed on a stale pilot, the attempt is spent and the head is unchanged.

Submit now preflights both task-pilot freshness (and pilot admission holds) and crew environment readiness before any reservation, repair-budget charge, task readmission, or worker launch. If a pilot assessment is stale, refresh it while the task stays in `review` with `orbit task repilot <task>` (or MCP `orbit.task.recover` action `repilot`) and resubmit — nothing was reserved, so the same key and binding remain usable. If a crew's env source is unset or empty, export the named source in the launching shell, add it to the owner's `~/.orbit/clock.env` (mode 600), or select another crew for the task, then submit again.

When a `source_repair` run stops (`failed`, `timeout`, `cancelled`, or `interrupted`) before `worktree_setup` creates a checkout, run finalization automatically returns a task readmitted from `review` back to `review` (`source_repair_pre_worktree_failed` or `source_repair_pre_worktree_stopped`) and restores its standing `completion_hold` as it was, instead of stranding the task `in-progress` or dropping completion markers.

To recover an already-stranded `in-progress` task, a `review` task whose `completion_hold` continuity was cleared by a stopped pre-worktree failure (before automatic restoration), or a `blocked` task after a stopped `source_repair` whose original published PR head is unchanged:

1. **Preserve the evidence.** Leave the original publishing run, the stopped repair run, the PR, the branch and the history entries `source_repair_reserved` and `source_repair_linked` as they are. Never edit a receipt, ledger or binding. Read them with `orbit run show <repair-run-id>` and the task history.
2. **Recover task state and `completion_hold` continuity explicitly (idempotent).** On the owning host, run `source_repair` `action: "recover"` against the **original publishing run**:

   ```json
   {
     "action": "resume",
     "id": "<original-publishing-run>",
     "source_repair": {"action": "recover", "task_id": "<task>"}
   }
   ```

   `recover` verifies the conclusively stopped repair run and unchanged PR head, returns a stranded `in-progress` (or unreplaced-PR `blocked`) task to `review`, and restores its `completion_hold` as it was, without re-evaluating it, while keeping the original PR, branch, head, explicit `hold`, historical `completion_held` evidence, and repair budget charge intact. Replaying `recover` writes no duplicate decision and spends no budget.
3. **Fix the cause** the stopped run names (for example, refresh a stale pilot in `review` with `orbit task repilot <task>`, or fix an unset crew source reported by `orbit doctor`).
4. **Retry on the same head only when authenticated as pre-worktree or `blocked_adoption_conflict`.** Replaying the identical request key returns the stopped run and never starts it again. A new `request_key` for the same PR and head is refused with `this published head already has a repair reservation`, except when the existing reservation ended in either:
   - an authenticated **pre-worktree failure** (`failed` or `timeout` owner-local `source_repair` run with zero worktree/post-worktree checkpoints, zero post-worktree step starts, zero retained checkout/candidate, and no candidate handoff; a `cancelled` or `interrupted` run keeps its head reservation); or
   - an authenticated **`blocked_adoption_conflict`** run (which never started implementation and left the head unchanged).

   In both cases, a fresh `request_key` for the same PR and head may be reserved within the PR's shared repair budget of three: inspect the original publishing run (or the failed `blocked_adoption_conflict` repair run) and submit the fresh binding. Every post-worktree stopped repair attempt that published no new head stays refused on the same head and needs a moved head or a discard. Reconciliation covers only a reservation that never admitted a run, and generic resume refuses an operator repair run, which authorizes one attempt.
5. **Pick the recovery route from the stopped run's own handoff receipt when not using same-head `source_repair`.** `orbit task requeue` reads only the stopped repair run named by the task's current run link, so only a stopped repair run that recorded a `blocked_failure_pr` or `blocked_conflict_pr` `pr_failure_handoff` receipt is recoverable that way: once its final recovery has blocked the task, `orbit task requeue <task-id> --reason '<cause fixed>'` returns it to `backlog` with its publication preserved, and the next run adopts the same branch and PR through the stopped repair run's own handoff receipt. See [Requeue a failure-handoff task onto its published candidate](./RB-27-requeue-published-candidate.md#requeue-a-failure-handoff-task-onto-its-published-candidate). A stopped repair attempt that recorded `blocked_adoption_conflict` or `no_candidate` records no PR handoff, so `requeue` refuses as an unbound publication (`the task has a pull request or preserved candidate on record that its stopped run's handoff does not bind ...`): recover it with `source_repair` `action: "recover"` and a fresh explicit `source_repair` `request_key` as in steps 2–4 within the shared repair budget of three. The requeue writes no new repair reservation and refuses while a run, linked run or execution claim is live. If the head moves later, inspect the publishing run and submit a new key for the new head, as in [A published repair cancelled after it published a new head](#a-published-repair-cancelled-after-it-published-a-new-head).

The budget never resets. The stopped attempt keeps its charge against the PR's shared repair budget of three, and a PR that has spent all three gets no further explicit repair. The live-writer guards still apply: inspection, recover, and submit refuse while any run, pull claim or unsettled execution claim holds the task. Current validation, review and completion policy still apply to the next run.

### Review-only `completion_hold` continuity across stops and recovery

When a managed `source_repair` run (operator or resident) readmits a held `review` task, the task's unresolved `completion_hold` stays visible on `completion_hold` while `in-progress`, and original `completion_held` history is preserved. A carried hold is dropped only when the rules were evaluated on the changed files of an exact head and an exact base commit and none matched. A branch name, and the local or tracking ref behind it, is never that base.

| Return to `review` | The hold |
|---|---|
| Stop before `worktree_setup`, `recover`, final recovery | Kept as it was; nothing is evaluated. |
| `pr_promote` and the check after `landing_push` | Evaluated on the base commit `sync_base` pinned and the published head; kept without that pair. |
| A person or command returning a stopped repair task | Evaluated when the live pull request, the remote base and the local base agree; otherwise kept, marked unverified if the proof disagrees. |
| Cancelled run whose delivery landed | Evaluated on the landed commits; kept when no `paths` rule reads them, and marked unverified if they cannot be established. |

Before a before-landing reviewer follow-up (`landing_push`) advances the pull request branch, Orbit records a durable pending gate (`completion_hold_pending`) so an interruption between push and reassessment stays fail-closed, and replays reconcile idempotently against verified `pr_auto_fix_pushed` evidence. If a process or store failure occurs after the remote write succeeded and before `pr_auto_fix_pushed` was persisted, replay refuses without pushing again or fabricating authorship, keeping `completion_hold_pending` active; once the repair run has stopped, an operator inspects the live pull request and reconciles the gate idempotently through `source_repair` `action: "recover"` with `"reconcile_observed_head": "<head-sha>"` and `"disposition": "<inspection rationale>"`, which records `observed_publication_operator_disposition` provenance without minting `pr_auto_fix_pushed`. A resolved or unrelated hold never comes back, and a prior head's approval is never inherited for a changed head.

#### Who can release a carried hold

A held task that moves into `blocked` or `backlog`, straight from `review` or after a source-repair readmission, keeps the unresolved hold through every such move, including one recorded by a history event Orbit does not recognize. `completion_hold` does not show it there; returning the task to `review` restores or re-evaluates it, as in the table above.

Only a person releases it: their own status change or forced move into `blocked` or `backlog`, their `orbit task requeue`, or their candidate discard. So requeuing a held task as in step 5 above releases its hold when a person runs it. The same events recorded by an agent session (even one with operator authority), a job run, a routine or no identified actor keep it. On a dashboard started with `--operator`, a person's press counts as that person's, also when the server has no terminal (the server records its OS user). A dashboard write that names a `model` is an agent's and keeps the hold.

`done`, `archived` and `rejected` end the hold. So does a move into `in-progress` that is not a source-repair readmission, including a resumed repair or a drain starting a `backlog` task. Check the hold before either happens.

## When the host refuses

Inspection and admission refuse when they cannot prove the publication. Each row below is one refusal. [RB-51](./RB-51-source-repair-recovery-checks.md#refusals-at-inspection) gives the full list and the reasons.

| Refusal | Meaning |
|---|---|
| A run in the chain is missing, live, foreign, claimed, unsettled or candidate-producing. | Inspection refuses. Stop any live attempt, or resume or discard a candidate-producing run explicitly. |
| The publishing run is older than the task's 64 most recent runs. | Inspection refuses. Do not reconstruct the chain. |
| The task's PR references disagree with the publication. | Recovery refuses, even beside a matching reference. |
| Review, validation or publication evidence is missing, failed or inconsistent. | Recovery refuses. A local or remote head change alone never authorizes it. |
| The published branch moved with no recorded provenance. | The move is refused as drift. |
| Changed or uncertain reconciliation evidence. | Refused without starting work or altering the reservation. |
| The task's crew reads an env source that is unset or empty where the request was made. | Submit refuses before any reservation, charge or readmission, naming the crew and source. Export the source or select another crew. |

## Related

- [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run): start here for run states and logs.
- [Repair or rework a published pull request](./RB-28-source-repair-published-pr.md): the base inspect-and-submit protocol.
- [Requeue a blocked task onto its published candidate](./RB-27-requeue-published-candidate.md): requeue routes for a published candidate.
- [Why the host refuses a source-repair recovery](./RB-51-source-repair-recovery-checks.md): the checks behind each refusal and adoption.

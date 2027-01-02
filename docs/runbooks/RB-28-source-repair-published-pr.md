---
id: RB-28-source-repair-published-pr
type: runbook
summary: Authorize explicit source repair or bounded rework on an open pull request from a kept inline failure, a successful unmerged run, or a held run.
reader: "an operator authorizing source edits on an already published pull request"
question: "how do I inspect and submit explicit source repair for a published pull request?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: [ORB-18166]
last_validated: 2027-01-01
created_date: 2026-12-10
---

# Repair or rework a published pull request

Stop all delivery attempts on the task, then inspect the original publishing run with the `source_repair: inspect` command below before repairing or reworking an open, unmerged pull request from a stopped delivery run.

```json
{
  "action": "resume",
  "id": "<original-publishing-run>",
  "source_repair": {"action": "inspect", "task_id": "<task>"}
}
```

`<task>` is the task ID. `<original-publishing-run>` is the run that published the pull request, not the newest run for the task. [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run) shows how to find it.

**On this page**

- [Choose your case](#choose-your-case)
- [Repair a kept inline publication after completion expired](#repair-a-kept-inline-publication-after-completion-expired)
- [Explicit rework of a successful unmerged publication](#explicit-rework-of-a-successful-unmerged-publication)
- [Repair a held run's published candidate](#repair-a-held-runs-published-candidate)
- [Recorded case: ORB-19689 and PR #6851](#recorded-case-orb-19689-and-pr-6851)

## Choose your case

Find the row that matches the run's state, then follow its section. These terms recur below:

- **Owner-local**: the run executed on the host that owns the task.
- **Candidate**: the committed change that the run published.
- **Final recovery**: Orbit's recovery step for a stopped run. It decides what happens to the task.
- **Completion budget**: the absolute time allowed for a run's completion. It is kept across the run's retries.
- **Auto-fix**: an automatic repair attempt Orbit makes on a red pull request. Each PR has a shared budget of three.
- **Held**: the run stopped without failing, for example at `complete_pr` while required-check evidence was unavailable.
- **Lease**: a push that succeeds only if the remote branch still has the head you expect.

| If the publishing run | Go to |
|---|---|
| Published through its own host steps, its completion budget expired, and its candidate needs repair. | [Repair a kept inline publication after completion expired](#repair-a-kept-inline-publication-after-completion-expired) |
| Fixed a candidate failure in final recovery, then escalated while the base was red. The fix is uncommitted in its checkout. | [Adopt final-recovery edits left in the publisher's checkout](#adopt-final-recovery-edits-left-in-the-publishers-checkout) |
| Had final recovery resume it in place, then failed again at completion. | [Final recovery resumed in place, then failed again](#final-recovery-resumed-in-place-then-failed-again) |
| Succeeded and published, but leaves an acceptance criterion unmet, such as a hosted Check over its runtime. | [Explicit rework of a successful unmerged publication](#explicit-rework-of-a-successful-unmerged-publication) |
| Ended `held` after publication, for example at `complete_pr`. | [Repair a held run's published candidate](#repair-a-held-runs-published-candidate) |

## Repair a kept inline publication after completion expired

Use `orbit.run` action `resume` with `source_repair` on the owning host when the run published through its own host steps but its candidate needs repair. This works with red hosted checks and an expired completion budget. It grants one new repair attempt on the original branch and PR.

It neither renews the old completion deadline nor resumes the old completion authority.

### Inspect and submit the repair

1. Stop all delivery attempts first.
2. Select the **original publishing run** explicitly, even when the task now names a later failed attempt with no publication.
3. Identify that run with `orbit.run` action `list`, and with the original run's checkpoints and failure receipt. Do not pick the newest run merely because it is the current binding.
4. Inspect with this command:

   ```json
   {
     "action": "resume",
     "id": "<original-publishing-run>",
     "source_repair": {"action": "inspect", "task_id": "<task>"}
   }
   ```

5. Review `binding`, `review` and `policy_digest` in the reply.
6. Submit the exact objects with the [bounded rework payload](#explicit-rework-of-a-successful-unmerged-publication). Use this original run's `id`, a fresh `request_key`, a concrete `diagnosis`, and `unmet_acceptance` evidence that names the failed check and the published head.

Keep the task specification unchanged. A changed scope needs separate reconciliation. The operator's testimony authorizes the repair. Inspection does not certify the diagnosis or waive hosted checks.

### What inspection checks

Inspection needs all of these:

- A conclusively stopped, owner-local, single-task publisher with settled final recovery. The in-place shape in [Final recovery resumed in place](#final-recovery-resumed-in-place-then-failed-again) is the other option.
- A kept-publication receipt that names that run, the task and the unchanged task specification. The receipt is scope and preservation evidence, not a publication or validation certificate.
- Successful host checkpoints for the original commit, preparation, synchronization, review corrections, push and PR. They must authenticate the published head P and the candidate.
- An origin repository and a current open, unmerged PR that match the bound identity, with automatic merge disabled.
- A remote branch and PR that name the bound branch, with both heads equal to P exactly. A base-only merge is the exception, below.

Missing, contradictory or ambiguous evidence refuses before any source effect. No replacement PR is created.

### Reviewer corrections with no required commands

A review correction's host revalidation normally needs a passing check that binds the reviewed head and the publication branch. When `workflow.required_validation_commands` is empty, the revalidation runs nothing and records `skipped_no_required_commands`. That is not a passing check. Inspection accepts it only when all of these hold:

- The current required list is still empty. If the workspace now requires commands, the correction stays refused, because they never ran on it.
- The checkpoint lists no command and no receipt.
- Its `owned_paths` are exactly the paths the settled correction changes from its implementation head.
- Any recorded `tested_head`, `branch` and `base_sha` name the reviewed head, the publication branch and the synchronized base. A recorded head without a branch refuses.

Checkpoints written before the skip recorded its head name neither head nor branch, as in ORB-35175 and its PR #358. Their identities come from the authenticated settlement, the publication checkpoint's branch, head and lease, and the origin branch and PR head. Every other reviewer-correction check still applies. If one fails, inspection refuses and names the disagreement, and the publication stays held for an operator decision.

### Base-only merge and the local branch

Explicit operator source repair can authenticate a **base-only merge** commit M on the remote branch and PR head. M is a two-parent merge. Its first parent is P. Its second parent is an advancing commit on the first-parent lineage of `origin/<base_branch>`. Its tree must be clean and equal to `git merge-tree --write-tree --no-messages P M^2`. The task specification must be unchanged, and nothing may be discarded since the source started.

For a verified base-only merge:

- `binding.head_sha` is M, the remote lease.
- `binding.candidate_head_sha` is P.
- `binding.base_only_merge` binds `(P, M^2, M^{tree})`.
- The local branch must be at P or M.

Normally the retained local branch also points to P. It may instead point to an unpublished candidate tip T. That is allowed when the source run's current host-certified clean base-chase checkpoints form an unambiguous chain from P to T, and T still contains the last chase's target base. The binding records T as `candidate_head_sha`, and publication uses a lease on P. Any other local branch movement is refused.

A dirty retained checkout also needs explicit reconciliation. Adopt its edits, as described in [Adopt final-recovery edits](#adopt-final-recovery-edits-left-in-the-publishers-checkout), or discard them.

### Lineage check

The lineage check runs first, before the publication checks above. Every newer execution of the task must be an acknowledged replacement. These count:

- A conclusively stopped, cancelled, failed-before-source (with settled final recovery) or held-before-source owner-local run.
- For an inline publication, a completion retry whose publication checkpoints match the original.
- A held completion retry, such as an out-of-run auto-fix hand-back. Its own final-recovery `resume` republished the same pull request from the original's worktree.

For a held retry, inspection binds that retry and its republished head. That head must descend, through the receipt's repair commit, from the head Orbit last published. That is the original's push or a recorded auto-fix push. The task must be bound to the newest of these executions.

A footprint-held run is none of these. It passed candidate adoption and recorded its own `commit` checkpoint, so it is neither a held-before-source replacement nor a matching completion retry. Inspection therefore refuses before the branch is bound, and the identical-tree recommit is not an input here. The next ordinary delivery adopts it instead. See [A cancelled published source repair](./RB-29-source-repair-recovery.md#a-cancelled-published-source-repair).

### Final recovery resumed in place, then failed again

A final-recovery `resume` continues the same run. A later completion failure therefore leaves the run `failed`, with an applied `resume` receipt. It is not escalated or requeued, and final recovery does not run a second time.

The task stays in `review`, with the PR open and often red, after Orbit's own auto-fix attempts. Inspect that same publishing run. Inspection needs two things:

- The host's receipt on the run's checkpoints: an applied `resume` for this task, keyed to this run, with no host repair commit. It sits beside the kept-publication receipt.
- A binding head that is the PR's current published head. That head is reached only through the `pr_auto_fix_pushed` entries the run recorded from the originally pushed head.

Any other move of the head refuses as drift. That holds whether another run or actor recorded it, or nothing did. This route never admits a host-attested reviewer fast-forward.

An incomplete before-landing review pushes its reviewer commit in its failure handoff. That run ends `held` with `review_decision_pending`, not `failed`. This in-place repair admits only a `failed` run. That push belongs to the stopped review-decision hold route. There, requeue resumes the pull request at the attested reviewer head. See the [review gate](./RB-16-review-gate.md).

Submit with the usual explicit `unmet_acceptance` and the inspected `policy_digest`. The repair is review-only. It sets `completion: "review"` and `auto_fix: false`. It grants no merge or completion authority, renews no historical deadline and rewrites no auto-fix ledger entry.

The attempt counts against the PR's shared repair budget of three. So this route is available only while a slot remains. With two auto-fixes spent, one slot remains, and this explicit generation is the third attempt. A PR whose auto-fix spent all three attempts is refused and gets no explicit generation.

Retry with the identical key to replay. A replay returns the existing admission and spends no further slot. Never edit the receipt, ledger or binding by hand.

### Superseded lineage and the grant

The returned `binding.superseded` names the task binding being acknowledged. It digests the complete stopped delivery lineage within the 64-run inspection window. Every intervening replacement must meet the [cancelled or empty failed successor contract](./RB-29-source-repair-recovery.md#a-cancelled-published-source-repair).

Completion-only checkpoint retries must trace back to the original publisher. They must preserve its exact publication prefix, and its final and rebase recovery checkpoints.

A supported completion-repair grant may have cleared and renewed the deadline before its reader failed. Inspection matches that grant's task, source, PR, head, blocker and drain against its unique host start record. Copied input alone grants nothing. Later plain retries must preserve the renewed deadline and marker.

An inherited failure receipt must match its actual origin's complete receipt. It must belong to the original publication, and it must stay unchanged through every intervening parent. No old receipt or run is rewritten to make this proof fit.

The grant records permission, not proof that a repair ran. Admission still requires:

- Bounded host step-start audits, unchanged non-null outputs and publication checkpoints.
- No repair-agent admission or mutation provenance.
- No source-work step, and no dirty or divergent shared checkout.

Missing or ambiguous grant, receipt-origin or parent history refuses. A held retry is acceptable only after its worker has conclusively stopped. Active, foreign, claimed, missing, changed or candidate-producing members refuse. None is silently skipped to find an older usable publication. A change to a member invalidates the inspected binding.

### What a submit reserves

Before reserving, source repair preflights:

- **Task-pilot freshness and holds.** Both `inspect` and `submit`/`reconcile` check `task-pilot` freshness (`pilot_assessment_stale`) and unresolved pilot admission holds (`host_operational`, `operator_validation`) before writing `source_repair_reserved`, charging the repair budget, moving the task to `in-progress`, or launching a worker. If editing description or acceptance criteria staled the pilot (including between `inspect` and `submit`), refresh the pilot while the task stays in `review` with `orbit task repilot <task>`, MCP `orbit.task.recover` action `repilot`, or `orbit run task-pilot <task>` — no candidate discard, requeue, `no-pilot`, or direct record edit is needed. Automatic routine discovery and drain child pilots remain restricted to `proposed` and `backlog`.
- **Crew environment readiness.** Source repair refuses if any drawable crew needs an unset or empty environment source, even when another crew in the pool is ready. Set the named sources or select a ready crew before retrying; the refusal makes no reservation, charge or task readmission.

The append-only reservation captures the current validation and review policy, operator provenance, and any unresolved `completion_hold` active on the task when leaving `review`. While the repair run is `in-progress`, the original `completion_held` history entry stays intact and `completion_hold` exposes the pending gate so no automatic landing or completion can slip through.

The new run has `completion: review` and `auto_fix: false`. It inherits no successful checkpoints. It must implement, validate and undergo configured review afresh.

Because `completion: review` and `auto_fix: false` skip `complete_pr`, `pr_promote` (and any `landing_push` reviewer fix) re-evaluates current `[[completion.hold]]` rules against the actual published candidate when returning the task to `review`. Matching rules record a fresh `completion_held` entry stamped with the repair run's ID (never inheriting an earlier head's approval); unreadable diff proof or unloaded rules fail closed. A previously unheld task gains no hold from this.

A held task that stops in `blocked` or `backlog`, straight from `review` or after a source-repair readmission, keeps its unresolved hold through every such move. Only a person releases it there: their own status change, forced move, operator requeue or candidate discard. The same events recorded by anything else, such as an agent session, a job run or a routine, keep it. What else ends a hold is in [who can release a carried hold](./RB-29-source-repair-recovery.md#who-can-release-a-carried-hold).

Publication stays lease checked and reuses the original PR. The lineage and current policy are checked again before any source effect.

Replay the identical key and payload after an unknown reply. A divergent payload, or another key on that reserved head, refuses. Original failure evidence, receipts, deadlines and retained candidates stay intact. This repair grants no completion, merge or automatic-fix authority.

### Adopt final-recovery edits left in the publisher's checkout

Final recovery can fix a candidate-specific failure, such as a lint error, and then escalate while the base is red. That leaves the fix uncommitted in the original publishing run's checkout. Plain inspection refuses with `inline publication left uncommitted work`. Green requeue cannot accept the old red head. Do not copy the patch, archive the worktree or edit it by hand.

Inspect the same original publishing run with explicit adoption:

```json
{
  "action": "resume",
  "id": "<original-publishing-run>",
  "source_repair": {"action": "inspect", "task_id": "<task>", "adopt_retained_edits": true}
}
```

Inspection stays read-only. It reads the checkout's status and its `git diff --binary --full-index HEAD` with optional locks off, and it writes nothing. Every check in the kept-publication section still applies.

The reply's `binding.retained_patch` records the patch's `sha256`, its size in `bytes`, its `base_sha` (the checkout's `HEAD`) and the changed `paths`. The reply's top-level `retained_patch` carries the exact patch text when the patch is valid UTF-8.

A patch with other bytes, such as a Latin-1 edit, arrives as `retained_patch_base64` instead. Decode it. Confirm that the SHA-256 equals `binding.retained_patch.sha256` (`base64 -d | sha256sum`), and that the byte count equals `binding.retained_patch.bytes`. Then review the decoded bytes before you submit.

Inspection refuses when:

- The source is not a failed kept inline publication whose final recovery settled (escalated or requeued), or applied its `resume` in place.
- The checkout is missing or clean, holds an untracked or unmerged path, has a Git link (submodule) in its index, has a truncated listing, or its patch exceeds 8 MiB.
- The checkout's `HEAD` is not the binding's candidate head.

Git links are refused even when they look clean. Inspection does not enter nested checkouts to verify their state, so reconcile such edits manually.

Submit the inspected binding unchanged, with the usual `request_key`, `diagnosis`, `unmet_acceptance` and `policy_digest`. Leave `adopt_retained_edits` out of the submit. The binding carries that choice.

Submit reads the checkout again and compares the whole binding. Any of these refuses before a reservation, push or task lifecycle change:

- A stale or unreadable patch.
- A changed PR head or remote lease.
- An unsettled claim, a live owner, or a foreign or rebound scope.

Replaying the identical payload returns the original successor and spends no second repair attempt. The attempt counts against the PR's shared repair budget like any other.

The successor is the same review-only repair described in [Repair a kept inline publication](#repair-a-kept-inline-publication-after-completion-expired). It runs on the same branch and PR, under the lease on the published head. Its `candidate_resume` squash-merges the candidate. It asks the host for the bound bytes, reread from the original checkout and checked against `sha256`. It checks the digest again, then applies the bytes with `git apply --3way`.

The implementer then starts from the candidate plus those edits, as uncommitted changes. It is told the source run, digest and paths. It is also told that the delivery commit, validation and configured review cover them.

A patch that no longer applies refuses the run. So does a candidate that conflicts with the moved base. The bytes never land over conflict markers. A three-way conflict inside the patch goes to the implementer as a `conflict` repair.

For a binary or unmarked conflict, `candidate_resume` saves the conflicting sides under `.orbit/tmp/` and names them in the repair output. Both versions stay recoverable after the index is reset. If a side cannot be saved, the successor is refused with the index left unreset. The refusal names the conflicting paths still unmerged and the sides already saved. It also states that the source checkout and recorded patch are untouched. Inspect the source repair again for a fresh successor.

The task history entry `source_repair_retained_patch_applied` names the request key, source run, patch digest and successor run. The original checkout and its edits stay intact. Leave the original checkout for worktree GC after the successor publishes.

## Explicit rework of a successful unmerged publication

A successful owner PR run can still leave an acceptance criterion unmet. An example is a complete hosted Check that exceeds its required runtime. An operator on the owning host can authorize bounded source rework through the same explicit source-repair protocol.

A changed task description alone grants no continuation. Generic resume and automatic candidate reuse do not acquire this authority.

1. Update the task's canonical remaining specification. Record the diagnosis and the evidence for the unmet acceptance on the published candidate.
2. If editing description or acceptance criteria staled the task's `task-pilot` assessment, refresh it while the task remains in `review` using `orbit task repilot <task>` (or MCP `orbit.task.recover` action `repilot`, or `orbit run task-pilot <task>`). Both `inspect` and `submit` refuse stale pilot assessments before reserving an attempt.
3. Inspect the original **successful publishing run**. Use its `id`, `orbit.run` action `resume`, and `source_repair: {action: "inspect", task_id: "<task>"}`.
4. Review the returned `binding`, `review`, `policy_digest` and any `preserved_completion_hold`.
5. Submit the exact binding and policy digest, as in the payload below.

The task must remain in `review` and bound to that exact stopped, owner-local, single-task run. A newer binding, a live or foreign owner, a claimed delivery, or a merged or closed PR refuses inspection. The original host publication checkpoints, candidate and base, retained branch, repository, PR identity and remote branch lease must meet the [inspection checks](#what-inspection-checks), including the certified P-to-T exception.

```json
{
  "action": "resume",
  "id": "<successful-publishing-run>",
  "source_repair": {
    "action": "submit",
    "task_id": "<task>",
    "request_key": "bounded-rework-1",
    "binding": "<exact binding object from inspect>",
    "policy_digest": "<current digest from inspect>",
    "diagnosis": "Repair the remaining bounded source behavior on this PR.",
    "unmet_acceptance": "Criterion and observed evidence on the published head."
  }
}
```

Replace the `binding` placeholder with the returned JSON object, preserving all fields. Use `action: "submit"`. Give a new `request_key`, a `diagnosis` that describes the bounded implementation work, and `unmet_acceptance` that identifies the criterion and its evidence. For example, give the measured Check duration and the hosted run and job on this candidate. Both text fields accept 1 to 32768 bytes.

This is an explicit operator decision about the current task meaning. The evidence text is retained as operator testimony. The recovery endpoint does not certify it independently. Scope, publication, authority or policy drift requires another inspection. Policy covers the current resolved delivery definition, native gates, validation environment, crews and configured review. Orbit checks it again before it applies or publishes the admitted source.

### Provenance and replay

When the successful publisher was itself an operator repair, its original reservation, unique run link, successful branch adoption and immutable predecessor still authenticate the publication. That historical admission is provenance. A new operator decision binds the current specification separately. It does not reuse the old admission as authority for changed work.

The append-only reservation binds that evidence and diagnosis, the inspected publication and current task meaning, and the operator and current policy. Repeat an identical request key and payload after a lost reply to recover its one durable continuation. A divergent payload, or another key for the reserved head, cannot create a second worker. A replay reports the existing attempt, including a stopped attempt, and never restarts it.

### What the continuation runs

The continuation adopts the authenticated branch and the original PR. It requires fresh implementation. It inherits no validation, review or completion checkpoints.

The current `workflow.required_validation_commands` list is captured with the review policy and applied to the new candidate. An explicitly empty list is supported, including for workspaces that rely on hosted required PR checks. Native validation then records `skipped_no_required_commands`, with no command receipts. That is not a passing check. A nonempty list must run successfully and retain fresh candidate-bound evidence.

Changing the policy invalidates the admission. An empty list does not waive configured review or hosted required checks. Hosted checks and ordinary review remain required for acceptance. Previous green correctness checks do not establish rework acceptance.

Completion stays at `review`, automatic repair is disabled, and this authorization grants no merge. The original successful execution, performance observations, receipts and retained checkout stay intact. No replacement PR, synthetic failure or cancellation, checkpoint edit, or release or install action is involved.

## Repair a held run's published candidate

When a task PR pipeline ends `held` after publication, for example at `complete_pr` because required-check evidence was unavailable, use explicit source repair if the candidate needs changes. The task can be in `review` or `blocked`, and it needs an execution plan. The held run also needs a successful `pr_open` checkpoint; an explicit repair run that held before one is [refused](../config/30-validation-holds.md#an-explicit-source-repair-held-before-pr_open-succeeded).

1. On the owning host, use `orbit run` action `resume` with `source_repair.action: inspect` and the held publishing run's ID.
2. Submit the exact returned binding with `source_repair.action: submit`, a fresh `request_key` and a concrete `diagnosis`.

Orbit allows repair only when all of these hold:

- The recorded worker has conclusively stopped.
- The run is still the task's latest owner-local, single-task execution.
- The host has successful publication checkpoints, and the existing open, unmerged PR matches the published branch head.

A missing publication checkpoint, a discarded candidate or an unexplained head change refuses repair.

If a validation retry advanced the synchronized head, Orbit verifies these:

- The repair commit's parent, and its task, run, step and activity trailers.
- The validate checkpoint that binds the repaired head.
- The host's failed validation at the parent.
- Successful validation receipts for the exact repair commit.

The same validation-repair verification applies to blocked-PR failure handoffs. Any later reviewer correction still needs its own settlement and validation. Inspection leaves open decisions in place.

The new attempt adopts the PR branch. It reapplies the authenticated candidate to the current base for fresh implementation, validation and configured review. It uses the PR's shared repair budget and stops for review.

## Recorded case: ORB-19689 and PR #6851

The recorded case is ORB-19689 and PR #6851. ORB-19771 owns its post-deployment inspection, submission and recovery. ORB-19771 is done and ORB-19689 is archived, so confirm the case is still open before you act on these steps.

Once the change is deployed to its owner, an operator still needs to verify the stopped lineage. Then the operator inspects the original publishing run ending `0437-c18`, reviews the exact current PR head, and submits the repair with fresh policy and the red help-entrypoint evidence. After that, observe the same-PR repair's native validation, configured review and hosted checks. Make any landing decision separately.

The offline fixtures require no live owner credentials and do not perform that recovery.

Related: [Recover stuck job runs](./RB-18-stuck-job-runs.md), [Recover a stranded or cancelled source repair](./RB-29-source-repair-recovery.md), [Requeue a blocked task onto its published candidate](./RB-27-requeue-published-candidate.md).

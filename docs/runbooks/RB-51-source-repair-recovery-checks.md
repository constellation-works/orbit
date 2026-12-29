---
id: RB-51-source-repair-recovery-checks
type: runbook
summary: Explain what the host checks before it adopts a published source-repair branch, PR or run chain, and why it refuses.
reader: "an operator whose source-repair inspection or submission was refused, or who needs to know which published head a recovery keeps"
question: "why did the host refuse this source-repair recovery, and what does it check before it adopts a published head?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-engine/src/executor/automation/vcs/candidate/resume/**", "crates/orbit-engine/src/executor/automation/vcs/candidate/source_identity.rs", "crates/orbit-engine/src/executor/automation/vcs/pr/identity.rs"]
related_features: [activity-job]
created_date: 2026-12-10
---

# Why the host refuses a source-repair recovery

Inspect the host checks and refusal meanings before it adopts a published source repair. Use this when [Recover a stranded or cancelled source repair](./RB-29-source-repair-recovery.md) sent you here, or when a refusal names a run, a binding, a PR or a head.

```sh
orbit run show <run-id>
```

Run it for each run in the chain, starting with the publishing run. The chain is that run and every newer owner run that bound the task after it. A binding is the record that inspection returns, tying a request to the task, head, branch, PR and runs.

**On this page**

- [Refusals at inspection](#refusals-at-inspection)
- [Same-head reservations](#same-head-reservations)
- [Which published head a recovery keeps](#which-published-head-a-recovery-keeps)
- [Provenance of a moved branch](#provenance-of-a-moved-branch)
- [Corrections before PR creation or landing](#corrections-before-pr-creation-or-landing)
- [Blocked-publication receipts](#blocked-publication-receipts)
- [Resumed runs and their checkpoint owner](#resumed-runs-and-their-checkpoint-owner)
- [Task PR references](#task-pr-references)
- [Repair admission and the resume candidate](#repair-admission-and-the-resume-candidate)
- [Footprint holds](#footprint-holds)
- [Discarded candidates](#discarded-candidates)
- [Superseded chains](#superseded-chains)
- [Publication settling and refused identity](#publication-settling-and-refused-identity)
- [Related](#related)

## Refusals at inspection

Inspection refuses when it cannot prove the chain's history. A checkpoint is a durable record of a step's result. Owner-local means run on the host that owns the task. Each row is one refusal.

| Refusal | Why it happens |
|---|---|
| A run in the chain is missing, live, foreign, claimed, unsettled or candidate-producing. | Inspection cannot prove the chain. A candidate-producing run is a resume candidate: resume or discard it explicitly. |
| The publishing run is older than the task's 64 most recent runs. | Lookup covers only the task's 64 most recent runs. |
| A superseded run has a commit, push, PR or landing-push checkpoint, or a step or step-start audit row. | Each run in a superseded chain must have none of these. |
| A held run passed candidate adoption, or left uncommitted work. | It is refused. Its receipts and historical run state are never edited. |
| Review, validation or publication evidence is missing, failed or inconsistent. | Recovery refuses. A local or remote head change alone never authorizes it. |
| The request names a published head that already has a reservation, and that reservation did not end in an authenticated `blocked_adoption_conflict` run. | The request is refused. Cancelled attempts keep their charge against the shared per-PR repair budget. The exception is in [Same-head reservations](#same-head-reservations). |

## Same-head reservations

Submission, not inspection, runs this check. A request for a published head that already has a `source_repair` reservation is checked in two steps:

1. **Shared budget.** Every earlier repair attempt on the pull request counts toward the budget of three, cancelled attempts included. A request past the budget is refused with `pull request repair budget exhausted`, whatever its head.
2. **Same head.** A request whose head matches an existing reservation's head is refused with `this published head already has a repair reservation; replay its request_key`. Only the exception below lets it through.

The exception applies when that reservation ended in an authenticated pre-implementation `blocked_adoption_conflict` run. The run must be:

- a conclusively stopped, failed, owner-local pipeline run whose final recovery requeued or escalated it;
- proved by its checkpoints, audit events and conflict worktree to have adopted a conflicting published candidate, with no implementation or publication step beyond candidate adoption, so it left the PR head unchanged;
- on the same pull request, branch and head as the new request.

Such a request is admitted within the same budget. Inspect either the failed repair run or the original publishing run, then submit the fresh binding with a new `request_key`. Replaying the same key returns the run it already created. [RB-29](./RB-29-source-repair-recovery.md#a-stopped-repair-attempt-on-the-same-published-head) gives the procedure.

Every other same-head reservation stays refused, including one whose run was cancelled. A cancelled repair that published a new head is recovered on that new head instead; [RB-29](./RB-29-source-repair-recovery.md#a-published-repair-cancelled-after-it-published-a-new-head) gives the steps.

## Which published head a recovery keeps

A transient completion-observation failure can requeue an owner-local task whose candidate is already published. Final recovery records the task meaning with its requeue decision.

The next admission authenticates the successful host commit, preparation, synchronization, review correction (if any), push and PR checkpoints. The candidate is the implementation Orbit publishes. It then checks the retained branch, the remote lease and the exact open PR. The lease is the remote head the push expects to replace.

The remote branch and PR must both match the authenticated published head P. The retained branch may instead point to a candidate tip T. That is allowed only when the source run's current host-certified clean base chase connects P to T. A base chase is the host rebasing a candidate onto an advanced base. T must still contain the last chase's target base.

The successor then adopts T as its candidate and publishes under a lease on P. Unexplained local movement, or remote or PR drift, is refused.

If setup lost its reply after rebinding the task, admission selects only the immediate preceding owner PR run from durable task-bound history. It never searches past a newer attempt for a usable publication.

The admission adopts that PR's branch and skips implementation when the candidate applies cleanly. Conflicts require repair.

Current validation, review and completion policy still apply. Old successful checks confer no approval. Review and recovery budgets keep their existing charges.

The original execution records and retained checkout remain available. Branch adoption renames the old local branch aside without changing its commit or files.

## Provenance of a moved branch

If Orbit's own auto-fix moved the published branch before the requeue, the next run adopts the authenticated head that move produced. The same applies when an incomplete before-landing review's failure handoff pushed its reviewer commit as a fast-forward.

That head is reached through the `pr_auto_fix_pushed` records Orbit wrote for the same run and PR. Any host-attested reviewer push receipt follows them.

When an auto-fix repair changed files the task does not declare, the next run's commit adds them to the task's context files. That addition does not void the adoption.

A published branch move with no such recorded provenance is an unexplained move. It is refused as drift.

## Corrections before PR creation or landing

Inspection selects the final authenticated host publication. That includes a reviewer's correction made before PR creation or before landing.

A correction must extend the head its successful review settlement identifies. Successful host validation must name that exact corrected head. A before-landing push must also retain the original publication's lease and PR binding.

Missing, failed or inconsistent review, validation or publication evidence refuses recovery. A local or remote head change alone never authorizes it.

## Blocked-publication receipts

Inspection can select a stopped, escalated owner publication when its terminal hook recorded a blocked-publication receipt. The retained head must be the original host candidate, or one preservation commit on an authenticated parent.

A before-PR reviewer correction qualifies only if two things hold. Successful host settlement must bind it to the synchronized implementation and base. Successful host validation must name that exact reviewer head and branch before publication. A push alone provides no validation.

Inspection checks the original PR, branch and remote lease. Submission requires fresh validation and configured review, and it grants no merge approval. Source receipts stay unchanged.

Completion-preservation receipts are a distinct contract. They cannot substitute for blocked-publication evidence.

## Resumed runs and their checkpoint owner

Inspection of a stopped resumed run requires the task to stay bound to its owner. It authenticates the resumed run's applied `resume` receipt for this task.

The published head must be the receipt's exact repair. That repair must be made from the owner's latest authenticated host candidate in the same worktree.

The resumed run must not have passed its own commit boundary. Every run from it back to the owner must be a stopped run of the same job.

The returned `binding.checkpoint_owner` names the owner. It digests the owner's run, steps, checkpoints and definition. A changed owner invalidates the binding before admission. The admitted run then refuses before any source effect.

The new run adopts the same branch and PR, and it revalidates the candidate from scratch. Source and owner receipts stay unchanged.

## Task PR references

Inspection and submission corroborate the authenticated publication against the task's PR references, in any order. Historical references are preserved.

The current PR number must be recorded on the task. When its reference includes a URL, that URL must match the authenticated repository and PR.

A reference that gives the PR number a different URL, or gives the URL a different number, refuses recovery. This holds even beside a matching reference.

Key-only references remain supported. Repository authority comes from the host checkpoints, origin and provider. The association is checked again before the admitted source is applied.

## Repair admission and the resume candidate

Inspection authenticates the repair's successful `resume_candidate` branch adoption. It checks that adoption against the immutable operator admission, the durable reservation and the run link. The setup branch may differ from the original PR branch.

The task must still belong to that exact stopped owner-local run. The retained branch, the published lease, the repository and the open PR must agree.

Missing or changed adoption or admission evidence refuses recovery. An old request only returns its existing run. It never restarts a cancelled worker.

## Footprint holds

A footprint is the task's files, which other tasks can lock. A run's footprint locks guard those files while it edits.

A requeue that kept its publication does not wait behind other tasks' context locks. Its gate takes a reservation that holds no files, marked `footprint_deferred: true`. That reservation names the holders the gate did not wait on.

An operator's explicit ship (`operator_readiness_override`) un-defers the footprint (`footprint_deferred: false`). The gate then records a `readiness_overridden` event naming the holders it overrode. The run then re-applies the unchanged published patch, which is not an edit.

Before its first agent that may edit, a run without an operator's explicit ship takes the task's footprint locks. It waits while another task holds them. The editing agents that wait are these: an implementer repairing a conflicting re-application, a reviewer fix, and step, conflict or check repair. Read-only reviewers and the final-recovery decision do not wait.

If the locks stay held for the gate's wait (`max_wait_seconds`, default one hour), the agent is refused with `footprint_unavailable`, naming the holders. That refusal is a hold, not a failure. No editor started.

A shipped run skips that wait and the `footprint_unavailable` hold. Its `acquire_deferred_footprint` returns immediately, and its editing agents work beside the local holders.

The task stays bound to the held run. Admission and the next run's adoption look through it to the publication it adopted. Readiness therefore still reports `published_delivery`, and the next run reuses the same branch and pull request.

Another resumed run that still waits for its own footprint holds no file and is not a holder. Two overlapping resumed runs therefore take the footprint one after the other, instead of refusing each other. The run that took it excludes the other until it ends. The run's reservation is released when the run ends.

### A recommitted publication

A footprint-held run that adopted the publication may have recommitted the unchanged published patch. The retained branch then names a different commit with the identical tree (same content, different timestamp).

On automatic adoption, the next ordinary delivery accepts that tip and keeps the published head P as its candidate. It does so only when the held run's own `commit` checkpoint names the tip, and the held run neither pushed nor opened a pull request itself. Any other branch move is still refused.

Green requeue and explicit source repair do not accept this tip. See [An escalated run that published its own pull request](./RB-27-requeue-published-candidate.md#an-escalated-run-that-published-its-own-pull-request) and [Repair a kept inline publication after completion expired](./RB-28-source-repair-published-pr.md#repair-a-kept-inline-publication-after-completion-expired).

## Discarded candidates

An operator discard (`--discard-candidate`) of a publishing run keeps governing after attempts that stopped without publishing. No second discard is needed.

The next run implements fresh, reusing neither the discarded head nor its PR. It does so only when the host records prove the whole chain. Each condition below must hold. Otherwise the legacy refusal applies, and the candidate must be reconciled explicitly.

- Every attempt between the discard and the new run must be a conclusively stopped (failed or cancelled), owner-local, single-task attempt.
- Each such attempt has no preservation record, no push, no PR and no publishing failure handoff.
- Each such attempt has no `commit` checkpoint and no uncommitted work in its checkout.
- Its authenticated worktree checkpoint names the next older run as its prior run.
- Its authenticated `resume_candidate` checkpoint records a fresh outcome.
- The first attempt after the discard records that it refused the discarded publisher's candidate (`candidate_discarded`), or that it found none.
- The publisher is stopped, owner-local and has no preservation record.
- Anything else, including a newer execution, keeps the legacy refusal.

A new publication after the discard goes through the normal adoption checks.

## Superseded chains

If the task now names a newer replacement, inspection binds every owner run that bound the task after the publishing run, up to the current binding. It records them in `binding.superseded`: `run_id` is the current successor binding, and `digest` covers the complete stopped successor chain and its checkpoints.

Each run in a superseded chain must be a single-task `task_pr_pipeline` run of the same task, on the same machine, created after the source. It must be conclusively stopped and unclaimed. It must have no local pull record, no commit, push, PR or landing-push checkpoint, and no step or step-start audit row.

Gate and auto-dispatch wrappers are not bindings. Inspection skips them.

Each run in the chain is one of three kinds.

### Cancelled run

Its retained files are left intact.

### Failed before producing source

Its final recovery is settled: escalated or requeued. The run stopped at or before candidate adoption. All of these hold:

- No step after `resume_candidate` has a state or a step-start audit row.
- Adoption did not succeed or record output.
- Its failure handoff, if any, recorded `no_candidate`.
- Its retained worktree has no uncommitted changes.

A failed run that reached implementation or left work behind is a resume candidate. Resume or discard it explicitly instead.

### Held before producing source

The run conclusively stopped `held` at or before candidate adoption. It is judged under the same pre-adoption, audit, no-handoff and clean-worktree guards, and it ran no final recovery.

A held run that passed candidate adoption, such as a footprint-held run, or that left uncommitted work, is still refused. Its receipts and historical run state are never edited.

## Publication settling and refused identity

### Waiting for PR metadata

After a confirmed source-repair replacement push, publication can wait for PR metadata that still names the previous head. Each read must keep the admitted owner, the task scope, the PR identity and the merge intent. An independent origin branch read must name the candidate, including when the metadata catches up.

Only a successful, matching, leased replacement push from this run supplies the previous head. Unknown outcomes and foreign heads refuse.

The bound is three re-reads with five-second waits, which is 15 seconds of reserved wait. The budget is shared across repeated calls in that run. Git and provider operation deadlines remain separate.

Once a candidate is observed, a regression to its previous head refuses. Settling performs reads only: it cannot push again or create a PR.

The task history's `source_repair_publication_observed` entries retain the waiting and converged observations. Each records a cumulative `settling` counter, the reserved delay, independent `remote_branch` evidence and the authenticated push hash. Delay is recorded before waiting, so an interruption cannot replenish the budget.

Automation replays the typed `source_repair_publication` decision on each entry. Only older entries without a decision replay the diagnostic JSON note. Editing the note on a typed entry does not change its reservation. Original pipeline receipts are unchanged. A later exact candidate read can reconcile an exhausted wait without repeating the push.

### Waiting for GitHub quota

A read that GitHub quota refuses shows no identity, so it is not a refused one. This covers a refusal by the local quota guard and a rate-limit answer from GitHub. The run waits inside `pr_open` until the recorded reset. It then repeats every identity, authority and merge check before it writes to the PR. It does not push again, and it spends no requeue, final recovery or auto-fix attempt.

One task comment per run says that the PR could not be read and when reads resume. The publication check's PR-status read (`read_pr_status` in `verify_publication`) records each wait as a `source_repair_publication_observed` entry whose `quota_hold` names the resource, the reset, `not_before` and the attempt. The later PR-view read that reuses the published PR (`read_view(...).numbered(...)` in `pr_open`) records no such entry: its wait only posts that hold comment, then re-runs `verify_publication` before any write, so the history's next entry is that recheck's own observation. These waits do not use the stale-metadata budget above.

The waits of one `pr_open` step total at most two hours. When GitHub names no reset, or still refuses after the one it named, they back off from 60 to 300 seconds. If the next wait would pass the bound, the run ends `held` as [`delivery_forge_observation_unavailable`](../config/30-validation-holds.md#delivery_forge_observation_unavailable), without final recovery. On the PR-status read that exhausted wait is a `source_repair_publication_refused` entry with `refusal_reason` `quota_hold_exhausted`; on the PR-view read the hold ends the run the same way, with no refused entry.

An ordinary unreadable response with no rate limit on the PR-status read (for example, HTTP 404) is refused at once with a synthesized error saying that the PR could not be read. Its entry's `refusal_reason` is `pull_request_unreadable`. A non-quota provider timeout on that read is also recorded as unreadable, with `failure_kind` `timeout` and `refusal_reason` `pull_request_unreadable`, but the call returns the original timeout error instead of the synthesized diagnostic. No quota wait or resume time is inferred. Because both cases can have the same refusal reason, inspect `read.failure_kind` to tell them apart. On the PR-view read, an unreadable response returns at once as an error, with no `source_repair_publication_refused` entry.

History: the timeout branch is present in the quota-hold implementation introduced by `a2790cbc9bb060e51e69aac2e25225d1dbc8b923` (ORB-42682), remained at frozen base `6dce275510544a5acc955486d091cc0310f5039f`, and is still present at `d13e1cbda01760382049cd4094da33910e12ea9c`. The later PR-status runbook clarification, `8701e83ef4b1c0f6f3e32df9f5dbe7980fac2a3b` (ORB-42736), restated the synthesized diagnostic without documenting this timeout distinction.

### Refused PR identity

If publication refuses the PR identity after pushing, the task history holds `source_repair_publication_refused` entries. Each entry retains a versioned JSON record. The record names the `mismatches`, each with its `field`, `expected` and `observed` values.

The field `recorded_head` means that the checked-out head is neither the adopted head nor one that this delivery recorded publishing, by its push step or by an auto-fix push that follows from it. The PR can name the same head and still be refused.

The record also holds the admitted source and task digests, the binding hash and the checked-out `published_head`. It holds the PR read's operation, selector and timestamps.

`successful_push` quotes only a matching successful step or checkpoint from this run. A null value means that provenance could not be confirmed. The record never infers publication from caller input. Entries are retained per refused read, even when the ordinary handoff comment for that run and phase already exists.

Missing fields are distinguished from present values and from unreadable responses. Merge absence requires explicit null `mergeCommit` and `mergedAt` GraphQL metadata. A REST provisional `merge_commit_sha` supplies no merge evidence.

Evidence keeps only selected identity fields. It redacts secrets and URL credentials and query payloads. It bounds each string to 512 UTF-8 bytes. A long value carries a prefix, its byte count and a truncation marker. Arbitrary provider objects and error streams are not copied.

The refusal names the failing fields. It still forbids creating or replacing the PR.

## Related

- [Recover a stranded or cancelled source repair](./RB-29-source-repair-recovery.md): the procedures that use these checks.
- [Repair or rework a published pull request](./RB-28-source-repair-published-pr.md): the base inspect-and-submit protocol.
- [Requeue a blocked task onto its published candidate](./RB-27-requeue-published-candidate.md): requeue routes for a published candidate.
- [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run): run states and logs.

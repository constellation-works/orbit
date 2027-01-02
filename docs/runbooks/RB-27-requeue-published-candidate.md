---
id: RB-27-requeue-published-candidate
type: runbook
summary: Requeue a blocked or review task onto its published pull request after a failure handoff, an escalated publication, or a transient infrastructure lock block.
reader: "an operator recovering a blocked task whose run already published a pull request"
question: "how do I requeue this task onto its published candidate, or discard it safely?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: [ORB-18166]
last_validated: 2026-12-09
created_date: 2026-12-10
---

# Requeue a blocked task onto its published candidate

Requeue a blocked or review task onto its published candidate, or discard it safely. Use this when a failure handoff, an escalated publishing run, or a transient infrastructure lock left a published pull request.

```bash
orbit decision list
```

Contents:

- [Requeue a failure-handoff task onto its published candidate](#requeue-a-failure-handoff-task-onto-its-published-candidate)
- [Understand an escalated run that published its own pull request](#an-escalated-run-that-published-its-own-pull-request)
- [Recover a task blocked on transient infrastructure](#a-task-blocked-on-transient-infrastructure)

Start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run) to confirm the publishing run has stopped. A failure handoff publishes work from a failed run; a candidate is the work the next run can carry forward.

## Requeue a failure-handoff task onto its published candidate

When the work is finished, open the task's block decision in the dashboard or use the list above. If **Approve and land** is offered, choose it there
or run `orbit decision answer <request-id> land`. This accepts the option's owner
sign-off, merges the handoff pull request and moves the task directly to `done`.
It does not start another run. Only the operator can choose it; automatic corpus
rules and agents cannot.

The answer is hidden while a required pre-landing review has not settled for the exact candidate.

Requeue remains the route to finish that review.

At answer time, Orbit refuses a missing receipt, changed task specification, live run, mismatched PR head, closed or draft PR, failed, pending, unreported, inconclusive (skipped or neutral) or unreadable required checks (from both rulesets and classic branch protection, including when `enforce_admins` is false), conflicting merge or wrong target branch.

Each refusal names the condition and leaves the request open and the task unchanged.

Forge branch protection still applies.

A matching `completion.hold` rule is recorded; this explicit human approval satisfies the hold.

A run whose failure handoff published a `[BLOCKED]` pull request leaves the
task `blocked`. When the candidate is sound (the failure was the environment,
not the work), requeue it as an operator decision:

```bash
orbit task requeue <task-id> --reason '<why this candidate can continue>'
```

MCP is Orbit’s tool interface.

The MCP equivalent is `orbit.task.recover` action `requeue` with `id`, `reason` and optional `discard_candidate`; it needs operator authority and is unavailable inside a managed run.

An operator or agent return from `blocked` or `review` to `backlog` is authenticated the same way: a plain `orbit task update --status backlog` (and the same move through MCP, HTTP or the dashboard) applies the requeue publication preflight in the shared core operation before writing.

A publication a requeue would refuse (a specification changed after publication, or a pull request or preserved candidate no handoff receipt binds) refuses the plain update with the same message and discard/explicit-source-repair guidance, and the task keeps its current status with nothing written to the task, history or publication.

Starting a fresh shipment does not bypass this authentication.

A publication a requeue would accept is returned to `backlog` with the same `requeued` decision and publication-preservation record a requeue writes, so its next run resumes it; with no publication on record the task simply returns to `backlog`.

A plain update with `--discard-candidate` still discards the candidate and closes the task's undelivered Orbit pull requests.

The requeue waits for the task's run to stop.

Final recovery blocks the task before the run's failure handoff publishes, so while the run is live the requeue is refused and nothing changes; requeue once it has stopped.

A claimed task's run is a follower's leaf that the owner cannot probe, so while its execution claim is unsettled the requeue is refused.

The refusal identifies the live linked run, live PR pipeline run, or unsettled execution claim and its run ID.

Run IDs are unique only within a machine's store: the task's `job_run_machine` qualifies its `job_run_id`.

When that binding names another machine, the owner uses the claim's settlement and never a same-ID local run, failure-handoff receipt, or publication checkpoint.

Inspect the leaf on its recorded execution host; a bare `orbit run show <run-id>` reads the selected host's store.

A settled claim fences the follower leaf, so an unrelated same-ID owner run does not prevent requeue.

When `sync_base` fails, the handoff can still authenticate a published head
that matches the owner's host-recorded commit or the handoff's single
preservation commit directly above it. The publication identity and head
lease must still match. A head whose provenance depends on synchronization
requires a successful synchronization checkpoint. The successor prepares
against the current base under the normal bounded synchronization budget.

For an owner-local publication, requeue authenticates the handoff receipt before taking the task's write lock: the stopped run is this machine's own single-task delivery, conclusively stopped and still the task's newest execution, its candidate was not discarded, and the task specification is unchanged.

Under the lock it re-checks that the task is still blocked and unchanged, records a `requeued` decision that supersedes the escalation, plus the publication-preservation record, and returns the task to `backlog`.

The decision is written only with that record: a discard, or a requeue with nothing published, leaves the run's escalation as its recorded outcome.

Both records are written by `system`, because the next run trusts only Orbit's own records; the operator's name and reason are on the status change and its comment.

A requeue after a re-block of the same stopped run finds that identical record already on the task and appends no second one; the `requeued` decision from the first requeue stands.

The answer names the pull request, branch and head the next run resumes.

That run re-authenticates the same receipt and adopts the branch without re-implementing (`resumed_carried`, `implement: false`).

Commit, validation, push and landing run afresh on the same pull request, which later moves between `backlog` and `someday` do not close.

Review follows the successor run's own captured `review.timing`:

| Timing | Review behavior |
|---|---|
| `off` (workspace default) | `landing_review_gate_admit` reports `applies: false` (`review_before_landing_off`); `landing_review` is skipped. |
| `before_landing` (for example `--review before-landing` on the successor run) | The published candidate receives before-landing review. |
| Supported legacy `before_pr` (or `--review before-pr`) | `review_gate_admit` gates the candidate before push. |

That authentication of the publication is independent of the successor's review timing: it preserves the publication and does not select review.

Its `[BLOCKED]` title is not rewritten.

### Discard a candidate or handle a refusal

A refusal changes nothing.

A specification edited since the publication is reported with its exit: `orbit task update <task-id> --status backlog --discard-candidate` on the operator CLI, since `orbit.task.update` does not accept `discard_candidate`.

That command records the discard, returns the task to `backlog` and closes the task's undelivered Orbit-authored pull requests.

It is the equivalent route to a requeue's discard, without a recorded requeue decision.

An operator requeue carries the same discard across CLI, MCP, remote and dashboard (`orbit task requeue <task-id> --discard-candidate --reason '<why the candidate should be discarded>'`, `orbit.task.recover` action `requeue` with `discard_candidate: true`, or the dashboard's requeue), including for any other open task carrying a stopped published or retained candidate; terminal tasks (`done`/`archived`), live local runs, unsettled claims, and non-blocked tasks with no discardable candidate are refused without changing history.

In the dashboard, a task with a published or retained candidate offers **Discard candidate** in open statuses by requesting `detail_candidate=true` for the open task.

Its detail then reports `published_candidate` when the evidence can be read.

Confirm the consequences and enter a reason.

The action records the dashboard actor and reason, discards the candidate, closes its undelivered Orbit-authored pull requests, and returns the task to `backlog`.

A held run has already stopped; a live run or unsettled claim is refused and left untouched.

A forge closure failure is reported after the requeue and can require manual cleanup.

Answering a block-triage decision option whose rewrite changes the description or acceptance criteria of a task that holds a published or kept candidate discards that candidate with the answer: it applies the rewrite, records the discard in the task history, closes the task's undelivered Orbit pull requests and says so in the answer's comment.

An option that leaves the specification alone keeps the candidate resumable.

The next run implements fresh.

A closure the forge refuses is reported in the answer (`discard_closure: incomplete`), and the requeue stands.

Any other refusal of the publication (an interrupted or timed-out run, a newer execution, a foreign source) offers the same discard exit.

Also refused, with the same discard exit:

| Refused publication | Why |
|---|---|
| A run published through its own push and `pr_open` steps. | Its pull request is not ready to land; see [An escalated run that published its own pull request](#an-escalated-run-that-published-its-own-pull-request). |
| An owner pull-request run last delivered the task without a handoff receipt. | A pull request or preserved candidate remains on record, and the next run would refuse to start from it. |
| An earlier requeue preserved a stopped run's publication. | The task changed in what its digest covers: meaning, required tools, crew or complexity. The record no longer describes the task; a second would make the next run refuse. Use discard. |

A claimed delivery keeps its own candidate contract and is not refused this way: requeue resumes the candidate the owner kept from the claim. See the [distributed drain runbook](RB-38-claim-recovery.md).

### Understand final recovery and identity refusals

A final-recovery requeue preserves a run's own publication only when the run is this machine's exact owner-local single-task execution, the identity the next run's `candidate_resume` authenticates.

Otherwise it blocks the task instead of admitting a successor that would fail before implementation: the diagnosis names the failed predicate, and a `final_recovery_unresumable_publication` history entry records it as `reason` (`source_machine`, `task_machine`, `claimed_input`, `task_set`, `local_pull`, `execution_claim`, `job_kind`, `local_identity_missing`, `pr_checkpoint_missing` or `publication_binding`).

For identity refusals other than `publication_binding`, when the read-only check says the stopped run is resumable, `orbit job resume <run>` [creates a new run in the stopped run's retry lineage](./RB-26-resume-and-replay-runs.md#another-run-already-resumes-the-lineage), using the named run's checkpoints. If the check is unavailable or says it cannot resume, inspect the run first. To start over instead, discard the candidate (`orbit task update <task-id> --status backlog --discard-candidate`), which does not resume the stopped run. Explicit source repair is a separate route subject to its own admission limits.

`publication_binding` means the task is not bound to the publishing run, or that run is not the task's newest delivery, so the publication is not the one the task owns. Its decision offers only `Keep blocked` (answer `dismiss`), not a discard. Keep the task blocked until every attempt has stopped and claims have cleared. Then verify the open pull request and its recorded head. If only the base needs updating, use `orbit.workflow` action `refresh` on the task to update that pull request, as the decision directs.

Owner-source refusals end with the same reason code, except `local_identity_missing`, which keeps the retained `source repair refused: local identity missing` refusal.

That block is the requeue guard and is unchanged. `pr_checkpoint_missing` means the run pushed without an authenticated successful `pr_open` checkpoint, so the successor has no authenticated pull request to adopt.

Ordinary publication requeue always needs that checkpoint. When the read-only check permits it, `orbit job resume <run>` creates a new run in the stopped run's retry lineage, using the named run's checkpoints. To start over instead, discard the candidate and implement fresh.

The failed-open exception applies only to explicit source repair. It is limited to a failed `pr_open` whose failed source already carries operator source-repair input and whose failed attempt is authenticated.

It does not widen source-repair admission.

A later `candidate_resume` that still meets an operator-decision refusal (no unique requeue binding, a publication that predates the current binding, a pushed head that is not the reviewed publication head, a retained local branch that moved, a source that is not an exact owner-local single-task execution, or a source that is live, discarded, changed, or lacks an applied requeue) holds the run as `delivery_source_repair_decision` with the same message and next step.

It does not requeue, discard, or resume. `local_identity_missing`, untrusted preservation, a missing operator reservation, and a changed remote or pull-request identity still fail that run.

### Understand the blocked-task backstop

The blocked-task backstop is stricter: its decision is recorded under the recovery run, not the publishing run, so it can never preserve the failed episode's publication.

When that episode still holds a published candidate — the publisher's own `push`/`pr_open` checkpoints, a failure-handoff checkpoint with any decision other than `no_candidate` (an unknown or missing decision stays fail-closed as a possibly published candidate), or a pull request recorded for its pipeline run — a backstop `requeue`, and a backstop `rerun_ci` that would requeue, are refused before any forge rerun.

The task stays `blocked`, no publication-preservation or requeued record is written, and the escalation names the publishing run and the supported route: an operator requeue (`orbit task requeue <task-id> --reason '<why the candidate can continue>'`), which preserves the publication under the publisher's own binding, or explicit source repair (`orbit run` action `resume` with `source_repair` for the publishing run), with `--discard-candidate` only to implement fresh.

A backstop requeue of an episode that published nothing — including a stopped delivery whose failure handoff recorded `no_candidate` with no `push`/`pr_open` or task pull request — is unchanged, as is in-run final recovery of the publishing run itself.

## An escalated run that published its own pull request

A run can push and open its pull request through its own `push` and `pr_open`
steps and then stop without landing in any of four terminal owner-local states:

| Run state | Publication outcome |
|---|---|
| `failed` | Final recovery recorded a publication-preserving requeue, such as after an expired wait for base checks to turn green; the failure handoff does not run. |
| `failed` | The failure handoff kept the PR open and unmerged (`review_completion_failure` or `landing_review_failure`), and final recovery escalated, leaving the task `blocked` without a `[BLOCKED]` PR. |
| `cancelled` | The run pushed and opened the PR; there is no failure-handoff receipt. |
| `held` | The run stopped for a before-landing review decision (`review_decision_pending`). |
| `success` | The PR remains open, for example after a review-only run in `review`, or after a move to `blocked`. |

Requeue can carry a green candidate (or one on a forge-confirmed
zero-required-check base); explicit source repair can authorize repairs to that
same publication under fresh operator policy. The admission rules below govern
requeue only; source repair has the separate, stricter status and field
prerequisites described after them.

Once every required check has passed on the recorded head (or the forge
positively confirms the base branch configures no required status checks):

- from `blocked`, requeue the task with
  `orbit task requeue <task-id> --reason '<why the published head can land>'`
  (or `orbit task update <task-id> --status backlog`);
- from `review`, `orbit task requeue` is refused (`only a blocked task can be
  requeued; <task-id> is review`), so use the plain backlog return
  `orbit task update <task-id> --status backlog` (or append
  `--discard-candidate` to close the pull request and implement fresh).

A pull request that conflicts with its base is refused by both entry points, and
by a `block_triage` decision's requeue answer, whatever else holds; waiting does
not clear it. Whether explicit source repair on the publishing run
(`orbit.run` action `resume`, `source_repair` `inspect`, then `submit` the
returned binding with a `request_key` and a `diagnosis` naming the conflict)
is admitted, and which fields it requires, depends on both the task's status
and the source run's state:

#### Status prerequisites

In `review`, source repair admits `held`
(`review_decision_pending`), `cancelled`, `success`, and kept-inline `failed`
publications.

In `blocked`, source repair admits only a `held`
(`review_decision_pending`) or kept-inline `failed` source (and supersedes an
open requeue decision while keeping the candidate).

Normally bound `success`
and `cancelled` runs fail the source-repair status gate while the task is
`blocked` (and `blocked` cannot transition back to `review`), so discard the
candidate with `orbit task update <task-id> --status backlog
--discard-candidate` (or `orbit task requeue <task-id> --discard-candidate
--reason '<why the candidate should be discarded>'`)
to close the pull request and implement fresh.

#### Field prerequisites (`unmet_acceptance` and `policy_digest`)

A `held`
(`review_decision_pending`) or `cancelled` source returns `policy_digest:
null` on `inspect` and refuses rework fields on `submit`, so leave
`unmet_acceptance` and `policy_digest` unset. A `success` or kept-inline
`failed` source (`review_completion_failure` or `landing_review_failure`)
returns a `policy_digest` on `inspect` and requires both `unmet_acceptance`
evidence on the published candidate and that inspected `policy_digest` on
`submit` (pass `"adopt_retained_edits": true` on `inspect` if a kept-inline
`failed` run left uncommitted edits in its checkout).

### Check whether the publication can be resumed

Both entry points apply the same publication authentication, preserve PR repair
attempts, and cannot authorize repair or renew an expired completion deadline.
A `review` task with failed, pending, missing, or stale required checks stays in
`review`, and its refusal names
`orbit task update <task-id> --status backlog --discard-candidate` without
suggesting blocked-only `orbit task requeue`. The requeue resumes the pull
request only when all of these hold, and otherwise refuses with nothing written:

#### Check the source run

The stopped run is this machine's own single-task delivery, conclusively
stopped (`finished_at` set and worker stopped) in `failed`, `cancelled`, or
`success` state, or `held` for a before-landing review decision
(`review_decision_pending`), still the task's newest execution, and its
candidate was not discarded.

#### Check the receipt and task specification

For a `failed` run whose failure handoff ran (and any non-failed run that
recorded a `pr_failure_handoff` receipt naming itself), the receipt names
this run and the task, keeps the pull request
(`review_completion_failure` or `landing_review_failure`), and its recorded
task specification still matches the task.

A failed run whose final recovery
already requeued the publication has no failure-handoff receipt; instead,
task history must contain exactly one trusted, system-authored schema-v1
non-handoff preservation for this run and record the final recovery outcome
as `Requeued`.

The task specification must still match the run, with no later
edit to its description or acceptance criteria.

The published-head identity
and required-check conditions below still apply.

For a `cancelled`, `success`,
or `review_decision_pending` `held` run without such a receipt, task history
likewise records no `task_fields_updated` edit to the task description or
acceptance criteria at or after the run started.

#### Check the branch and retained candidate

The run's checkpoints authenticate the branch, and the pull request is open
and unmerged at the authenticated published head: the recorded pushed head,
followed through any recorded `pr_auto_fix_pushed` entries and, only for a
review-decision hold (a before-landing review that did not approve, which ends
its run `held` with `review_decision_pending`), the host-attested reviewer
fast-forward its failure handoff pushed ([review-gate.md](RB-16-review-gate.md)).

That published identity must match the remote branch and pull request exactly.

The retained local branch matches that published head, a host-certified clean
base-chase tip, or, for a stopped failed run or review-decision hold, the
attested reviewer repair its failure handoff preserved: a commit `R` above the
published head `P`, recorded as `reviewer_preservation` with decision
`preserved` and kept on `refs/orbit/candidates/<task>/<run>`
([review-gate.md](RB-16-review-gate.md#requeue-a-preserved-reviewer-commit)).

The requeue answer's
`resumes` object reports `P` as `head_sha`, `R` as `candidate_head_sha` and the
ref as `candidate_ref`. `P` stays the remote branch and pull request head, and
the successor adopts `R` and publishes it under a lease on `P`.

A
`preserve_failed` or `commit_refused` handoff preserves no such commit and is
not a candidate (see [review-gate.md](RB-16-review-gate.md)).

#### Check the pull request and required checks

The pull request does not conflict with its base, and the forge reports every
required check on exactly that published head as passed: none failed, none
unfinished, and none configured by classic branch protection or a readable
ruleset missing from the head's results (`required checks have not reported
on the recorded head: <names>`).

Checks on another head describe a different
candidate and are refused.

The required-check policy then decides which of
these cases applies:

| Required-check policy and result | Requeue outcome |
|---|---|
| Classic protection or a repository or organization ruleset is unreadable or truncated. | Refused as `required check policy is unreadable`, even if every reported check passed. |
| Readable policy requires checks, but none is reported as passed on the head. | Refused as `the recorded head reports no required check, so none has passed`. |
| Readable policy requires checks; at least one passed, but a configured check never reported on the head. | Refused as `required checks have not reported on the recorded head: <names>`. |
| Readable policy positively confirms no required status checks in classic branch protection `requiredStatusChecks` or repository or organization rulesets. | Every check the head reports is required, as landing judges it, unless the forge flags a check required. Accepted when each reported check passed, or when none is reported; a failed or unfinished one refuses. |

### Understand the successor run

Requeue resolves the task's bound execution, and that execution must be the stopped `failed`, `cancelled`, or `success` run, or `review_decision_pending` `held` run, that published the candidate, still the task's newest execution.

A footprint-held run that adopted the publication and recommitted it is bound to the task after terminal cleanup, and it is none of those admitted source states, so requeue refuses it.

Its identical-tree commit is not a requeue input.

The next ordinary delivery adopts the publication through that run instead (see [A cancelled published source repair](./RB-29-source-repair-recovery.md#a-cancelled-published-source-repair)).

It writes the same `requeued` decision and publication-preservation record a final-recovery requeue writes, and the answer's `resumes.source` is `pipeline`.

The next run sets up a fresh worktree, adopts the branch and pull request without re-implementing (`resumed_carried`), then validates, pushes and lands it afresh.

Review follows the successor run's own captured `review.timing`:

| Timing | Review behavior |
|---|---|
| `off` (workspace default) | `landing_review_gate_admit` reports `applies: false` (`review_before_landing_off`); `landing_review` is skipped. |
| `before_landing` (for example `--review before-landing` on the successor run) | The published candidate receives before-landing review. |
| Supported legacy `before_pr` (or `--review before-pr`) | `review_gate_admit` gates the candidate before push. |

Requeue authentication preserves the publication independently of that timing; it does not select review for the successor.

The stopped run's worktree does not have to exist.

When checks are still running, requeue once they pass.

When the candidate needs source changes, use the [explicit repair protocol](./RB-28-source-repair-published-pr.md#repair-a-kept-inline-publication-after-completion-expired).

A pull request that already merged is settled with `orbit task settle-merged <task-id>`; a closed one, an unexplained moved head or remote drift (a head that moved to anything other than a recorded auto-fix or an attested reviewer commit), or a changed specification leaves `--discard-candidate` as the exit.

A run whose receipt was written before the receipt named its run and specification is refused the same way.

Do not resume such a run with `orbit job resume`. Its checkpoints reuse the
stopped run's worktree, and a resume whose recorded worktree no longer exists
is refused before the task or the lineage changes.

## A task blocked on transient infrastructure

A deterministic delivery step (worktree, locks, commit, branch, push, pull request, review gate, completion) that lost only to a busy lock (`lock_busy`, a file-lock timeout) or a locked task store did not judge the candidate.

Final recovery classifies it without an agent, blocks the task with a `transient_infra_blocked` history entry, and the failure handoff still publishes the candidate.

A validation step's failure is never classified this way, even when its output quotes the same text, and neither is a claimed leaf's: its task belongs to its owner, and its recovery agent decides as before. `orbit task recheck-blocked` lists these blocks with their class, pull request, whether the probe passes now, how many requeues they have taken, and what holds one (`held`).

The probe is a proxy, not a replay: it checks that the task store takes an
immediate write transaction and that the task's own write lock is then free.
It cannot take the lock that actually timed out, which may have been another
file lock or a remote owner's, so a condition that persists elsewhere can
recur after a requeue.

The owner's clock tick, and `orbit task recheck-blocked --confirm`, requeue a
cleared block onto its candidate through the same records as the operator
requeue, so the next run resumes the same pull request. `recheck-blocked`
reports what holds a block (`held`). Two holds are temporary, and the clock
retries once they pass:

- its run, or an execution claim of the task, has not conclusively stopped
  (its failure handoff may still publish);
- the last attempt hit a transient error: the remote, the forge or the store
  did not answer, or the activity catalog would not load, for example a global
  activity file caught mid-edit. It is recorded as
  `transient_infra_requeue_deferred` and retried no sooner than ten minutes
  later. Once the unreadable file is repaired, the first attempt after the
  backoff loads the catalog and, if the publication authenticates, requeues
  the same candidate.

An unreadable catalog is a deferral, not a refusal: it does not record
`transient_infra_requeue_refused`, and the publication is still authenticated
once the catalog loads.

The other holds leave the block for an operator `orbit task requeue`:

| Hold | Why automation stops |
|---|---|
| Someone other than Orbit's automation commented on or wrote to the task after the block. | A human's call stands. |
| An attempt found that its publication does not authenticate. | The refusal is recorded once (`transient_infra_requeue_refused`), so the forge is not asked again on every tick. |
| Five attempts in a row hit transient errors. | An operator must requeue. |

Each publication (or, when nothing was published, each task) takes at most
two such requeues; after that the task stays blocked for an operator. A
claimed worker that could not reach its owner (`owner_route_unavailable`) is
held for an operator decision immediately: final recovery skips it, release
evidence preserves host suppression, and the owner blocks the task rather
than retrying it. Resolve the route and explicitly requeue the task.

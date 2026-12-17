---
id: RB-31-operator-decision-holds
type: runbook
summary: Resolve tasks held for owner sign-off, blocked by an implementer-declared blocker, or held at the landing review gate.
reader: "an operator handling a task held for owner_signoff_required, task_blocked_by_agent, or landing_review_gate_settle"
question: "how do I approve, salvage, steer, or requeue a task stopped for an operator decision?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: []
last_validated: 2026-12-09
created_date: 2026-12-10
---

# Recover tasks held for owner sign-off, blockers, or landing review

Approve, salvage, steer, or requeue a task stopped for an operator decision. Use it when a run ends `held` for owner sign-off, an implementer blocker, or a landing review-gate escalation.

```sh
orbit run show <run-id> --json
```

**On this page**

- [A task held for owner sign-off](#a-task-held-for-owner-sign-off)
- [A task blocked by an implementer's blocker](#a-task-blocked-by-an-implementers-blocker)
- [A delivery held at the landing review gate](#a-delivery-held-at-the-landing-review-gate)

A run is one execution of a task. `held` means the run stopped and waits for an operator. `blocked` means the task waits in that state. The candidate is the work the run kept. If you have not inspected the run yet, start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run). Placeholders below: `<run-id>` names the held run, `<task-id>` names its task, `<worktree>` names a checkout path, and `<paths>` names files to keep.

| What you see | Where to go |
|---|---|
| Run ends `held` with code `owner_signoff_required` and the task is `blocked` | [A task held for owner sign-off](#a-task-held-for-owner-sign-off) |
| Run ends `held` under `task_blocked_by_agent` with uncommitted work | [A task blocked by an implementer's blocker](#a-task-blocked-by-an-implementers-blocker) |
| Delivery ends `held` or `blocked` with an open pull request at `landing_review_gate_settle` | [A delivery held at the landing review gate](#a-delivery-held-at-the-landing-review-gate) |

## A task held for owner sign-off

A run that ends `held` with code `owner_signoff_required` stopped because its implementer needs recorded owner approval that no agent can record. A stable-tier breaking change is one example. Nothing failed.

The task is `blocked` with the declared message under a `workflow run held:` note. The blocked-task recovery backstop does not act on it. Its system comment and its `candidate_held` history entry name the run, the failed step, the branch, and the candidate head.

The candidate is committed on the run's branch. The handoff tries to push it to `refs/orbit/candidates/<task>/<run>` on `origin`. When the push succeeds, another host can fetch it. When it fails, the comment identifies the host-local candidate, and another host cannot fetch it. No pull request was opened.

Record the approval on the task first. An operator comment or decision approving the change the implementer named is enough. Then move the task back to `backlog` (or `in-progress`) and start a new delivery run.

The handoff tries to push the candidate to its durable ref on `origin`. A successful push lets that run resume it from any host.

If the system comment says the candidate is host-local, recover or push the named head before routing a run to another host. It cannot fetch a host-local candidate and would implement afresh.

Do not run `orbit job resume <held_run_id>`. Resume refuses held runs of this kind.

See [configuration reference](../config/30-validation-holds.md#owner-sign-off-holds-the-run-owner_signoff_required).

## A task blocked by an implementer's blocker

An implementer that cannot proceed declares a blocker. Its run ends `held` under `task_blocked_by_agent` with the blocker kind. Nothing was committed or pushed, and no pull request was opened.

The task is `blocked`. Its one-line system comment names only the run. Inspect it with:

```sh
orbit run show <run-id> --json
```

The status note records the blocker kind, the run ID, the failed step, the candidate head, and the branch. It says no pull request was opened. It does not include the worktree or salvage instructions.

Find those in the run's `pr_failure_handoff` step output, under `worktree` and `recovery`. That output also records the failed step, the candidate head, and the branch. The candidate is uncommitted in that worktree, and no other copy exists.

`orbit job resume <held_run_id>` refuses this run by design. No later run reuses its uncommitted files.

Once the blocker is resolved, keep the candidate before anything else. Leave the worktree in place.

1. From your checkout, inspect its changes and stage only the intended paths:

   ```sh
   git -C <worktree> add -A -- <paths>
   ```

2. Save the staged changes as a patch:

   ```sh
   git -C <worktree> diff --cached --binary HEAD > .orbit/tmp/<task-id>-salvage.patch
   ```

3. Attach the patch to the task:

   ```sh
   orbit task artifact put <task-id> .orbit/tmp/<task-id>-salvage.patch
   ```

   Name it in a task comment. The next run's prompt carries that comment.

4. Once the run has stopped, return the task to backlog:

   ```sh
   orbit task requeue <task-id> --discard-candidate --reason '<why it can continue>'
   ```

Requeue is refused while the run still runs. A plain requeue refuses while the recorded worktree stays dirty or cannot be verified.

Explicit discard records that the next run starts fresh. The next run starts fresh from the base.

The refusal from `orbit job resume` repeats these steps with the run's own worktree and branch. See [configuration reference](../config/30-validation-holds.md#agent-declared-blockers-stop-the-run).

## A delivery held at the landing review gate

During delivery, the pipeline runs the before-landing review gate at step `landing_review_gate_settle`. When final recovery escalates from this step, it records the task history event `final_recovery_escalated`. The delivery run then ends `held`, or the task becomes `blocked` with an open pull request.

Unlike a transient forge failure (see [A delivery held for the forge](./RB-30-environment-and-provider-holds.md#a-delivery-held-for-the-forge)), a run held at the landing review gate requires an operator decision.

### Read the situation

Before deciding how to recover the task, gather three pieces of evidence.

1. Read the review verdict and findings:

   ```sh
   orbit run logs <run-id> -s landing_review_gate_settle
   ```

   Check whether the reviewer returned `verdict complete`, `verdict incomplete`, or `verdict reject`. Note the finding count, such as 0 findings versus concrete defect findings.

2. Read the escalation note in the task history:

   ```sh
   orbit task show <task-id>
   ```

   Look for the `final_recovery_escalated` event under `History:`. Its note says why final recovery escalated rather than settling or retrying automatically.

3. Read the open pull request's required checks on the forge, such as GitHub CI check status. Confirm whether every required check passes on the candidate head.

### The decision rule

The evidence decides the recovery path. Each case below needs its own steps, so each has its own heading.

#### Merge a clean candidate whose checks are green

The reviewer returned `verdict incomplete` with 0 findings because of an environmental or baseline condition, not a defect in the candidate diff. Examples are an empty `workflow.required_validation_commands`, a host-resident baseline failure on a specific runner (see [A task held for a red base](./RB-30-environment-and-provider-holds.md#a-task-held-for-a-red-base)), or `validation_contradicted` from a reproduction check using a reverted fix.

When every required check on the pull request is green, merge the pull request directly on the forge. Then settle the task to `done`:

```sh
orbit task settle-merged <task-id>
```

See [A delivery pull request merged outside Orbit](./RB-33-settle-merged-delivery-prs.md#a-delivery-pull-request-merged-outside-orbit) for settlement rules.

#### Steer a candidate with a real finding

The reviewer returned `verdict reject` with a genuine defect. Examples are an unbounded scan, or a summary-only finding where the implementation omitted required deliverables.

Steer the agent by appending an operator comment that explains the correction:

```sh
orbit task update <task-id> --comment '<guidance on fixing the finding>'
```

Then requeue the task:

```sh
orbit task requeue <task-id> --reason '<why the task is requeued>'
```

See [Requeue a failure-handoff task onto its published candidate](./RB-27-requeue-published-candidate.md#requeue-a-failure-handoff-task-onto-its-published-candidate) and [An escalated run that published its own pull request](./RB-27-requeue-published-candidate.md#an-escalated-run-that-published-its-own-pull-request).

#### Re-scope criteria the leaf cannot measure

The escalation arose from acceptance criteria the leaf cannot measure or reach inside an isolated execution worktree. Examples are live-drain throughput numbers or deployed-service metrics.

Re-scope the task's acceptance criteria to what the leaf's own build can demonstrate. Keep the existing candidate as an attached patch artifact:

```sh
orbit task artifact put <task-id> .orbit/tmp/<patch-file> --path <artifact-name>
```

Then update the criteria (or attach with `orbit task update <task-id> --artifact <path=content>`):

```sh
orbit task update <task-id> --acceptance-criteria '<scoped-criterion-1>' --acceptance-criteria '<scoped-criterion-2>'
```

Then requeue or re-run the task under the reachable criteria.

### Refusals and workarounds

An operator recovering a held or blocked delivery may meet two common refusals.

#### A held run without a review-decision hold refuses requeue

Green requeue of a `held` run needs a finished run, a stopped worker, and recorded steps that identify the before-landing review-decision hold.

In that case, `orbit task requeue <task-id> --reason '<why the candidate can continue>'` authenticates the candidate. It resumes its pull request when it stays open at the authenticated published head. That head is the recorded head, or a head advanced by recorded auto-fix (`pr_auto_fix_pushed`) or an attested reviewer commit ([review-gate.md](./RB-16-review-gate.md)).

Every required check must pass, or the forge must confirm a zero-required-check base. An unfinished run, an unexplained moved head, or a held run without that recorded decision still refuses candidate preservation.

Workaround: when the candidate should be retired, save its patch first as a task artifact with `orbit task artifact put` (or `orbit task update --artifact`). Then discard the candidate to implement fresh:

```sh
orbit task requeue <task-id> --discard-candidate --reason '<reason for fresh run>'
```

The alternative is `orbit task update <task-id> --status backlog --discard-candidate`.

#### A task in `review` cannot be requeued without discarding

Plain `orbit task requeue` accepts only tasks in `blocked` status (`only a blocked task can be requeued; <task-id> is review`).

When the published candidate is unchanged and its pull request stays open at the recorded head with every required check green (or zero required checks confirmed by the forge), return it to `backlog` with:

```sh
orbit task update <task-id> --status backlog
```

That preserves and resumes that publication. To continue editing a held run's published candidate, use [explicit source repair](./RB-28-source-repair-published-pr.md#repair-a-held-runs-published-candidate).

To retire the stopped candidate and implement afresh, discard it with:

```sh
orbit task requeue <task-id> --discard-candidate --reason '<reason>'
```

The alternative is `orbit task update <task-id> --status backlog --discard-candidate`. This discards the preserved candidate and closes any unmerged Orbit pull request. It returns the task to `backlog` for fresh execution.

When no live run watches the pull request, see also [A conflicting or red pull request no run is watching](./RB-32-unwatched-delivery-prs.md#a-conflicting-or-red-pull-request-no-run-is-watching).

Related: [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run) · [Recover tasks held for a red base, provider, or forge](./RB-30-environment-and-provider-holds.md).

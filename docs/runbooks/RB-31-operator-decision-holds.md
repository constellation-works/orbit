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
---

# Recover tasks held for owner sign-off, blockers, or landing review

Use this runbook when a run stopped for an operator decision: required owner sign-off, an implementer-declared blocker with uncommitted work, or an escalation at the landing review gate. Start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run).

## A task held for owner sign-off

A run that ends `held` with code `owner_signoff_required` stopped because its
implementer needs recorded owner approval that no agent can record (for
example, a stable-tier breaking change). Nothing failed. The task is
`blocked` with the declared message under a `workflow run held:` note, which
the blocked-task recovery backstop does not act on, and its system comment (and
`candidate_held` history entry) names the run, failed step, branch and
candidate head. The candidate is committed on the run's branch, and the
handoff tries to push it to `refs/orbit/candidates/<task>/<run>` on `origin`.
If the push succeeds, another host can fetch it; if it fails, the comment
identifies the host-local candidate and another host cannot fetch it. No PR
was opened.

Record the approval on the task (for example, an operator comment or decision
approving the change the implementer named). Then move the task back to
`backlog` (or `in-progress`) and start a new delivery run. The handoff tries
to push the candidate to its durable ref on `origin`, so a successful push
lets that run resume it from any host. If the system comment says the
candidate is host-local, recover or push the named head before routing a run
to another host; it cannot fetch a host-local candidate and would implement
afresh. Do not run `orbit job resume <held_run_id>`: resume refuses held runs
of this kind.
See [configuration reference](../config/05-workflow-validation.md#owner-sign-off-holds-the-run-owner_signoff_required).

## A task blocked by an implementer's blocker

An implementer that cannot proceed declares a blocker, and its run ends `held`
under `task_blocked_by_agent` with the blocker kind. Nothing was committed or
pushed, and no PR was opened. The task is `blocked`, and its one-line system
comment names only the run; inspect it with `orbit run show <run-id> --json`.
The status note records the blocker kind, run ID, failed step, candidate head,
and branch, and says no PR was opened. It does not include the worktree or
salvage instructions. Find those in the run's `pr_failure_handoff` step output,
under `worktree` and `recovery`. The output also records the failed step,
candidate head, and branch. The candidate is uncommitted in that worktree, and
no other copy exists.

`orbit job resume <held_run_id>` refuses this run by design, and no later run
reuses its uncommitted files. Once the blocker is resolved, keep the candidate
before anything else:

1. Leave the worktree in place.
2. From your checkout, inspect its changes and stage only the intended paths:
   `git -C <worktree> add -A -- <paths>`, then save them with
   `git -C <worktree> diff --cached --binary HEAD > .orbit/tmp/<task-id>-salvage.patch`.
3. Attach the patch with `orbit task artifact put <task-id> .orbit/tmp/<task-id>-salvage.patch`,
   and name it in a task comment, which the next run's prompt carries.
4. Once the run has stopped, return the task to backlog with `orbit task requeue <task-id>
   --discard-candidate --reason '<why it can continue>'`. Requeue is refused while the run still
   runs, and a plain requeue refuses while the recorded worktree stays dirty or cannot be
   verified; explicit discard records that the next run starts fresh. The next run
   starts fresh from the base.

The refusal from `orbit job resume` repeats these steps with the run's own
worktree and branch. See [configuration reference](../config/05-workflow-validation.md#agent-declared-blockers-stop-the-run).

## A delivery held at the landing review gate

During delivery, the pipeline runs the before-landing review gate at step
`landing_review_gate_settle`. When final recovery escalates from this step
(recording the task history event `final_recovery_escalated`), the delivery run
ends `held` or the task becomes `blocked` with an open pull request.

Unlike a transient forge failure (see [A delivery held for the forge](./RB-30-environment-and-provider-holds.md#a-delivery-held-for-the-forge)),
a run held at the landing review gate requires an operator decision.

### Read the situation

Before deciding how to recover the task, gather three pieces of evidence:

1. **Review verdict and findings:** Inspect the captured logs for the review gate step:
   ```bash
   orbit run logs <run-id> -s landing_review_gate_settle
   ```
   Check whether the reviewer issued `verdict complete`, `verdict incomplete`,
   or `verdict reject`, and note the finding count (such as 0 findings versus
   concrete defect findings).
2. **Escalation note in task history:** Inspect the task's history entries:
   ```bash
   orbit task show <task-id>
   ```
   Look for the `final_recovery_escalated` event under `History:` and read its note,
   which details why final recovery escalated rather than settling or retrying
   automatically.
3. **Pull request required checks:** Inspect the open pull request on the forge (such
   as GitHub CI check status). Confirm whether all required checks are passing on
   the candidate head.

### The decision rule

The evidence determines which recovery path to take:

- **0 findings, every required check green, and the failure unrelated to the diff:**
  The reviewer returned `verdict incomplete` with 0 findings because of an
  environmental or baseline condition rather than a defect in the candidate diff—such
  as an empty `workflow.required_validation_commands`, a host-resident baseline
  failure on a specific runner (see [A task held for a red base](./RB-30-environment-and-provider-holds.md#a-task-held-for-a-red-base)),
  or `validation_contradicted` from a reproduction check using a reverted fix. If every
  required check on the pull request is green, merge the pull request directly on the
  forge, then settle the task to `done`:
  ```bash
  orbit task settle-merged <task-id>
  ```
  See [A delivery pull request merged outside Orbit](./RB-33-settle-merged-delivery-prs.md#a-delivery-pull-request-merged-outside-orbit)
  for settlement rules.
- **A real finding:**
  The reviewer returned `verdict reject` with a genuine defect (such as an unbounded
  scan or a summary-only finding where the implementation omitted required deliverables).
  Steer the agent by appending an operator comment explaining the correction, then requeue:
  ```bash
  orbit task update <task-id> --comment '<guidance on fixing the finding>'
  orbit task requeue <task-id> --reason '<why the task is requeued>'
  ```
  See [Requeue a failure-handoff task onto its published candidate](./RB-27-requeue-published-candidate.md#requeue-a-failure-handoff-task-onto-its-published-candidate)
  and [An escalated run that published its own pull request](./RB-27-requeue-published-candidate.md#an-escalated-run-that-published-its-own-pull-request).
- **Unreachable criteria:**
  The escalation arose from acceptance criteria the leaf cannot measure or reach inside
  an isolated execution worktree (such as live-drain throughput numbers or deployed-service
  metrics). Re-scope the task's acceptance criteria to what the leaf's own build can
  demonstrate, keep the existing candidate as an attached patch artifact, and update the
  criteria:
  ```bash
  orbit task artifact put <task-id> .orbit/tmp/<patch-file> --path <artifact-name>
  orbit task update <task-id> --acceptance-criteria '<scoped-criterion-1>' --acceptance-criteria '<scoped-criterion-2>'
  ```
  (or attach via `orbit task update <task-id> --artifact <path=content>`). Then requeue or
  re-run the task under the reachable criteria.

### Refusals and workarounds

An operator attempting to recover a held or blocked delivery may meet two common refusals:

- **A held run without a review-decision hold refuses source-repair requeue:**
  Green requeue of a `held` run requires a finished run, a stopped worker, and recorded steps
  that identify the before-landing review-decision hold. In
  that case, `orbit task requeue <task-id>` authenticates the candidate and resumes its pull
  request when it remains open at the authenticated published head — the recorded head, or a
  head advanced by recorded auto-fix (`pr_auto_fix_pushed`) or an attested reviewer commit
  ([review-gate.md](RB-16-review-gate.md)) — with every required check passed (or a forge-confirmed
  zero-required-check base). An unfinished run, an
  unexplained moved head, or a held run without that recorded decision still refuses candidate
  preservation. **Workaround:** If the candidate should be retired, save its patch first as a
  task artifact using `orbit task artifact put` (or `orbit task update --artifact`), then discard
  the candidate to implement fresh:
  ```bash
  orbit task requeue <task-id> --discard-candidate --reason '<reason for fresh run>'
  ```
  (or `orbit task update <task-id> --status backlog --discard-candidate`).
- **A task in `review` cannot be requeued without discarding:**
  `orbit task requeue` without `--discard-candidate` accepts only tasks currently in `blocked` status (`only a blocked task can be requeued; <task-id> is review`).
  When the task's published candidate is unchanged and its PR is open at the
  recorded head with every required check green (or zero required checks
  confirmed by the forge), return it to `backlog` with
  `orbit task update <task-id> --status backlog` to preserve and resume that
  publication.
  To continue editing a held run's published candidate, use
  [explicit source repair](./RB-28-source-repair-published-pr.md#repair-a-held-runs-published-candidate).
  To retire the stopped candidate and implement afresh, discard it with
  `orbit task requeue <task-id> --discard-candidate --reason '<reason>'` (or
  move the task to `backlog` with `orbit task update <task-id> --status backlog --discard-candidate`).
  This discards the preserved candidate, closes any unmerged Orbit pull request, and returns
  the task to `backlog` for fresh execution. If no live run watches the pull request, see
  also [A conflicting or red pull request no run is watching](./RB-32-unwatched-delivery-prs.md#a-conflicting-or-red-pull-request-no-run-is-watching).

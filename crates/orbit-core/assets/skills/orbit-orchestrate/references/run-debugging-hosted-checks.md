# Diagnose hosted checks and red bases

## Contents

- [Hosted-check failures and inherited red bases](#hosted-check-failures-and-inherited-red-bases)
  - [Inspect the owner, task and provider evidence](#inspect-the-owner-task-and-provider-evidence)
  - [Interpret the classification before choosing recovery](#interpret-the-classification-before-choosing-recovery)
  - [Recognize the bounded wait and its outcome](#recognize-the-bounded-wait-and-its-outcome)

## Hosted-check failures and inherited red bases

For owner landing waiting on or stopped by a failed hosted check: classify
required and review-owed checks on the pinned PR head before spending candidate
recovery. A red rollup alone proves neither a code defect nor an abandoned run.

### Inspect the owner, task and provider evidence

1. On the owning host and workspace, inspect the landing run, delivery leaf and
   drain; the shipped `task_landing_pipeline` uses step `land` for activity
   `handoff_land`:

   ```bash
   orbit run show <landing-run-id> --no-reconcile --json
   orbit run show <landing-run-id> --step land --no-reconcile --json
   orbit run events <landing-run-id> --no-reconcile --json
   orbit run logs <landing-run-id> --step land --no-reconcile --json
   orbit tool run orbit.task.show --input '{"id":"<task-id>","fields":["status","job_run_id","external_refs","history","comments"]}'
   ```

   - Copy actual step IDs for a customized job. Run JSON uses `.run.state`; a
     step read exposes `step_output`. Read the run error and task history even
     if a failed deterministic step has no output or agent log. The commands
     read only their own host; without owner access, report the gap, never a
     follower's store.

2. In task history, read `event` and decode its JSON `note`:
   - `landing_waiting_for_base`: `state: "waiting_for_base"`, `head`, `reason`,
     absolute `deadline_ms`: a bounded poll, not a cue to restart it.
   - `ci_base_suspect`: `base`, `head`, `check`, `signature`, `run_id`, `job_id`,
     `run_attempt`, `pr_number`, `event`, `started_at`, `completed_at`, `reason`.
   - `ci_base_suspect_reclassified`: `head`, `check`, `signature`, `from`
     (`base-suspect`), `to` (`candidate`), `base_run_id`, `base_sha`,
     `base_tip`, `pr_number`: base proven green, candidate requeued, not held.
   - `ci_check_rerun`: `head`, `run_id`, `pr_number`, `event`, and `jobs[]`
     with the earlier attempt's `check`, `classification`, `signature`,
     `job_id`, `run_attempt`, `started_at`, `completed_at`.
   - `pr_base_update_reserved`: `execution`, `repository`, `pr_number`,
     `head_sha`, `base_sha`, `base_branch`, `deadline_ms`, `evidence`.
     Inherited handoff recovery names `evidence.cause: "inherited"` and
     `evidence.handoff_id`; count reservations for that PR, not polls.

     - A no-edit rerun's refresh uses `evidence.cause: "base_inherited_refresh"`
       with `trigger: "no_edit_rerun_failed"`, `rerun_failure`, `fork_point`,
       `landed_base` and `checks` ([no-edit refresh](run-debugging-no-edit-rerun.md#a-failed-no-edit-rerun-refresh-before-hold)).
   - A landing wait whose note has `state: "read_deferred"` (provider throttling) or `state: "job_logs_unavailable"` (all-unknown logs): a bounded read wait, not a cue to restart it. See the last section below.
   - `landing_stopped`: stop reason with classification, diagnostic
     signature/log excerpt or the unreadable evidence; the owner claim's
     stopped landing attempt keeps it all. Structured PR refusals have
     `kind: "owner_landing_refusal"`, `reason`, `repairable`, `accepted`,
     `observation` and, for a requeue stop, `requeue: true`.

   Completed landing output has `phase: "landed"` and `evidence`;
   `evidence.check_recovery` lists any check-recovery actions. Recovery activity
   success alone proves no check passed and no PR merged.

3. Independently inspect the PR, the exact failed job and base push runs with
   the installed GitHub CLI in the owning repository:

   ```bash
   gh pr view <pr-number> --repo <owner/repo> --json number,url,state,headRefOid,baseRefName,mergeStateStatus,statusCheckRollup
   gh pr checks <pr-number> --repo <owner/repo> --required
   gh run view <workflow-run-id> --repo <owner/repo> --attempt <attempt> --verbose
   gh run view <workflow-run-id> --repo <owner/repo> --attempt <attempt> --job <job-id> --log
   gh run list --repo <owner/repo> --branch <base-branch> --event push --commit <base-sha>
   ```

   - Repeat for the relevant base runs. Record workflow and job name, failed
     step, emitted diagnostic signature, head/base SHAs, event, PR
     association, run/attempt IDs and timestamps; a shared job name or
     failed-step label alone is insufficient.
   - Latest-base push evidence walks first-parent history to the newest
     success or failure for the same job.
     - Each lookup reads at most eight commits where the job is not running,
       including the starting commit and a decisive result. At most seven
       silent commits can precede a decisive result; after eight silent
       commits, the search stops before another commit. Each lookup reads at
       most 20 commits total.
     - An absent job or one ended cancelled, skipped or neutral is silent. A
       running job is passed without counting toward eight.
     - A duplicate listing, completed job without a verdict, unreadable
       listing or history, or exhausted bounds leaves no result.
     - A green result behind the base tip counts only when its commit contains
       every commit recorded red for this head. A red result behind a running
       job is no evidence.
     - A green result behind a running job proves the base was repaired only
       when its commit contains all recorded-red commits and the fork point's
       red commit when known, at least one such red commit is known, and the
       PR head does not already contain the green commit.

   An unreadable listing/log is a gap, never a passing base.

### Interpret the classification before choosing recovery

| Class | Decisive evidence and owner-landing behavior |
|---|---|
| **Inherited** | The same signature fails on the accepted base, or a moved base tip passes the same workflow/job. Untouched-file failures go through base-suspect unless matching base failure evidence proves inheritance. An approved held handoff stops before reserving or sending a branch update. Otherwise, if admitted, landing updates the PR branch onto the current base and rereads checks; a still-red or unproven base waits, no repair agent. |
| **Transient** | Logs show runner or network failure. Landing reruns failed jobs within `workflow.ci_infrastructure_retry.max_attempts` (default 3), with exponential backoff from `workflow.ci_infrastructure_retry.backoff_seconds` (default 60). Budget exhaustion records the attempt count and fails the landing run. The candidate stays in review without a typed held-run outcome or code repair. Orbit classifies dependency handoff failures from step names alone when every failed check on the PR head is answered by an unsuccessful workflow job, all answering jobs belong to one workflow run, and every unsuccessful job in that run has a `failure` conclusion and exactly one reported failed step matching `workflow.ci_infrastructure_retry.handoff_steps`. When the shortcut does not apply, Orbit classifies ordinary workflow job failures from their individual logs. An unreadable log can leave a failure unknown. Cancelled or timed-out jobs keep their conclusion-only route without reading logs. |
| **Base-suspect** | The log cites only files the candidate did not change and the base does not show the same failure. Wait for a successful same-check push run on the accepted base ancestry; even a pass predating the PR failure permits only one unchanged-head PR rerun. A passing rerun clears it; candidate attribution needs the same signature repeated on it. A matching base failure stays inherited. Exhaustion of `max_base_ci_cycles` follows the bounded wait below. |
| **Candidate** | A real diagnostic and readable base evidence do not explain the failure, or the unchanged-head rerun repeats the base-suspect signature after a same-check base pass. A set with no cause evidence (no aggregate, no changed-file citation, no transient, inherited, unknown or inconclusive job) on a head with no prior rerun first gets one unchanged-head classification rerun, spending the shared once-per-head reservation before sending; a repeat failure requeues. Other candidate failures requeue at once (see the bounded wait below). |
| **Workflow failed before jobs** | A pinned-head workflow run completed non-success with an empty complete job listing, and a required context from it is absent. Completion stops waiting on that poll. If the candidate diff changes the workflow file, `--auto-fix` admits ordinary candidate repair directly (workflow path, run, attempt, readable provider diagnosis), no classification rerun first; without `--auto-fix`, completion stops in review with that evidence. Otherwise completion uses the PR's single cumulative infrastructure rerun and holds if it fails again, no agent repair. A queued or running workflow with no jobs stays pending. An absent context never passes or authorizes a merge. Final recovery gets the candidate-owned classification, excluding `rerun_ci`; repair or requeue through the candidate's admitted lane. |
| **Unknown** | An unreadable log, including a truncated log without a selected diagnostic, leaves its job unknown. Readable evidence takes precedence. When all entries are unknown, landing waits 5, 10 and 20 seconds within its deadline, then holds in review as `delivery_forge_observation_unavailable` with a `job_logs_unavailable` waiting gate. For an eligible retry, the owner sweep re-reads logs for up to 60 seconds and resumes classification once they are readable, even while CI stays red. An expired bounding base-update reservation or unreadable reservation history parks the retry before the probe. A readable merge past the expired reservation's head can still qualify for readback. A cancelled or timed-out job is transient from its conclusion. |
| **Inconclusive** | A read log has no diagnostic, so its signature is just the step name, or a classification rests on fails, such as the base jobs or a base log. Stop in review; do not rerun, update or repair. |

An unchanged-head rerun must be a verified `pull_request` execution for the same
PR and head: the same workflow run, a later `run_attempt` started after the
earlier attempt completed, same check and signature. Check provider evidence
against `ci_base_suspect` or `ci_check_rerun`; a suspicion note, another
push/dispatch run or a green base alone cannot spend the repair.

`ci_check_rerun.jobs[].classification` is `transient`, `flaky` (including the
rerunnable untouched-file case) or `unattributed` (the pre-repair
classification rerun). A flaky or unattributed rerun keeps one shared
reservation; only a pure logged transient set expands to the infrastructure
retry budget.

Each failed required check needs its own evidence. A required aggregate check
with no answering workflow job is candidate-owned only if its own failure
annotations all name changed files; otherwise inconclusive. Passing analysis
jobs do not clear a failed aggregate.

### Recognize the bounded wait and its outcome

An approved held handoff stops before reserving or sending a branch update
(store base-update admission also refuses it), because updating would create an
unapproved version.

For other handoffs, inherited handoff base updates share a persisted budget of
three cumulative updates, each onto a different base commit, across polls,
retries and restarts. After the first, a newer tip where every inherited job
passes can permit another. A red, pending or unproven tip waits within the
landing deadline, budget spent or not.

Only a head already containing that passing tip that still fails earns candidate
repair (one automatic repair, then requeue). These are verified merges of base
advances into the PR branch; landing never edits or rebases the candidate to
bypass a check.

`landing_waiting_for_base` shows the wait. At the landing deadline an unresolved
base wait stops in review with the reason `the base never recovered before the
landing deadline`, and never reclassifies. Base-suspect observations get
`max_base_ci_cycles` (default 3) per unchanged head/check/signature.

At exhaustion, a same-check pass on a base-branch push run at a commit
containing the candidate's base, with no same-check failure there or on the
landing tip, proves the base green: the failure is reclassified `candidate`
(`ci_base_suspect_reclassified`) and requeues to the backlog.

Without that proof (no pass, a red tip or an unreadable base), exhaustion holds
the candidate in review as `delivery_base_checks_pending`, naming check,
signature and missing evidence.

CI retry evidence unreadable (plan authentication or log reads) for the same
cycle count escalates: a same-check base pass sends a flaky failure to
candidate repair (or requeue once spent).

Candidate failures keep immediate requeue, inherited ones base update/wait
(except approved held handoffs, which stop before reserving or sending a branch
update); other classes stop naming the read failure. Read the effective activity
input and recorded deadline; never extend or restart the wait by assumption.

A conclusive candidate failure ends the claim and returns the task to `backlog`
at once, keeping the candidate and failure evidence for its next run, subject to
the landing repair budget. The landing run is held as
`delivery_landing_repair_requeue`, not failed, and is neither resumed nor handed
back to completion. Exhausting the landing repair budget blocks the task for an
operator.

Unresolved base waits and undecided classification keep the candidate in review
without ending the claim. Confirm the actual task and latest landing attempt
state before recommending any action.

Two read waits sit outside the base wait. Neither is a classification, and
neither reruns, updates or repairs anything:

- **Provider throttling** (`read_deferred`): a rate-limited read of the head's
  jobs, a failed job's log or a base comparison waits for the provider's
  not-before time, at most three waits per landing pass. A not-before at or past
  the landing deadline, or a read still throttled after those waits, holds the
  landing as `delivery_forge_observation_unavailable` with the reset in its
  reason. `orbit job resume` continues it once the forge answers.
- **All-unknown logs** (`job_logs_unavailable`): landing waits 5, 10 and 20
  seconds only when every entry is unknown, as in the Unknown row above. Each
  wait leaves a landing wait with that state. After the last one, or when the
  next wait would pass the deadline, the landing holds with a
  `job_logs_unavailable` waiting gate.

  Only an eligible owner retry probes the gate. The sweep checks backoff,
  remaining retries and live jobs first. An expired bounding base-update
  reservation or unreadable reservation history parks the retry. A readable
  merge past the expired reservation's head can still qualify for readback to
  verify and settle the merge. See
  [parked retries](run-debugging-review-delivery.md#review-deliveries-without-a-handoff).

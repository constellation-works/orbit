---
id: RB-26-resume-and-replay-runs
type: runbook
summary: Resume an interrupted, failed, timed-out, or eligible held run from checkpoints, handle unchanged published completion observations, or replay from step zero.
reader: "an operator continuing a stopped or forge-observation-held job run"
question: "when can I resume this run from checkpoints, and when must I replay it?"
tags: [operations, jobs, runs, recovery, debugging]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job, auditability]
related_artifacts: [ORB-10070, ORB-17179]
last_validated: 2027-01-02
created_date: 2026-12-10
updated_date: 2027-01-02
---

# Resume or replay a stopped run

Resume a stopped job run from its checkpoints, the saved results of completed steps, or restart it from step zero. Use this when a run ended `interrupted`, `failed`, `timeout`, or in a resumable `held` state; first find the leaf run ID, the run that did the work, with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run).

```sh
orbit job resume <run_id>
```

**On this page**

- [Resume from checkpoints](#resume-from-checkpoints)
- [Replay from the beginning](#replay-from-the-beginning)
- [When resume is refused](#when-resume-is-refused)
- [What a resume does to the task and pull request](#what-a-resume-does-to-the-task-and-pull-request)
- [An unchanged published completion observation](#an-unchanged-published-completion-observation)

## Resume from checkpoints

The v2 executor checkpoints every completed top-level step into `job_run_states.pipeline_state_json`. That is one row per run, beside `job_runs`, in `~/.orbit/orbit.db`. There is no separate checkpoint file.

### Check that the run's state allows a resume

Resume accepts the states below, except on [an explicit source-repair run](#an-explicit-source-repair-run), which it refuses in every state. Any other state errors with `resume requires an interrupted, failed, or timed-out run`. A forge is the hosted Git service that holds the pull request.

| State | What it means and what to do |
|---|---|
| `interrupted`, `failed`, `timeout` | Resume accepts it. |
| `held`, push refused by the forge | Resume accepts it. See [A delivery held for the forge](./RB-30-environment-and-provider-holds.md#a-delivery-held-for-the-forge). |
| `held` as `delivery_forge_observation_unavailable` | The completion or publication could not read the forge. Resume accepts it. See [An unchanged published completion observation](#an-unchanged-published-completion-observation). |
| `held` as `delivery_check_evidence_inconclusive` | Resume rechecks the pull request and its required checks when evidence is readable again. |
| `held` as `base_chase_exhausted` | Resume continues from certified checkpoints with a fresh budget for following the moving base. |
| `held` as `review_budget_exhausted` | Reset the local review budget before resuming. Admission checks the budget again. |
| `held` as `delivery_merge_quota_unsent` | The local GitHub quota guard refused the merge request before sending it. An owner drain with `--complete` resumes eligible runs after the reset. You can also resume the run manually once quota returns. |
| `held` as `delivery_task_held` | A task of the delivery is held, or a task or the delivery record could not be read. Resume refuses this run and every other run of its retry lineage, before and after a release. Release a recorded hold with `orbit task update <task-id> --release-hold` when its conditions are met. An unread task or delivery has nothing to release: restore access, and if the read keeps failing merge it by hand. See [a held task](../config/30-validation-holds.md#delivery_task_held). |
| `held` as `operator_stopped` | The host manager stopped the run. Resume accepts it. |
| `held`, stopped by an implementer's blocker | Resume refuses it, with salvage steps in [a task blocked by an implementer's blocker](./RB-31-operator-decision-holds.md#a-task-blocked-by-an-implementers-blocker). |
| Any state or hold code, on an explicit source-repair run | Resume refuses it, whatever the rows above say. See [an explicit source-repair run](#an-explicit-source-repair-run). |

For `delivery_merge_quota_unsent`, resume re-observes the same pull request, reviewed head, base and current gates before it sends a merge. An early retry or continued exhaustion holds again. See [merge quota holds](../config/30-validation-holds.md#delivery_merge_quota_unsent) for automatic recovery eligibility and spacing.

### Resume the leaf run, not its wrapper

A ship or drain coordinator, the run that launches child runs, fails only because a child run failed. Resuming it re-checks that same failed child result and fails again.

`orbit run show <coordinator>` prints a `Resume:` line naming the failed leaf whenever one can be resumed (`orbit job resume <leaf>`). The leaf carries the worktree and checkpoints. On success it hands the task to `review` like the original run would have.

### See what the command does

The command submits a detached worker and returns the new run ID. The worker continues after the CLI exits.

Use `orbit run show <new_run_id>` to inspect it. Or add `--wait` to block until it finishes and receive a nonzero exit status if the run does not succeed.

Resume starts a new linked run with `attempt + 1` and `retry_source_run_id` set. Checkpointed steps are skipped and their outputs are replayed into the pipeline. A run with no successful checkpoints degrades to a full replay.

```text
$ orbit job resume jrun-20260704-0927-2
$ orbit run events jrun-20260704-0928
│ 2026-07-04T09:28:15Z   -         run.started         cli:demo_sleep_long                                   │
│ 2026-07-04T09:28:15Z   nap_one   step.skipped        step=nap_one reason=resume: step already completed    │
│                                                      in checkpointed run (index 0)                         │
│ 2026-07-04T09:28:15Z   nap_two   step.started        nap_two                                               │
│ 2026-07-04T09:28:17Z   run.finished        success                                                         │
```

### Know which job definition a resume runs

A run submitted from a direct job YAML file keeps that definition. Resume copies the snapshot stored beside the source run onto the new run, and a later resume of that new run copies it again.

Deleting the original file, or installing a catalog job with the same name, does not change which definition the resumed run executes. A catalog-backed run still resolves its job name from the catalog.

Resume first uses the run's pinned definition snapshot, when one was recorded. A run started from a raw YAML path does not need that job registered under `resources/jobs/`. It can resume after the original YAML file is gone.

Only a run without a recorded definition snapshot needs its job in the catalog (`orbit job list --all`). Referenced activities still resolve through the current activity catalog.

## Replay from the beginning

When checkpoint outputs are invalid or the run must start from step zero:

```sh
orbit job replay <run_id>
```

Replay runs in the foreground and exits nonzero unless the new run succeeds.

For `orbit run job` and `orbit job resume`, add `--wait` to wait for the terminal outcome and exit nonzero unless it succeeds. A run that ends `held` exits nonzero because delivery is still waiting on evidence or the forge.

## When resume is refused

Resume refuses in the cases below, usually before it creates a run. Each case names what to do instead.

### The worktree no longer exists

A resume reuses the worktree its checkpoints recorded. When that worktree no longer exists, the resume is refused before the task or the run lineage changes. The steps it would rerun cannot start there.

A blocked task whose run published a pull request is requeued instead (`orbit task requeue`). Its next run sets up a fresh worktree on the published branch.

### A blocked task cannot be readmitted

A resume can readmit a task owned by any run in the retry lineage, including the original run when you resume a retry. A `blocked` task qualifies if its latest status transition records a block by a run in the lineage. A `backlog` task qualifies only on a completion repair and only if its latest status transition records a requeue by a run in the lineage.

Resume skips tasks owned by another run in the lineage that is still live. It also skips manual blocks, manual requeues, and other statuses (including `backlog` outside completion repair).

If the source names a task bound to a run outside the lineage or to the same run ID on another machine, [resume refuses before creating a run](#a-task-is-bound-to-a-different-run).

When an eligible task cannot be readmitted, the resume is refused. The usual cause is that the task's footprint, the files it declares, overlaps an execution claim held by another run.

The check normally runs before the resumed run is created (a pre-creation refusal), and when it fails there the outcome sentence is `Nothing was changed.` If the obstacle appears only after the run is created (a post-creation refusal), the outcome sentence is `No step was started.`

The refusal names the task, its status, and what prevented readmission, followed by the outcome sentence and then the clearance text and retry command:

- For a footprint overlap, it also names the holding task and run in the failure detail, then after the outcome says to wait for the holding run to finish (or recover its execution claim) and retry `orbit job resume <run_id>`. See [claim recovery](./RB-38-claim-recovery.md).
- For any other cause, after the outcome it says to resolve what prevented readmission and retry `orbit job resume <run_id>`.

A task already in `in-progress`, `review` or `done` does not cause this refusal.

### The leaf run is claimed

A **claimed** leaf, a run bound to a claim, cannot use this path. That holds whether its claim is still live or has settled. Resume would mint a different run that cannot inherit the claim/run binding, so the command refuses and names deliberate recovery.

1. Inspect the claim on the owner with `ORBIT_OPERATOR=1 orbit tool run orbit.drain.claims --input '{"task_id":"<task-id>"}'` (add `"state":"active"` only when you expect a live claim). Filter by `task_id` or `state: "active"` rather than listing unfiltered, which also includes settled history and may be large.
2. Reconcile any uncertain merge.
3. Do not ship the same task again.

See [claimed-run resume refusal](./RB-38-claim-recovery.md#interrupted-claimed-run-resume-refusal).

When final recovery of a claimed leaf escalated an exhausted review budget, the escalation's open decision request names two things in its `operator_detail`. They are the owner host and the exact `orbit task requeue` command. Read it with `orbit task show <task> --json` under `open_decisions[]`.

The command has `--root` (the owner's Orbit data directory) and `--workspace` (the registered workspace), so it selects the checkout from any working directory. Run it on the owner.

The task's next claim continues the candidate the failed claim kept, or implements the task afresh when that claim kept none. It runs under a new admission with its own review budget.

### An explicit source-repair run

An explicit source-repair run is one an operator admitted to [repair or rework a published pull request](./RB-28-source-repair-published-pr.md). Its input carries `__source_repair`, and that authority covers one attempt.

Generic `orbit job resume` refuses every such run, whatever its state or hold code:

- `interrupted`, `failed` and `timeout`;
- `held` as `operator_stopped`, `delivery_forge_observation_unavailable` or `delivery_merge_quota_unsent`;
- `held` as `delivery_check_evidence_inconclusive`, `base_chase_exhausted` or `review_budget_exhausted`.

The refusal reads `operator source-repair authority covers one attempt only; inspect and submit a new explicit recovery request`. A quota reset or a review budget reset does not change it.

Once the run has stopped, take a one-attempt recovery route. For `delivery_task_held`, release [the task's hold](../config/30-validation-holds.md#delivery_task_held) first only when a hold is recorded. When the stop is an unread task or delivery, restore access instead of releasing a hold; a release does not repair an unreadable record. The source-repair run still cannot be resumed: its authority covers one attempt.

| Situation | Route |
|---|---|
| The reply to a submit was lost | Replay the same `request_key` and payload. It returns the existing run, even a stopped one, and never restarts it. |
| The attempt published a new head, and the task is in `review` or `blocked` | Inspect that attempt's run, then submit a new explicit source-repair request with a new `request_key`. |
| You keep the published change | Review the pull request and its required checks, merge it, then run `orbit task settle-merged <task-id>`. |
| You discard it, and the task is in `review` or `blocked` | Run `orbit task update <task-id> --status backlog --discard-candidate`. |
| You discard it, and the task is still `in-progress` | Run `orbit task requeue <task-id> --discard-candidate --reason '<why>'`. |

A run held before its `pr_open` step succeeded cannot be inspected for a new attempt. See [that hold](../config/30-validation-holds.md#an-explicit-source-repair-held-before-pr_open-succeeded). For an attempt that stopped without publishing a new head, see [a stopped repair attempt](./RB-29-source-repair-recovery.md#a-stopped-repair-attempt-on-the-same-published-head).

### Another run already resumes the lineage

A lineage has at most one live resume. The lineage is the source's `retry_source_run_id` ancestors and everything descended from them. While any run in it is `pending`, `running`, or `retrying`, another resume of any member is refused on every surface: CLI, MCP, and dashboard.

The refusal reads `already has a live resume in its retry lineage (<run_id>)`. Over HTTP it is a 409 with code `resume_run_in_flight`, and that `run_id` is in the payload.

All lineage runs share one worktree, so a second one would edit it concurrently. The refusal is atomic: concurrent requests, even from different processes, create exactly one run.

1. Watch or cancel the named run with `orbit run show <run_id>` or `orbit run cancel <run_id> --confirm`.
2. Once it is terminal, resume again.

A later resume chains from the run you name, using that run's checkpoints and `attempt + 1`. It is refused once any run of the lineage stopped on `delivery_task_held`, whether that stop was [a task hold or an unread delivery](../config/30-validation-holds.md#delivery_task_held). To continue from further along, resume the latest attempt instead of the original source.

A lineage run stuck as `running` after its worker died, for example after a host reboot, is reconciled to `interrupted` before the check. It does not block recovery.

### A task is bound to a different run

Resume refuses before it creates a run when a task the source names is bound to a run outside the retry lineage or to the same run ID on another machine. The error names that binding (run ID and machine).

Checkpoints, the worktree, and the validation input are not reused, and the foreign claim is left as it is. `orbit job resume` does not rebind a foreign claim. Do one of these:

- Continue the binding on the machine it names.
- Admit a new attempt after an authorized rebind.

A task still bound to the source run, or to the checkpoint batch in its retry lineage, resumes as before. The new run keeps that batch id in its checkpoints.

## What a resume does to the task and pull request

These are the effects of a resume that you can see in task history and on the pull request (PR).

### Which run owns the candidate

For PR workflows, the reused worktree checkpoint keeps the original run as the task/candidate owner. Delivery and terminal failure handoff accept that owner only when the active run's durable `retry_source_run_id` chain reaches the checkpoint owner.

Direct ownership still authorizes the original run. An unrelated run, a broken lineage, or a task re-claimed by a superseding run fails before Orbit commits, pushes, or updates the task.

### A repair commit in a resumed run

A resumed run's own final recovery can commit a repair and resume the commit step. Its receipt (exact before/after HEAD and worktree) is recorded in the resumed run's state, not the owner's.

The commit step accepts that HEAD only when two things hold. The receipt was recorded on a bounded same-job `retry_source_run_id` chain from the executing run to the checkpoint owner. And the task is still bound to that owner.

Preparation, synchronization, native validation and configured review then run again on the repaired candidate, on the same branch and PR.

A descendant of the repair, a copied receipt, or a run outside the lineage is refused with `worktree_head_changed`. A task bound to any other run is refused before the commit as well.

### Restoring `review` after a blocked completion

When a completion attempt was blocked after promotion, resume restores `review` only when two things hold:

- Its reused host promotion checkpoint names the task.
- Its latest status history proves that this source run or an ancestor blocked it from `review`.

The checkpoint must be in the reused successful prefix. It remains valid when a later non-completion step fails or the scan reaches the end of the job. This includes re-review steps after PR completion.

The submitted run must carry `completion: done`, and the task must still belong to that retry lineage and the same PR. The restoration records `resume_review_restored`, the source and resumed run IDs, and the blocking run in task history. Repeating the resume while the task is already in review adds no restoration event.

Early implementation retries still restore `in-progress`. A block the same lineage wrote through its failure handoff is readmitted the same way, including back to `review` when the checkpoint rules above hold. Those blocks are:

- `pr_failure_handoff`
- `pr_conflict_blocked`
- `validation_environment_blocked`
- `review_gate_escalation`

An implementer-declared blocker (`task_blocked_by_agent`) is not in that list: resume refuses it and leaves the task blocked. Its candidate stays uncommitted in the run's worktree, so save it before requeueing. See [a task blocked by an implementer's blocker](./RB-31-operator-decision-holds.md#a-task-blocked-by-an-implementers-blocker).

These cannot gain review through this repair:

- missing stage evidence;
- an unrelated or superseding attempt;
- a manual block;
- withdrawn or terminal states.

A merged PR alone is not review authority: normal candidate, merge and task-completion guards still run after restoration. Source checkpoints and prior task history remain unchanged.

## An unchanged published completion observation

A transient read-only completion lookup can spend the run's one final-recovery attempt, the run's one automatic attempt to recover from a failure. It retries completion in the same worker.

The retry keeps the published commit SHA, PR and successful checkpoints. It does not reimplement, recommit or repush the candidate, or restart hosted CI. Final recovery must be enabled for the run.

### Which failed reads qualify

An eligible lookup is one of completion's authenticated reads made before any mutation:

- the PR status;
- the required-check and merge-policy reads;
- the base-refresh and missing-prerequisite evidence reads, such as a commit's combined status.

Only a transient failure of the kind `classify` in `crates/orbit-engine/src/executor/automation/vcs/operations/process.rs` assigns qualifies:

- an HTTP 499 or HTTP 5xx answer;
- a GraphQL timeout;
- a TLS handshake timeout;
- a connection the peer reset or one `gh` could not open, including a REST call that never reached GraphQL;
- GitHub's `we couldn't respond to your request in time` response;
- a GraphQL response containing `something went wrong while executing your query`.

`gh`'s `error connecting to api.github.com` and `dial tcp …: connect: network is unreachable` count as transport failures.

These keep their ordinary failure:

- invalid or truncated evidence;
- a changed head, base, policy or identity;
- a credential, permission, rate-limit, administrative-rule or other permanent refusal;
- a permanent HTTP 4xx diagnostic.

### Budget expiry is a different hold

If the completion budget expires between reads or while waiting, completion instead returns the typed `delivery_completion_budget_expired` hold. The task stays in review, and this read-only final-recovery path is not dispatched.

The PR state the hold reports is the last one completion read. The PR may have merged since, through forge auto-merge that was already enabled (a hold does not cancel it; completion newly requests no auto-merge) or another actor, so check the forge.

A provider read that itself errors or exhausts its subprocess timeout is not reclassified as a budget hold, even when the completion deadline has also passed. Unless a completion mutation started, a qualifying failure holds as `delivery_forge_observation_unavailable` (see [How a run ends held](#how-a-run-ends-held)). Any other failure remains a failure.

A failed read never counts as passing required checks. The resumed completion reads them again.

### What the host checks before reusing the publication

The host first authenticates all of these:

- the successful commit, preparation, synchronization, push and PR chain;
- an exact clean checkout on the published head and branch;
- current task ownership;
- the remote branch lease.

A base that advanced after publication does not refuse reuse. The receipts stay bound to the base they judged, and the resumed completion applies its own base-freshness and required-check handling to the published head.

Native validation must have captured the same task meaning, command list, resolved job, effective validation environment and review policy. Every command needs its complete successful host-written log and matching artifact hash.

When `sync_base` rewrote the candidate, the list is `workflow.post_sync_check_commands` followed by the required commands, in that order. Each needs its log, and the captured policy binds the post-sync list too.

A workspace with neither list has no log to check. Its `skipped_no_required_commands` capture must still carry the same effective policy. With no required commands but post-sync checks on a rewritten candidate, the post-sync receipts are what is checked.

A missing capture, deferred result, known-red result or damaged receipt grants no reuse. A configured review must have an unchanged successful settlement and matching host certificate.

### What limits the continuation

This continuation is limited to a failed observation before any merge, automatic merge, post-publication rebase or repair mutation. Merge, local rebase and local base-refresh merge attempts record write-ahead mutation provenance (as did earlier auto-merge attempts), and unknown replies keep it.

These do not exclude reuse:

- A `delivery_preparation` checkpoint from a `pr_prepare` step before the first push. The published head and validation receipts must still match the completion binding.
- A `delivery_preparation_refresh` checkpoint at `sync_base_preparation`, when the host issued it in this run as a refresh of the initial `prepare_branch` preparation. It names that preparation as its source, matches its task IDs, workspace path and head, and leaves the candidate head unchanged. The same receipt and binding checks apply to it.
- Enabling automatic source repair, for an otherwise unchanged original publication.

The host checks the existing repair admissions and publications, and the source-repair, infrastructure and base-update reservations, including pending or unreadable records. Any such task history refuses this narrow continuation, even if the tree or head is unchanged.

These require governed recovery instead:

- other rebase recovery checkpoints, including a refresh that does not meet those conditions;
- reviewer fixes;
- a `failure_activity_checkpoint`.

A retry descendant this process still owns is not that case. When the candidate, policy and validation are unchanged, the same one in-worker observation retry applies. A finished retry descendant is requeued under current policy, as a stopped run is (see [When the retry is refused](#when-the-retry-is-refused)), rather than refused only because the record names a parent run.

Refusals identify the mutation provenance, the checkpoint step, the failure-activity checkpoint or the reviewer repair that prevented reuse. Native policy captures from before this provenance contract cannot authorize reuse.

### What the retry does

The retry waits 10 seconds before completion reads the PR again. Current hosted checks, merge policy, PR identity and merge state are read again by ordinary completion, which merges only the published head.

Unknown mutation replies retain the existing reconciliation path. They are not classified as read-only failures.

The original completion deadline and final-recovery charge survive retries and checkpoint resumes, so a run retries once.

<a id="how-a-run-ends-held"></a>

### How a run ends held

A second failed observation ends the run `held` as `delivery_forge_observation_unavailable`, without the failure handoff. The task and PR stay in review, and nothing on the forge changed.

Once the forge answers, `orbit job resume <run>` reads it again and continues completion from the checkpoints.

The same hold ends a run in these cases:

- its job has no final recovery;
- a read happened after the completion budget expired;
- a read that repair, reservation or source-repair provenance kept from the authenticated retry;
- a GitHub quota refusal with a known reset stopped `pr_open` in a local run and stopped the job (see [Quota refusal during `pr_open`](#quota-refusal-during-pr_open) and [the validation holds guide](../config/30-validation-holds.md#github-quota-holds-during-pr_open));
- the local `core` quota guard refused a completion read as exhausted, not already classified as a hold, in an ordinary owner-local `done` run after a repair, rebase or base-refresh merge, with no merge or auto-merge request in task history. The run holds as `delivery_forge_observation_unavailable`, the reason names the reset, and no authenticated quota record is stored. Once the forge answers, `orbit job resume <run_id>` reads it again. For this plain refusal, a watch-only `review` completion, a claimed run, or a history with an unproven merge or auto-merge request keeps its failure, and an explicit source-repair run keeps its one-attempt hold text. The auto-fix rechecks in [the table below](#holds-after-a-merge-request-or-in-auto-fix) classify their own refusal and hold, including in a `review` pass. A refusal at the delivery reserve threshold is not exhaustion and carries no `core` quota hold (see [the hold](../config/30-validation-holds.md#delivery_forge_observation_unavailable)).
- the local `core` quota guard refused a completion read in an unrepaired publication or a source-repair run, with no merge or auto-merge request recorded, and Orbit declined the [authenticated quota record](../config/30-validation-holds.md#delivery_forge_observation_unavailable). The diagnostic names the reset. For an ordinary local publication, `orbit job resume <run>` reads the forge again after the reset; for an explicit source-repair run, generic resume is refused because its authority covers one attempt only, so after the reset inspect and submit a new explicit recovery request (if this attempt published a new head), review and merge the pull request and run `orbit task settle-merged <task-id>`, or discard it back to `backlog`.

#### Quota refusal during `pr_open`

This covers local quota guard refusals of `gh pr list`, `gh repo view`, `gh pr view`, `gh pr create`, `gh pr ready` or `gh api`, and GitHub rate-limit refusals whose reset is known. The task stays `in-progress`, and the clock resumes the held run once automatically after its recorded reset once its worker is confirmed to have exited. If the worker's liveness cannot be determined, the clock leaves the run held; you can resume it manually after the reset.

Non-quota failures, quota refusals with no known reset (including local cooldowns and legacy holds without established provider-reset provenance), claimed runs, explicit source-repair runs and other holds are not resumed by this path. If the typed hold record could not be stored, the clock cannot resume the run and only manual resume applies.

A nested branch refusal whose join still succeeds records only the quota refusal and reset on the step and task comment without held-handoff or resume guidance. Generic `orbit job resume` refuses a run that succeeds.

### Holds after a merge request or in auto-fix

In auto-fix, a failed forge read can hold the run under a different code, or fail it.

| Situation | Outcome |
|---|---|
| A transient required-check read in completion's primary observation, after a merge mutation in this run, or with recorded merge, auto-merge or unclassified completion-mutation provenance | Holds as `delivery_check_evidence_inconclusive`. The next auto-fix pass rereads PR status and reconciles the mutation. |
| A read-only PR status, required-check or merge-capability transport failure after a completion rebase or local base-refresh merge, without a merge request in this run or recorded merge, auto-merge or unclassified completion-mutation provenance | Holds as `delivery_forge_observation_unavailable`. It still refuses the unchanged-publication retry. |
| A transport failure at any other observation boundary after a merge request in this run or a recorded merge, auto-merge or unclassified completion-mutation provenance | Still fails. |
| The auto-fix base-tip comparison and repair-admission recheck of required checks, when a transient transport error or throttle persists through the provider's bounded retries | Holds as `delivery_forge_observation_unavailable`, keeping a local `core` quota hold when one applies, with or without mutation provenance. No in-run observation retry follows, and the next auto-fix pass hands it back to completion. |
| The same recheck, when the answer is empty, truncated or unparsed and persists through the provider's bounded retries | Holds as `delivery_check_evidence_inconclusive`, with or without mutation provenance. No in-run observation retry follows, and the next auto-fix pass hands it back to completion. |
| A credential or permission refusal on the auto-fix base-tip or repair-admission recheck of required checks | An unheld `auto_fix_stopped` failure, not a hold. No repair agent runs and no merge is admitted. |
| A permanent required-check evidence read failure in auto-fix's primary observation, including a credential or permission refusal | Holds as `delivery_check_evidence_inconclusive`, before or after mutation. It admits neither a repair agent nor a merge. |
| A permanent forge-read refusal at any other boundary | Still fails. |

<a id="when-the-retry-is-refused"></a>

### When the retry is refused

These refuse reuse of the in-worker continuation:

- changed task meaning, policy, candidate, review repairs or publication;
- a live foreign owner or lease;
- a dirty checkout.

Refusal blocks the task with the refusal as its diagnosis and preserves the publication for explicit governed source repair. The agent cannot override that refusal by requesting the same stale prefix.

A foreign execution whose record is still running cannot acquire that continuation. A finished run is not refused only because it is no longer the active owner, provided its owner probe confirms the recorded worker is gone. A finished record whose owner probes alive or unverifiable keeps the refusal.

When the only fault is a transient completion observation, and the published candidate, policy and validation are unchanged, final recovery requeues that publication under current policy. That requeue is not a candidate-changed escalation and does not ask an operator to inspect the publication and admit source repair. It does not grant merge authority.

When that requeue is successfully applied, or the host parks the requeue for a human instead, the run ends `held` as `delivery_forge_observation_unavailable`. It preserves the recorded recovery disposition and skips the failure handoff. A failed application of the decision keeps the ordinary failed outcome.

A changed or unauthenticated candidate is never retried. Final recovery records its `candidate-changed` escalation for human inspection. When the host applies that escalation, the run ends `held` the same way, with the escalation and candidate preserved and no failure handoff.

A changed policy requeues as a policy change. A non-transient error and every other escalation keep their ordinary failures.

Authenticating the tail for a merge continuation still requires this process to own the live run, with no retry parent. No successful receipt is rewritten and no replacement PR is created by the continuation.

### Answer the block decision of a held forge observation

A requeue refuses a run held as `delivery_forge_observation_unavailable`, because the run did not stop as a failed delivery. So when final recovery parks such a run and blocks its task, the block-triage decision offers no **Done — requeue** answer.

It offers a single **Keep blocked — resume the held run** answer (`dismiss`), which applies nothing. The decision's human action names the next step in plain words: once GitHub answers again, press **Run** next to **Resume** on the task. The run then reads the pull request again and goes on with the same change.

The exact `orbit job resume <run>` command lives in the decision request's `operator_detail`. That command reads the pull request again at its published head and readmits the task on the same candidate.

The task readout's `resume_command` names the same command. It appears only while all of these hold:

- that run is the task's newest delivery;
- it is stopped `held` on the forge observation;
- it is an exact owner-local single-task execution of the task;
- it has no discard recorded since it started.

A block decision raised before this change can still show a requeue. Answering it with a requeue, or with a rewrite that keeps the candidate, is refused without writing anything. The refusal names `orbit job resume <run>` and the discard form `orbit task requeue <task> --discard-candidate`, without a reason. A runnable operator command must add the required reason, for example `orbit task requeue <task-id> --discard-candidate --reason '<why the candidate should be discarded>'`.

Discarding stays an explicit operator choice. Escalations of other failures keep their **Done — requeue** answer and its guarded requeue.

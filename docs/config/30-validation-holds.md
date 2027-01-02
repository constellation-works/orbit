---
type: context
summary: "What happens when validation fails, flakes, or hits a hold: missing tools, supervisor stops, network flakes, delivery refusals, red bases, agent blockers, and owner sign-off."
reader: "an operator or contributor diagnosing a validation failure or delivery hold"
question: "what happens when validation fails, flakes, or hits a hold?"
created_date: 2026-12-11
updated_date: 2026-12-31
---

# Validation holds and failure handling

When validation fails, flakes, or hits a hold, Orbit distinguishes environment failures, transient network flakes, red base commits, typed delivery refusals, agent-declared blockers, and missing owner sign-off so healthy candidates (the proposed tree for delivery) are held or retried instead of spending rework budget.

For configuring validation commands, build output, incremental builds, `PATH`, required validation, and post-sync checks, see [Workflow validation](05-workflow-validation.md).

**On this page**

- [Missing tools block the task](#missing-tools-block-the-task)
- [Supervisor stops are inconclusive](#supervisor-stops-are-inconclusive)
- [Network flakes are rerun](#network-flakes-are-rerun)
- [Delivery refusals are held](#delivery-refusals-are-held)
- [A red base is held, not blocked](#a-red-base-is-held-not-blocked)
- [Agent-declared blockers stop the run](#agent-declared-blockers-stop-the-run)
- [Owner sign-off holds the run (`owner_signoff_required`)](#owner-sign-off-holds-the-run-owner_signoff_required)

## Missing tools block the task

A command that fails for lack of a tool says nothing about the candidate. Orbit detects exit status 127, a shell `command not found` / `not found` line, `make`'s `Error 127`, `No such file or directory` for the program, a missing cargo subcommand, or a guardrail's "`<tool>` is required … install" line for a tool absent from PATH.

The step fails with the `[validation_environment]` marker and error code `validation_environment`, naming the tool, PATH and source. The diagnostic includes the full searched PATH, even when it exceeds the bounds used for other diagnostic fields. The durable log preserves that same full PATH in its output and `validation_env.path`, and records `failure_kind: "environment"` and `missing_tool`. No step, final or blocked-task recovery runs, and no review, rework or recovery budget is spent.

The handoff pushes nothing, opens no `[BLOCKED]` PR, and blocks the task under `validation_environment_blocked` with the candidate kept in its worktree. Fix the environment, check `orbit doctor`, then `orbit job resume <run>`. A claimed leaf skips repair the same way: its claim settles as a failure carrying the diagnostic and is not released for another follower to implement again.

## Supervisor stops are inconclusive

Output-capture stops, incoming signal interruptions and children terminated without an exit code are validation-environment failures. The shared runner uses structured metadata from the process supervisor for candidate and claim validation, base comparisons and hold refresh, review checks and resumed candidates. A stopped base is inconclusive and is never cached. Printing a supervisor diagnostic on stdout or stderr cannot establish a stop: a normal nonzero exit still gets compared with the synchronized base.

The failure message still names the first failure the captured output shows (a test panic and its message, or else the first compiler error), so a stop caused by a flood of failures says what they were.

## Network flakes are rerun

Network-inconclusive output (HTTP status `000`; a curl connect, resolve, timeout, TLS or receive error such as `curl: (6)`, `(7)`, `(28)`, `(35)`, `(56)`; a DNS resolution failure; a TLS handshake timeout) reruns the command up to twice, after 2 s and 6 s. Only the last attempt counts; the log records `network_retries`. Owner `candidate_validate` and claimed `claim_validate` follow the same rule.

If the candidate still shows network-inconclusive output after those retries and the base passes, the result is a transient failure because the candidate was not judged. A candidate-attributable failure with a passing base remains a candidate failure for step recovery. The exception is a base run the supervisor stopped: on both routes it is a validation-environment failure (`[validation_environment]`), not transient, and the candidate is not judged. A network-inconclusive base run cannot establish a red-base hold ([verdicts below](#a-red-base-is-held-not-blocked)).

## Delivery refusals are held

A fail-closed delivery decision ends the run `held` with a typed diagnostic code.

An `--auto-fix` drain pass (or dashboard **Fix PR**) hands a `review` task held on `delivery_evidence_stale`, `delivery_requirements_unsatisfied`, `delivery_base_checks_pending`, `delivery_completion_budget_expired`, `delivery_check_evidence_inconclusive`, `delivery_runner_or_network`, `delivery_forge_observation_unavailable` or, once the published head, or a head produced by an Orbit-audited clean base refresh of it, reports a required check run or the forge positively confirms zero required status checks on the base branch, `delivery_check_runs_absent` back to its completion step, within a backoff and ceiling (see [held deliveries a fresh read can clear](27-pr-repair.md#held-deliveries-a-fresh-read-can-clear)):

| Code | Decision |
| --- | --- |
| `delivery_head_changed` | The PR reports a head different from the one this run published. |
| `delivery_evidence_stale` | [Details](#delivery_evidence_stale) |
| `delivery_repair_dispatched` | [Details](#delivery_repair_dispatched) |
| `delivery_pr_draft` | The PR is still a draft. |
| `delivery_pr_closed` | The PR closed without merging. |
| `delivery_task_not_promotable` | The task's current status refuses promotion. |
| `delivery_landing_conflict` | Owner landing requires a conflict repair with fresh validation and a new handoff. |
| `delivery_completion_conflict` | [Details](#delivery_completion_conflict) |
| `delivery_completion_held` | [Details](#delivery_completion_held) |
| `delivery_task_held` | [Details](#delivery_task_held) |
| `delivery_merge_in_progress` | [Details](#delivery_merge_in_progress) |
| `delivery_merge_quota_unsent` | [Details](#delivery_merge_quota_unsent) |
| `base_chase_exhausted` | [Details](#base_chase_exhausted) |
| `delivery_landing_repair_requeue` | [Details](#delivery_landing_repair_requeue) |
| `delivery_requirements_unsatisfied` | Required reviews or checks are unsatisfied, without a failed check. |
| `delivery_base_checks_pending` | Failed checks are inherited from, or suspected to affect, the base; wait for the base's own result before candidate recovery. Under `--auto-fix` it also ends a wait for [another pull request's repair of the same failure](27-pr-repair.md#failures-several-pull-requests-share). |
| `delivery_candidate_rerun_pending` | The owner landing reached its deadline while observing a reserved CI rerun. The owner sweep can retry once the pull request is mergeable and its required and owner-owed checks pass. |
| `delivery_completion_budget_expired` | [Details](#delivery_completion_budget_expired) |
| `delivery_check_evidence_inconclusive` | [Details](#delivery_check_evidence_inconclusive) |
| `delivery_runner_or_network` | [Details](#delivery_runner_or_network) |
| `delivery_forge_observation_unavailable` | [Details](#delivery_forge_observation_unavailable) |
| `delivery_origin_unavailable` | [Details](#delivery_origin_unavailable) |
| `delivery_dependency_not_delivered` | [Details](#delivery_dependency_not_delivered) |
| `delivery_check_repair_activity_absent` | [Details](#delivery_check_repair_activity_absent) |
| `delivery_check_runs_absent` | [Details](#delivery_check_runs_absent) |
| `delivery_source_repair_decision` | [Details](#delivery_source_repair_decision) |
| `delivery_stale_branch` | [Details](#delivery_stale_branch) |
| `no_diff_expected_changed` | [Details](#no_diff_expected_changed) |
| `review_budget_exhausted` | [Details](#review_budget_exhausted) |

### `delivery_evidence_stale`

Pinned delivery identity is missing or cannot be confirmed, or merge evidence is contradictory. Verified `already-landed.json` evidence also holds here on a task scope change after capture: owner landing holds on any scope mismatch, while the implement-side commit holds only when comments were appended and fails the step on other mismatches. `no-diff.json` uses a separate verifier that never compares captured scope or comments, so scope never holds it.

Immediately before requesting a merge, completion (`pr_complete`) and owner landing reread the pull request's base branch, its tip and its required-check policy. In `pr_complete`'s poll loop, when only the base tip advances (same base branch name and same required-check policy), completion sends no merge on the old evidence, waits one poll, rereads the pull request and its required checks against the new tip, and confirms again—at most three pre-merge base confirmations (two rereads) within the completion deadline. If that attempt ceiling is reached or a base-tip advance leaves no budget for another poll, completion sends no merge, leaves the task in `review`, and holds with `delivery_evidence_stale`; let an `--auto-fix` drain pass (or dashboard **Fix PR**) hand the task back to completion once the base settles, or start a new delivery attempt.

A retargeted base, a changed required-check policy, an unreported base tip, or a reread refused by a permission or not-found answer still refuses immediately with `delivery_evidence_stale` and sends no merge. A reread lost to a transport error or exhausted GitHub quota is not a change: completion and the batch pull-request merge (`git_merge` with `strategy: pr_merge`) send no merge and report the [unavailable observation](#delivery_forge_observation_unavailable) instead. A deadline that expires during the reread itself is not a change either: completion and owner landing (`handoff_land`) send no merge and hold as [`delivery_completion_budget_expired`](#delivery_completion_budget_expired) instead (the batch pull-request merge passes no deadline). Owner landing (`handoff_land`, the owner sweep, `orbit.workflow.land`, and **Approve and land**) is otherwise unchanged: any base move stops with `delivery_evidence_stale` and sends no merge ([last base read before a merge](../runbooks/RB-39-owner-landing.md#last-base-read-before-a-merge)).

### `delivery_repair_dispatched`

A repair was already admitted for the blocked head.

This includes a duplicate `--auto-fix` admission for that head that observes a repair an earlier run already admitted while that run may still be live, an in-budget check repair whose `step_failure_recovery` ran but returned an unsuccessful outcome, or whose decision admits no retry (a clean no-edit result is the exception below), and a no-edit repair whose one unchanged-head rerun is already spent in CI history (no rerun or refresh is sent).

A clean no-edit repair is not this hold: its failed checks rerun once on the unchanged head first. A scope or ledger refusal, where the host refuses a repair’s edits, commit or no-edit rerun record before the retry, fails the step with that refusal and is not this hold either. A check repair the job cannot route because it has no `step_failure_recovery` is not this code: that initial hold is `delivery_check_repair_activity_absent`, and no recovery ran.

When that no-edit rerun ran and failed again, completion first refreshes the head to its base tip once when the failure is base-inherited (see [PR auto-fix repairs](27-pr-repair.md#pr-auto-fix-repairs)). A refresh that applied is pending automatic recovery, not a hold; a `held` run names the refused or unattempted refresh in its reason.

An `--auto-fix` drain pass (or dashboard **Fix PR**) hands back an in-budget unrepaired check-repair hold (`pr_auto_fix_check_repair:` without `auto_fix_stopped:` or a post-recovery `pr_complete` wrapper) through the repair ledger for its remaining attempts while a blocker remains (reporting `budget_exhausted` or policy skips with remaining budget once spent or held), or back to completion once its published head reports green required checks.

If a repair is running or a refresh is pending, let it finish; a new head would be refused as `delivery_head_changed`. Once the prior run ends, inspect the hold reason and any recovery attempt. If the no-edit repair’s unchanged-head rerun is spent and checks still fail, repair and publish a new head before starting a new delivery attempt.

If check recovery was unsuccessful and the no-edit rerun is not spent, configure `step_failure_recovery` if missing; a new authorized delivery run can use remaining per-PR repair budget on the same head, or you can repair and publish a new head.

### `delivery_completion_conflict`

Completion found the pull request's branch in merge conflict and no authorized repair is admitted (the run has no recovery checkpoint, or its one conflict refresh already ran). The task stays in review. Repair the conflict or rebase the branch onto its base, then start a new delivery attempt.

### `delivery_completion_held`

An owner landing under `workflow.distributed_completion = "done"` matched a `[[completion.hold]]` rule against the accepted candidate's diff or task before merging or landing anything. Orbit records the `completion_held` history entry, system comment and non-repairable landing stop, leaves the pull request open and unmerged (or the local branch unlanded) and the task in `review`, and ends the landing run `held` rather than `failed`.

For a held pull request from a follower or a single-task delivery published by the owner, review the changes and choose **Approve and merge** in **Delivery** or **For you**. Only the dashboard operator can approve the displayed hold. The approval pins the pull request, its repository, the head commit, the source branch, the base branch name and the displayed hold, and records the base commit it was built on.

The approval stays valid if the base branch moves on, as long as the head commit and base branch name stay the same, required checks are green, there is no conflict and no other rule, open decision or task hold stops it.

Orbit still checks the rules against the approved head’s change since the commit it was built on, rereads the base right before the merge request, and never updates the approved branch. A changed head or base branch name needs a new approval.

Before sending the merge request, Orbit reads the task again for tags, type, complexity, open decisions and task holds, and reloads the current `completion.hold` rules from configuration.

A rule added or changed while a landing attempt waits for checks stops the merge when it matches, and a configuration that cannot be read at that moment stops the landing before the merge request. Other settings of the running attempt stay as they were at its start. A change to the task or configuration in the short moment between that check and GitHub’s merge is no longer seen.

An open decision or any other match, even a second path or tag under the same rule, stops delivery. Until Orbit sends the request, choose **Withdraw approval** in **Delivery** to cancel permission to land this delivery.

For an owner delivery, the run must already carry completion authority and Orbit verifies one open pull request against the publication record.

The owner sweep picks up pending approvals across restarts, keeps the approval usable when a merge is provably not sent (such as a task hold, local merge quota refusal, or a concurrent base move detected by the final base read or GitHub’s base-modified refusal), directs you to merge on GitHub if GitHub refuses the merge for another reason, and waits for merge confirmation if a send reply is lost. A task hold or a delivery that [cannot be read](#delivery_task_held) is recorded on the task once while the reason stays the same; **Delivery** shows it, and an unread delivery names what could not be read.

The open claim prevents task approval with `--approve`. A retry reason cannot answer a hold. Orbit refuses the retry before reserving another attempt unless the operator has approved the exact match. The held run stays held. For a local candidate, review and land it yourself.

For a manually landed local candidate, run `orbit task recover-claim <claim-id> --phase handed_off --status done --reason <reason> --request <key>` after the landing is on record. The claim ID is in the task's `pulled_by` history entry.

A landing is a landing record in the task's history, a linked pull request merged into its landing branch, or a commit on that branch, as last fetched, that names the task. Recovery to `done` is refused when nothing landed or the branch or forge could not be read. A task that delivers no change is the exception and recovers without a landing: one tagged `no-diff-expected`, `orchestration`, `resident` or `act-request`, a human crew's decision or act request, a plugin request, or a workspace checkout that is not a git repository. To close a refused task that lands nothing, recover the claim to `review`, then run `orbit task update <task-id> --status done --lands-nothing <reason>` (`lands_nothing` on `orbit.task.update`). Task history keeps the reason. The reason is refused when a landing is found.

### `delivery_task_held`

Orbit found a [hold](04-workflow-tags.md#what-a-hold-does-to-a-delivery-that-already-runs) or could not read a task before merging. It keeps the work and review. Restore access if the read failed. If a hold still stands, release it when its conditions are met with `orbit task update <task-id> --release-hold`. Under a claim, an operator runs that command alone on the owner. What happens then depends on the delivery:

| Delivery | After the release |
| --- | --- |
| One task through a pull request, with completion authority | The owner's next pass merges it. |
| An accepted handoff that the owner lands | The next eligible sweep opens a new attempt without backoff, subject to the [reservation guard](#retry-a-stopped-owner-landing). |
| Several tasks in one pull request | Nothing carries it on. Review and merge the pull request yourself, run `git fetch`, then `orbit task update <task-id> --approve` for each task. |
| A local delivery | Nothing carries it on. Review the run's branch and merge it into the base yourself, move the task to `review`, then run `orbit task update <task-id> --approve`. Moved to `backlog` instead, the task is implemented again from the start. |
| An operator source repair | It cannot be resumed. Submit a new source-repair request, or review and merge the pull request yourself. |

- **Everything is read again.** The merge needs the same reviewed head, a current base, green checks and no matching `completion.hold` rule. A head that changed or a check that turned red stops it, as it would without the hold.
- **A required check must have passed.** The owner's pass leaves a pull request without a passed required check to you. Merge it with the land action.
- **The wait costs nothing.** It spends no landing retry.
- **The held run is not resumed.** `orbit job resume` refuses it, before and after the release, and says what to do instead. It also refuses every other run of the same retry lineage, such as the earlier run that the held one resumed or a replay of the held one.
- **The review stays valid** for the head it covers, however long the wait lasts. Setting or releasing the hold, during the review or after it, does not change that.
- **The files stay locked.** The task keeps its footprint locks while it waits. When they keep other tasks out of every drain for two hours, `orbit attention` reports `parked_lock`.
- **A task that cannot be read waits the same way.** Nothing shows then that it is free. The delivery goes on once the task can be read and carries no hold.
- **An unknown delivery is refused too.** The owner's pass, the land action, an **Approve and land** answer and `git_merge` (local or several-task delivery) read a delivery's tasks from its run. They stop when that run cannot be read, has no record on the landing host, belongs to another host, or records and binds no task. A release does not help. If a read failed, restore access: the owner's next pass or the same answer can then go on. Otherwise check that no task in the delivery has a hold and merge it yourself. For a pull request, merge it on the forge, then run `orbit task settle-merged <task-id>` for each task. For a local delivery, follow the table above.
- **An accepted handoff does not read the run.** The owner's landing of it reads the one task its claim names. A follower's handoff therefore lands on the owner as usual; its run being on another host is no reason to merge it by hand.

### `delivery_merge_in_progress`

GitHub already has a merge in flight during owner landing or a batch pull-request merge. The run took its allowed read-only status observations (one for a batch merge) and did not see the pinned head merged; a batch merge records no merged evidence and its tasks stay in review. The run holds and does not send another merge.

Check the pull request on the forge. If it has merged, retry landing so that merged evidence can complete the handoff. Do not send another merge while the forge still reports one in progress. This hold is not handed back to completion.

### `delivery_merge_quota_unsent`

The local GitHub quota guard refused a completion merge before dispatch. The task stays in review on the same candidate. An owner drain started with `--complete` can resume an eligible ordinary local run automatically after the recorded reset. It checks the shared quota record before each attempt and spaces recoveries in the workspace at least 60 seconds apart, with up to 15 seconds of additional jitter. The oldest eligible hold goes first.

Automatic recovery requires proof that the merge was unsent and that the run still owns the task's recorded publication. A live owner of the task or pull request, a task hold, a completion hold, `no-drain`, `no-auto-approve`, or a merge that may have been sent prevents automatic recovery. Each attempt records its reset and attempt number in task history.

Once capacity returns, an operator can resume an ordinary local run with `orbit job resume <run_id>`. A resident with recovery authority can also resume an eligible host-authenticated core-quota hold. Every resume rechecks the pull request, head, base, required checks, review and merge policy.

For an explicit source-repair run, generic resume is refused. After the reset, inspect the held run and submit a new explicit source-repair request if it published a new head, review and merge it and settle the task, or explicitly discard the candidate. Replaying the original request key returns the stopped run.

### `base_chase_exhausted`

The base branch advanced past a recovered head again after the step had already followed its base the per-run limit of times, or advanced after green-base diagnosis during an auto-fix refresh. Any certified recovery and the pull request are kept. The refresh does not publish its stale candidate or dispatch a repair agent. The next authorized owner drain pass can resume the run with a fresh per-run chase budget, or an operator can run `orbit job resume <run_id>`. The hold is not handed back to completion by `--auto-fix`.

### `delivery_landing_repair_requeue`

A required check was classified as caused by the candidate. The same hold covers a spent section-gap draft and a spent unreadable retry classified as the candidate's. The landing run is held. The claim ends and the task returns to the backlog with the candidate kept, or it is blocked once the landing repair budget is spent. The next run repairs that candidate. This hold is not handed back and the held run is not resumed.

### `delivery_completion_budget_expired`

The completion budget (deadline) expired before completion could be confirmed; the last observed pull request state was unmerged and the task stays in review. The pull request may have merged since through forge auto-merge that was already enabled (a hold does not cancel it; completion newly requests no auto-merge) or another actor, so check the forge.

### `delivery_check_evidence_inconclusive`

An auto-fix stop whose check evidence could not be read conclusively; no repair agent runs. In completion's primary observation, after a merge mutation in this invocation, or recorded merge, auto-merge or unclassified completion-mutation provenance in task history, a transient required-checks read failure is held as `delivery_check_evidence_inconclusive`; the next auto-fix pass rereads PR status and reconciles any earlier mutation.

After a completion rebase or local base-refresh merge without a merge request, primary PR status, required-checks and merge-capability transport failures instead hold as `delivery_forge_observation_unavailable`. The auto-fix base-tip comparison and repair-admission recheck of required checks are a separate route. There, a required-checks read that persists through the provider's bounded retries holds as `delivery_forge_observation_unavailable` when it is a transient transport error or a throttle (preserving a local `core` quota hold), and as this code when the answer is empty, truncated or unparsed; a log read that persists holds as this code too. A credential or permission refusal is an unheld `auto_fix_stopped` failure, not a hold. These holds apply with or without mutation provenance. The rechecks get no in-run observation retry, and the next auto-fix pass hands the task back to completion, which rereads PR status.

The required-checks read itself retries an empty, truncated or `unexpected end of JSON input` response a bounded number of times (never past the completion deadline) before holding.

A failed job's log read that the forge throttled for the authenticated account first waits for the forge's reset (or a bounded backoff when none is reported), at most three times per job and never past the completion deadline; each wait is recorded in the task history as `pr_auto_fix_read_deferred`, and a resumed completion honors it.

A prerequisite evidence read the forge throttled (the failed prerequisite job's log, or the pinned workflow file) waits for the reset the same way, at most three times per read pass and never past the completion deadline, without a history record; when the reset falls past the deadline, the stop holds as `delivery_check_evidence_inconclusive` with the forge's diagnostic and no rerun is sent.

The owner's landing also holds this way when a failed required check stays unclassified, its evidence is inconclusive, or a transient failure has already used its one rerun (the "failed again after its one rerun" stay): the candidate stays in review and the run is held.

### `delivery_runner_or_network`

An auto-fix stop whose failed-job log shows the runner or the network failed, not the candidate: a DNS or other network-inconclusive line, a runner-loss marker, or a signature in `workflow.ci_infrastructure_signatures`. No repair agent runs. The pull request stays open and the run is held.

The next auto-fix pass hands the task back to completion, which rereads the job. A cancelled or timed-out conclusion, a check no job answers, and an infrastructure retry whose budget is already spent stay ordinary unheld stops.

### `delivery_forge_observation_unavailable`

Completion's primary read-only forge observation (PR status, required checks, merge policy, prerequisite evidence) kept failing with a transport error before any completion mutation: after the one authenticated completion retry, when the run has no final recovery, past the completion budget, or after repair provenance that rules the retry out. The auto-fix base-tip and repair-admission rechecks of required checks also hold a transient or throttled failure as `delivery_forge_observation_unavailable`, with no in-run observation retry; an empty, truncated or unparsed answer holds as [`delivery_check_evidence_inconclusive`](#delivery_check_evidence_inconclusive).

An exhausted local `graphql` quota guard refusal of completion's read-only `gh pr view` is a separate immediate hold as `delivery_forge_observation_unavailable` when no merge or auto-merge request was sent in this invocation or task history. It skips the authenticated completion retry, and the hold message names the quota reset time. That resume guidance is for the ordinary hold, where no `[[completion.hold]]` rule matched: resuming before that reset hits the same quota guard and holds again; resume after the reset to continue completion. With an already-matched `completion.hold` rule and auto-fix enabled, the same refusal is not a held run. The completion step succeeds as held ([`delivery_completion_held`](#delivery_completion_held)) with the refusal as `watch_error`, leaving the operator decision in force: decide the existing hold first, as [What a hold does](11-review.md#what-a-hold-does) describes, before acting on the watch error. Generic `orbit job resume` is unavailable for that successful job, so waiting for the reset alone does not continue completion.

Read-only PR status, required-checks or merge-capability transport failures after a completion rebase or local base-refresh merge without a merge request also hold this way. The same hold follows when final recovery successfully applies a current-policy requeue of the unchanged publication, or the host parks the requeue for a human instead. When final recovery requeued the task, it returned to `backlog`; when parked, it is `blocked` for a human; otherwise, completion has not sent a merge request and the task stays in `review`.

A source repair also holds this way when GitHub quota keeps its published PR unread for longer than `pr_open` may [wait for the reset](../runbooks/RB-51-source-repair-recovery-checks.md#waiting-for-github-quota). The pushed head is kept and the PR is not changed. A claimed run releases its task as `transient`.

#### GitHub quota holds during `pr_open`

A local run also holds as `delivery_forge_observation_unavailable` when any GitHub quota refusal with a known reset stops `pr_open` and stops the job. This covers local quota guard refusals (such as `gh pr list`, `gh repo view`, `gh pr view`, `gh pr create`, `gh pr ready` or `gh api`) and GitHub rate-limit responses whose reset is known.

Known reset evidence comes from `X-RateLimit-Reset`, `Retry-After`, or, for an authenticated primary rate limit, a fresh `gh api rate_limit` answer showing the bucket the refused call spent is exhausted. When GitHub names both a reset and a `Retry-After`, the later one counts. Non-quota failures still fail the step.

A quota refusal with no known reset also fails the step and is never held with an invented time. That includes refusals whose bucket cannot be told, named times that are past or out of range, or a local guard refusal based on its own cooldown or a legacy record without established provider-reset provenance.

The hold reason and the run's held-handoff task comment name the reset and `orbit job resume <run_id>`, and the run's pipeline state stores a typed `pr_open_graphql_quota_hold` record with the reset timestamp. The task stays `in-progress`, and step recovery, final recovery and the failure handoff do not run.

The clock (`orbit clock tick`) resumes the held run once automatically after the recorded reset has passed (and not before), provided no retry has already resumed it, its worker is confirmed to have exited, and its delivery tasks remain `in-progress` and coupled to the run. While the worker is alive, or its liveness cannot be determined (it was recorded in another PID namespace, or the platform has no process probe, as on Windows), the clock leaves the run held and checks again on a later tick. The resumed run skips its checkpointed push (never pushing a second candidate) and looks for an open pull request for the pushed head before creating one.

An operator can also resume the run manually after the reset with `orbit job resume <run_id>`. If a retry is admitted before the clock submits its own, the clock skips that source even if the retry has already finished. If the typed record could not be stored, the clock cannot resume the run: the comment says so and names only manual resume.

Claimed runs, explicit operator source-repair runs (`__source_repair`), and other delivery holds (including other `delivery_forge_observation_unavailable` holds without this typed record) are not resumed by this path. A claimed run is not held this way and keeps its failure for its owner to settle. An explicit source-repair run's reason and comment instead name [its two recovery routes](#an-explicit-source-repair-held-before-pr_open-succeeded).

If that resumed run fails and is itself resumed, a delivery task the hold names but the job input does not stays in the footprint and readmission checks only while a `pr_open`, `pr_promote`, `pr_complete`, `git_merge`, `task_complete`, `git_push`, `git_rebase` or `pr_prepare` step is unfinished.

It stays in the foreign-binding check for longer: a completed checkpoint output that names the task — such as `pr_promote`'s `performed_task_ids` or `reused_task_ids`, or a `pr_open` `closed_stale_pull_requests` entry's `task_id` — keeps it in that check even after every delivery step has finished.

When `pr_open` itself hits the refusal, the record depends on where its step sits. A top-level `pr_open` converts to the hold before its step audit is written: that audit is `held` with `delivery_forge_observation_unavailable`, and its message and the held-handoff task comment name the reset and `orbit job resume <run_id>`.

A `pr_open` inside a parallel branch, fan-out worker or loop body records only the quota refusal and its reset, on its own step audit and in its task comment, without held-handoff or resume guidance. Only when that refusal stops the job does the enclosing top-level step record the hold.

The typed quota record commits with the `held` outcome, and the held-handoff comment follows. If cancellation settles the run first, it leaves neither the typed record nor the held-handoff comment. The comment goes to the tasks `pr_open` delivers (its `completed_task_ids`), which in a custom workflow can differ from the job input's tasks.

When a sibling satisfies an `any` or `quorum` join, the join passes and the job continues: a later top-level step can still fail the job, so the run's outcome is set by the steps after the join. Generic `orbit job resume` refuses a run that succeeds.

An unrepaired publication or a source-repair run also holds this way when the local GitHub `core` quota guard refuses a completion read, no merge or auto-merge request was recorded, and Orbit declines to record the authenticated quota hold (such as for a source-repair run or a credential it cannot bind). The reason names the reset. No quota record is stored, so a resident cannot resume it as a quota hold. A `completion quota record declined` warning in the log names the check that declined. A claimed run is not held this way. For this declined `core`-quota completion hold:

- **Ordinary local publication.** The diagnostic directs you to resume; after the reset, `orbit job resume <run_id>` reads the forge again and continues completion from its checkpoints.
- **Explicit source-repair run.** The diagnostic does not promise generic resume. Because operator source-repair authority covers one attempt only, `orbit job resume <run_id>` is refused before checking the hold, and replaying the same `request_key` returns the stopped run. After the reset, inspect the held run and submit a new explicit source-repair request with a fresh `request_key` (if this attempt published a new head; the same reserved head is refused), review and merge the pull request and run `orbit task settle-merged <task-id>`, or discard it with `orbit task update <task-id> --status backlog --discard-candidate`.

In `review`, `orbit job resume` reads the forge again and continues completion from its checkpoints, unless an explicit source repair admitted the run. A local run held at `pr_open` is recovered according to how it was admitted:

- **GitHub quota refused `pr_open` with a known reset and stopped the job: clock or manual resume.** The task stays `in-progress`. The clock resumes once after the reset, or run `orbit job resume <run_id>` manually; resume skips pushing again and reuses an open pull request before creating one. See [GitHub quota holds during `pr_open`](#github-quota-holds-during-pr_open) for joins, typed-record failures and source repair.
- **Adopted owner publication: resumable.** A local run that adopted the branch and pull request an owner run published (its input carries no `__source_repair` admission) resumes with `orbit job resume`. This holds while its task is still `in-progress`, not only in `review`: `pr_promote` runs after `pr_open`, so the task was never promoted. The resume rereads the forge and continues from its checkpoints.
- **Operator source-repair admission: one attempt.** A run admitted by an explicit operator source repair carries `__source_repair` in its input, and that authority covers one attempt. Generic `orbit job resume` refuses the run before it checks the forge hold, with `operator source-repair authority covers one attempt only; inspect and submit a new explicit recovery request`. Replaying the same `request_key` returns the stopped run and never restarts it. A new inspection does not recover it either: see [An explicit source repair held before `pr_open` succeeded](#an-explicit-source-repair-held-before-pr_open-succeeded).

For a requeued task in `backlog`, do not resume this held run; the next delivery attempt runs it (or completion repair readmits it).

For a parked task in `blocked`, a requeue is refused while the run is held. Its block decision names **Run** next to **Resume** as the task action. The exact shell command, `orbit job resume <run>`, appears in the decision request's `operator_detail`; it reads the forge again and readmits the task on the same candidate. An operator source-repair run is refused by this resume, as described above. Discarding stays an explicit `--discard-candidate` choice.

After a repair, rebase or base-refresh merge, an ordinary owner-local completion also holds this way when the local GitHub `core` quota guard refuses one of its reads as exhausted (a plain refusal, one not already classified as a hold) and the task history proves that no merge or auto-merge request was sent (a local rebase or base-refresh merge does not count). The run must be `completion: done`; a claimed leaf is not held this way. The reason names the reset. The hold creates no authenticated quota recovery record for the repaired publication, so a resident cannot resume it as a quota hold; once the forge answers, resuming the held run reads it again. Other cases of this plain refusal keep their existing outcomes: a watch-only completion (`completion: review`, including the auto-fix review pass) keeps the underlying quota error, which fails the run rather than holding it; a task history with a merge or auto-merge request that was not proven unsent keeps its failure; and an explicit source-repair run keeps the source-repair hold text, where generic resume is refused. An unrepaired publication keeps the declined-record rule above.

The auto-fix base-tip comparison and repair-admission recheck of required checks are not plain refusals. They classify their own refusal as `delivery_forge_observation_unavailable`, keeping the `core` quota hold, before the restrictions above apply, so they hold even in a `completion: review` pass.

Only an exhausted read carries a `core` quota hold: the guard is holding the bucket until its reset because GitHub reported it empty or answered with a rate limit. A refusal at the delivery reserve threshold, with no such hold on the bucket, carries none. Neither this rule nor the declined-record rule holds it, so in the repaired run above it fails the run unless another route classifies the read. The auto-fix rechecks above and the last base read before a merge, described next, do: they still hold it, without a quota hold.

The last base read before a merge follows the same rules in completion when a transport error loses it. Exhausted quota there holds at once, without the short retry. The batch pull-request merge (`git_merge` with `strategy: pr_merge`) holds this way for both. After a recorded merge or auto-merge request, a quota failure stays a failure.

The owner's landing also holds this way when GitHub rate-limits its failed-check job or log reads past its bounded waits or its deadline (the reason names the reset), when a pre-write transient forge-observation failure exhausts its three landing passes, or when a verdict read (pull request status, pending check runs, required-check evidence, required-check policy, base-refresh or post-update current-gates checks, merge-method capabilities, or the [last base read before a merge](../runbooks/RB-39-owner-landing.md#last-base-read-before-a-merge)) is lost to transport after an answered check rerun or branch update with no open merge intent (holding at once without another in-run pass; a rerun or branch update whose own request failed with an unknown outcome keeps its stop without a waiting gate, except for a lost last base read, which holds this way too). Pull-request holds whose attempt stop and typed `waiting_gate` (`job_logs_unavailable` or `forge_observation_unavailable`) are recorded are retried automatically by the owner sweep within its retry budget unless an expired bounding persisted base-update reservation (or unreadable reservation history) parks the pull request; on an expired reservation only a readable merge past the reserved head may still open a readback attempt, and otherwise inspect the pull request and reservation before explicit recovery with `orbit task recover-claim`. When no expired reservation blocks it, an operator can also use **Try landing again** / `orbit task retry-handoff` ([landing a handoff](../runbooks/RB-39-owner-landing.md#let-the-owner-land-follower-deliveries)).

If the task store stays locked while that stop is written, no stop or waiting gate is recorded, so the sweep cannot re-observe the forge. The dispatched attempt remains open until its job is terminal; the owner's landing outbox then opens the next attempt without the waiting-gate probe or retry backoff, and an operator can use **Try landing again** / `orbit task retry-handoff` to retry sooner.

A landing is held this way too when its verdict cannot read the required-check evidence or the base's required-check policy: a transport failure or exhausted GitHub quota there is not a refusal of the candidate. A permission or not-found answer stops the landing with no waiting gate.

#### An explicit source repair held before `pr_open` succeeded

Inspection of a held run needs that run's successful `pr_open` checkpoint. So no explicit repair run that held before one can be inspected for a new attempt.

A repair run that GitHub quota holds at `pr_open` has already pushed its repair to the pull request. Its task stays `in-progress`, bound to that run. No resume or resubmission route continues it:

| Attempt | Result |
|---|---|
| Source-repair `inspect` on the held run | Refused: `task status does not allow source repair for this run`. |
| The same `inspect` after moving the task to `blocked` or `review` | Refused: `source lacks pr_open evidence`. |
| `inspect` on the older publishing run | Refused. After a cancelled publisher: `newer execution has candidate/publication evidence`. After a successful one: `successful publication is superseded by a newer task binding`. |
| `orbit job resume <run_id>` | Refused: the authority covers one attempt. |
| Replaying the same `request_key` | Returns the stopped run. |
| Source-repair `reconcile` | Not applicable. It covers only a reservation that never admitted a run. |

Do not edit checkpoints or task history to get past these checks. Once the run has stopped, the operator reconciles the pull request in one of two ways:

- **Keep the pushed repair.** Review the pull request and its required checks, merge it on GitHub, then run `orbit task settle-merged <task-id>` in the owning workspace. The task can still be `in-progress`, and the [settlement conditions](../runbooks/RB-33-settle-merged-delivery-prs.md#what-a-task-needs-before-it-settles) apply. Settlement does not compare the merged head with the held run's validation, so your review is what vouches for it.
- **Start over.** Run `orbit task requeue <task-id> --discard-candidate --reason '<why>'`, which accepts this `in-progress` task, returns it to `backlog`, and attempts to close its undelivered Orbit pull request. The next run implements fresh, without the pushed repair. If the reply says `discard_closure: incomplete`, close the pull request yourself.

A run that held before it pushed left the published head unchanged. If it also held at or before candidate adoption and left no uncommitted work, inspecting an older publishing run that did not end `success` can set it aside as [superseded](../runbooks/RB-51-source-repair-recovery-checks.md#held-before-producing-source).

### `delivery_origin_unavailable`

`worktree_setup` could not reach origin during pre-admission base fetch while every task being admitted was still in backlog, including a fetch-lock wait whose bounded origin probe confirms a transport outage. The run is held without changing those tasks; a later admission retries after origin recovers. If any task is already in progress, the outage follows ordinary run failure handling (or claim settlement for a claimed leaf) instead of a hold with no generic resume path.

Authentication, permission and missing-ref refusals remain failures. This applies to remote base sync; a `base_sync: local` run treats origin as best effort and cuts from its owner branch when origin cannot be fetched.

### `delivery_dependency_not_delivered`

`worktree_setup` found a `done` dependency whose commits exist only on other refs, not in the base the run is cut from (typically a forced `done` before its pull request merged), while every task being admitted was still in backlog. The run is held without changing those tasks, and backlog selection withholds the task as `dependency_not_delivered` until the commits reach the base. A task already in progress keeps ordinary run failure handling, and `dependency_delivery: ignore` skips the check.

### `delivery_check_repair_activity_absent`

An in-budget `--auto-fix` check repair was admitted, and the job has no `step_failure_recovery` to run it. The run holds, no repair agent runs, and the pull request stays open. The admission remains in the per-PR ledger and spends one repair attempt. This is the missing-route hold only: no recovery ran.

A recovery that ran and left no admissible retry, a spent no-edit rerun, or a duplicate admission observing an earlier run's repair while that run may still be live holds as `delivery_repair_dispatched`, not this code. That row also says a clean no-edit rerun is not a hold and a scope refusal fails the step.

Because the held run is terminal, configuring `step_failure_recovery` and starting a new authorized delivery run on the same head admits another repair attempt while the per-PR budget remains, or repair and publish a new head, then start a new delivery attempt. Exhausting the per-PR budget still fails the run.

### `delivery_check_runs_absent`

The head this run pushed reported no workflow run at all, and no run of any required check, for five minutes. A workflow run the forge reports for that head, including one that is `queued`, `pending`, `waiting`, `requested` or `in_progress`, is checks still pending: completion keeps watching under its normal budget and does not re-request checks or hold.

When the forge reports no workflow run, completion re-requests hosted checks once through the forge adapter, recording `pr_checks_retrigger_requested` with the pull request and head in the task history before the request; the GitHub adapter closes and reopens the pull request, which changes neither the head, the branch nor its reviews and leaves it open and ready, and asks nothing when a workflow run already exists for the head. Checks that start afterwards are watched as usual.

When none has started five minutes after the request, the run holds: the task stays in review and no repair attempt is spent. One re-trigger is allowed per pull request head, so a later completion attempt on the same head holds without asking again.

An unreadable re-trigger record is not this hold. Completion reads the task history for earlier re-triggers on the first poll that finds the head with no workflow run, before the five-minute wait starts. A `pr_checks_retrigger_requested` entry with neither a typed decision nor a readable JSON note fails completion with a store error that names the event and the entry's timestamp. That error does not hold the run as `delivery_check_runs_absent`: no re-trigger is requested, the forge receives no mutation, and no repair is spent. The lookup covers every pull request head on the owning tasks, so a later completion that reaches the absence path fails the same way while the entry stays in the history. A new head that also reports no run hits the same error, so pushing one does not clear it. Do not edit the task history to get past it. Starting the required checks on the head lets completion take its normal wait, because the lookup runs only while the head reports no workflow run.

An auto-fix pass hands the hold back to completion once the published head, or a head produced by an Orbit-audited clean base refresh of it, reports a required check run or the forge positively confirms the base branch configures no required status checks (neither classic branch protection nor rulesets require checks); until then — including when required-check policy is missing or unreadable — the pass lists it under this code and spends no hand-back.

If no check run appears, confirm the forge runs workflows for the repository, then start the required checks on that head by hand or push a new head. When completion instead fails with the store error for an unreadable re-trigger record, a new head does not clear it; see the paragraph above.

### `delivery_source_repair_decision`

`candidate_resume` refused a published candidate that needs an operator to inspect explicit source repair for the publishing run, or discard the candidate (`orbit task update <task-id> --status backlog --discard-candidate`) so the next run implements fresh.

The held reasons are: no unique requeue binding, a publication that predates the current binding, a pushed head that is not the reviewed publication head, a retained local branch that moved, a source that is not an exact owner-local single-task execution, and a source that is live, discarded, changed, or lacks an applied requeue. The refusal message is unchanged and names that next step. A task the run left `in-progress` is blocked under that message, so that it shows as waiting for an operator; a task in any other status stays as the refusing action left it. The blocked-task recovery backstop does not act on that block.

Nothing requeues, discards, or resumes the run. Untrusted publication preservation, a missing operator reservation, a changed remote or pull-request identity, a missing local identity, and other authority refusals stay failures.

### `review_budget_exhausted`

A candidate's review budget in its lineage is spent, and each candidate gets one review. For a local run, record an operator review-reset, then resume the run with `orbit job resume <run_id>`; admission still enforces the ledger on the retry. For a claimed task, requeue it on its owner for a fresh claim, because a claimed run cannot use generic resume. The hold is not handed back to completion by `--auto-fix`.

### `no_diff_expected_changed`

A claimed task tagged `no-diff-expected` produced changes or moved HEAD. Orbit holds the delivery without staging or committing the candidate. Inspect the retained work, then revert the changes or remove the incompatible tag and resume delivery. The claim settles as `delivery_hold` without counting a failure or suppressing the host or crew.

### `delivery_stale_branch`

`worktree_setup` found an existing branch or registered checkout whose tip does not match the freshly resolved base. Setup leaves the retained branch and worktree untouched for operator inspection and does not reset or discard unexplained history.

Before a `base_sync: local` run is cut, a clean owner checkout whose base is behind `origin/<base>` starts the run at the fetched fast-forward commit without changing the owner branch or checkout; filing-time `context_files` checks screen the registered checkout first and a recognized caller worktree when needed; if those local checks leave the selector missing or wrong-kind, the checks consult the fetched `origin/<base>` tree and resolve it when it contains the expected file or directory kind.

Thus a wrong-kind result from either local checkout can resolve from the fetched tree; invalid selectors are rejected. The fetched-tree check reads existing objects only and never fetches or moves either checkout; a dirty or diverged owner checkout is refused here with this hold, and its message names the checkout and both commits.

Local runs hold without blocking the task; claimed leaves release under an operator-inspection hold without suppressing the host or crew and settle as `delivery_hold` (`counts_as_failure: false`).

`orbit run show` and `orbit.pipeline.wait` report held delivery descendants even when their wrapper succeeded. If a descendant cannot be read, `delivery_hold_scan_errors` identifies the run and cause; the reported holds then cover only the readable parts of the tree. Run detail also prints this incomplete coverage in text output. `orbit run readiness` and the dashboard task Readiness card show the latest held delivery separately from admission eligibility, including its run, refusal and suggested next step. If hold history or clearance cannot be read, the affected task reports `latest_delivery_hold_error` with its identity and cause; other tasks retain their readable evidence and eligibility is unchanged. A later delivery replaces that historical outcome; an owner-base refusal also clears after a later local setup succeeds for the same base and host. Retained-branch and other holds stay visible until a later delivery of that task replaces them.

### Retry a stopped owner landing

The forge gates are `base_checks_pending`, `candidate_rerun_pending`,
`required_checks_pending`, `job_logs_unavailable` and
`forge_observation_unavailable`. The sixth gate, `task_held`
(`delivery_task_held`), waits for a fresh task read showing no hold.
Restore access if the read failed. For a claimed task, only the operator
can release a recorded hold from the owner shell with
`orbit task update <task-id> --release-hold` alone.

The owner sweep opens a fresh attempt when the recorded gate clears, subject to the same reservation, candidate and authority checks as `retry-handoff`.

Before probing the waiting gate or reserving another attempt, the sweep checks the latest persisted base-update reservation for the repository and pull request. When reservation history is unreadable, or when a reservation that bounds later attempts (such as `absent_emission`; `base_inherited_refresh`, `inherited` and `auto_fix_landed` manage their own retries) has passed its original absolute deadline, the sweep skips the automatic retry regardless of which `waiting_gate` the stop recorded.

Only with readable reservation history can the owner make an exception for a pull request merged past the expired reservation’s head. The sweep may then still open a readback attempt to verify and settle that delivery. While parked (unmerged, or merged at the unchanged reserved head), the attempt and automatic retry budget stay intact; inspect the pull request and reservation before explicit recovery with `orbit task recover-claim`.

The owner counts the landing attempt number minus earlier attempts stopped
on `task_held`. Ordinary retries, including explicit retries, count toward
the automatic limit of three retries after the first counted attempt.
The sweep waits at least 60, 120 and 240 seconds after counted attempts
1, 2 and 3. A task hold spends no retry. Once clear, it can open a new
attempt on the next sweep without backoff, even at or beyond counted
attempt 4. The reservation guard still applies.

Explicit retry remains available after the ordinary ceiling. Restarts, repeated ticks and changing gate reasons do not reset that budget. The `landing_retry_reserved` history event records the stop code, retry number and landing attempt.

Live jobs, withdrawn handoffs, expired bounding base-update reservations (except a readable merge past the reserved head), candidate failures, conflicts and review refusals are left alone; legacy stops without typed waiting evidence still need explicit retry. Dry-run sweeps and shutdown admission holds start no landing work. Transient-failure and unknown-mergeability policies can use this same reservation mechanism; they do not by themselves grant waiting-gate eligibility.

`orbit.workflow` action `land` does not use that reservation. While GitHub reports mergeability `UNKNOWN` it reads the pull request again, waiting a fixed 90 seconds: after 5, 10, 20 and 40 seconds, then once more with whatever of the 90 remains. It then refuses with the existing `pull request #N mergeability is unknown` reason. A pull request reported conflicting is refused on the first read.

The bound is fixed, not a `config.toml` key: the delay is GitHub recomputing mergeability after a push to the base, not an operator policy. Deciding whether to rerun a failed check reads those checks without waiting on mergeability. The owner landing step already treats an unknown merge state as pending and polls inside its `max_wait_seconds` budget (default 3600 seconds).

These codes come from typed refusals, never from matching diagnostic wording. The refusing action keeps its existing task transition and landing evidence; run finalization does not change the task's status. Retry, step recovery, final recovery and the failure handoff do not run for these decisions. Gate and auto parents pass the held child, run history lists it as `held`, and reliability counts it under held, outside the failure rate.

For `delivery_origin_unavailable` and `delivery_dependency_not_delivered`, backlog tasks remain there and a later normal admission retries worktree setup. An already-in-progress task follows ordinary run failure handling, or claim settlement for a claimed leaf; the held run itself has no generic resume path. Routine fires retain their existing `succeeded` status for a held underlying run.

Missing pinned identity fields, including the PR head, and contradictory merge evidence produce typed `delivery_evidence_stale` holds. Owner landing also records this hold and keeps the candidate in review when it rechecks verified already-landed evidence (`already-landed.json`) and finds that the task scope has changed since capture.

At the implement-side commit, the already-landed scope comparison produces the same hold when one or more comments were appended, all captured comments still match in order, and the rest of the scope still matches. Other scope mismatches at commit fail the step.

Genuine no-change evidence (`no-diff.json`) has a separate verification path at commit and owner landing. It checks the task ID, run lineage, tested head and validation logs without comparing the task's captured scope or comments.

A permanent failure to read required-check evidence in auto-fix's primary observation, including a credential or permission refusal, holds as `delivery_check_evidence_inconclusive` before or after a completion mutation; no repair agent runs and no merge is admitted on that evidence. A credential or permission refusal on the auto-fix base-tip or repair-admission recheck of required checks is instead an unheld `auto_fix_stopped` failure. Permanent forge-read failures at other boundaries and unlisted refusals remain failures.

A candidate-caused required-check failure holds as `delivery_landing_repair_requeue`: the claim ends, the task returns to the backlog with the candidate kept (or blocks once the landing repair budget is spent), and the held run is not resumed.

Transport failures at other observation boundaries after a merge request in that run, or after a recorded merge, auto-merge or unclassified completion-mutation request in the task's history, also remain failures. The exceptions are a transient required-checks read in completion's primary observation during auto-fix, after a merge mutation in this invocation or with recorded merge, auto-merge or unclassified completion-mutation provenance in task history, which holds as `delivery_check_evidence_inconclusive` and admits no repair or new merge — the next auto-fix pass rereads PR status and reconciles any earlier mutation — and the separate auto-fix base-tip comparison and repair-admission recheck, whose persistent required-checks read failures hold as `delivery_forge_observation_unavailable` for a transient transport error or throttle, or as `delivery_check_evidence_inconclusive` for an empty, truncated or unparsed answer, with or without merge provenance.

A transient failure in the primary PR status, required-checks and merge-capability observations — a read-only transport failure after a completion rebase or local base-refresh merge, without a merge request in this run or recorded merge, auto-merge or unclassified completion-mutation provenance — holds as `delivery_forge_observation_unavailable` (still refusing the unchanged-publication retry).

Persistent required-check transient transport or throttle failures in the later auto-fix base-tip comparison and repair-admission reads are a separate route: they hold as `delivery_forge_observation_unavailable` regardless of rebase history, and an empty, truncated or unparsed answer holds as `delivery_check_evidence_inconclusive`.

A narrowly classified synchronous HTTP 500/502/503/504 merge server error, or a merge response that ends before it decodes (`unexpected end of JSON input` with an empty or truncated body), permits one read-only reconciliation within the original deadline.

Only fresh `MERGED` evidence matching the published and reviewed candidate, PR, repository, head branch and base branch permits completion; a failed response grants no managed-merge attribution. An inconclusive read retains the original failure and mutation provenance and never sends another merge request. A transient auto-fix required-check read in completion's primary observation holds as `delivery_check_evidence_inconclusive` after a merge mutation in this invocation or with recorded merge, auto-merge or unclassified completion-mutation provenance in task history.

The auto-fix base-tip comparison and repair-admission recheck of required checks hold a read that persists through the provider's bounded retries as `delivery_forge_observation_unavailable` (a transient transport error or throttle) or `delivery_check_evidence_inconclusive` (an empty, truncated or unparsed answer), with or without that provenance; a credential or permission refusal is an unheld `auto_fix_stopped` failure. They get no in-run observation retry, and the next auto-fix pass hands the task back to completion. In particular, `delivery_evidence_stale` text alone does not establish a hold. Completion's ordinary conflict-recovery path also retains its existing failure and repair semantics.

Resolve the named refusal before starting a new delivery attempt. Among these holds, generic `orbit job resume` admits only `delivery_forge_observation_unavailable` (when the task stays in review, is parked in `blocked`, or is still `in-progress` on a run held at `pr_open`, either on a GitHub quota hold or on an adopted owner publication), `delivery_check_evidence_inconclusive`, `delivery_merge_quota_unsent`, `base_chase_exhausted` and a local `review_budget_exhausted` (after a review reset).

Explicit source-repair authority covers one attempt, so generic resume refuses an explicit source-repair run for all of these holds.

## A red base is held, not blocked

The integration branch has no merge gates, so a command may already fail on the base. A command still failing after its reruns is rerun on the base commit in a clean detached worktree under `<git-common-dir>/orbit-baseline/`, cached per base commit, command and selection behind a file lock (concurrent candidates on one host share one base run). `validation/<run>/<n>.json` gets a `baseline` record; `validation/<run>/<n>.baseline.json` holds the base log.

Candidate logs record `failures` and `baseline_reproduces`; baseline records and logs retain their parsed `failures`. The baseline record's `decision` describes the base run's outcome separately from whether it reproduces the candidate.

| Base run | Outcome |
|---|---|
| Comparable completed failure with the same exit status, and every identified candidate failure is a test that fails there too | Known red: the candidate proceeds (below). |
| Comparable completed failure with the same exit status and every candidate failure identity confirmed on the base, including compiler or lint errors | The task is held (below). |
| Neither run names identities, but complete normalized diagnostics and exit status match, with no timeout or coverage refusal | The task is held, with a diagnostic fingerprint as its failure identity. |
| Fails with different or additional candidate identities, unmatched diagnostics, identities missing on only one side, or a timeout | Matching failures are unconfirmed; candidate repair remains enabled, with both logs preserved. |
| Passes | A candidate-attributable failure remains a candidate failure; a candidate still network-inconclusive after its retries is transient because it was not judged. |
| Inconclusive (missing tool or network) | The base comparison is inconclusive, so the candidate failure remains unconfirmed and cannot establish a hold; nothing is cached. |
| Stopped by the supervisor | A validation-environment failure (`[validation_environment]`), not a red base: the candidate is not held, and nothing is cached. |
| Not comparable (below) | Candidate failure; the `baseline` record's `decision` is `not_comparable`. |

For `make ci-guards`, every failed guard (`ci-guardrails: FAILED <guard> (exit N)`) is identified by its name, exit status and diagnostic lines before that guard's timing line. The wrapper mirrors a failed guard's stdout to stderr before replaying its stderr, so diagnostics written only to stdout can appear in the step error and contribute to the named-guard fingerprint.

The pool's live `ci-guardrails-progress:` lines (`still running: <names>`, `<name> finished in <seconds> s` and `<name> exited without signaling completion`) are not guard output. They are skipped wherever they appear, so they never name a guard's diagnostic or change its fingerprint.

The fingerprint hashes the set of failed guards with those normalized lines and ignores successful guards' output, summaries and timings, so a candidate and base that fail only the same guard with the same diagnostic match even when the rest of the output differs.

The step error uses this named-guard summary only when no failure identities were parsed separately. It describes up to the first eight failed guards in report order, each with its exit status and one diagnostic line selected by the rule below, and gives a count of any remaining failed guards (`and N more`) instead of naming them, before the step error's text bound is applied.

The selected line is the first `canon check: FAIL:` line of that guard (case-insensitive, after leading whitespace) when it has one. `docs/standards/check.sh` prints every finding, including those `canon.baseline` allows, before it compares them, and prints `canon check: FAIL:` for a rule and path with no baseline entry or over its allowance, so an allowed finding printed earlier is not shown. It also prints `canon check: FAIL:` for a vendored-standards integrity failure (a missing or changed `SHA256SUMS`, `canon.lock` or managed block in `AGENTS.md`, a vendored file that does not match `SHA256SUMS`, or a file not listed in it), which it reports before any script or baseline comparison runs; that line is then the failure and is selected. A guard with no FAIL line shows its first non-advisory line instead: leading `warning:` and `canon check: notice:` lines are skipped (case-insensitive, after leading whitespace), and that first non-advisory line is selected even when it is the first line, including when the next line is advisory. The fallback to the first line applies only when all available lines are advisory.

The comparison stays conservative: a candidate that fails an additional or a different guard, or the same guard with a different diagnostic line, does not match.

A repeated guard name, a failed guard with no diagnostic line, a malformed `FAILED` record or one that does not match its preceding timing boundary, and stderr lines left unattributed after the last timing boundary have no fingerprint, so they cannot establish a hold by fingerprint-based comparison.

Raw stdout is judged by attribution, not by its wording alone. A stdout line containing `error:` or `failed` (case-insensitive) disqualifies the fingerprint only when that trimmed line is absent from every failed guard's captured diagnostics. Lines the wrapper mirrored from a failed guard's stdout onto stderr before its timing boundary are already present in that guard's diagnostics, so they are attributed and can contribute to the fingerprint. A failure-looking stdout line with no counterpart in the failed guards' diagnostics is unattributed evidence the fingerprint would drop, so it remains disqualifying even when the bounded log's display cap omits it.

Stream markers are judged by when they appear, not by how they look in the stored log. A truncation marker (below) already present in the complete stdout or stderr means bytes were lost before the fingerprint was calculated, so it disqualifies. The display cap runs after the fingerprint is calculated from those complete streams and inserts its own truncation markers into the bounded stored log; those display markers alone do not disqualify, so an oversized run whose stored log shows `[stdout truncated: …]` and `[stderr truncated: …]` can still carry a fingerprint.

That refusal covers fingerprint-based comparison only: parsed failure identities are collected independently, and matching candidate and base identities still follow the ordinary red-base rules above (a comparable completed failure with the same exit status and every candidate identity confirmed on the base).

A genuine stream-loss marker in the complete streams is a whole line, ignoring surrounding whitespace, in one of three shapes: `[stdout|stderr truncated: kept <h>+<t> of <total> bytes, <omitted> omitted]`, `[stdout|stderr truncated: selected <n> of <m> nextest failure blocks]`, or `[stdout|stderr truncated: <n> bytes omitted]`.

Other `truncated` text, including in complete output, keeps its fingerprint. Other commands keep the whole-output fingerprint below. Cached base results from an older cache version or another base commit are never reused.

### When failed tests are known red

**Known red.** The candidate introduced none of the base's failures when the candidate run did not time out, printed no host coverage refusal (sandbox-unavailable diagnostics, `DEFERRED:`, `SKIP:`, `skipping:` or `skipping ` notices), names at least one failure, and every failure it names is a failed test that also fails in the base run.

Both runs' failures and the candidate's host coverage notices are read from the complete output, not the bounded log, using the identities a hold records (below). A declared deferred-sandbox replay must report executed tests before known-red continuation, including when it exits nonzero; a missing or zero executed-test count refuses the replay.

The step does not fail: it records the command under `known_red` in its output (decision `passed_with_known_red`), marks the command's log `failure_kind: "known_red"` with the failures, appends a `known_red_validation` history event naming command, base commit, candidate commit and failing tests to each delivered task, and goes on to the next command.

`pr_open` lists that run's known-red commands, for the published head and base, under `## Known-red validation` in a body it opens; one found by a later revalidation, after the PR exists, is only on the task and the run. The red base keeps its repair task through other holds. A compiler or lint error with an identity confirmed on the base can be held as below. Diagnostic fingerprints never qualify as known-red tests.

Timeouts, unmatched diagnostics, or any candidate identity absent from the base leave the candidate requiring repair. Host coverage refusals still follow the validation-environment rules. A resumed candidate is judged the same way.

### When the base holds a task

**Hold.** The step fails with the `[baseline_red]` marker and error code `baseline_red`, and the run ends `held`, not `failed`; the gate and auto parents waiting on it pass it as held. No step or final recovery runs and no budget is spent; the handoff publishes no branch and opens no `[BLOCKED]` PR.

It carries the candidate to `refs/orbit/candidates/<task>/<run>` on `origin`; the task's `candidate_held` history entry records `durable_ref`, or `carry_failure` with the push error when the push was refused and the candidate stays on its host. The task moves to `backlog` under a `baseline_red_hold` history event naming base ref, base commit, command and what fails on the base (run finalization does this for a local pipeline), with the candidate kept in its worktree.

The hold's `failures` record keeps up to 20 failure identities the base output names (each nextest `FAIL [..]` summary line as `test <binary-id> <test>`, a libtest `test <name> ... FAILED`, a compiler or lint error at its location) and counts the rest; when neither run names identities, equal diagnostic fingerprints establish reproduction instead.

Except for the named guard comparison above, the fingerprint hashes the complete output after stripping ANSI codes, collapsing whitespace, replacing workspace/worktree roots and temporary paths, removing PATH lines, the pool's `ci-guardrails-progress:` lines and elapsed-time tokens, and sorting lines. Empty normalized output has no fingerprint. The hold records a readable SHA-256 fingerprint identity; legacy holds without identities retain up to 5 output lines instead. Older cached results without fingerprints remain readable but cannot establish identity-less reproduction from bounded logs.

Admission withholds the task; `orbit run readiness --json` reports `reason: "baseline_red_hold"`, and its `detail`, like each hold verdict, names the failing tests. Operator steps: [stuck job runs](../runbooks/RB-30-environment-and-provider-holds.md#a-task-held-for-a-red-base).

### How Orbit tracks a red-base repair

**Repair task.** The owner's clock tick files one repair task per red base failure: the first standing hold for a command and failure set files a `bug` in the workspace's `backlog` (priority `high`, complexity `medium`, tag `baseline-red-repair`, external ref `baseline-red:<digest>`) naming the failures, the first red base commit and the held task.

When the failures are only diagnostic fingerprints, it also quotes the base run's output tail, and it carries a copy of the held task's base run log when the held task has one: `validation/<run_id>/<n>.baseline.json` for an owner-local run, or `validation/<claim_id>/<n>.baseline.json` for a claimed run whose log records that run's `run_id`.

Every later hold with the same command and failures, on another task or a later base, is added to that task as a `related_to` relation with a comment. Once it is done, rejected or archived, a hold still naming the same failures files a new one. A hold that records no failures, such as one written before holds kept them, files nothing.

A hold whose base already has a passing result for its command lifts on that tick without filing or linking a repair. New holds retain a SHA-256 digest of the complete trimmed, sorted, deduplicated failure identities before limiting their display to 20 entries and a 240-byte prefix plus an ellipsis for long entries. Repair identity uses that digest, so input order, duplicate names and display truncation do not change which complete set is tracked.

Older holds without a digest retain their original display-based repair key and still find existing open repairs; a new digest-bearing hold can therefore file a separate repair from an older hold for the same failures. Fingerprint holds key repairs on command plus fingerprint, so changing host paths or output tails cannot file another open repair for the same diagnostics. Legacy output-only failures continue to use the bounded output tail.

### Release a held task

**Release.** The held command must pass on a new base tip. When a hold records runnable failing test identities and a selection, refresh first reruns only those tests: a comparable failure keeps the hold without running the full command. If those tests pass, or their replay is inconclusive or not comparable (including a command that ignores the test filter or a renamed test that executes nothing), refresh runs the full recorded selection before lifting.

A hold without recorded tests, with a non-test or shortened identity, or without a selection runs the full command directly. Narrowed and full runs retain separate cache entries per base tip, command and selection; cached full results take precedence, and cached narrowed failures also suppress another refresh on the same tip. A failed or inconclusive full run keeps the hold.

`orbit clock tick` never runs it (it holds the sweep lock): it reads the cached base result for the new tip, or dispatches one `baseline_hold_refresh_pipeline` run per workspace at a time to run it and record a `baseline_red_hold_verdict` event. An inconclusive attempt suppresses refreshes for that tip and command for 15 minutes; a new tip is checked at once, and a conclusive cached result overrides the attempt.

Readiness, the backlog snapshot and pull admission only read verdicts, so a hold with none stays held. The next run resumes the preserved candidate.

### Compare self-selecting commands

**Self-selecting commands** (`make ci-test-affected`) report their selection and executed-test count through `ORBIT_VALIDATION_SUMMARY`, and the base run reruns the candidate's selection from `ORBIT_VALIDATION_SELECTION`; a base run with another selection, or a pass with no counted test, is not comparable ([validation summary](../development/validation-evidence.md#report-a-selection-the-validation-summary)). A hold records the selection and lifts only when that selection passes on a moved base with at least one test executed.

A hold from before selections were recorded is judged by exit status, and a still-red base re-holds the next delivery with the selection. A command that writes no summary has no selection check, but reproduction still requires completed failures with the same exit status and either a nonempty candidate failure set covered by the base identities or equal diagnostic fingerprints when neither run names identities.

### Red-base checks on followers

**Followers.** A claimed leaf validates before it pushes or opens a PR and judges a red base by the same rule against its own base run. A known-red command does not stop it: `claim_validate` reports it under `known_red` (decision `passed_with_known_red`), the leaf's `pr_open` lists it under `## Known-red validation`, and the command's claim validation log keeps the non-zero exit with a `known_red` report naming the base commit, the selection and the complete failing set.

The owner does not take that report on the leaf's word. Before it accepts the handoff it judges each reported command it requires itself, on the handed-off base, which must be in the history of the base branch the owner captured when it admitted the claim (this membership rule applies to both same-OS and cross-OS settlements; a base off that branch is refused without running a validation command).

For same-OS settlements, it uses a full result it has cached for that base, command and selection, else a replay of only the reported tests when the command reports a selection, else the whole command. When the follower was admitted on the same host OS as this owner, it accepts only when its own base run fails every reported test, the same way when the whole command ran, and then appends the `known_red_validation` history event to the task.

A different host OS is a different validation environment: after checking that same base-branch membership, the owner does not run or consult its own base validation for that report, does not release the claim as `known_red_contradicted`, and accepts the follower's base evidence for the admitted OS, recording the same history event. The handoff is accepted, so a pull request the leaf opened stays this delivery rather than being left open while the task returns to the backlog.

Owner settlement shares a ten-minute deadline across its base comparisons, below the fifteen-minute routed delivery budget, leaving room for observation, cleanup and the reply. Lock waits and base commands use the remaining time. An attempted base run that is cut or otherwise inconclusive is retained under the base, command and replay selection separately from conclusive base results: settlement retries reuse that refusal rather than starting another cold run.

Partial failures from a cut never confirm known red, and ordinary candidate validation and reviewer base replays do not read these inconclusive claim records. A later conclusive base result may supersede the refusal.

When the follower was admitted on this owner's OS, a report its own completed, comparable base run contradicts (the base passes the reported tests, fails without one of them, or fails the whole command with another exit status) can never be accepted.

The owner ends the claim instead of refusing it: it releases the task to the backlog as a `transient` failure whose reason, led by `known_red_contradicted`, names its verdict and counts against the task's release budget, and the follower closes its pending settlement obsolete.

A report it cannot establish either way (the base run is inconclusive or not comparable, the report names another base, or the base is off the owner's base branch) refuses the settlement while the owner keeps the claim, and the leaf retries it; a non-zero log without a report is refused as before. A candidate failing a test its base lacks requires candidate repair; equal exit status alone never creates a `baseline_red_hold`.

The candidate and base logs retain their complete parsed identity sets and the reproduction decision even when bounded output omits a failure. An owner running a release without this rule refuses a log carrying a report until it is upgraded.

### Replay candidate-only flakes

**Candidate-only flakes.** A comparable passing base triggers one isolated candidate replay when the captured failure set contains at most three tests and the command reports a replayable selection. The affected-test gate runs only those tests serially, with retries disabled. A pass must report the exact selection and executed coverage without host refusals. Delivery then proceeds with `flaky_validation` history, captured original/base/replay evidence and a PR section naming the tests; each command/test signature is filed once as a workspace friction.

Claimed handoffs carry the same pinned evidence, which the owner validates and records at acceptance. A repeated failure, an over-bound set, or missing comparable evidence keeps the normal failure handling. See [validation summaries](../development/validation-evidence.md#report-a-selection-the-validation-summary).

### Check a reviewer’s red-base claim

**Reviewer claims.** A before-PR reviewer can attach a `baseline` claim to a further failing check. Settlement runs on the host, outside the reviewer's sandbox, so it reruns only `workflow.required_validation_commands` and `review.baseline_commands` entries (never the reviewer's command text) on the final candidate and the pinned base, using the lists captured at admission.

On the base it reads a full result already cached for that exact base, or else, when every failure the candidate run printed is a test and the command reports a selection, replays only those tests (`failing_tests`, [validation summary](../development/validation-evidence.md#hand-back-a-selection)); other failures replay the whole selection. `review-baseline.json` records the path as `base_replay` (`cached_failure_set`, `failing_tests` or `full_selection`).

Each claim's host runs get `review.minutes` of wall clock, the last quarter reserved for the base: the candidate rerun is stopped at three quarters (each run still at most 45 minutes), and a stopped run settles `incomplete` under `baseline_cut`, naming the cut and the failures it printed that the base shares.

A confirmed claim with nothing else open holds the task as above, unless its candidate failures are known red by the rule above: then the review settles `accept` (`accept_with_fixes` over a reviewer repair), before the PR and before landing alike.

The record stays `failed`; the certificate's `known_red` names the command, base, final candidate, run and tests, `review-baseline.json` records the check's `decision` as `known_red`, the step output carries `known_red`, and each task gets the same `known_red_validation` history event, which `pr_open` lists in the PR body. Outcomes for refuted or uncheckable claims: [review-gate design §4](../design/review-gate/2_design.md#4-what-the-validation-records-establish-orb-11528-orb-11545).

## Agent-declared blockers stop the run

An implementer that cannot proceed returns `blocker: {kind, evidence}` (a short token and the reason) from `implement_one` or a resolved `agent_implement` target. The step fails with the `[task_blocked_by_agent]` marker and error code `task_blocked_by_agent`; the run ends `held`, and gate and auto parents pass their success guards. The held diagnostic in `orbit run show` retains the blocker kind. No step retry, step recovery or final recovery runs.

On the PR pipeline the handoff commits, pushes and opens nothing, blocks the task under `task_blocked_by_agent` with the kind, and leaves the worktree as the implementer left it, uncommitted files included. `orbit job resume` refuses the held run and does not move the task back.

Once the blocker is resolved, an operator saves the uncommitted candidate from the worktree, attaches it to the task and returns the task to backlog with `orbit task requeue` once the run has stopped (requeue is refused while it still runs); the next run starts fresh ([stuck job runs](../runbooks/RB-31-operator-decision-holds.md#a-task-blocked-by-an-implementers-blocker)). An implementation activity cannot set status `blocked` itself (operators and other activities can). A claimed leaf stops before its next step and final recovery.

Blocked-task recovery skips a marked failure note, or for a claimed leaf, a marker in the execution summary.

An implementer's exit-0 `status: "failed"` envelope with the exact code `unresolved_policy_decision` and a non-empty `error.message` uses the same hold. The task history records the decision reason, and the operator can resolve the decision before restarting work.

A blocker may add `requires_os` (`linux`, `macos` or `windows`) when a required check runs only on that OS. On a claimed leaf whose host runs another OS, the leaf releases its claim instead of failing it. The owner keeps the candidate, replaces the task's `os:` tags with that OS's tag, and returns the task to the backlog under `os_requirement_requeued`, with the blocker recorded on that history entry.

Neither the host nor the crew is suppressed for the drain's window. The task still blocks as above when the host already runs that OS, when the value is not one of the three names, when the task's `os:` tags admit only other hosts, or when the requested OS conflicts with the stored crew's executor limits.

In the latter case the owner records a placement conflict, keeps the candidate, and blocks the task until its crew or required OS is changed. It also blocks on an owner's own run, and when the owner predates the field.

A blocker whose kind names an Orbit upgrade refusal (`upgrade_pending`, `upgrade_admission_refused`, `orbit.generation_switch_pending` and similar spellings) is the host's state, not the task's. It ends any agent step, reviewers included, with error code `upgrade_pending` instead.

The step is not retried or recovered, the candidate is kept, and on an owner run (which ends `held` with `upgrade_pending`) or an in-budget claimed release the task returns to the backlog (`upgrade_pending_requeued`) rather than `blocked`; a claimed release that exhausts the 2-in-24h release budget instead moves the task to `blocked` (`claim_release_budget_exhausted`) until an operator returns it to the backlog.

The owner counts both kinds per task: the third refusal since the task last reached `review` or `done`, or since an operator reset, blocks it with the candidate kept (`upgrade_readmission_exhausted`) until an operator requeues it once the upgrade settles. See [in-flight agent steps during a binary swap](../runbooks/RB-46-binary-swap-handover.md#in-flight-agent-steps-during-a-binary-swap).

`step_failure_recovery` declares the same blocker with an `external_blocker` decision when a human must act on a cause outside the run; the post-recovery attempt and final recovery are skipped and the task is blocked as above.

For an upgrade refusal the outcome is the one in the previous paragraph, not always backlog: an owner run returns the task to the backlog (`upgrade_pending_requeued`), an in-budget claimed release returns it to the backlog (`upgrade_pending_requeued`), a claimed release that exhausts the release budget blocks it (`claim_release_budget_exhausted`), and the third refusal of an episode blocks it (`upgrade_readmission_exhausted`).

A recovery that writes no decision gets its one post-recovery attempt only if Orbit sees the worktree, the run's base-ref tip or the validation environment change while it ran. Mechanism: [activity-job design](../design/activity-job/2_design.md#recovery-authority-is-host-only).

## Owner sign-off holds the run (`owner_signoff_required`)

An implementer that needs recorded owner approval it cannot record itself stops with error code `owner_signoff_required` (for example, a stable-tier breaking change with no approval on the task). The run ends `held`, not `failed`, and gate and auto parents pass their success guards. No step retry, step recovery or final recovery runs: another agent cannot record that approval.

On the PR pipeline the handoff (`held_owner_signoff`) commits the candidate on the run's branch and tries to push it to its durable candidate ref `refs/orbit/candidates/<task>/<run>` on `origin`. It opens no PR and records a `candidate_held` history entry and a system comment naming the run, failed step, branch and head.

If the push fails, the comment says the candidate is host-local and includes the source machine and failure; a run on another host cannot fetch it, so recover or push the named head before routing a run there. Run finalization blocks the task with the declared message under a `workflow run held:` note (not `workflow run failed:`), and the blocked-task recovery backstop does not recover that block. `orbit job resume` refuses this held run.

Once the approval is recorded on the task, move the task back to `backlog` (or `in-progress`) and start a new delivery run: `candidate_resume` treats `held_owner_signoff` as preserving, so that run resumes the held candidate instead of implementing afresh (an implement-step candidate resumes as a repair for the implementer to finish). Operator steps: [stuck job runs](../runbooks/RB-31-operator-decision-holds.md#a-task-held-for-owner-sign-off).

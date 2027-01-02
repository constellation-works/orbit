---
id: RB-32-unwatched-delivery-prs
type: runbook
summary: Adopt a delivery leaf that died after opening its pull request and repair a conflicting or red pull request no live run is watching.
reader: "an operator with an open delivery pull request whose run died, went red, or conflicted"
question: "how do I adopt a dead delivery leaf or repair an unwatched conflicting or red pull request?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: []
last_validated: 2026-12-14
created_date: 2026-12-10
---

# Recover an unwatched, conflicting, or red delivery pull request

Inspect readiness to recover an unwatched delivery pull request by resuming the stopped run, adopting a dead leaf, or repairing a red or conflicting pull request. Use this when a task records an open pull request, its run has stopped, and no run of the task is live.

```sh
orbit run readiness
```

**On this page**

- [Adopt or resume a delivery leaf that died](#adopt-or-resume-a-delivery-leaf-that-died)
- [Repair a red or conflicting pull request no run watches](#repair-a-red-or-conflicting-pull-request-no-run-watches)
  - [Fix PR from the dashboard](#fix-pr-from-the-dashboard)

## Adopt or resume a delivery leaf that died

<a id="a-delivery-leaf-that-died-after-opening-its-pull-request"></a>

A delivery leaf is the run (`task_pr_pipeline`) that opens a task's pull request and then watches it. With `--complete` it merges the pull request. With `--auto-fix` it repairs failed required checks and conflicts. A required check is a CI check that the base branch demands before merge. The leaf is owner-local: it runs on the task's owner machine, not on a follower.

If the leaf's worker dies after `pr_open` (the step that opens the pull request) and the task is already in `review`, nothing is watching the pull request. Orphan reconciliation, the sweep that finds runs whose worker has gone, then ends the run as `interrupted`. If the host manager sent the terminating signal, it ends the run as `held` with `operator_stopped` instead. A held run is stopped but not failed. The task waits in `review`.

A leaf that dies before it moves its task to `review` leaves the task `blocked`, with a `workflow_run_interrupted` history entry. The blocked-task backstop, the [final recovery pool](../config/26-final-recovery.md#final-recovery-pool), decides that case. It is not the owner drain (`orbit run auto`, the loop that admits queued work).

### Check why the drain left a leaf alone

If you do not have the run IDs yet, start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run). Then read the drain's latest `adopt_orphans` step output. Replace `<drain-run>` with the drain's run ID.

```sh
orbit run show <drain-run> --step adopt_orphans --json
```

The leaf's decision is in the `step_output` field. Each completed pass replaces this checkpoint (the saved result of the latest pass) immediately, including while the enclosing drain loop is still running.

The following are not decisions. A later pass considers the leaf again:

| Code | Meaning |
|---|---|
| `authority` | A grant is missing. |
| `store_unreadable` | The store cannot be read, or a repair ledger entry has a missing or malformed note. The detail names the entry's event and time. |
| `forge_unreadable` | GitHub cannot be read. See the note below. |
| `resume_unplannable` | The resume could not be planned, for a reason other than validation. This includes an activity catalog that does not load, such as a file caught mid-edit. |
| `resume_failed` | The submission failed. |

**Note on `forge_unreadable`:** After the first failed read, a pass defers its remaining leaves without asking the forge (the code host) again. An unreachable GitHub therefore delays admission by at most one read. In the separate out-of-run auto-fix scan, GitHub's `UNKNOWN` mergeability answer is a per-pull-request `mergeability_unknown` skip, so other repair candidates are still checked.

The step never ends the drain. When it cannot read its candidates or the drain's slots, its output carries a `pass_error`, and the pass goes on to admission.

### Resume a leaf the drain did not adopt

When the drain does not adopt a leaf, you have two routes:

1. Resume the leaf yourself: `orbit job resume <leaf-run>`, where `<leaf-run>` is the leaf's run ID.
2. Or requeue the task.
   > **Warning:** When an operator moves the task back to `backlog`, any of its pull requests that no live run is delivering are closed ([`[pr]` rules](../config/12-delivery.md#pr--pull-requests)).

A claimed leaf on a follower is never adopted this way. A claimed leaf is one that a follower host owns (see [RB-37](RB-37-follower-drain.md)). Its claim's release keeps the candidate (the work the run produced) and the pull request. The task's next claim continues them ([distributed drain](RB-38-claim-recovery.md#dead-leaves-and-their-pull-requests)).

### How the drain adopts a leaf

Each pass of a running owner drain adopts such a leaf before it admits new work. That includes one held because the host manager stopped its worker. The adoption resumes the run from its checkpoints (its saved step results), as `orbit job resume` would. The resumed run then continues landing review, completion and auto-fix on the same pull request and head.

Completion is the step that merges the pull request when the run holds `--complete`. It still refuses a head (the commit at the pull request's tip) that the run did not publish. The retry carries the run's repair ledger (the record of repair attempts) and its authority.

A leaf is adopted only when all of these hold:

- its run ended within the last 24 hours. For an interrupted run, its last recorded activity also bounds this window when available, so a late orphan detection does not extend it;
- it did not stop at an upgrade boundary (the clock resumes those), and it is not a claimed execution (a run that a follower host owns);
- its worker is dead and no retry has resumed it yet;
- it is an original attempt, not itself a resume: a leaf that dies again after a drain or an operator resumed it is left for you to resume. The test reads the run records, so it holds even if the adoption's audit row was lost;
- its `pr_open` succeeded and that pull request is still open on the same branch;
- every task it carries is still in `review`, checked again just before the resume is submitted;
- the drain holds the `--complete` and `--auto-fix` grants the leaf was started with;
- checkpoint resume accepts it.

A leaf held on `base_chase_exhausted` can be adopted again even when it is itself a resume. The drain still waits for its worker to exit. A resumed attempt interrupted by another worker death is left to you.

Adopted leaves take free drain slots. A stopped drain, or a pass held by host resource pressure, adopts nothing. Each adoption, and each final refusal, is decided once and recorded in the audit log as `pipeline.run.orphan_adoption`.

A final refusal ends the adoption for good:

| Refusal | Meaning |
|---|---|
| `pull_request_not_open` | The pull request is no longer open. |
| `task_moved` | The task left `review` or no longer exists. |
| `no_pull_request` | The run recorded no pull request. |
| `no_task` | The run carries no task. |
| `claimed_execution` | A follower owns the run. |
| `resumed_attempt` | The leaf is itself a resume. Resume it yourself. |
| `not_resumable` | Checkpoint resume refused it. |

## Repair a red or conflicting pull request no run watches

<a id="a-conflicting-or-red-pull-request-no-run-is-watching"></a>

A delivery leaf repairs its pull request only while it runs. The leaf ends without completing when its completion deadline runs out, when final recovery escalates or requeues the task, or when its worker dies after a resume. Then the pull request can go red or conflict with its base while nothing watches it. Red means a required check failed. The base is the branch the pull request merges into.

A drain started with `orbit run auto --auto-fix` repairs it. Without `--auto-fix`, the drain never does (see [Passes that start no repair](#passes-that-start-no-repair)).

### How a pass hands a pull request back

After adoption, each pass takes every task in `review`, `blocked` or `backlog` that records a GitHub pull request. It also takes an `in-progress` task whose newest delivery held before it published, for the case in [Refresh a pull request the base turned red](#refresh-a-pull-request-the-base-turned-red). It does this however long ago the run ended and however many deliveries ran since. No window of recent runs bounds the pass.

Then, for each task, the pass looks at its newest `task_pr_pipeline` run. It hands the task back to that run's completion step (a hand-back resumes the run) when all of these hold:

- the run carries only that task and is unclaimed. It failed, timed out, was interrupted, was stopped by the host manager, or [succeeded without `--complete`](#hand-back-a-leaf-that-succeeded-without---complete). Cancelled leaves stay stopped;
- the task is in `review`, or in `blocked` or `backlog` because that run's lineage put it there (a delivery failure handoff, an interruption, or a final recovery escalation or requeue);
- no run of the task is live and no claim of it is unsettled;
- the drain holds `--complete` when the run was started with it;
- the run opened the pull request the task records, on the task's `orbit/<task>-` branch, and the forge reports it open on that branch, naming the task and authored by a delivery identity (`pr.delivery_authors`, else the authenticated `gh` login);
- it conflicts with its base, or a required check failed on its current head;
- the pull request's auto-fix ledger (the record of repair attempts for that pull request) would admit a repair of that head and blocker, and every earlier hand-back for that head and blocker admitted an attempt. A blocker is the conflict or failed check that a repair must fix.

The hand-back is a checkpoint resume of the run. A checkpoint resume restarts the run from its saved step results. This one rewinds to the first `pr_complete` round after the last publication (`git_push`) that the run checkpointed. It grants `auto_fix` and deferred footprint locks, and it records the repair under `out_of_run_auto_fix` in its input. Footprint locks keep runs from overlapping on the paths a task edits (see [footprint locks](../config/22-workflow-concurrency.md#let-tasks-overlap-on-a-file)).

When a reviewed head conflicted and a re-review republished it (`re_push`, `re_push_2`), the rerun round completes that publication. It therefore pins the head the pull request carries. The last round (`complete_reviewed_pr_2`) has no re-review left. There, a reviewed head that conflicts ends `review_gate_stale`, and a red one ends `auto_fix_stopped`. Resume such a run as the operator, [below](#resume-a-held-auto_fix_stopped-task).

The task returns to `review`. The watcher (the delivery leaf's watch over its pull request) admits the repair against the pull request's attempt ledger. Then the `workflow.purpose_crews.auto_fix` crew takes the task's footprint locks before it edits, and it pushes to the same branch. A crew is the set of agents configured for a job (see [crews](../config/06-crews.md)).

Completion then merges only when the run holds `--complete`. A review-only run leaves the repaired pull request in `review`. Each hand-back is recorded in task history as `pr_auto_fix_out_of_run`.

### Refresh a pull request the base turned red

A head can fail a required check only because the base failed it too. The leaf records this as `pr_auto_fix_base_red` or `ci_base_suspect` in task history. When that record names the pull request's current head, and covers every failed check, the pass reads the base branch's required checks first:

- The base is green when its required checks pass on the current tip. While the tip has not finished, the newest finished commit among the 20 newest decides: it must be green and contain every base commit recorded red for the head. Cancelled, skipped and missing checks say nothing; a newer red commit or an unreadable one keeps the wait.
- While the base is red, a clean pull request waits: the task is skipped as `base_red` and no repair is spent. The same wait applies to a conflicting pull request behind a held successor (see below). A conflicting pull request with no held successor is repaired through the ledger at once, whatever the base reports, with the ordinary repair reason.
- Once the base is green, a head that already contains the tip goes through the repair ledger. If only the forge can confirm that the tip is present, the next pass uses its recorded answer.
- Otherwise the pass merges the green base into a clean branch through the audited refresh, and new checks start. No agent runs and no repair is spent. The refresh is recorded as `pr_inherited_refresh` (`reserved`, then its outcome), at most once per head and base tip. The pass's `auto_fix.started` entry has `action: "inherited_refresh"`, `green_base_sha` (the green commit that ended the wait) and `seconds_to_new_checks`, the time from the recorded failure to the new checks.
- Once the base is green, a conflicting pull request behind a held successor is repaired through the ledger, as any conflict is, with `reason: "inherited_base_cleared"`. A conflict with no held successor never waits for the base, so its ledger repair keeps the ordinary reason.

The pass repairs an unrelated failed check as usual. A reclassification to a candidate failure or an admitted repair on the same pull request and head supersedes earlier evidence of a base failure.

If final recovery requeued the task and its newest delivery held before it published, the task stays `in-progress` with nothing running. The pass then acts through the newest delivery that opened the pull request, only for a failure the base caused, and only once the base is green. A clean pull request missing the tip is refreshed. A conflicting one or a red one already containing the tip is resumed with `reason: "inherited_base_cleared"`. If the held delivery took the task's claim, resume refuses to take it over and the pass reports `successor_bound`. Resolve it with [source repair of the published pull request](RB-28-source-repair-published-pr.md), or discard the candidate.

### Limits on repeat repairs

The limit per head and blocker prevents concurrent repairs. While an attempt is live, or while its run's end cannot be confirmed, no other run can repair that same head and blocker. Once the run is confirmed ended without publishing a new head, its admitted attempt still counts toward the pull request's three-attempt budget. A later run may try the same head and blocker while budget remains.

An out-of-run hand-back (a repair started by a drain pass or by **Fix PR**, not by the leaf's own run) reserves its head and blocker until the resumed run admits an attempt. If that run ends without admitting one, the same head and blocker are not handed back again, unless it only waited for [another pull request's repair of the same failure](../config/27-pr-repair.md#failures-several-pull-requests-share). This stops a hand-back that never reaches repair admission from looping. Blocker hand-backs are also capped at three per pull request.

### Repairs that wait

Repairs take free drain slots after adoption. A pass held by host resource pressure starts none. A pull request found unblocked is not read again for five minutes. `orbit run show <run>` shows a live repair in the resumed run's input.

### Read why a pull request was skipped

`orbit run readiness` lists live repairs and the latest pass's skipped candidates under `out_of_run_auto_fix`. Each skipped entry has `state: "skipped"`, `reason`, `detail`, `pr_number`, `task_ids`, `source_run_id`, `drain_run_id`, `drain_live` and `observed_at`. A `blocker` is present when the pass verified a conflict or failed required checks. It is null for a refusal before the forge read, such as an operator hold or no capacity.

These entries are a snapshot of the latest pass, not a fresh forge query. When no drain is live, readiness labels the most recent drain's snapshot as ended.

For the full persisted pass, including every skip and any `pass_error`, replace `<drain-run>` with the drain's run ID and run this command:

```sh
orbit run show <drain-run> --step adopt_orphans --json
```

Then read `step_output.auto_fix.skipped`. Each entry names `task_id`, `pr_number`, `source_run_id`, `blocker`, `reason` and `detail`. The reasons are:

| Reason | Meaning |
|---|---|
| `no_capacity` | No free leaf slot remains after adoption and earlier repairs. |
| `resource_throttled` | Host resource pressure holds this pass. |
| `operator_hold` | An operator blocked or requeued the task. Release it first. |
| `opted_out` | The task is tagged `no-auto-approve`. |
| `authority` | The run was started with `--complete` and the drain was not. |
| `not_orbit_pull_request` | The branch, body or author is not Orbit's. |
| `pull_request_not_recorded`, `pull_request_not_open`, `no_pull_request` | The pull request is not recorded, not open, or missing. The code names which. |
| `failure_handoff` | The run published its pull request through its failure handoff instead of `pr_open`, so the drain cannot resume it. See the note below. |
| `no_blocker`, `checked_recently` | Nothing to repair. |
| `mergeability_unknown` | GitHub is still calculating this pull request's mergeability. Other candidates in the pass are still checked. |
| `already_repaired`, `already_started`, `budget_exhausted` | The ledger refused the repair. See the note below. |
| `live_run`, `claimed_execution` | Another run or machine owns the delivery. |
| `not_resumable` | Checkpoint resume refused the run, for example one that stopped before its completion step. |
| `base_red` | The head failed only as its base did, and the base is not proven repaired yet; the detail names the commit that decided. No repair is spent. |
| `shared_repair` | Another pull request's live run is repairing the same failure; the detail names it. The head is handed back once that run lands the repair or ends. No repair is spent. |
| `already_refreshed`, `base_contained` | This head already used its refresh for this base tip, or the forge reported the tip was already present. In the latter case the next pass checks the repair ledger. |
| `refresh_conflicted`, `refresh_refused`, `refresh_failed` | The base refresh did not move the head. Only a newer base tip earns the same head another refresh. |
| `held_successor` | The task's newest delivery held before it published, and the blocker is not a failure that a now-green base caused. |
| `successor_bound` | The base is green, but the conflict needs a repair and the held newer delivery holds the task's claim. |
| `base_chase_exhausted` | The held leaf's base advanced past its chase budget. The pass does not hand it back, even with an `auto_fix_stopped:` diagnostic. Orphan adoption or `orbit job resume <run_id>` continues it ([details](#hand-back-a-hold-that-a-fresh-read-clears)). |
| `store_unreadable`, `forge_unreadable`, `resume_unplannable`, `resume_failed`, `task_moved` | A later pass tries again. |

**`failure_handoff`:** When the published candidate is sound, requeue the task. The reason is recorded with the operator decision.

```sh
orbit task requeue <task-id> --reason '<why this candidate can continue>'
```

**Ledger refusals:** Every refusal of a pull request that may need a repair ends with its repair attempts spent and remaining. It says the budget is spent, or it states that repair attempts are unavailable when the task ledger cannot be read. An entry with a missing or malformed note also makes the ledger unreadable. The refusal then names that entry's event and time, and every later pass refuses again until the entry can be read. A repair that published no new head leaves its head repairable while attempts remain.

### Holds and other reasons

- `publication_identity_changed`: the pull request no longer matches the head that the held run published in its newest completion round. That includes a re-review republication, or an Orbit-audited refresh of that head. Other replacement heads stay outside the held run's repair authority.
- `completion_held`: a `completion.hold` rule keeps the held task in review for a person.
- A delivery hold code, such as `delivery_check_evidence_inconclusive`, means one of two things:
  - a held leaf is waiting out its backoff, or it has been handed back 3 times on this head for this hold. The detail says which;
  - the same code is also the reason while a `delivery_check_runs_absent` head still reports no required check run, and the forge has not positively confirmed zero required checks on the base branch. This includes policy that requires checks, and policy that is missing or unreadable. The detail says the hand-back ceiling is not spent.
- Once the ceiling is spent, resolve the hold with the check-hold table in the `orbit-orchestrate` skill, `references/run-debugging-delivery-holds-checks.md`.

### Resume a held auto_fix_stopped task

The stopped leaf is `held`, not failed. So `orbit task update <id> --status backlog` refuses it (`is held, not a conclusively stopped failed delivery`). `orbit task requeue` without `--discard-candidate` takes only a blocked task. When every delivery run of the task is held, the refusal names the keeping route on the newest held run. That route is a completion retry before the run it retried, and it is the `resume_delivery` command below.

> **Warning:** `orbit run cancel` does not stop a held run. It emits both `pipeline.run.cancel.requested` and `pipeline.run.cancel.completed` audit records with the same `request_id`. The completion record reports `outcome: already_terminal` and `observed_state: held`. The command returns the successful `already_terminal` result and exits 0, and the run remains held. It cancels pending, running and retrying runs.

As the operator, resume it without a resident cycle (one run of the workspace's resident agent):

```
orbit tool run orbit.task.recover --input \
  '{"action":"resume_delivery","id":"<task>","run_id":"<held run>","diagnosis":"<cause and remaining work>"}'
```

The resume starts a repair leaf on the kept candidate for a task in `review` or `blocked`. A repair leaf is the delivery run that repairs the pull request. It records you and your diagnosis in the repair reservation. It counts against the three-attempt repair budget. Like any source repair (a repair of an already published pull request), it needs the run to be conclusively stopped. A caller without the operator override is refused, and the refusal names this command.

### Hand back held leaves once checks go green

A held leaf with typed code `delivery_head_changed` or `delivery_repair_dispatched`, and with an `auto_fix_stopped:` diagnostic in its message, is handed back once the published or Orbit-refreshed head is clean. A refreshed head is one that Orbit updated by merging the base. Clean means all of these hold:

- there is no conflict, and no required check is pending, unreported or failed;
- classic and ruleset policy are readable, and every configured check is reported on that head;
- there is at least one passed required check, or the forge confirms that the base branch has zero required checks. Neither classic branch protection nor rulesets require status checks in that case. Missing or unreadable policy stays skipped under `auto_fix_stopped`.

Readiness reports `checks_green_after_hold`. Completion checks the current review, required checks and branch protection. It accepts a refreshed head only when its exact first-parent history from the publication matches Orbit's successful refresh audits and consists of clean base merges. The green-check hand-back skips the held-leaf backoff (the wait before a held leaf is handed back, covered below). It still counts toward the hand-back ceiling.

### Hand back held leaves after a failed recovery

A held leaf with typed code `delivery_repair_dispatched` is observed by an `--auto-fix` drain pass (and **Fix PR**) without waiting for the held-leaf backoff. This applies when its `step_failure_recovery` failed or admitted no retry before publishing. The leaf carries `pr_auto_fix_check_repair:` and neither `auto_fix_stopped:` nor a post-recovery `pr_complete` wrapper.

While a blocker remains, the pass retries through the per-PR ledger for the remaining attempts. It skips under `budget_exhausted`, `operator_hold`, `opted_out` or `completion_held`. Readiness shows the spent and remaining attempt count for those.

Once every required check the base branch configures reports green on the published or Orbit-refreshed head, with readable classic and ruleset policy, the pass hands it back to completion as `checks_green_after_hold`. An unreadable policy, or a required check still unreported, keeps it waiting.

### Hand back a hold that a fresh read clears

A task in `review` whose newest leaf ended `held` with its pull request open is handed back when a fresh forge read can clear the hold. These holds qualify:

- `delivery_check_evidence_inconclusive`
- `delivery_runner_or_network`
- `delivery_completion_budget_expired`
- `delivery_evidence_stale`
- `delivery_requirements_unsatisfied`
- `delivery_base_checks_pending`
- `delivery_forge_observation_unavailable`
- `delivery_check_runs_absent`, under the condition below

`delivery_check_runs_absent` clears only once the published or Orbit-refreshed head reports a pending or passed required check. The other way it clears is when the forge positively confirms that the base branch configures no required status checks. Until one of these holds, the pass lists `delivery_check_runs_absent` under that code and spends no hand-back. Missing or unreadable policy is never treated as zero required checks.

Completion reruns with a fresh budget, and it repairs only what its own watcher then finds. A conflict or failed required check on the pull request goes through the ledger above. Otherwise the hand-back spends no repair budget. The record, the started entry and the resumed run's `out_of_run_auto_fix` input carry `hold_code` with a null `blocker`.

A drain pass hands a held leaf back no earlier than 5 minutes after it held. That wait (the backoff) doubles for each earlier hand-back of that pull request for that code. A pull request gets at most 3 hand-backs for each head and code.

Other holds keep their own next step, and the pass does not list them. Examples are `delivery_head_changed` or `delivery_repair_dispatched` without an `auto_fix_stopped:` or unrepaired `pr_auto_fix_check_repair:` diagnostic, `delivery_pr_draft` and `delivery_landing_repair_requeue`.

`base_chase_exhausted` is the exception the pass does report. Its held leaf is skipped with reason `base_chase_exhausted`, even when its message carries an `auto_fix_stopped:` diagnostic, and the pass never hands it back to completion. The leaf continues in one of two ways, neither of them a hand-back:

- orphan adoption: the drain's `adopt_orphans` step resumes it with a fresh chase budget, under the [adoption rules](#how-the-drain-adopts-a-leaf);
- explicit resume: `orbit job resume <run_id>`, for a leaf that adoption has not taken, such as one that ended more than 24 hours ago.

### Hand back a leaf that succeeded without --complete

A task in `review` whose newest leaf succeeded without `--complete` is handed back in the same way. So a pull request that goes red or conflicting after its run ended is repaired without an operator.

The drain adopts it only while the pull request still carries the head that leaf published, or an Orbit-audited clean refresh of that head. A head that moved on is listed as `publication_identity_changed` and left alone.

### Passes that start no repair

- A write-free pass (one that makes no writes) reports `hold_reason: "write_free"` and does not scan or persist candidates.
- A stopped drain or a host shutdown hold also starts no scan.
- A drain without `--auto-fix` never repairs out of run. It reports `hold_reason: "auto_fix_not_granted"` under `auto_fix`.

To repair one task's pull request without starting a drain, use **Fix PR** in the dashboard ([below](#fix-pr-from-the-dashboard)). Otherwise repair the pull request yourself, or requeue the task.

### Fix PR from the dashboard

The task details panel shows **Fix PR** beside approve, reject and archive on a `review` task that records a pull request. It starts the hand-back described above for that one task. It uses the same checks, ledger, budget, footprint locks and `pr_auto_fix_out_of_run` record, with no drain. The record and the resumed run's `out_of_run_auto_fix` input name no `drain_run_id`.

When the panel opens, it reads the pull request's state from GitHub (`GET /api/tasks/<task>/auto-fix`), which skips the drain's five-minute recheck. That reading is cached for 60 seconds. A dashboard refresh after the cache interval reads it again, so a pull request whose checks or mergeability changed is re-evaluated without reopening the task.

The button is enabled only when the pull request conflicts with its base or a required check failed on its head. It is also enabled when the task's newest leaf is held on a hold the drain would hand back. Fix PR skips the drain's backoff but not its ceiling. Otherwise the button is disabled, and its title names the reason: no blocker, mergeability still being calculated, budget spent, a repair already running, and so on.

The action needs an operator session, governed as `auto_drain.auto_fix`. It grants repair only. The resumed leaf keeps its own `completion`, so a pull request whose leaf lacked `--complete` stays in `review` after the repair. A leaf started with `--complete` is resumed only when the session also holds `auto_drain.complete`. Without it, the reason is `authority`.

A refused start (`POST /api/tasks/<task>/auto-fix`) answers `409` with `code: "task_auto_fix_<reason>"`, `reason` and `error`, and starts nothing. The reasons are those in [Read why a pull request was skipped](#read-why-a-pull-request-was-skipped), except `no_capacity` and `checked_recently`, which a single-task start never reports. A single-task start adds these:

| Reason | Meaning |
|---|---|
| `no_delivery_leaf` | The task has no `task_pr_pipeline` run of its own. |
| `leaf_not_stopped` | The newest delivery merged (it was started with `--complete`), or it was cancelled. See the note below. |
| `live_run` | The newest delivery, or an earlier repair, is still running. |
| `task_status` or `no_pull_request` | The task is not delivered, or it records no pull request. |
| `write_free` | The dashboard is read-only. |
| `replica_checkout` | This checkout is a replica, so repair on its owner. |
| `claimed_execution` | The task is bound to another machine's run (a follower). |
| `resource_throttled` | Host resource pressure holds new runs. |

**`leaf_not_stopped` note:** Both a drain pass and Fix PR hand back a delivery that succeeded without `--complete`, and so left its pull request in review (a dashboard ship or `orbit run ship`). The difference is the head check: a drain pass adopts it only while the pull request still carries the leaf's published head or an Orbit-audited clean base refresh of it (else `publication_identity_changed`), whereas Fix PR takes the head as it is. It resumes at the completion step under the delivery's own `completion`.

A session without the operator capability gets `403` `authorization_denied`, naming `auto_drain.auto_fix`. An unknown task gets `404`.

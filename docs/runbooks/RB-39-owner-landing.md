---
id: RB-39-owner-landing
type: runbook
summary: Let the owner land follower deliveries, and settle handed-off or stopped deliveries whose pull requests were updated or merged outside Orbit.
reader: "an operator who wants the owner to land followers' pull requests, or whose handed-off pull request changed outside Orbit"
question: "how does the owner land follower deliveries, and what happens when someone updates or merges one by hand?"
tags: [operations, distributed-drain, multi-host, delivery]
paths: ["crates/orbit-core/src/unit/distributed/**"]
related_features: [distributed-drain]
related_artifacts: [ORB-13663]
last_validated: 2026-11-29
created_date: 2026-12-10
---

# Let the Owner Land Follower Deliveries

Inspect owner landing before turning it on, recovering a stopped landing or drain settlement, or reconciling a pull request changed outside Orbit. The owner lands follower pull requests once `workflow.distributed_completion` is `"done"`, and settles external updates or merges through readback, `orbit task settle-merged`, or `orbit task reconcile-review`.

```bash
orbit config get workflow.distributed_completion
```

**On this page**

- [Enable owner landing on the owner](#enable-owner-landing-on-the-owner)
- [How owner landing handles retries, locks, and drafts](#how-owner-landing-handles-retries-locks-and-drafts)
- [How failed hosted checks are classified](#how-failed-hosted-checks-are-classified)
- [How automatic repair and candidate requeue work](#how-automatic-repair-and-candidate-requeue-work)
- [Rerun budgets, log cache, rate limits, and refusal diagnostics](#rerun-budgets-log-cache-rate-limits-and-refusal-diagnostics)
- [Recover a stopped landing or reconcile a changed merged PR](#recover-a-stopped-landing-or-reconcile-a-changed-merged-pr)
- [Stop or cancel a follower drain](#stop-or-cancel-a-follower-drain)
- [Operator updates and external merges of handed-off PRs](#operator-updates-and-external-merges-of-handed-off-prs)
- [External merges of stopped native deliveries](#external-merges-of-stopped-native-deliveries)

<a id="let-the-owner-land-follower-deliveries"></a>

## Enable owner landing on the owner

Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) first. A *follower* pulls tasks through a [follower's pull drain](./RB-37-follower-drain.md#8-start-the-followers-pull-drain) and returns a *handoff* with its *candidate* commits to the *owner*. [Claim inspection and manual recovery](./RB-38-claim-recovery.md) covers claims that stop before handoff.

To land follower deliveries the way `orbit run auto --complete` lands the owner's own tasks, set this on the **owner** checkout, then restart its long-lived processes:

```toml
[workflow]
distributed_completion = "done"
```

Followers pick up the setting on their next probe. A request built from the old contract is refused with `ship_contract_mismatch` and retried with the new one.

From then on, each accepted handoff is authorized in the same transaction that moves the task to `review`. `task_landing_pipeline` starts at once, and the task reaches `done` once the landing job verifies the merge.

- Claims admitted before the change keep their `review` contract and still need **Approve for landing**.
- Setting the key back to `review` (or removing it) stops unlanded handoffs authorized by owner policy once the owner runtime reads the new setting (restart long-lived owner processes as above).
- The landing job refuses those handoffs with `owner completion policy withdrawn`. It does not stop a handoff an operator already approved, which keeps its separate operator authorization. Restore the key, or revoke the handoff and recover the claim.

## How owner landing handles retries, locks, and drafts

### Pending check-run polling

Once an initial poll verifies the pull request identity and finds required check runs still queued or in progress on the pinned head, `handoff_land`, `pr_complete`, and the review-left check watch re-poll with two small reads instead of repeating full pull-request status or `actions/runs` and `/jobs` listings on every interval. The first reads the pull request's state, head and branches. If it is still open on the same head, the second reads its check runs: `GET repos/{owner}/{repo}/commits/{sha}/check-runs?filter=latest&per_page=100`, paginating only when `total_count` exceeds the returned page. If it merged, closed or moved to another head, Orbit skips the check runs, so a check that never finishes on the old head cannot hide the change. `handoff_land` and `pr_complete` also skip them when the pull request changed branches.

While those required checks stay pending and the head, the check set, and each check's status are unchanged since the previous poll, `handoff_land`, `pr_complete` and the review-left check watch lengthen the wait: the configured interval (30 seconds unless you set another), then twice that, then twice again, up to 120 seconds. A configured interval already longer than 120 seconds stays at that interval. The wait still stays inside the 5-second to 10-minute poll bounds. The next wait returns to the configured interval when a check starts or concludes, or when a full read reports a different head, base tip, or review decision. A cheap check-runs read does not include the base tip or the review decision, and leaving them out does not reset the wait. No wait runs past the time left in the landing budget or the deadline. Those limits are unchanged. Once `pr_complete` has requested a merge, it polls at the configured interval. Its wait on a red base lengthens the same way: see [Read caches that save quota](../config/28-crew-recovery-details.md#read-caches-that-save-quota).

- Every check run in the answer must carry the exact expected `head_sha`; a stale or mismatched answer is never accepted.
- These reads never authorize a merge or clear a wait gate on their own. Once all required checks conclude, any required check concludes unsuccessfully (or, when the polled names are a snapshot of the checks pending at the start, any check run in the answer fails, even one outside the snapshot), or a stale head is observed, Orbit ends the cheap poll and reads the full pull-request status on the current GitHub-reported head SHA in the same iteration. Required-checks and `actions/runs` + `/jobs` classification reads are conditional on that fresh status: they are collected only when the resulting merge or failure-classification path needs that policy or job evidence. A refreshed rollup that still reports only pending checks refines to pending before any required-check read and recovers without job reads, so the poll waits again.
- `BaseChecksPending` wakes in the owner waiting-gate sweep use the same single check-runs read on the exact fetched base tip while base checks are still queued or in progress, falling back to the full push-jobs read only once required base checks conclude or fail.

### Transport retries and quota holds

A provider transport failure—a TLS or request timeout, a reset connection, or an HTTP 5xx—is retried by the same landing job against the same handoff only before any external write runs. It makes at most three passes, 20s and then 60s apart, within its check-wait budget.

This forge-observation recovery covers every read of the landing verdict: pull request status, pending check runs, required-check evidence, the verdict's required-check policy, base-refresh status and emission reads, post-update current-gates checks, merge-method capabilities, and the owner's [last read of the base before a merge](#last-base-read-before-a-merge). Recovery still requires fresh check evidence for the accepted head. A credential, permission, or rate-limit refusal is not retried.

Once an answered check rerun or branch update has run in that pass (with no merge intent open), a transport failure on any of those verdict reads does not retry another pass in the same run: it stops with `waiting_gate: forge_observation_unavailable` and holds as `delivery_forge_observation_unavailable` at once, sending no merge and repeating no write. The next attempt reads the pinned head and every gate again and does not repeat a still-running rerun or branch update because its durable reservation stays recorded. A check rerun or branch update whose own request failed with an unknown outcome, and an open merge intent, keep the existing stop and intent-reconciliation path instead of holding behind the waiting gate; the one exception is a lost [last read of the base](#last-base-read-before-a-merge), which holds after such a request too.

For pull requests, a landing job that still cannot observe the forge (GitHub) records its attempt `stopped` with typed `waiting_gate: forge_observation_unavailable` evidence. It holds the run (`delivery_forge_observation_unavailable`) with the candidate in `review` instead of failing.

If the reviewed merge PUT fails with the exact TLS handshake timeout before a connection is established, the request was not sent. Landing resolves its published intent as unmerged and holds with the same waiting gate; a later attempt rechecks the candidate before sending a merge. Other merge timeouts and uncertain responses retain their existing failure and intent reconciliation behavior.

The owner waiting-gate sweep re-observes the forge and opens the next attempt automatically within its retry budget, unless an expired bounding persisted base-update reservation (or unreadable reservation history) parks automatic retries for that pull request. While parked, only a readable merge past the reserved head can still open a readback attempt; otherwise inspect the pull request and reservation before explicit recovery with `orbit task recover-claim` (see [Older published heads missing a required check](#older-published-heads-missing-a-required-check)). When no expired reservation parks it, you can also retry at once with **Try landing again** or `orbit task retry-handoff`.

Exhausted GitHub quota holds the same way, without in-run retries:

- This covers a rate-limited read (`core` or `graphql`), or a merge the host's quota guard refused before sending.
- A refused merge never reached GitHub, so its intent resolves as unmerged before the hold.
- The waiting-gate sweep keeps the gate closed while the host's quota record shows `core` or `graphql` exhausted.
- The next attempt rechecks the accepted head and every gate before its one merge.

### Store lock during a hold stop

If the owner's task store stays locked past its deadline while the hold's stop is written, no stopped attempt or typed waiting gate exists. The run still holds with the candidate in `review` and nothing merged, and its diagnostic says no stop or waiting gate was recorded and does not promise the sweep's re-observation.

The attempt stays `dispatched` behind a terminal job. The owner's landing outbox reopens it as the next attempt without the waiting-gate probe or retry backoff; use **Try landing again** or `orbit task retry-handoff` to retry sooner.

### Other landing failures and merge intents

Other failures record the attempt `stopped` with the error. The dashboard and `orbit.drain.claims` then show the stop instead of an attempt left `dispatched` behind a finished job.

Immediately before it records the merge intent, the owner rereads the pull request's base branch, its tip and that base's required-check policy. If any of them changed since the verdict, it stops with `delivery_evidence_stale` and sends no merge; **Try landing again** judges the moved base afresh. (By contrast, `pr_complete`'s poll loop treats a same-base, same-policy tip advance as a reason to wait one poll and reread the pull request and required checks against the new tip without merging—making at most three pre-merge base confirmations (two rereads) within its completion deadline—before holding as `delivery_evidence_stale`; a retargeted base, changed policy, unreported tip or a reread refused by a permission or not-found answer still refuses at once, and a reread lost to transport or quota is reported as an unavailable observation instead, while one stopped by the completion deadline holds as `delivery_completion_budget_expired`.) The owner sweep's merge of an authorised delivery, `orbit.workflow.land` and an **Approve and land** answer reread the same way, before they record any merge intent, and a change stops that merge with `delivery_evidence_stale`. Those three paths also refuse to merge while any required check from the base's rulesets and classic branch protection together is unreported, inconclusive (skipped or neutral) or unreadable, even when `enforce_admins` is false; unpinned, ungated `pr_complete` likewise waits for checks and uses the synchronous guarded merge path rather than arming auto-merge. On the owner sweep and `orbit.workflow.land`, the pull request stays in review for the next pass, and an operator merge refused this way can be retried at once. A refused **Approve and land** answer is different: nothing is applied, the pull request stays unmerged, the decision request stays open and the task stays `blocked`, so no later pass carries the answer forward. Retry it only by answering the still-open decision again once the required checks pass and the base evidence is fresh. GitHub's merge is conditioned only on the head, so a change in the seconds between that reread and the merge request is not detected.

<a id="last-base-read-before-a-merge"></a>

In owner landing, a read that fails is not a change. If the reread of the base and its tip, of the base's rulesets or of its classic protection fails on a transport error or exhausted GitHub quota, no merge intent is recorded and no merge is sent. The landing follows [Transport retries and quota holds](#transport-retries-and-quota-holds): it stops with `waiting_gate: forge_observation_unavailable`, the run holds as `delivery_forge_observation_unavailable`, and the owner sweep opens the next attempt. The stop reason says which read failed: `base could not be read again` or `base policy could not be read again`. If the run already sent a check rerun or branch update, answered or with an unknown outcome, it holds at once without the in-run passes. A permission or not-found refusal of a policy read is permanent: it stops with `delivery_evidence_stale` and is not retried. If the landing deadline expires before or during a reread, no merge intent is recorded and no merge is sent either; it stops with `delivery_completion_budget_expired` instead, since an expired budget says nothing about the base. GitHub's 404 for classic protection is an answer, not a failure: it means the branch has none.

A failure after the merge request was sent is never resent under the same merge intent. By default the attempt keeps its unresolved merge intent, and the next attempt (**Try landing again**) reconciles that intent against the pull request before anything else. Three post-send cases instead read the pull request and resolve the intent in this attempt, before stopping, holding, or asking again:

- **Landing deadline.** On the ordinary deadline path, when the deadline passes with the intent still open, for example because the merge request itself ran past it, the owner reads the pull request once more before stopping. A merged pinned head completes the landing. An unmerged one resolves the intent as unmerged, then stops with the timeout; the store refuses that stop while the intent is still open. That final read belongs to the ordinary path only. The in-progress observation deadline below is different, and does not take another read after a wait.
- **Merge already in progress.** When the provider answers that a merge is already in flight, the owner never sends another merge request. It reads the pull request up to three times, with a normal wait between observations; a read showing the pinned head merged completes the landing. The in-progress branch always takes its first reconciliation read after the in-progress answer, even when the merge request itself ran past the deadline. Later observations follow a wait only while budget remains: if the remaining budget is spent during that wait, the owner resolves the intent as unmerged using the preceding unmerged observation and stops with the timeout, without another pull-request read. The timeout therefore need not reflect an observation taken after the last wait. If it still reads unmerged after the third observation and the deadline has not passed, the owner resolves the intent as unmerged, records the landing attempt as stopped, and holds the run with `MergeInProgress`. The stopped attempt and the held run are separate records: task history shows the stop (`landing_stopped`), while the run itself is held rather than failed, so no still-dispatched attempt remains to look for.
- **Base modified.** When the provider refuses the merge because the base branch moved, nothing merged, so the owner reconciles the intent against the pull request: a merged pinned head completes the landing, and an unmerged one resolves the intent as unmerged. Below the ceiling of three refused attempts, it waits one poll, re-reads the pull request, and retries the merge under a fresh intent; on the third refusal it stops with the intent already resolved.

### Draft pull requests

A section-gap draft—one whose live body matches the body a recorded section gap created it with, or, for an older pull request, carries Orbit's missing-required-section note—returns for the automatic repair below.

Its `landing_stopped` reason names the missing headings and asks the repair to fill them or attach their evidence, then resume `pr_open`, which refreshes the body and marks the pull request ready. If the automatic repair is already spent, the preserved candidate returns to `backlog` under the same bounded requeue policy.

A draft without section-gap evidence still stops in `review`. Its reason asks the operator to mark the pull request ready on the forge and retry landing.

### Pull requests that need to wait

**Owner-sweep eligibility.** After a delivery run ends, the owner pass
considers `review` tasks whose newest single-task delivery run carried
`completion: done` and ended successfully, or ended held on a delivery hold a
fresh forge read can clear or on `delivery_task_held` once the task is clear. The task must have no live run or claim, no open
decision request on the delivery task, and no `completion.hold` rule.

**Pull request evidence.** The pull request must be the only open delivery PR,
have all required checks passed on its current head, and be covered by the
required pre-landing review. A held run also needs at least one required check
with a passing result on that head. An empty required-check report is not
evidence, so the owner pass waits and reads again. A failed run or a held run
with any other stop is ineligible.

**Task holds.** Give the hold a reason and list its release conditions in
`until`. The owner skips auto-landing while the record stands; a bare
`no-drain` tag controls admission only. Release with
`orbit task update <task-id> --release-hold` when the conditions are met;
the owner then rechecks eligibility and completion rules.

Orbit checks every delivered task again immediately before sending a merge,
including an operator's manual landing, and stops on a hold or an
unreadable task. The owner pass, the land action, an **Approve and land**
answer and `git_merge` also read the delivery's run to find its tasks. They
stop when that run cannot be read, is not recorded on this host, belongs to
another host or names no task;
[check the holds, then merge and settle by hand](../config/30-validation-holds.md#delivery_task_held).
Landing an accepted handoff reads only the task its claim names, never the run,
so do not merge a follower's handoff by hand because its run is on another
host. A hold set after that read comes too late. Orbit cannot cancel a merge
the forge has already accepted or prevent a merge made directly on the forge,
including GitHub auto-merge.

**Open decision requests.** If an unresolved decision must keep a green pull
request from merging, leave its request open on the delivery task; owner
landing skips tasks with an open request there. The separate
`landing-stop-decision` holder described in [RB-33](./RB-33-settle-merged-delivery-prs.md#answer-a-landing-stop-decision-request)
does not block the delivery task, so the owner pass can merge its pull request
once it turns green.

## How failed hosted checks are classified

When a pull request's hosted check fails, landing classifies each failed job from its failed-step log (the CI sweep's log read and error signature) before stopping anything:

| Class | When it applies | What landing does |
|---|---|---|
| **inherited** | Same signature fails on the base, or passes on a newer landing-branch tip | Stops without updating an approved held handoff; otherwise updates the PR branch (no agent runs) or waits for the base |
| **transient** | Log shows the network or runner giving out | Reruns failed jobs up to 3 times per PR head, with backoff |
| **base-suspect** | Log cites repo files all outside the candidate's changed paths, with no matching base failure | Runs one unchanged-head rerun if a base push passed, or holds to recheck |
| **candidate** | Any other failure, or an aggregate check citing only candidate-changed files | Returns the task to `backlog` with its candidate for repair |

### Inherited failures

Landing treats a failure as **inherited** when the same signature fails on the candidate's base commit. It also does so when the landing branch moved past that base and the same job passes on its tip. Landing updates the pull request's branch from the landing branch and waits for checks on the new head. No agent runs.

For an approved held handoff, recovery stops before reserving or sending a branch update because updating would create an unapproved version. Store base-update admission also refuses to reserve an update for an approved held pull request.

A failure that survives the update while the base stays red records `landing_waiting_for_base` in task history with the reason, head, and landing deadline, and landing keeps polling. When the same jobs pass on a newer base commit, it updates again and rechecks, up to three cumulative updates per handoff across polls, restarts, and retries.

Each update records `pr_base_update_reserved` before the provider call. Suppose the same check still fails on a head that already contains a green base tip for that job. The failure is then the candidate's: landing stops for the one automatic repair, and stop evidence carries the failed job, signature, and log excerpt.

A repair that is already spent returns the task to `backlog` instead. A base that stays red waits until the landing deadline, then stops in `review` without a repair, saying the base never recovered.

`orbit run auto --auto-fix` uses this same classification for an unmoved red base: it spends no repair attempt, waits out its completion deadline, and stops with a base-red reason. When the base branch has moved, local auto-fix completion compares the failed required checks with the current base tip first (walking back along first-parent history when a commit skipped, cancelled, omitted, or is still running the job):

- **Matching inherited failure.** If the base still fails a required check with the same diagnostic signature (and not behind a running job), completion preserves the `base_red` hold on the moved tip, spends no repair attempt, and waits out its completion deadline.
- **Decisive green result.** If every non-candidate-owned required failure succeeds on the moved tip (or on a qualifying earlier first-parent commit that proves the fix, with no known-red sibling), completion ends any recorded `base_red` hold. When the head is behind, it takes the base-refresh path (or proceeds to check repair when the head already contains that base or the failure is candidate-owned).
- **No decisive result.** When the current-tip comparison yields no verdict and the failure already matched the head's fork point (with the moved tip not yet contained in the head), completion retains the `base_red` hold if the tip's jobs cannot be read, if any matching job has not concluded, or if none of the matching jobs ran to `success` or `failure`—including a listing with no matching job, or only skipped, cancelled, neutral, timed-out, or other non-decisive conclusions. That hold clears only when every failed check's matching jobs on the moved tip have concluded and at least one ran to `success` or `failure` (for example, a failure with a different signature takes the ordinary repair path). Once a head has a recorded `base_red` hold, a later poll that cannot read base evidence keeps waiting instead of admitting a repair. While the head still fails with the recorded diagnostic, that hold also outlasts a rerun of the red job, a newer tip without a result and a base that fails another way. It ends when the base passes the check on its tip, or on a commit that contains every base commit recorded red.

See [A wait while the base may be fixed](../config/28-crew-recovery-details.md#a-wait-while-the-base-may-be-fixed) for walk limits and history-matching edge cases.

The owner merges that head only when it is a clean merge of the accepted candidate with a commit already on the landing branch. Suppose the owner checkout has `origin`. Adopting a newly observed updated head then requires a successful fresh fetch of the landing branch, even if the initial fetch failed and the head and base are cached. A failed fetch stops adoption without spending rerun, update, or repair budgets.

### Transient failures

When the log shows the network or runner giving out, landing reruns the failed jobs up to 3 times per PR head, with exponential backoff from 60 seconds. Reservations survive restarts. Exhaustion records a transient-class hold with its attempt count; candidate failures never use this path.

### Base-suspect failures

A failure is **base-suspect** when its log cites repository files (`path:line` locations naming files at the head) that all lie outside the candidate's changed paths, and no same-signature failure on the base explains it. An earlier passing base run alone cannot attribute the failure to the candidate, because an advisory database or toolchain can change without a base commit change.

A successful same-check push run on the accepted base or a descendant through the landing tip—including a run predating the candidate failure—authorizes one `gh run rerun <id> --failed` for the original `pull_request` run on its unchanged head.

GitHub retains the original event's `GITHUB_SHA` and `GITHUB_REF` on a rerun ([GitHub documentation](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs)). Orbit CI's candidate-build jobs check out `github.event.pull_request.head.sha` (not a merge with the current base). The change-scope job checks out the merge ref only to classify paths via the GitHub API and builds no candidate code. This retry is therefore not a fresh current-base merge check.

- A pass on the rerun clears the failure.
- If it fails with the same signature while the base has that successful same-check result, landing classifies it as **candidate** and returns the task to `backlog` for repair with no further base run needed.
- A same-signature base failure stays **inherited**.
- The lookup examines up to 100 recent base-branch push runs, retaining the latest run per workflow and commit; evidence outside that window does not authorize the claimed landing's repair.

This attribution policy belongs to `handoff_land` and independent completion recovery. `orbit run auto --auto-fix` instead admits a source repair on the first completion poll unless the failure is held as a known-red base, requiring neither an unchanged-head repeat nor eligible-set authorization first. With `auto_fix=false`, completion recovery keeps the non-mutating hold until a verified manual repeat answers the first failure.

Surviving `ci_base_suspect` records are deduplicated by head, check, and signature, even when the base tip changes. Every merge path separately checks the latest required results on the head being merged: neither flaky nor base-suspect attribution clears a red check; only a passing rerun of the failed workflow run, or a pass on the repaired or new head, clears it before merge. A pass from a separate workflow run on the same head does not clear it. A skipped or neutral required result is not treated the same way on every path. On `handoff_land` and `pr_complete`, which consult the head's complete check history, it passes only when no run of that check failed on the head. The owner sweep's merge of an authorised delivery, `orbit.workflow.land` and an **Approve and land** answer instead refuse any inconclusive required result, even when that check never failed on the head — see [Other landing failures and merge intents](#other-landing-failures-and-merge-intents) — rather than merging there. The owner sweep and `orbit.workflow.land` leave the pull request in review for the next pass; a refused **Approve and land** answer instead leaves the task `blocked`, the decision open and the pull request unmerged, for the operator to answer again once the check passes.

When the unchanged-head rerun's evidence cannot be read or authenticated for `max_base_ci_cycles` consecutive polls, a same-check base pass sends a flaky failure to candidate repair (or requeue once spent).

For a candidate set with no cause evidence (no aggregate, no changed-file citation, and no transient, inherited, unknown, or inconclusive job), an eligible set on a head with no prior rerun first gets one classification rerun on the unchanged head. `ci_check_rerun_reserved` spends the shared once-per-head budget before sending, and a repeat candidate failure returns the task to `backlog`.

Other candidate failures keep their requeue route. Inherited failures keep their base update or wait route, except an approved held handoff, which stops before reserving or sending a branch update. Other classes stop in `review` naming the read failure rather than `waiting_for_base`.

Without decisive evidence, `handoff_land` holds the candidate in `review` as `delivery_base_checks_pending` after `max_base_ci_cycles` (default 3) observation cycles or the `max_wait_seconds` deadline (default 3600 seconds), whichever comes first. A cycle is one landing poll that rechecks the same failed job against the accepted base ancestry.

- When the cycle limit ends (not the deadline), landing reads the base once more.
- If the same check passed on a base-branch push run at a commit containing the candidate's base, with no same-check failure there or on the landing tip, the base is proven green.
- Landing reclassifies the failure as **candidate**, records `ci_base_suspect_reclassified` with the base run id, base SHA, and check, and returns the task to `backlog` for repair instead of holding.
- A missing pass, a red tip, or an unreadable base keeps the hold.
- A hold at the `max_wait_seconds` deadline never reclassifies, even when a same-check base pass exists.

Hold evidence names the check, signature, and missing rerun or base result for operator review. A log that cites no repository file, or cites a file the candidate changed, is classified as before.

### Candidate and aggregate failures

Any other failure is **candidate**. Landing returns the task to `backlog` with the candidate and the failed step's signature and log excerpt for its next repair run.

A failed required check that no failed job answers—such as a provider app's aggregate beside passing analysis jobs—is also classified, so a job failure beside it never hides it. Its evidence is its failure annotations, read as `--auto-fix` reads them (see [a failed check that no workflow produced](../config/28-crew-recovery-details.md#a-failed-check-that-no-workflow-produced)):

- It is **candidate** only when every annotated source file is one the candidate changed from its base.
- Annotations on other files, or annotations that cannot be read or validated, are **inconclusive**.
- A failed optional check that no job answers keeps its previous handling.
- When every entry of the combined evidence is `unknown`, landing retries the unreadable logs after 5, 10 and 20 seconds while its deadline permits, then holds in `review` as `delivery_forge_observation_unavailable` with a `job_logs_unavailable` waiting gate. [Unreadable logs and provider throttling](#unreadable-logs-and-provider-throttling) defines that set, the owner's re-observation, and the other paths.
- `delivery_check_evidence_inconclusive` applies to other unclassified evidence and to readable evidence that still cannot decide the failure. It also covers a transient set that already used its one rerun (`failed again after its one rerun`). These cases keep the candidate in `review`.

After a rerun or branch update, a stale failure for a job already acted on waits while replacement jobs register. That wait does not hide a separately failed required aggregate: it is classified on the next poll, even when every workflow job now passes.

### Unreadable logs and provider throttling

Classification reads one combined evidence set: each failed workflow job, plus each failed required check that no job answers, classified from its own annotations. Each entry has a class, and the decision follows the most decisive one. `unknown` (a log that could not be read) ranks below every readable class, so it never decides a set that has a readable entry.

- **Readable evidence decides.** An unreadable log beside any classified entry does not wait. The unreadable job is named in the evidence, and the readable entries set the class. A failed required aggregate whose annotations name only files the candidate changed is `candidate` even when the only failed workflow job has an unreadable log, so the candidate route applies. If the readable entries do not decide, the set holds on their class (for example `inconclusive`, which holds in `review` as `delivery_check_evidence_inconclusive`).
- **All unknown waits, then holds.** The 5, 10 and 20-second retry applies only when the combined set is non-empty and every entry is `unknown`: each failed job's log is unreadable, and no aggregate, cancelled or timed-out job, or dependency-handoff job adds classified evidence.
  - Each wait records a landing wait with `state: "job_logs_unavailable"`. If the logs are still unreadable after the third wait, or the next wait would pass the landing deadline, the landing holds in `review` as `delivery_forge_observation_unavailable` and records a `job_logs_unavailable` waiting gate.
  - For an [eligible owner retry](#automatic-waiting-gate-retries), the sweep re-reads the failed-job logs, bounded to 60 seconds per sweep, and resumes classification once they are readable, even if CI stays red.
  - The sweep checks the retry budget, backoff, live jobs and the persisted base-update reservation before probing the gate. An expired bounding reservation or unreadable reservation history parks the retry before the log probe.
  - With a readable expired reservation, a forge-confirmed merge past the reserved head can still qualify for a readback attempt to verify and settle it.
  - The log retry sends no CI rerun, branch update or repair.
- **An empty set is not this path.** A failed check that no workflow job or aggregate answers depends on whether this landing has already rerun or updated the branch. Before either, the empty set holds in `review` as `delivery_check_evidence_inconclusive` without a wait. After either, the empty set waits, polling, while the replacement jobs register; the rollup can still show an already-handled job's failure meanwhile, as the paragraph above describes. That wait is bounded by the landing deadline and records no landing wait. The 5, 10 and 20-second retry applies to neither: it covers only a non-empty set where every entry is `unknown`.
- **Provider throttling is a quota wait.** A read the provider rate-limits for the account (the head's job listing, a failed job's log, or a base comparison) is neither an unreadable log nor a class. Whatever the other entries are, the landing waits until the provider's not-before time (or a backoff when the provider names no reset), records a `read_deferred` landing wait, and reads again, at most three waits per landing pass. It does not use the 5, 10 and 20-second retry and does not record `job_logs_unavailable`. A not-before at or past the landing deadline, or a read still throttled after those waits, holds the landing as `delivery_forge_observation_unavailable` with the reset in the reason. Nothing is rerun, updated or repaired either way.

## How automatic repair and candidate requeue work

### Automatic repair reservation and owner fallback

For a repairable conflict or other repairable stop, the one automatic repair is a new claim on the same task, admitted to a pull. While the stopped claim is `repair_pending`, the task is `in-progress`.

The repair is reserved for the executor that delivered the candidate, because it already holds the candidate's objects. Its next `orbit run auto --pull` pass takes the repair before any backlog task; no other follower ever takes it.

If that executor stops pulling (its admissions stopped, its host is offline, or its window is over), the owner's own `orbit run auto` drain takes the repair 30 minutes after the landing stopped:

- Until then, each pass of the owner drain lists the task in its last pass's waiting tasks (`orbit run show <drain>`, the dashboard Drain card) with reason `repair_reserved`, naming the original executor and the time the owner takes over.
- After 30 minutes, the pass starts one repair-only pull drain against the owner itself, a one-pass `workspace_pull_pipeline` child marked `owner_repair_pull`, reporting `repair_owner_fallback` and naming that pull run. The owner admits its request under its local identity and offers only pending repairs, never backlog tasks (the owner wave admits the backlog).
- The repair takes one free slot, passes the drain's `--allow-crew`, OS, browser-kit, and capacity screens, and inherits the owner drain's total workspace leaf ceiling (unrelated active leaves count once). The owner reserves due repairs' free slots separately from its backlog wave, and each pull allocation atomically checks shared occupancy before admitting work.
- The superseded claim settles `revoked` in the same commit, and the repair leaf runs on the owner as a claimed leaf.
- An owner drain whose admissions are stopped, or that is held by a scheduled shutdown or has no free slot, starts no repair pull; its pass says what the repair waits for.
- A repair pull that ends without taking the repair (for example because its crew is not runnable here) has its own last pass explaining why, and the owner drain starts another one 10 minutes after that pull ended.
- To hand a repair back to its original executor before the owner takes it, restart that executor's pull drain.

### Candidate failure requeue

A **candidate** failure never leaves the task in `review`, even when an automatic repair has already been spent. The owner ends the claim, keeps its candidate with the stop's reason, and returns the task to `backlog` with history event `landing_repair_requeued`.

That landing run is held as `delivery_landing_repair_requeue`, so it is not a failed run and is not resumed. The task's next run resumes that candidate and repairs it with the failed check and its signature in its prompt rather than implementing afresh, opening its own pull request (which closes the old one).

A task returns to `backlog` at most twice this way. The next such stop blocks it (history event `landing_repair_exhausted`) with a comment carrying that stop and every counted earlier stop. The candidate is kept for the run after an operator unblocks the task, and that run starts with a fresh budget.

**Typed history evidence and backward compatibility.** Alongside the existing prose notes, authorized task history reads (`orbit task show <task> --fields history --json` / `orbit.task.show`) expose additive typed `decision` objects so consumers do not need to parse notes:

- `landing_repair_requeued` (`decision.kind = "landing_repair_requeued"`) and `landing_repair_exhausted` (`decision.kind = "landing_repair_exhausted"`): carry `handoff_id`, `claim_id`, `machine_id`, `failed_head_sha` (the observed checked head, falling back to the accepted candidate when unavailable), optional `preserved_head_sha` (the original candidate when different), `branch`, optional `producing_run_id`, optional `pull_request`, redacted and bounded `cause` (at most 4,096 characters, never raw logs or refusal diagnostic JSON), `attempt`, and `budget`.
- `claim_candidate_kept` (`decision.kind = "claim_candidate_kept"`): carries `claim_id`, `machine_id`, `head_sha`, `branch`, optional `source_run_id`, optional `handoff_id`, optional `pull_request`, optional `failed_step_id`, `published` (omitted when false), optional `durable_ref`, and optional redacted, bounded `landing_stop`.
- `candidate_resume` (`decision.kind = "candidate_resume"`): written on both owner-local runs and bound claimed leaves (verified against the owner's bound claim and run; transient or outcome-unknown owner history write failures after applying a candidate recover on retry via a worktree-private pending snapshot without re-applying over the dirty checkout, recording once while still refusing stale or mismatched claim authority) as well as admission-time `fresh` refusals. A claimed leaf given neither `candidate` nor `claim_repair` writes no event. Carries `outcome` (`fresh`, `resumed_carried`, `resumed_held`, `resumed_repaired`), optional `run_id` (absent on admission-time `fresh` refusals, which record no run), optional `machine_id`, optional `claim_id`, optional `repair_trigger`, optional `fresh_reason_code`, `source_head_sha`, optional `source_branch`, optional `source_run_id`, optional `source_claim_id`, optional `source_machine_id`, optional `source_handoff_id`, and `landing_repair` (omitted when false).

Unknown optional identifiers (`producing_run_id`, `source_run_id`, `run_id`, `claim_id`, `pull_request`) are omitted rather than invented. A queued repair alone, an unrelated next run, a discarded candidate (only `candidate_discarded`, `discarded`, or `spec_changed` fresh refusals mark a discard; the remaining reasons never do: `no_candidate` means no candidate was offered, `candidate_missing` means the offered commit is unavailable (when a `durable_ref` or branch was recorded, its fetch yielded nothing; when neither was recorded — for example an owner-local held head with no `worktree.head_ref` — there was no ref to fetch) or its squash merge was refused without conflict markers (for example after a base history replacement leaves unrelated histories) — read the `candidate_resume` event's note and `decision` for which refusal occurred and its recorded cause rather than assuming a fetch was attempted, `not_durable` means it lives only on another host, and `already_on_base` means the changes are already on base), or a missing producer never implies a completed producing-run-to-repair-run link; repeated attempts remain separated by `handoff_id`, `claim_id`, and `attempt`. Pre-change history entries omit `decision` and remain readable with their existing notes and without invented identifiers. Existing workspace access checks, secret redaction, and the two-requeue landing repair budget are unchanged.

## Rerun budgets, log cache, rate limits, and refusal diagnostics

### Shared durable rerun budget

Transient, flaky, and unattributed classification reruns share one durable rerun budget per head across owner completion and claimed landing. Inspect `ci_check_rerun_reserved` first: it stores the complete exact failed-job authorization before sending `gh run rerun <run> --failed`.

Its note is one line naming the checks, pull request, run, and attempt. The complete plan, provider authentication included, is the entry's `decision` (`kind: ci_rerun_reserved`) in `orbit task show --json` history (entries written before that carry the plan as a JSON note).

After the reservation, inspect the task history (`orbit task show <task> --fields history --json` / `orbit.task.show`) and match entries to the reserved plan by head, pull request, run, and run attempt. Three states are distinct:

- **No observed send outcome.** Neither a `ci_check_rerun` nor a `ci_check_rerun_send_failed` entry matches the reserved run and attempt. That absence is ambiguous — the request may have been sent before a restart recorded nothing — so it is not permission to resend: restart and concurrent observations only observe the same reservation, sending nothing and spending no repair charge or worker.
- **Recorded failed send.** A `ci_check_rerun_send_failed` entry means that request returned an error, and its outcome is treated as unknown. The error can be a refusal made before any request was sent.
  - Its JSON note carries `head`, `pr_number`, `run_id`, `run_attempt`, the send `attempt` number (1 or 2), `failed_at_ms`, and `error` (redacted and bounded to 512 bytes); inspect that error first.
  - Only the first failure is recoverable: once 60 seconds have passed since `failed_at_ms`, a later poll that still authentically reads the same workflow attempt as completed sends exactly one more request under the same reservation and budget — no second `ci_check_rerun_reserved` entry and no further budget spent.
  - Orbit records a `ci_check_rerun_second_send` entry before that second send, so the send is claimed first. A crash after the claim, or a failed history write, can leave no `attempt: 2` entry; the claim still exhausts the reservation.
  - Before the 60 seconds elapse it sends nothing, and if the authenticated read instead shows a higher attempt it also sends nothing and observes that new attempt.
- **Accepted reply.** A later `ci_check_rerun` entry means the request received a definite accepted reply; observations then wait for that new attempt without resending.

If the bounded retry also fails, a second `ci_check_rerun_send_failed` entry (`attempt: 2`) exhausts the reservation. Later polls send nothing further under that reservation.

Landing holds for the same 60-second observation window, measured from that failure or from the claim. If the workflow starts a new attempt during that window, Orbit observes it and settles without stopping or resending.

If the outcome stays unknown after 60 seconds, a later poll stops and reports the unknown outcome, naming the run, attempt, pull request, and head with the last recorded error. Inspect the workflow run on GitHub, start the failed jobs again if needed, then retry the landing.

- The complete failed set must contain only independently eligible roots and authenticated dependency-only waiters; a genuine candidate sibling keeps its repair route and vetoes the workflow-wide retry.
- Unreadable or truncated jobs, steps, or logs, pending or unknown outcomes, foreign events or identities, policy/source/lease changes, and ambiguous dependencies hold explicitly.
- No check name or error-message match proves a dependency, and dependency-only records hold only when no other job failed.
- In owner completion, look for `pr_auto_fix_ci_rerun_hold` on the task: the hold expires after 15 minutes on one head (`pr_auto_fix_ci_rerun_hold_expired`) and the failure goes to the ordinary repair path.

### Dependency-only waiters and `isolated-source-v1`

For a dependency-only waiter, the trusted workflow declares `ORBIT_DEPENDENCY_PRODUCER`, `ORBIT_DEPENDENCY_PRODUCER_SHA`, `ORBIT_DEPENDENCY_JOB_NAME`, `ORBIT_DEPENDENCY_STEP`, and `ORBIT_DEPENDENCY_EXECUTION: isolated-source-v1`.

The last binding promises that source acquisition precedes candidate commands, the workspace-owned invocation excludes ambient imports, shell hooks, tool search, and configuration, and the actual producer bytes are re-established after the last candidate operation. Earlier steps share the workspace and could overwrite the checkout, so the launch must verify runtime bytes since blob parity alone cannot detect tampering.

The adapter verifies the source promise against the record's `execution_contract` and immutable workflow bytes, not by interpreting a language or trusting a label alone. Inspect the actual invocation and its executable regressions when adopting it.

- This workspace uses an absolute isolated Python step shell, a cleared allowlisted environment, fixed system tool paths, fresh `gh` configuration, and a raw `/usr/bin/git` byte check against the isolated base checkout before launch.
- That check is anchored through hash-verified commit/tree objects from the immutable trusted base, excluding mutable refs, clean filters, and replacement-object indirection, and executes those verified bytes without reopening the helper path.
- It executes the producer in a complete separate event-base checkout; an overwritten helper fails closed without evidence.
- The v1 `orbit-dependency-evidence:` record binds the repository, workflow execution and producer revisions, run/attempt, waiter job/failed step, and failed dependency identities, which the adapter checks against provider identities, current required integration/policy, unchanged trusted workflow/producer blobs, and the current event merge.

Sparse or candidate-source producer checkouts, timeout/API/own failures, legacy/spoofed records, and unresolved/cyclic dependency graphs give no dependency-only authority. Step-only dependency evidence and multiple workflows requiring a first retry hold in this initial bounded contract; source-policy or merge-ref drift can require operator inspection and never relaxes a required check.

The contract assumes intact runner/OS binaries, system libraries, Actions runtime, and filesystem. It does not protect against same-user file tampering, process-loader injection such as `LD_PRELOAD`, privileged runner compromise, or forged logs from a compromised runner; those require a separate trusted execution boundary outside this recovery authority.

A passing retry answers only the checks that actually pass; reviewed-head, review, merge, and every current required-check gate remain in force. Only the reserved root's same-signature next attempt of the same PR/head, workflow, and run earns candidate attribution; an unrelated identity or signature cannot inherit it or receive another first retry. Older PR heads without the producer need separately authorized operator recovery; these records cannot authorize them retroactively.

### Job log cache and rate-limit waits

Reruns and repairs are spent once, and inherited handoff updates are bounded to three per handoff. A failure past that budget, or one landing cannot classify (its jobs or log are unreadable), stops landing with the task in `review` and the classification in the stop evidence (`orbit task show <task-id>`).

A completed job's failed-step log read is kept in `<data root>/state/ci_job_log_cache/`, keyed by repository, run, job, and run attempt, so later polls, landing passes, and PR watchers reuse it instead of downloading it again.

- A rerun is a new attempt with new jobs, so it is read fresh.
- Only a readable answer from a job GitHub reports completed is kept; a failed, throttled, or incomplete read is not.
- The cache holds at most 128 answers of at most 256 KiB each (32 MiB), drops the oldest beyond that, and ages entries out after 7 days; deleting the directory only costs the next reads.

When GitHub rate-limits a job or log read for the host's account (an HTTP 403 or 429 naming the account, or a secondary rate limit), landing classifies nothing around the gap. It records a `read_deferred` landing wait with the not-before (the later of `Retry-After` and `X-RateLimit-Reset`, or a 1–5 minute backoff when GitHub names neither), sleeps until then, and reads again, up to three waits per landing pass.

A not-before at or past the landing deadline, or a read still throttled after those waits, holds the landing as `delivery_forge_observation_unavailable` with the reset in the reason. `orbit job resume` continues it once the forge answers; nothing is rerun, updated, or repaired either way. The review-left PR watch records such a failure as `deferred` with the reset instead of `inconclusive`.

### Owner PR refusal diagnostics

Owner PR refusals retain a versioned JSON diagnostic in the landing-attempt evidence string (`kind: owner_landing_refusal`, `schema_version: 1`) alongside its safe human-readable `reason.value`.

The task status note, handoff revocation reason, repair leaf's stop text, and blocked repair comment carry that human `reason.value`, not the diagnostic object. Read the object from the stopped attempt, whose attempt number and owner run bind it to the accepted handoff; retrying the same handoff preserves that first attempt's evidence, and older plain-string evidence remains valid and is still shown as recorded.

The diagnostic records the accepted base/candidate, latest typed PR identity, review and rollup, owner-owed contexts, final observed classification, bounded `checks` categories (`required`, `review_owed` and `optional`, each check with its app ID where the forge names one), and whether the required-check read was collected, failed to read/parse, or disagreed about the head. Its allowlisted required-check projection includes the provider's `isRequired` observations, **not** a separately versioned branch-policy snapshot; missing, null, unreadable, unknown, and collected-empty observations must not be interpreted as passing checks. When branch protection or rulesets name required checks, optional check failures do not trigger check recovery, reruns, or candidate requeues while required and review-owed checks are still running or after they pass. Completed PR landing evidence includes the bounded `checks` categories only when the landing collected them for an observed head that matches the delivered merged head. An already-merged first observation settles before required checks are read, so its completed evidence may have no `checks` projection.

| Field or group | Retained bound | Truncation behavior |
|---|---|---|
| Status observation | Latest 1 retained | `status_observations` counts replaced observations |
| Diagnostic collections | At most 32 entries | Keeps original count and truncation flag |
| Observation strings | At most 512 characters | Redacted first; keeps original count and truncation flag |
| Human reason (`reason.value`) | At most 4,096 characters | Keeps beginning and final disposition |

Capture adds no provider requests, and arbitrary payloads, URL fields, and transcript archives are excluded. Workflow prerequisites and emission proof are explicitly `not_collected` by this diagnostic, even if separate recovery work obtained its own evidence. A later workflow or job timestamp cannot prove what the initial API returned or that a required check would appear. These observations grant no wait, repair, or merge authority and do not change existing deadlines.

### Older published heads missing a required check

An older published head can also lack a currently required context while every reported check succeeded. With captured landing authority (or the owner's `auto_fix` completion authority), recovery can update the branch once. To qualify, authenticated PR-run, integration, effective-rule revision, and complete workflow source evidence must prove that the old event cannot emit those exact contexts and the freshly fetched descendant base does emit them:

- The adapter supports literal PR synchronize triggers, literal branch lists, and unconditional jobs on supported literal hosted runners and its bounded single-axis literal matrix names.
- It recognizes the adapter's finite live-PR-state REST projection with its exact open-state dependent condition, or the fixed fail-soft read emitting `unknown` on failure with an exact open-or-unknown dependent condition (fallbacks inferring state from the event payload are unsupported).
- A job may also be narrowed by the exact `Change scope` job of `ci.yml`, and a job in that gate's full (non-docs) form may additionally need one to four distinct sibling jobs in the same form with no further needs.
- Path-filtered (`paths` or `paths-ignore`) PR workflows and label-gated jobs (no `needs` or `uses`, exact literal label condition with optional `workflow_dispatch` prefix) contribute no guaranteed contexts without refusing sibling job or workflow proofs.
- A prior PR run may conclude `skipped` only when its workflow produces no guaranteed PR contexts and at least one other completed prior PR workflow run on the head concluded `success`.
- Other needs/conditions, reusable jobs, and dynamic evidence refuse this recovery; a check name or an unrelated successful push is insufficient. Every currently required and owner-owed check must actually succeed on the new head before the normal conditional merge.

This uses the same cumulative base-update reservation as inherited failures. Absent-emission and auto-fix recovery get one update per repository/PR; only inherited handoff recovery may reserve further distinct heads and base tips, up to three updates per handoff, each recorded before mutation.

The owner rechecks current handoff authorization and pinned native/review evidence in the owner claim/task transaction and again before the provider update; revoked or unreadable authority cannot reserve an update. Polls, sibling executions, and restarts cannot reset or extend its original absolute deadline.

An ambiguous provider reply is observed against the remote head and exact clean merge tree and never authorizes a repeated write. Expiry stops further provider actions and waiting, though an exact existing merge can still settle through verified readback and normal native gates; pending checks retain their ordinary bounded wait, and missing emission never dispatches a source-repair agent.

Two deadline outcomes behave differently for automatic recovery on an unmerged pull request:

- **Fresh landing read expiry (`completion_budget_expired`).** When a fresh verdict or current-gates read spends the current landing attempt's budget (and no matching persisted base-update reservation has expired), landing holds as `delivery_forge_observation_unavailable` with `waiting_gate: forge_observation_unavailable` and `observation.completion_budget_expired = true`. The owner waiting-gate sweep re-observes the forge and can start the next attempt automatically within its retry budget. (The pre-merge final base reread is separate and holds as `delivery_completion_budget_expired` with no waiting gate, as described under [last base read before a merge](#last-base-read-before-a-merge).)
- **Expired persisted base-update reservation (`base_update_reservation_expired`).** When a matching persisted non-skipped base-update reservation (for example `absent_emission`) has passed its original absolute deadline, landing keeps that deadline, sends no merge, leaves the task in `review`, and holds as `delivery_completion_budget_expired` with **no** `waiting_gate`. Its stop evidence sets `observation.base_update_reservation_expired = true` and names the reservation's cause, execution, and original deadline. While that reservation remains expired, the owner waiting-gate sweep opens no attempt for an unmerged pull request, whatever `waiting_gate` an earlier stop recorded, so the attempt and automatic retry budget stay intact. It can open one after a merge only for a stop that recorded a waiting gate and a merged head past the reserved one, and that attempt still has to verify the merge. A merge of the unchanged reserved head is not settled automatically; inspect the pull request and reservation before explicit recovery (`orbit task recover-claim`). Inherited and `auto_fix_landed` / `base_inherited_refresh` reservations keep their own retry rules and are unaffected.

## Recover a stopped landing or reconcile a changed merged PR

> **Warning:** Do not merge follower pull requests on the provider by hand. That skips the owner's validation gate, and the owner still has to settle the claim.

### Automatic waiting-gate retries

The forge gates are `base_checks_pending`, `candidate_rerun_pending`,
`required_checks_pending`, `job_logs_unavailable` and
`forge_observation_unavailable`. The sixth gate, `task_held`
(`delivery_task_held`), waits for a fresh task read showing no hold.
Restore access if the read failed. For a claimed task, only the operator
can release a recorded hold from the owner shell with
`orbit task update <task-id> --release-hold` alone.

While base checks on the exact base tip are still pending, a `BaseChecksPending` wake uses the single [pending check-run read](#pending-check-run-polling) and falls back to the full exact-tip push-jobs verification once every required check concludes or fails.

A deadline while observing a reserved candidate rerun records the `candidate_rerun_pending` waiting gate. The sweep wakes it when the verified pull request head is mergeable and its required and owner-owed checks pass, even if CI on the base remains red.

The stop's typed `waiting_gate` field distinguishes these from candidate failures, conflicts, and review refusals; opaque diagnostic text does not authorize retries. The sweep uses the same guarded retry reservation as **Try landing again**, preserves the accepted handoff, and records each retry in `landing_retry_reserved` history.

Before probing the waiting gate or reserving another attempt, the sweep also checks the latest persisted base-update reservation for the repository and pull request. An expired persisted base-update reservation records no `waiting_gate` on a new stop. While a bounding reservation remains expired, or reservation history cannot be read, the sweep skips automatic retries even for an earlier stop with a typed `waiting_gate`.

With readable history and an expired reservation, only a readable merge past the reserved head can still open a readback attempt to verify and settle the delivery. An unmerged pull request or a merge of the unchanged reserved head stays parked with its attempt and automatic retry budget intact. Inspect the pull request and reservation before explicit recovery (`orbit task recover-claim`). See [Older published heads missing a required check](#older-published-heads-missing-a-required-check).

The owner counts the landing attempt number minus earlier attempts stopped
on `task_held`. Ordinary retries, including explicit retries, count toward
the automatic limit of three retries after the first counted attempt.
The sweep waits at least 60, 120 and 240 seconds after counted attempts
1, 2 and 3. A task hold spends no retry. Once clear, it can open a new
attempt on the next sweep without backoff, even at or beyond counted
attempt 4. The reservation guard still applies.

For an exhausted forge gate, use **Try landing again** or `orbit task retry-handoff`. See [stopped owner landing retries](../config/30-validation-holds.md#retry-a-stopped-owner-landing). Older stops without typed waiting evidence continue to require explicit recovery.

### Retry landing or recover the claim

An authorized, stopped accepted handoff whose exact head is already merged can use **Try landing again** on the owner. The public retry also accepts a provider base-only update when fresh Git/provider evidence proves a two-parent clean merge of the immutable accepted candidate with a descendant landing base.

It preserves the accepted candidate/base, native and review certificates, foreign leaf binding, and original stopped attempt. An already-merged update requires its reported merge on the freshly fetched landing branch and the exact clean delivery tree; readback settles it without a second merge. Initial handoff acceptance remains strict, and the retry accepts no replacement-head or provider-evidence JSON from the caller.

A source edit, foreign merge, failed fetch, or unavailable proof cannot use that exception. If deliberate operator recovery is needed, revoke the handoff and use **End this attempt** to `blocked` (or `orbit task recover-claim`) on the owner before moving the task through `in-progress` to `review`. The task keeps its original `job_run_id` and `job_run_machine`; changed source needs fresh review and validation, and the old certificate is never copied to a new head.

On the dashboard, **approve** on a review task that has a handed-off claim sends **Approve for landing** for the exact candidate. A plain status write is refused with `active execution claim requires a claim-scoped mutation`, naming the task and the claiming run.

Closing the task from the dashboard while a follower's claim is open is refused too, and changes nothing. The refusal names the recorded blocker and its next step, and never asks you to stop a follower that already handed off. See [When the dashboard refuses to close the task](RB-33-settle-merged-delivery-prs.md#when-the-dashboard-refuses-to-close-the-task).

### Reconcile a merged follower PR whose head changed

Reconcile that changed merged head as an operator on the owner. The owner checkout must hold the merged head and merge commit; run `git fetch origin` there first:

```bash
orbit task reconcile-review inspect <task-id>
orbit task reconcile-review submit <task-id> --request <key>
orbit task reconcile-review status <task-id>
```

`inspect` shows the binding (run, host, claim, handoff, pull request, merged head, and base) and the `contract` a new key would freeze. It refuses with the next step while a claim is live, the pull request is open or names another repository or landing branch, there is no command to validate with, or `workflow.purpose_crews.review` is unset or does not resolve.

- `required_commands` in the contract are the accepted handoff's captured list (`commands_source: accepted_handoff`).
- Because an accepted handoff always captures one, an empty list means that acceptance explicitly required no check. Reconciliation then adopts the owner's `workflow.required_validation_commands` at submission (`commands_source: owner_configuration_at_submission`, with `accepted_commands: []`) rather than claiming the delivery was held to it.
- `review_crew` is `workflow.purpose_crews.review` at submission; a pool contributes one member, preferring one that did not implement the task, with `review_crew_source` naming the pool's layer.

`submit` freezes that contract into the record and admits one run of `task_review_reconciliation_pipeline`. It runs every contract command at the merged head (and each failure again at the base), has the contract's reviewer inspect exactly that head read-only, and settles the reconciliation.

Editing the owner's configuration afterwards changes nothing for that record: every attempt, including one admitted after a stopped run, uses the frozen contract. If the frozen crew no longer resolves, the attempt fails and resubmitting the key refuses until the crew is restored; a new key adopts the current configuration.

Resubmitting the same `--request` key replays a live or settled reconciliation without running anything again; a new key starts a new reconciliation. The record lives in the owner's review store, separate from review-gate certificates, and never changes the original run's identity or the merged pull request. Agents cannot submit or dispose one.

The default text output includes this information; `--format json` returns the full tool document. `status` prints one line per reconciliation with its id, outcome, current run (when present), and exact next step; `submit` and `accept-baseline` print that same summary, including when a request is replayed. Use the printed id with `--reconciliation`:

| Outcome | Meaning and next step |
|---|---|
| `accepted` | All checks passed and review accepted; complete the task from `review` |
| `refused` | Reviewer left open findings (filed as one follow-up task), a command failed only at merged head, or delivery changed while running; fix forward via follow-up or submit a new key |
| `awaiting_disposition` | Every failing command also fails at the base; remediate on the landing branch and record the disposition below |
| `accepted_with_disposition` | Baseline failure accepted after remediation passed; validation stays incomplete in the record |

For `awaiting_disposition`, once a commit on the landing branch remediates the failure, record the decision. The command reruns that same required check at the named commit in a detached checkout, records the output, and refuses the disposition unless the check passes: `orbit task reconcile-review accept-baseline <task-id> --reconciliation <id> --command '<command>' --remediation <commit> --reason '<why>'`.

The remediation must contain the delivery as it landed (`binding.pull_request.landed`: its merge commit, squash commit, or last rebased commit). The disposition refuses before running anything if the remediation is not a descendant of it.

A fix that reached the landing branch before the PR merged passes without the delivery's code. Land the fix on top of the landed commit and name that new commit. Only the landed commit counts, not the PR head, which a squash landing does not keep.

The disposition also refuses when the provider's answer (head, landed commit, task, claim, or handoff) changes before or while the check runs; inspect and submit a new request key.

A legacy all-pass `accepted` record (schema 3 or earlier) can still authorize completion once the consumer confirms task meaning, execution, handoff, pull request, merged head, and binding integrity. However, a record written before the landed commit was bound (schema 3 or earlier) keeps its validation and failed evidence but cannot record a disposition or authorize `accepted_with_disposition`; submit a new request key to reconcile the same head with an authenticated landed binding first.

## Stop or cancel a follower drain

Stopping or cancelling a follower drain ([ORB-13663], [ORB-13892]) is safe in all three forms: none strands a claim, and none fails a task that never ran. Prefer `--stop` when you only want no new work, because it ends nothing; the dashboard's cancel prompt says this too.

| Control | What it does |
|---|---|
| `orbit run auto --stop` (dashboard **Stop**) | Closes window; drain runs until admissions settle and runs a settle-only pass; lists live leaves (`remaining_children` in `--json`) |
| `orbit run cancel <drain-run> --confirm` (dashboard **cancel** → **Cancel**) | Graceful: returns `cancelling: waiting for N leaves` (`waiting_leaves` in `--json`); releases unlaunched claims to `backlog`; drain ends `cancelled` once launched leaves settle |
| `orbit run cancel <drain-run> --confirm --force` (dashboard **OK** to stop leaves) | Immediate: stops drain and leaf process groups, marks claims released to `backlog`, lists `forced_runs` |
| `orbit_workflow` (`orbit.workflow`) `action: "auto"`, `mode: "stop"`, `force: true` | Stops admissions, then force-cancels each live drain (including local drain task runs); fails naming any unconfirmed leaf |

With graceful cancel, `orbit run show <drain-run>` prints a `Cancelling:` line and the `Claimed leaves:` it waits for (`.run.drain_cancel` and `.claimed_leaves` in `--json`). The dashboard's run page shows the same. A graceful cancel waits as long as a leaf runs and its settlement is owed. If the owner stays unreachable, the drain keeps showing `cancelling` and reports each transport error; `--force` ends it while keeping undelivered settlements recorded for retry.

With `--force`:

- A comment naming the drain and your `--reason` is written on each released claim returning to the owner's `backlog`. The release holds even with `--block`, which only decides how stopped leaves' own local task couplings are left.
- A leaf that had already recorded its handoff is left to finish and deliver it.
- `--force` on a drain that already ended still stops the leaves it left running; it touches only leaves that drain admitted and, while live, those an ended drain for the same owner left behind, never a leaf another live drain admitted.
- If the pull drain worker cannot be confirmed stopped (for example in another PID namespace or with an unverifiable identity), `--force` fails naming the drain and signal outcome before finalizing the drain, stopping leaves, or releasing carried claims; stop the drain on its host and retry once its exit is confirmed (already-exited workers permit forced cancellation and release).
- A leaf `--force` cannot stop and see gone keeps its claim on the owner (another PID namespace or unverifiable identity); cancel lists it under `unstopped_leaves` (flagged in the dashboard) and exits 1. If refused before the stop, nothing is released and the leaf delivers its own outcome when it ends.
- A stop that was signalled but not confirmed holds the recorded release (`release_held` in `pull_settlements`): it reaches the owner only once the leaf is seen to stop so a second executor never starts beside a live first; stop that leaf by hand on its host.

A drain still queued, or whose worker is gone, is cancelled at once: unlaunched claims return to `backlog` and live leaves settle themselves. Cancel prints a `Pull settlements` section, one line per admission, and `--json` carries `pull_settlements`.

### Cancel the owner's local drain

For the owner's local drain (`orbit run auto`), cancel detaches the task runs it started so they finish on their own, while `--force` cancels them too. Each one takes the default outcome of a direct cancel: its task returns to `backlog` with its candidate preserved and the cancellation reason recorded, or moves to `review` when its delivery already landed (a local fast-forward, or a merged pull request on its delivery branch).

Use `orbit run cancel <drain-run> --confirm --force --block` to keep those tasks blocked instead, landed or not. The MCP forced-stop control applies the same default outcomes. A pull drain's released claims return to the owner's `backlog` through claim release, not the `review` outcome.

Stops are confirmed before each child is finalized. An unconfirmed stop is reported under `unstopped_children` with the child run ID and reason; the CLI exits 1, the dashboard flags the incomplete cancellation, and the MCP forced-stop control also fails. Successfully stopped parents and children remain reported as cancelled and `forced_runs` respectively.

### Flush pending pull settlements

The dashboard reports the `pull_settlements` list after **Stop** and **cancel** as a one-line summary counting each outcome. It calls out `owner_unreachable` and `pending_delivery` (run Stop again once the owner is reachable) and `launch_uncertain` (needs manual recovery). When no window is admitting, the auto card offers **Send pending results** only on a replica checkout and runs the same settle-only pass; an owner checkout with no live window shows no stop or settle control.

If leaf delivery fails because the owner was unreachable when the leaf ended or when `--force` released it, the settlement stays recorded on the follower as `settling` and is retried without a new drain:

- A live drain retries on each pass, and a leaf's worker retries briefly (15s, 60s, 240s).
- After both end, the OS clock sweep (`orbit clock tick`, every minute by default after `orbit clock install`; use `orbit clock enable` to resume a paused clock) retries across the host's replica checkouts only to deliver recorded settlements. It never ends unlaunched work, and delivers a leaf's failure once its dead worker is reconciled.
- On a host without the clock, flush with `orbit run auto --stop` in the replica checkout once the owner is reachable (safe to repeat, needs no active drain), by starting the next drain, or with `orbit run cancel <drain-run> --confirm` on a drain that already ended.
- When the drain and its leaves died together (such as a host OOM killing the user systemd manager and clock), the follower's `orbit run history` or `orbit run show` marks dead-worker runs `interrupted`. It then settles dead-leaf failures and unlaunched claim releases that no live drain carries, contacting no owner while any drain or leaf is alive.
- `orbit doctor --check pull-settlements` reports a warning while any recorded settlement is undelivered (how many wait, how long the oldest has, and `orbit run auto --stop` as the fix), and reports `ok` once delivered or on a workspace that never pulled. Every line leaving operator work says what to do next, and `launch_uncertain` still needs deliberate recovery.

### Settlements an older binary stranded

A binary before [ORB-13663] left a cancelled drain's finished leaves `settling`, its failed leaves `launched` with no settlement, and their owner claims `running`. After upgrading the follower, run `orbit run auto --stop` in its replica checkout: delivered handoffs move tasks to `review` on the owner, and failures move theirs to `blocked`.

Inspect first: `orbit doctor` counts recorded-but-undelivered (`settling`) settlements, not a failed leaf that recorded no settlement (`launched`). For a complete read-only list of everything still holding a slot, query the database:

```bash
sqlite3 -readonly ~/.orbit/orbit.db "SELECT leaf_run_id,
  json_extract(record_json,'$.phase'),
  json_extract(record_json,'$.receipt.claim.task_id')
  FROM local_pull_admissions
  WHERE json_extract(record_json,'$.phase') NOT IN ('settled','idle','refused')"
```

If the owner revokes those claims in the meantime, the owner refuses the next pass's settlements as `stale_claim`. The pass looks up each claim on the owner, sees it has ended, and closes the local record (`closed_obsolete`) with `refusal` recording why. Those tasks still need an owner-side status decision: set a task to `done` if its PR merged, otherwise move it back to `backlog`.

### Settlements refused while the owner holds the claim

A settlement the owner refuses while it still holds the claim ([ORB-13979])—for example, an owner refusing a footprint widening onto a protected path—is an answer, not a lost delivery, and repeats until an operator changes the owner.

The follower records the refusal on the admission (`settlement_refusal`), logs it once, and keeps the record `settling` with its outcome unchanged so nothing is lost. It is not a failed pass and does not degrade the drain, though the drain requests no new claim while a non-delivery refusal is held (`refusal: settlement_refused: …` and `settlement_refused_holding: <count>`).

A delivery refusal, such as a changed pull request head, holds only its own settlement so the pass can still claim other work; `settlement_refused` counts both kinds.

- Drain passes, the clock sweep, and the leaf's worker retry after a backoff starting at one minute and doubling to at most 15 minutes, rather than on every pass.
- `orbit run show <drain-run>` lists each one on a `Settlement refused:` line (`.refused_settlements` in JSON) with the owner's reason, refusal count, next attempt, and remedy; a leaf's `orbit run show` carries it on its `Claim:` line (`.pull_claim.settlement_refusal`).
- Fix the named condition on the owner so the next due attempt settles and the drain resumes requesting. To retry at once, run `orbit run auto --stop` in the replica checkout (an operator's settle-only pass ignores the backoff, though it closes the drain's window).

To give the claim up instead, revoke or recover it from the owner's dashboard (**End this attempt**, choosing `blocked`, `backlog`, or another valid status) or with `orbit task recover-claim`. The next delivery on the follower (a drain pass or `orbit run auto --stop`) sees the ended claim and closes the record `closed_obsolete`, freeing the slot; a claim whose bind the owner refuses before the leaf launched closes the same way (the leaf is failed and never starts).

### Approve or revoke a handoff

Handoff **approval** and **revocation** are owner-operator mutations (agent capability cannot approve). Never substitute `--complete` on a follower or `orbit job resume`.

- **Approval** uses the owner's dashboard (`POST /api/distributed/handoffs/<handoff-id>/approve`, governed as `handoff.approve`). It records one immutable candidate-scoped authorization and landing-start request without merging. It carries the shown candidate and base commits (`stale_claim` refuses a stale page), and retries of the same request ID replay that decision instead of creating a second grant.
- **Revocation** is reached on the dashboard (`.../revoke`, governed as `handoff.revoke`), via `orbit task revoke-handoff <handoff-id> --candidate <commit> --base <commit> --reason <reason> --request <key>`, or via operator tool `orbit.task.recover` action `revoke_handoff`. It invalidates pending landing permission, leaves the task in `review`, and requires a reason; unresolved merge intent must be reconciled first (both dashboard and store refuse with `uncertain_merge_intent`).
- Pull eligibility and `agent` access never grant merge rights; a replica refuses all three actions with `replica_checkout`, so route them to the owner.

## Operator updates and external merges of handed-off PRs

Follower acceptance records its `github-pr` reference in the same journal commit that moves the owner's task to `review`. Retrying the handoff keeps one reference, and landing need not start for the dashboard to show the PR link and **Fix PR** control. Existing repair-readiness checks still apply (a foreign delivery without an owner-local delivery leaf shows the control disabled; recording the reference grants no cross-host repair authority).

For older review tasks whose landing history names a PR but whose task has no `github-pr` reference, run this on the owner checkout after upgrading:

```bash
orbit doctor --fix-missing-pr-refs
```

The repair uses the owner's accepted follower handoffs, preserves unrelated references and all lifecycle, claim, reservation, and landing state, and is safe to repeat. It skips tasks that already have a PR reference or lack an accepted PR handoff.

It refuses a task with multiple distinct accepted PRs rather than guessing from free-text history; inspect its accepted handoffs first. Refresh the task detail after repair to see its PR link and CI controls; no handoff revocation, claim recovery, or landing retry is needed.

Landing, `orbit.task.recover` action `retry_handoff`, and auto-fix base-update admission accept a pull request head that is the accepted candidate plus a first-parent chain of base merges (such as a second **Update branch** an operator ran on top of Orbit's own).

Every extra commit must have exactly two parents: the previous head first, and a commit contained in the freshly fetched landing branch second. Its tree must also equal the clean merge tree of those two; a head with any other change is foreign and needs `reconcile_review`.

A waiting landing sees an operator merge on its next poll and completes from it, carrying `"external_merge": true` in its `landing_completed` history note. It verifies the accepted head and target, records any standing hold, and files one follow-up for still-owed criteria. An open operator decision keeps the task open. A different or unverified merge leaves an existing merge intent unresolved.

The external-merge settlement pass (clock tick or `orbit task settle-merged`) also settles a stopped handoff that still holds completion authority, with no revoke or recover step:

- It verifies the accepted candidate and base, the whole update chain, and the merged tree against the fetched landing branch, fetching `refs/pull/<number>/head` when the provider deleted the source branch.
- One claim-journal commit marks the attempt merged, completes its landing request, ends the claim as landed, and moves the task to `done`, recording `external_merge_settled` with the PR, merge commit, and verified head.
- An active owner job handles its own merge readback. An unresolved intent or changed head keeps the claim open. A match can also close a handoff awaiting approval or one whose completion authority was revoked.

## External merges of stopped native deliveries

The clock tick or owner drain admission pass can also settle a blocked or stalled *native delivery* (one run on the owner without a follower claim). Orbit matches a merged PR's number and URL, head branch, and target branch against the stopped completion run's publication checkpoints:

- For an eligible non-backlog native delivery, the merged head may be the exact published head, the authenticated final candidate of an accepted complete review, or a verified clean base refresh of either starting point (every added commit is a clean merge of commits already on the target branch, and the merge commit's tree is that head merged onto the target).
- A preserved backlog owner publication settles only at its exact published head, pull request, and landing branch.
- A merged head carrying any other commit does not settle, unless it is an [authenticated replacement](./RB-33-settle-merged-delivery-prs.md#recover-a-changed-publication) with its own passing checks.
- This works when REST quota is exhausted and the forge can still list merged PRs. Task history records the PR, merge time, and merge commit under `external_merge_settled`; a closed, unmerged PR leaves the task where it was.

A hand-resolved base conflict changes the merge tree and does not qualify as a clean base refresh. Settlement requires an [authenticated replacement and passing checks](./RB-33-settle-merged-delivery-prs.md#recover-a-changed-publication). Without that evidence, the task stays open. Guarded desktop completion also refuses an unverified head. Only accepted foreign handoffs qualify for `reconcile-review`.

An operator can close the local task explicitly after independently verifying the stopped run, PR number, repository and branches, published head, exact merged head and merge commit, and fresh review and validation for that merged head:

1. Record those identities and evidence on the task.
2. Recheck that the forge still reports the same merged head and commit.
3. Move a blocked task through `in-progress` and `review` to `done` using the operator task update.

This is operator attestation, not automated reconciliation: do not use it for an unreviewed, moved, or misbound head, and ordinary completion gates still apply. This differs from F2026-11-575: there, source-repair admission refuses a retained publication earlier because validation-fix provenance is missing, whereas the merged local case above concerns settlement after a hand-resolved merge.

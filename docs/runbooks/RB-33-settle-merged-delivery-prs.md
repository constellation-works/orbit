---
id: RB-33-settle-merged-delivery-prs
type: runbook
summary: Settle a delivery pull request merged outside Orbit, link a pull request opened by hand, auto-land a green pull request nobody is left to merge, and settle revoked or recovered claimed handoffs.
reader: "an operator settling an externally merged delivery pull request or an unmerged green pull request"
question: "how do I settle a task whose delivery pull request merged outside Orbit or went green with no watcher?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: []
last_validated: 2026-12-24
created_date: 2026-12-10
---

# Settle or merge an orphaned delivery pull request

Settle a task with a delivery pull request that merged outside Orbit, or land a green pull request that no run is left to merge. Use this when a task remains `blocked`, `in-progress`, `review` or `backlog` although its pull request merged or its checks passed.

```bash
# Run in the owning workspace's checkout.
orbit task settle-merged <task-id>   # read each pull request Orbit recorded for the task
orbit task settle-merged             # match every candidate against the recent merges
```

**On this page**

- [Find the case that fits](#find-the-case-that-fits)
- [A delivery pull request merged outside Orbit](#a-delivery-pull-request-merged-outside-orbit)
- [A pull request you opened by hand](#a-pull-request-you-opened-by-hand)
- [A delivered pull request whose checks passed and nobody is left to merge it](#a-delivered-pull-request-whose-checks-passed-and-nobody-is-left-to-merge-it)
- [After revoking a claimed handoff](#after-revoking-a-claimed-handoff)
- [After recovering a refused follower handoff](#after-recovering-a-refused-follower-handoff)

## Find the case that fits

Start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run) to see what the task's run is doing. Then pick the row that matches.

| What you see | Go to |
|---|---|
| You merged the delivery pull request on GitHub yourself | [A delivery pull request merged outside Orbit](#a-delivery-pull-request-merged-outside-orbit) |
| You opened the task's pull request yourself, and settlement reports `Orbit recorded no delivery pull request for it` | [A pull request you opened by hand](#a-pull-request-you-opened-by-hand) |
| The task is in `review`, its pull request is open with passing checks, and no run is watching | [A delivered pull request whose checks passed](#a-delivered-pull-request-whose-checks-passed-and-nobody-is-left-to-merge-it) |
| You revoked a claimed handoff's completion authority | [After revoking a claimed handoff](#after-revoking-a-claimed-handoff) |
| A follower's handoff was refused, you recovered its claim, and the pull request merged by hand | [After recovering a refused follower handoff](#after-recovering-a-refused-follower-handoff) |

Three terms recur on this page:

- A *delivery pull request* is the pull request a run opens for a task. Its head branch is `orbit/<task-id>-…` and its body names the task.
- To *settle* a task is to move it to `done` from the merge, without starting any work.
- A *claim* records that a follower drain is executing a task for the owner workspace. A *handoff* is the follower's finished candidate returned to the owner. See [Inspect and Recover Distributed Drain Claims](./RB-38-claim-recovery.md).

## A delivery pull request merged outside Orbit

When you merge a task's delivery pull request on GitHub yourself, its running completion step observes the merge on the next poll, even if an earlier check run still reports pending. The owning run verifies the publication and its gates, completes the task, and releases its reservations. **Settle merged PR** in the dashboard and `orbit task settle-merged` identify the owning run while it is still processing that merge.

If the worker stopped before observing the merge, the owner clock and owner drain reconcile its run and look for a matching landed delivery. For an interrupted native completion, Orbit verifies the published candidate, target branch, review and required checks on the merged head before completing the task. The run history records the interruption and the task history records the verified landing. Owner passes match against the 100 most recently merged pull requests. To settle a task now, or one whose pull request merged before those 100, run this in the owning workspace's checkout:

```bash
orbit task settle-merged <task-id>   # read each pull request Orbit recorded for the task
orbit task settle-merged             # match every candidate against the recent merges
```

A task can be built a second time while its first pull request is still open, for example after a requeue for busy files. If the first one has merged into the landing branch by the time the second is handed off, Orbit does not land the second. The stop names the merged pull request and how to close the claim. If GitHub's answer about the first one is unclear, nothing lands: for a hosted pull-request handoff whose stop records a typed waiting gate (transient errors with no unknown write outcome; permanent forge errors take the non-waiting stop path), the owner waiting-gate sweep keeps the stopped attempt in place and spends no automatic retry while any earlier recorded pull request stays inconclusive or unreadable. When the retry budget remains (after its backoff), no landing job is live, the stop is neither repairable nor requeued, no expired or unreadable base-update reservation parks the attempt, and the earlier pull request can be read again, the sweep admits a guarded retry. While that waiting gate is active and retry is still offered, you can retry sooner in the dashboard with **Try landing now…** or from the CLI with `orbit task retry-handoff`; in a non-waiting stopped state (such as a permanent forge error or exhausted retries), the dashboard action is **Try landing again…**. That retry still checks whether an earlier pull request merged before attempting to land. A local fast-forward handoff records no waiting gate, so it is not re-observed automatically; retry it explicitly with **Try landing again…** or `orbit task retry-handoff` once GitHub answers conclusively.

### What a task needs before it settles

A task settles only when all of these hold:

- No recorded completion hold, open operator decision or matching `completion.hold` rule keeps it ([holds](#holds)).
- It is `blocked`, `in-progress` or `review`, or `backlog` after a requeue preserved the current failure-handoff candidate or owner publication.
  - First identify which preservation record the requeue kept; their task bindings and accepted heads differ.
    - A **preserved owner publication** uses the broader publication digest:
      task meaning (title, description, acceptance criteria, plan, selectors,
      tags, relations and type), required tools, crew and crew source, and
      complexity. Releasing unused selectors recovery added and setting or
      removing `no-drain` do not stale this digest; other tag or selector
      changes do. The pull request must merge at the exact head authenticated
      by the current owner publication, into the original landing branch. A
      host-authenticated push replacement counts only when it is the exact
      current publication head. A clean base refresh is not accepted on this
      route. A run that took the publication over and was requeued for busy
      files before publishing anything does not replace it.
    - A **preserved failure-handoff receipt** must still be the current requeue
      receipt, and its task-spec digest must match. The modern digest covers
      the description and acceptance criteria; legacy receipts can also
      include selectors. The receipt's pull request must merge at its recorded
      head, or at a verified clean base refresh where every added commit is
      only a clean merge of target-branch commits. No other successor is
      accepted.
  - For both routes, Orbit requires fresh required-check and review evidence
    for the exact merged head. The check policy must be known; every required
    check must be reported and conclusive, with none missing, failed, pending,
    skipped or neutral. When the policy requires checks, at least one required
    check must explicitly succeed. A host-authenticated replacement of an
    owner publication also needs an explicit required success even when the
    policy requires none. Required review must cover that head: the
    certificate's verdict passed, its validation is complete, and its task
    meaning still matches. That meaning is the title, description, acceptance
    criteria, plan, selectors, tags, relations and type. Status, priority,
    comments, history and the execution summary are excluded, so editing them
    does not stale the certificate. Two publication-only edits made after the
    certificate was issued change tags or selectors and can still preserve it:
    setting or removing `no-drain`, and Orbit releasing unused selectors that
    recovery added. Any other change to the meaning stales it. No open decision
    may remain. A merge by hand does not stand in for these gates.
  - If `orbit task settle-merged <task-id>` refuses for missing checks or
    review, start with the reason it prints. A direct command refusal does not
    itself write a `merge_settlement_refused` history entry; that entry is
    available only if the owner sweep later records a structured refusal (see
    [PR-close skip recovery](#interrupted-completion-check-evidence-and-pr-close-skips)).
    When complete evidence for the exact merged head becomes readable, retry
    `orbit task settle-merged <task-id>`. If it refuses again, work from the
    reason in that command's output and complete the missing evidence for the
    exact merged head. Look for `merge_settlement_refused` in task history
    only if a sweep recorded one.
    If the preservation record, accepted head or landing branch cannot be
    established, leave the task open for delivery-pipeline recovery or
    independent operator review; a comment cannot supply publication or check
    evidence.
- The owning worker settles a merge it observes while running. Settlement by the clock or an operator requires that the writer has stopped and that no other live run or unsettled execution claim carries the task. For handoffs with revoked completion authority, see [After revoking a claimed handoff](#after-revoking-a-claimed-handoff).
- One of its delivery pull requests is merged into the task's target branch. [Which pull requests count](#which-pull-requests-count) lists the rules.
- It owes no post-deploy acceptance criterion still awaiting an operator's met record. Merging the pull request does not discharge that measurement.
- Its newest unmet-criteria report, if any, is readable and leaves no remaining shortfall after observed evidence. [Unmet criteria and settlement](#unmet-criteria-and-settlement) gives the details.

### Holds

Merging a pull request by hand is not an approval, however it was delivered. The task stays open while an operator decision is open, a completion hold is recorded or a `completion.hold` rule matches the merged diff. The sweep and `settle-merged` refuse alike. A blocked task's triage question is not such a decision: the merged delivery answers it.

- For a recorded hold, review the merged change, then run `orbit task update <task-id> --approve`.
- For a rule, approve the task the same way, or [link the merged head](#a-pull-request-you-opened-by-hand) in your own name, which approves that head. A link an agent writes approves nothing, also from a session you served with operator authority.
- For a decision, answer it. A later pass settles.

### Which pull requests count

A delivery pull request has an `orbit/<task-id>-…` head branch and a body naming the task. These rules apply to it:

- Its author is a delivery identity (`pr.delivery_authors`, else the forge login). Other accepted authors are a follower handoff the owner accepted, or a pull request kept with a released or failed claim's candidate (including a before-landing evidence hold).
- A claim's pull request must merge into its recorded landing branch. That is the accepted handoff's branch, or the original admission receipt's branch for a released or failed claim. A missing or expired admission receipt cannot prove that branch.
- Other delivery pull requests must merge into the base branch of the task's delivery run, else the workspace base branch.
- A local delivery with `done` completion that stopped after it published its pull request is pinned to that publication's number, branch and head.
- For a task outside backlog, the pull request may also have merged at the authenticated final candidate of an accepted, complete review. When that candidate is not the published head, it is a replacement under [Recover a changed publication](#recover-a-changed-publication).
- It may also merge after either that candidate or the published head was brought up to its base (such as with `gh pr update-branch`). Every added commit must be a clean merge of commits already on the target branch before this merge. The landing note then names the verified starting head and the merged head.
- A merged head carrying any other commit does not settle the task, unless it is an authenticated replacement under [Recover a changed publication](#recover-a-changed-publication).
- A pull request you opened yourself is not a delivery pull request, whatever its branch, title or body says. It counts only through an operator's link, or through an agent session's link written while it is open, when the owning host turns on `machine.delivery.agent_link` (off by default). See [A pull request you opened by hand](#a-pull-request-you-opened-by-hand).

### Recover a changed publication

A conflict resolution can change what the pull request delivers. A rebase start, a matching branch, a similar patch or a forge merge supplies no authority for the new commit. Before merging, compare the published and observed heads. If they differ and the change is not a clean base refresh, keep the PR open. Use the delivery pipeline to review, validate and publish the resolution, then [verify the target base](#verify-the-target-base-before-merging-by-hand).

For a stopped native completion, Orbit checks the recorded repository URL, PR number, source and target branches. A replacement needs one of these records in the owning workspace.

- The delivery run's authenticated publication chain reaches the new commit, including any recorded auto-fix push or authorized retry.
- Outside backlog, the current run's latest settled review attempt and system certificate agree on the task, repository, base and final candidate. The review must have passed with complete validation. A later clean base refresh still requires the Git proof above.

Orbit reads the required checks again for the exact merged head. A replacement needs a known policy and at least one explicit required success, even when the policy does not require checks. Missing, pending, failed, cancelled, skipped or neutral required checks keep the task open. A replacement of a preserved backlog owner publication needs the same proof. Review obligations, open decisions, completion holds and acceptance criteria still apply. The settlement note identifies the run, replacement authority, published and replacement commits, and merge.

If the PR already merged, start with the reason `orbit task settle-merged <task-id>` prints; a sweep that saw the refusal may also have recorded `merge_settlement_refused` in task history. For `unverified_merged_head`, compare both commits against the run's publication and review records. For missing check evidence, rerun the checks on that exact head if available. Once the evidence is complete, retry `orbit task settle-merged <task-id>` in the owning workspace. If identity or checks cannot be established, leave the task open for independent operator review. A comment cannot supply publication evidence and the sweep never closes the task administratively.

### Unmet criteria and settlement

An unmet-criteria report lists the acceptance criteria a handoff did not fully meet. A `partial` criterion can name the evidence that will prove it in `owed_to`. See [unmet criteria hold](../config/11-review.md#unmet-criteria-hold).

- Interrupted completions, pull requests preserved by a requeue, authenticated replacements and [linked deliveries](#what-a-linked-task-needs-before-it-settles) read fresh check evidence. For other unclaimed tasks and rescued claims after recovery, a merge without recorded proof establishes only `merged`. It cannot establish `required_checks` or `base_ci`. Orbit observes the required checks on the head before requesting the native merge, but the `required_checks` proof only becomes durable after the forge returns the merge commit: `merge_delivery_pull_request` binds those observations to the returned merge commit and then persists them with a best-effort write. A retry after Orbit's own landing merged the PR but its post-merge read failed (a manual land or a sweep) reuses that persisted `required_checks` proof, but only when it names that exact PR, head and merge commit; proof from another head or merge never counts, and `base_ci` is never observed. When that post-merge persistence write failed or never ran (the process died or the store write failed), no durable proof exists, so a `required_checks`-owed partial stays held and the retry refuses. Each `merged`-owed partial, and each `required_checks`- or `bubblewrap_tests`-owed partial so proven, is recorded in `unmet_criteria_met_by_pipeline`. The task settles to `done` when none remain and no independent hold (such as post-deploy criteria) applies. A hold that only waits on that recorded proof is satisfiable by retrying, so don't approve it by hand.
- When another criterion keeps the task held and post-deploy criteria are all met, the verified merge still records any `merged`-owed partial once per merge. It then refuses, naming only the remaining criteria.
- For an unclaimed `review` task with no `unmet_criteria_held` on its current report, the operator's merge releases the unmet-criteria hold. The task's newest delivery run (single-task or multi-task) must never have carried completion authority. Unreadable history and post-deploy criteria still hold.
- A `handed_off` claim whose landing stopped, with completion authority intact, settles when the merge delivered the accepted work and proves every reported criterion. Orbit observes `merged`, and reads the merged head's checks when the report owes `required_checks` or `bubblewrap_tests`. A missing, skipped or failed check holds the task, and the refusal names it. If an operator approved that handoff, the approval accepts its readable shortfall instead; an unreadable report still holds. See [When an unmet-criteria hold refuses the settlement](#when-an-unmet-criteria-hold-refuses-the-settlement).
- A `handed_off` claim whose authority was revoked observes no post-handoff evidence and records no criterion met. Any reported criterion (including `owed_to: "merged"`) or unreadable report refuses settlement.
- Any remaining `unmet` criterion, `partial` without `owed_to`, `partial` owed to unobserved evidence (`base_ci`, or `required_checks` or `bubblewrap_tests` with no fresh or recorded proof bound to this merge), or unreadable newest report refuses settlement. The merged task stays in its current status.
- Approving an unclaimed `review` task releases the hold. `--approve` is refused while a local run still lists the task, or while an execution claim still protects it. A revoked handoff does; see [After revoking a claimed handoff](#after-revoking-a-claimed-handoff). A `blocked` task cannot be approved.

When an unclaimed `blocked` task has a readable shortfall, the refusal names a runnable route back to work. It is one of these two commands:

- `orbit task update <task-id> --status in-progress --plan "<plan>"`. Moving from `blocked` to `in-progress` requires a non-empty, non-placeholder execution plan.
- `orbit task update <task-id> --status backlog`. Plain `--status backlog` preserves a published pull request only while it stays open with passing required checks. Once it has merged, or when local preservation is refused, pass `--discard-candidate` to discard the candidate and start fresh.

Changing status or clearing the plan leaves the report active. It stays active until a later implementer handoff reports every criterion met, or the returned task reaches `review` and is approved.

When the newest report on an unclaimed task cannot be read, settlement fails closed. It returns only the unreadability reason, with no `orbit task update` command.

### A report that owes base CI

An implementer owes a criterion to `required_checks` when the pull request's CI proves it, and to `base_ci` only when the criterion is about the merged commit itself. A `base_ci` entry carries a `base_ci` object that names its proof: `{"scope": "all"}`, or `{"scope": "tests", "platform": "linux", "tests": [...]}`. See [say which base CI proof a criterion owes](../config/11-review.md#say-which-base-ci-proof-a-criterion-owes).

Orbit settles nothing on `base_ci`, with or without the object. Read base CI on the merge commit yourself, then decide.

An older report has no object. For such a report, `orbit task settle-merged <task-id>` refuses with `scope_missing`. The refusal lists the runs on the merge commit that a push to the landing branch or a manual start produced, each with its result, and names the next command:

- For an unclaimed `review` task, accept the shortfall with `orbit task update <task-id> --approve`.
- For a stopped or revoked handoff, accept it with the `orbit task recover-claim` command the refusal prints. A stopped handoff that an operator already approved needs no command: it settles with its shortfall.
- For any other status, follow the route back to work that the refusal prints.

If the runs do not show what the criterion asks for, leave the task open. When a workflow has no completed result, [start one for that commit](../development/hosted-ci.md#get-a-completed-result-for-a-chosen-agent-main-sha) and run `settle-merged` again. The clock's own pass records the hold but does not read base CI.

### Interrupted-completion check evidence and PR-close skips

When an interrupted native completion settles an already-merged pull request, Orbit keeps all review, candidate, completion-hold, decision-request, and owed-check gates and verifies required checks against the exact merged head, base branch, merge commit, merge timestamp, and effective required-check policy (classic branch protection and active branch rulesets, including required app identity). When neither source requires a check and the forge flags none required, every check reported on the merged head is required, as landing judges it. A merged head that reports no check at all settles when it is the exact published head, as landing would merge it. A replaced or refreshed head that reports none has no passing proof and stays held. If a check reported under an empty policy, or any check flagged required by the forge, has a missing or blank name, the required-check policy cannot be verified and settlement refuses (fails closed). Any required check left unreported by the head rollup also keeps settlement refused.

The required-check rollup classifier always treats `SKIPPED` and `NEUTRAL` results as inconclusive for proof; Orbit never treats a skipped check as passed or falls back to an older green run. If a pull-request-close workflow runs after merge and skips jobs sharing required CI lane names, Orbit recovers pre-merge passing proof only when complete, non-truncated forge history proves all of:

- **Exact merged identity and policy**: the GraphQL pull-request document matches the merged PR's URL, head branch, head SHA, base branch, merge commit, and `mergedAt` timestamp, and every classic and ruleset required gate (including app identity) is readable.
- **Complete pre-merge passing proof**: for every required gate, the latest completed check run at or before `mergedAt` matching that context and app concluded `SUCCESS` with `isRequired: true` and valid `startedAt <= completedAt <= mergedAt` timestamps. A check skipped, neutral, failed, cancelled, pending, or missing before merge, or satisfied only by a different app, never recovers.
- **Zero substantive post-merge failures or reruns**: no check run or workflow run on the merged head remained unfinished, was rerun (`run_attempt > 1`) after merge, or concluded `FAILURE`, `CANCELLED`, `TIMED_OUT`, `ACTION_REQUIRED`, `STARTUP_FAILURE`, `STALE`, or `NEUTRAL` after merge (including separate non-close workflow runs such as `ready_for_review` evidence runs).
- **Authenticated close-only bookkeeping**: every post-merge check run touching a required check belongs to a distinct, first-attempt (`run_attempt == 1`), `pull_request`-triggered workflow run created within the PR-close window at or after `mergedAt`, bound to the same PR, head branch, app, and workflow identity, whose suite and every job concluded `SKIPPED`. Unprovable event identity (such as a non-workflow check run, `workflow_dispatch`, `push`, or missing workflow-run record), truncated history, missing or ambiguous timestamps, or a changed policy requirement fails closed.

When interrupted-completion check verification refuses settlement, start with the reason printed by `orbit task settle-merged <task-id>`. That direct refusal may have no `merge_settlement_refused` history entry: the entry is written only when the owner sweep sees a structured refusal and successfully records it. Repeated identical sweep refusals for the same head are deduplicated.

The refusal distinguishes genuinely absent pre-merge proof from unproven post-merge activity or an incomplete timeline. If evidence was incomplete or not readable, retry `orbit task settle-merged <task-id>` once complete forge evidence becomes readable. Genuinely absent pre-merge proof cannot be supplied by a check run that finishes after the merge. Inspect the exact merged head's checks (`gh pr view <pr> --json url,state,headRefOid,mergeStateStatus,statusCheckRollup`) and verify it against repository requirements. For a preserved backlog task, take it over with `orbit task update <task-id> --status in-progress`; land a follow-up fix first if the merged head does not meet those requirements. For other interrupted-completion tasks, approve with `orbit task update <task-id> --approve` only after verifying the head or landing a follow-up fix.

### What settlement records

The settlement records an `external_merge_settled` history entry from the old status to `done`. Its landing note names the pull request, the branch and the merge commit. A task with no execution summary gets one naming the same landing.

The settlement starts no work, so another task's execution claim on the same files does not refuse it. The task's other open Orbit pull requests close as on any landing.

### When a task does not settle

`orbit task settle-merged <task-id>` names the reason a task does not settle, such as its own live claim or no merge into its target branch. `Orbit recorded no delivery pull request for it` means no run published one. If you opened the pull request yourself, [link it](#a-pull-request-you-opened-by-hand).

`the operator reopened task '<task-id>' after closing it` means you took back your own close on the dashboard. Neither this command nor the sweep closes such a task again. Close it on the dashboard when it is done.

When the scheduled external-merge sweep sees a merged delivery pull request it cannot settle (for example an unmet-criteria hold or a merged head that cannot be verified against the published head, the reviewed head, or a clean base refresh), it appends a `merge_settlement_refused` entry to the task's history naming the pull request, the merged head and the refusal reason. Within the current review episode, consecutive refusals with the same reason and merged head are deduplicated. If a different refusal intervenes, a previously seen reason and head can be recorded again; that newest entry becomes the current refusal and attention item. The A → B → A sequence therefore records three entries, while an immediate repeated A adds none. While the task remains in `review`, `orbit attention` raises one `merge_settlement_refused` item naming the task, the pull request, the reason and the next step (approving or accepting a shortfall, settling after the hold clears, reconciling the merged head on the owner for a protected stopped follower handoff with `orbit task reconcile-review inspect <id>`, or reviewing the merged pull request head); the item clears when the task leaves `review`. A clean settlement records neither.

When reviewer validation cannot authenticate the published head, the refusal names the missing evidence or the reviewed and expected published heads. Inspect the delivery's review and validation records before resolving the discrepancy. A different reviewed head settles only as an authenticated replacement (see [Recover a changed publication](#recover-a-changed-publication)): an accepted, complete review bound to this run, repository, base and final candidate, with passing checks on the merged head. A review that is misbound, incomplete or superseded by a later attempt does not settle it. Once the evidence is resolved, run `orbit task settle-merged <task-id>` again in the owning workspace.

While a live native delivery with completion authority is waiting for checks, `orbit.workflow.land` can take the merge operation for the exact PR and head the worker is waiting on. Orbit rechecks the target, required checks, review and completion holds before sending the merge. The original run records completion on its next poll. A competing writer or unresolved merge request leaves the task in review and identifies what to inspect before retrying.

## A pull request you opened by hand

Orbit settles a task only from a pull request it can prove is that task's delivery. A pull request you opened yourself carries no such proof. Two cases are common:

- The task's run ended held or failed before it published a pull request, and you delivered the fix yourself.
- The work was done and reviewed outside any Orbit run.

`orbit task settle-merged <task-id>` then refuses with `Orbit recorded no delivery pull request for it`. Link the pull request as part of the normal handoff. An operator links before or after the merge. A [session this host lets link](#a-session-the-host-lets-link) links while the pull request is open. An operator links in one of two ways:

- **You, from a terminal.** Run one of these in the owning workspace's checkout:

  ```bash
  orbit task update <task-id> --delivery-pr <number> --delivery-head <commit>
  orbit task update <task-id> --status review --delivery-pr <number> --delivery-head <commit>
  ```

- **A session you served with operator authority** (`orbit mcp serve --operator`), such as a captain's. Its handoff is one `orbit.task.update` call with `delivery_pr` and `delivery_head`, alone or with `status: "review"`. You act once, when you serve the session, not once for each pull request.

`delivery_head` is the full 40-character commit that was reviewed and delivered (`gh pr view <number> --json headRefOid`). `delivery_reading` (`--delivery-reading <reference>`) can name where the reading of that head stands, such as a comment or a report on the task. Orbit records it and verifies nothing about it.

No second command closes the task. The owner sweep and `orbit task settle-merged` treat a linked task as any other candidate and complete it once the linked pull request has merged. Orbit never merges or refreshes a linked pull request: a person merges it. Orbit can close a linked pull request you opened by hand when it passes the [three tests](../config/12-delivery.md#which-prs-orbit-may-close). Closure needs a pull request Orbit published for the task or an accepted follower handoff. A link records neither, so a task with only a link closes nothing.

### Who may link

Linking is the governed operation `orbit.task.link_delivery`. Orbit checks it where it checks every tool call and records each decision in the audit log.

- An operator's own command is admitted, as is a session the operator served with operator authority. The link records which it was, and the history entry names its writer: the person, or the session's agent with its seat and model. No agent writes as a person.
- Only a link in a person's own name approves the head it names against a `completion.hold` rule. A link an agent writes hands the pull request in, and a task a rule keeps for you stays in review until you approve it or link the head yourself. It never replaces your own link of the same head.
- A managed run, a runner, automation and any caller nothing identifies are refused with `capability_denied`, and so is an agent's own session unless [this host lets it link](#a-session-the-host-lets-link). A name, a label, a comment or `ORBIT_OPERATOR` in an agent's shell grants nothing.
- A session served with operator authority that names no agent is refused with `policy_denied`, because its link could not be attributed to a writer. Link from a session whose client identifies its agent, or from your terminal. Settlement applies the same rule when it reads a link, so no link is recorded that could never settle.
- An agent that is refused raises the update as an `orbit` act with `orbit.decision` (`action: "raise"`). The `[acts]` table never lets an agent link.

### A session the host lets link

[`machine.delivery.agent_link`](../config/02-machine.md#let-agent-sessions-link-pull-requests) is off by default. The operator turns it on for the host that owns the tasks, with their own command; a session, a tool call, the dashboard and an agent's shell are refused:

```bash
orbit config set --global machine.delivery.agent_link true
```

An agent's own session can then link with `orbit.task.update`, with `delivery_pr` and `delivery_head`. The setting opens that one operation and nothing else. Orbit admits a session only when all of these hold:

- it holds `agent` authority and reports its agent and model;
- it is bound to no run, and is not a follower's worker, a routine or a plugin backend;
- the setting is on for the host that owns the task. For a remote session the caller's own setting does not count, and the link records the caller's machine id.

The link records `agent_session` as its authority, the agent and model the session **reported** (Orbit verifies neither), and whether the pull request was open at that head when the link was written. A session's link never replaces an operator's. A session replaces a session's link, the operator replaces either, and each link stays on record.

A session's link closes less than an operator's. The merged pull request leaves the task open, with a recorded `merge_settlement_refused`, in these cases:

| Code | When | What ends it |
|---|---|---|
| `not_approved` | The link was not written while the pull request was open. A session that links the same head again after the merge records nothing, so an earlier link still counts. | The operator reads the merged head and links it. A review certificate alone does not end it. |
| `approval_insufficient` | A [`completion.hold` rule](../config/11-review.md#completionhold--keep-risky-completions-in-review) matches the linked diff. | The operator reads the merged head and links it. |
| `approval_insufficient` | A hold is recorded on the task. | The operator answers it with `orbit task update <task-id> --approve`. |
| `approval_insufficient` | A decision request other than a blocked task's triage question (`block_triage`) is open. | The operator answers it. A later pass settles. |
| `approval_insufficient` | A required review does not cover the head. | Orbit's review certificate for that head. |

A recorded hold, an open decision covered by the table and a required review apply to an operator's link too, so linking the head again ends none of them. A pull request whose required checks were skipped also keeps the task open, for either kind of link.

When Orbit cannot read what a session's link is held to, such as the pull request's commits, it decides and records nothing. The sweep tries again on its next pass, and `settle-merged` says that it could not read.

On mixed versions: a link with a session, a reading or `agent_session` authority cannot be read by an owner binary from before these fields. That binary refuses to settle a task whose newest link carries one (`its manual delivery link cannot be read`). Settle it with a binary that reads the link, and leave the history as it is.

### What the link checks

Orbit refuses the link unless all of these hold:

- The task is `blocked`, `in-progress` or `review` after the write, and no live run, execution claim or `run auto` leaf of its own carries it. A write that approves or starts work cannot carry a link.
- The same update sets nothing the link records: not the description, the acceptance criteria or the task's run, and it attaches no artifacts, which can resume a held run. Orbit refuses the whole update and writes nothing. Make that change first, then link in a second update.
- Orbit recorded no delivery of its own for the task: no delivery pull request, publication or handoff. A link never replaces one. Settle that delivery under [A delivery pull request merged outside Orbit](#a-delivery-pull-request-merged-outside-orbit).
- The forge reports the pull request open or merged in this workspace's repository, at exactly the stated head.
- The pull request targets the task's delivery branch: the base branch of the task's run, else the workspace base branch. No input names another base, so a link cannot move a delivery to another branch.

A task mention, a URL, a branch name or a comment links nothing. The link is one `manual_delivery_linked` history entry naming the workspace, repository, pull request, head, head branch, base, the task's run (or that it had none), the task's specification digest and how its writer was admitted. Linking the same delivery again records nothing only when the existing link is unchanged and still stands. Linking another head or pull request — or the same head after the link has gone stale — records a new entry naming the one it replaced.

### What a linked task needs before it settles

Everything under [What a task needs before it settles](#what-a-task-needs-before-it-settles) applies. A linked task also needs all of these:

- The linked pull request merged in the linked repository, from the linked head branch, at exactly the linked head, into the linked base. A merge of any other head does not settle the task, even after a clean base refresh. Review the merged head, then link it.
- The link still stands. It goes stale when the task's description or acceptance criteria change, a run is bound to the task afterwards, the task leaves `blocked`, `in-progress` and `review`, the task's delivery branch changes, or the workspace's repository changes. The refusal names the reason. Link the delivered head again.
- The forge proves the required checks on the merged head: a readable policy and no failed, pending, unreported, skipped or neutral required check. Where the base branch requires no checks and the forge flags none required, every check reported on the merged head is treated as required and must pass; only a head reporting no check settles without one. Missing check evidence keeps the task open.
- Any review Orbit requires covers the merged head. See [A link is not a review](#a-link-is-not-a-review).
- Completion holds and open decision requests hold settlement for both operator and agent-session links. A blocked task's open triage question (`block_triage`) is the sole decision exception. [Unmet criteria](#unmet-criteria-and-settlement) and post-deploy criteria hold as for any task.

The landing note names who linked which head, how they were admitted and the run it followed.

A merged pull request that differs from its link is recorded once as `merge_settlement_refused`, with code `unverified_merged_head` for another head. See [When a task does not settle](#when-a-task-does-not-settle).

### A link is not a review

A link names the delivery. It never stands for the delivery's review, and a comment saying the head was reviewed proves nothing. Orbit requires its own review of a linked delivery in the same cases as for any other:

- the workspace reviews before landing or before the pull request ([`review.timing`](../config/11-review.md#choose-when-review-runs)),
- the task's run captured such a review when it was admitted, or
- the task, or a task delivered with it, carries the `security-state-review` tag.

The task then settles only when the review gate's certificate, written by Orbit and recorded in the owner's review ledger, accepted this task with complete validation at the merged head. A `security-state-review` task needs that certificate for exactly the merged head. Otherwise the certified candidate may also be a head the merge only brought up to its base, proved from Git as for any delivery. A missing certificate, a certificate for another head, an incomplete one and a failed one all refuse with `the required review does not cover the merged head` and leave the task open.

A held run that reviewed the candidate before it stopped already holds that certificate, so delivering exactly the reviewed commit settles. Orbit has no command that reviews a hand-opened pull request after the fact. `orbit task reconcile-review` covers only a recovered follower delivery. Where the review is required and missing, the task stays open for you to decide.

## A delivered pull request whose checks passed and nobody is left to merge it

A delivery run started with `--complete` (`completion: done`) can end with its pull request open and the task in `review`. It held after a checks retrigger or a rerun hold, or ended before the checks went green.

An owner sweep tick (`orbit clock tick`) attempts the same merge and settlement as `orbit.workflow.land` for owner workspaces it reaches before the per-tick deadline. It needs all of these:

- The task is in `review`, no run or claim of its own is live, and no decision request is open.
- Its newest delivery run carried `completion: done` and ended `success`, or `held` on a delivery hold a fresh forge read can clear. The codes are listed under [a conflicting or red pull request no run is watching](./RB-32-unwatched-delivery-prs.md#a-conflicting-or-red-pull-request-no-run-is-watching).
- No `completion.hold` rule holds it. A matching rule records `completion_held` and leaves the merge to you.
- The pre-landing review covers the pull request's head.
- It has one open delivery pull request, mergeable with every required check (from rulesets and classic branch protection together) explicitly passed: a failed, pending, unreported, inconclusive (skipped or neutral) or unreadable required-check policy refuses the merge, even when `enforce_admins` is false. Several open ones record `ambiguous_delivery_pull_requests` and merge nothing.
- After a held run, at least one required check has passed on the head. A forge read that reports no required check (checks not started yet, or none readable) is not evidence, so a held delivery never merges before its checks ran.
- No unmet-criteria hold blocks the landing: the newest report is readable and leaves no criterion outside `required_checks`, `merged` or `bubblewrap_tests`.

### How unmet criteria affect an owner landing

- Owner auto-landing (and `orbit.workflow.land`) includes tasks whose partials are owed only to `required_checks`, `merged` and/or reported `bubblewrap_tests` in native pre-merge candidate selection. A Bubblewrap-only report is eligible there, but that does not mean the PR is ready to merge: before requesting the merge, Orbit verifies every owed Bubblewrap test through hosted Linux evidence and all required checks on the current head. Missing or stale hosted evidence, or evidence that omits any named test, prevents the merge; direct landing refuses and auto-landing skips the candidate.
- It then settles after merge with the evidence actually observed. Before merging, `orbit.workflow.land` and the owner sweep both refuse while any required check (from rulesets and classic branch protection together) is failed, pending, unreported, inconclusive (skipped or neutral) or unreadable, even when `enforce_admins` is false. After merging, settlement credits `merged`, plus `bubblewrap_tests` when hosted evidence verified the named tests, plus `required_checks` when at least one required check passed and none failed, is pending, went unreported or is inconclusive. `orbit.workflow.land` settling an already-merged pull request fetches no fresh checks: a verified external merge with no recorded proof matching it observes `merged` only (never `required_checks` or `base_ci`), while a retry of a native Orbit merge reuses durable `required_checks` or `bubblewrap_tests` proof only when it names that exact pull request, head and merge commit.
- Any other criterion, unobserved evidence (`base_ci`, `bubblewrap_tests` or checks unobserved after merge), an unreadable report, or an independent hold such as outstanding post-deploy criteria still holds.
- Under `workflow.distributed_completion = "done"`, an owner landing of a claimed pull request handoff attaches observed `merged`, (when owed and readable) `required_checks`, and (when owed) `bubblewrap_tests` when hosted Linux evidence proves the named deferred tests on the exact merged head with all required checks explicitly passed. It records matching partials met in `unmet_criteria_met_by_pipeline`, and reaches `done` when none remain and no post-deploy hold applies.
- Unlike the sweep, in that case any remaining criterion, unobserved evidence (including non-PR local, no-diff or already-landed landings) or unreadable report does not stop the merge, with one exception. For a handoff without operator approval, a readable newest report that owes `bubblewrap_tests` is checked before the merge request. Orbit sends no merge, and the pull request stays open, unless hosted Linux CI passed every named test on the exact head with required checks explicitly passed and settling the report with that coverage, `merged` and `required_checks` leaves no criterion held. That refusal is not the post-merge hold and writes no `unmet_criteria_held` entry. Otherwise the owner lands the candidate, and any criterion still held leaves the task in `review` with an `unmet_criteria_held` entry.
- Operator handoff approval (`review` policy / **Approve for landing**) accepts a readable shortfall: it is exempt from the unmet-criteria hold and from the Bubblewrap preflight, while outstanding post-deploy criteria still hold. It does not accept an unreadable newest report: approving that handoff names the unreadable report (with the unreadability reason) on the approval, the change may still land, and after the merge the task stays in `review` under an `unmet_criteria_held` entry naming the unreadable report until a person resolves it.

See [unmet criteria hold](../config/11-review.md#unmet-criteria-hold).

### Find the merge in the audit trail

Before calling the forge, Orbit must write a `pr_merge` audit row with phase `requested`. If that write fails, Orbit does not request the merge.

After the forge call, Orbit best-effort writes an outcome row with phase `merged`, `auto_merge_enabled`, `refused`, `ambiguous` or `failed`. An outcome-row write failure is logged but does not change the forge result, so the audit history may contain only the `requested` row.

The rows include the step and pull request, and include a job run ID when one is available. For example, an owner sweep row names the held or finished delivery run and step `owner_sweep.auto_land`. A direct `orbit.workflow.land` call can have no job run ID, so `--run <run-id>` is only a useful filter when that ID is known.

Inspect all pull request rows with this command. Match the pull request number and step in the row, then use `--run <run-id>` to narrow the listing when run attribution is available.

```bash
orbit audit list --kind pull_request --json
```

### Read why Orbit did not merge

Checks still running, or mergeability GitHub has not computed, are checked again on a later tick that reaches the workspace before its deadline.

- An invocation that finds the host sweep lock busy exits without running sweep phases.
- A workspace reached after the per-tick deadline is skipped for that tick.
- A later tick retries a skipped workspace only if it acquires the host sweep lock and reaches that workspace before its deadline.
- It can be skipped again on successive ticks, so there is no elapsed-time upper bound for work in a skipped workspace.

When Orbit does not merge, the task says why: a `landing_follow_up` history entry with a typed `code` and the `owner` of the next step. It is written once per code and pull request head.

| `code` | Meaning | Next step (`owner: operator`) |
|---|---|---|
| `completion_not_authorized` | The checks passed but the delivery never carried `--complete`. | Verify the target base before merging by hand, then settle it. See [checks passed but not authorized](#completion-not-authorized). |
| `pull_request_conflicting` | The pull request conflicts with its base | Fix PR, or rebase it |
| `required_checks_failed` | A required check failed on the head | Fix PR, or repair it |
| `publication_identity_changed` | The pull request no longer matches the revision the stopped run published; the entry names what differs. Orbit's own pushes are not a change (see below). | Check the new head, then discard the candidate with `orbit task update <task-id> --status backlog --discard-candidate`: this closes the moved pull request, and the next run implements fresh and publishes a new one |
| `review_not_settled` | The required pre-landing review does not cover the head | Requeue the task for review |
| `ambiguous_delivery_pull_requests` | Several open pull requests deliver the task, so Orbit merges none of them; the entry lists them and is written again only when that set changes | Close all but the pull request to land |
| `merge_refused` | The forge refused the merge; the entry quotes why | Read the reason, verify the target base, and merge by hand only when the required-check evidence is current |

### Verify the target base before merging by hand

Do this before a manual merge for either `merge_refused` or `completion_not_authorized`. Check that the required-check evidence covers the intended pull-request head against the current tip of its target branch. Compare the tested head and target revision shown by the check details with the pull request's current head and target tip, then recheck the target tip immediately before merging.

If the target advanced after those checks ran, or the evidence is missing or does not establish which target revision was checked, pause. Use an authorized path to refresh the pull request (for example, rebase or update it when permitted), then wait for fresh required checks covering the intended head against the current target tip. Repeat the check if the target advances again.

A green status on the pull-request head or a clean mergeability result alone does not prove that the checks covered the current target base.

For `publication_identity_changed`, Orbit's own later pushes count as the publication, not a change. They are an auto-fix push the run's lineage recorded, and a held completion retry's final-recovery republication of the same pull request.

<a id="completion-not-authorized"></a>

### Checks passed but the delivery never carried `--complete`

This is the `completion_not_authorized` code. A `--complete` run that failed or held is not this case; its own hold or failure is the disposition. First [verify the target base](#verify-the-target-base-before-merging-by-hand), then merge only when the required checks cover the intended head against the current target tip. Settle the completed merge afterwards:

```bash
orbit task settle-merged <task-id>
```

`settle-merged` reconciles work after the pull request has merged; it does not provide the pre-merge check that the required checks covered the current target tip.

- For an unclaimed `review` task with no `unmet_criteria_held` on its current report, whose newest delivery run never carried `--complete`, your merge releases the unmet-criteria hold. Independent holds such as outstanding post-deploy criteria or unreadable task history still apply.
- Where an unmet-criteria hold still applies, ordinary settlement discharges only `merged`-owed partials and `required_checks`- or `bubblewrap_tests`-owed partials with recorded proof bound to this merge. It leaves the task in its current status on any remaining criterion or unreadable report.
  - Examples: a prior authorized completion recorded `unmet_criteria_held`, the task is not in `review`, or a stopped or revoked `handed_off` claim protects it.
  - A stopped claim reads its evidence fresh from the merged head and accepts no recorded check proof. A revoked claim observes nothing.
- Approving an unclaimed `review` task after reading the reasons completes it directly, with no further settlement step. A `blocked` task cannot be approved; move it back to work first.
- A later handoff that reports every criterion met also releases the hold. A `handed_off` claim keeps the write lock, so follow its settlement refusal and recover it instead; see [After revoking a claimed handoff](#after-revoking-a-claimed-handoff).
- Settle again only after the report clears or the named blocking state is resolved.

### Answer a landing-stop decision request

A follow-up with any code but `completion_not_authorized` can still stand thirty minutes after the owner pass first recorded it. It must be on the same pull request and head; for `ambiguous_delivery_pull_requests`, the same set of open pull requests. Then Orbit asks you.

The pass files one human-crew task tagged `landing-stop-decision`, related to the delivery task. This is the *holder*. It raises one decision request on it as `owner-landing`. The delivery task records a `landing_stop_asked` entry naming that holder. The delivery task never holds on the request, so a pull request that turns green still merges.

The holder's description carries:

- the code and detail;
- the pull request and head;
- when the stop was first recorded;
- the delivery run;
- the automatic repairs spent of three;
- the next step from the table above.

The options:

| Option | Offered | Recommended |
|---|---|---|
| Repair it in place | `required_checks_failed` or `pull_request_conflicting` with a repair left, on your own delivery run (not a claimed follower's), and the task has an execution plan | Whenever offered |
| Discard the candidate and run the task again | Always | `publication_identity_changed`, or a conflict or failed checks on an owner-local delivery with no repair left or no plan |
| Finish it by hand | Always | `review_not_settled`, `merge_refused`, `ambiguous_delivery_pull_requests`, or a conflict or failed checks on a claimed follower's delivery |
| Leave it | Always | Never |

Answer it with `orbit decision answer` or on the operator's dashboard. The answer records the choice and completes the holder.

- "Repair it in place" runs `orbit.task.recover` `resume_delivery`. On a delivery run that succeeded, your press is also the consent to rework the published candidate: Orbit records the stop as the evidence and the policy inspected at the press.
- "Discard the candidate" runs its `requeue` with `discard_candidate`.
- Each runs through its own guards. A call a guard refuses fails with the guard's reason and leaves the holder open.
- "Finish it by hand" and "Leave it" run nothing; take the next step above yourself.

The pass asks once per pull request and head. A request a decision cap refused (five open per filer), or one that expired, is raised again on the same holder. An answered stop never asks again on that head.

It asks nothing for `required_checks_failed` while the task holds a base hold for the head (`pr_auto_fix_base_red`, or a `ci_base_suspect` not reclassified). The pass reads the task's holds only, not the base branch's checks.

Without a configured human crew no holder can be filed and the stop stays an attention item. The pass archives the holder once the delivery task leaves `review`, the pull request closes or its head moves.

## After revoking a claimed handoff

Revoking a claimed handoff's completion authority cannot be undone, and nothing lands that handoff afterwards. You revoke it with the dashboard's **Withdraw approval** or with this command:

```bash
orbit task revoke-handoff <handoff-id> --candidate <commit> --base <commit> --reason <reason> --request <key>
```

The claim stays `handed_off` and keeps the task in `review`, so **Approve** and a plain status write are both refused. The task's Delivery section on the owner's dashboard names the way out:

- If the handoff's pull request merged outside Orbit, `orbit task settle-merged <task-id>` (or the next `orbit run auto` pass) settles the task.
  - It must be exactly the handoff's own pull request, merged into the handoff's landing branch and naming the task.
  - One owner store write ends the claim as `revoked` and moves the task `review → done` with the usual landing note.
  - The write grants no completion authority, records no merge intent or landing attempt, and leaves the revoked request revoked.
- Otherwise, recover the claim from the task's Delivery section on the dashboard (**End this attempt**, with a target status: `blocked`, `backlog` or any other status the task lifecycle allows), or with this command, or another `--status`:

```bash
orbit task recover-claim <claim-id> --phase <phase> --status blocked --reason <reason> --request <key>
```

### When the dashboard refuses to close the task

Closing a task (**Mark done**, **Archive** or **Reject**) never settles or cancels a claim that another machine holds. The refusal for such a claim starts with `Task <id> cannot close yet` and names what this owner recorded. An unresolved merge intent is refused first, with its own message, `This claim has an unresolved merge. Reconcile its landing before closing the task.`, which has no such prefix and no forge answer.

#### The landing stopped or its authority was revoked

This is a handoff that delivered a pull request, and either its landing stopped while the handoff still holds completion authority, or an operator revoked that authority. The next step depends on the action you chose.

For **Archive** or **Reject**, recover the claim on this owner with the command in the refusal. It carries the status you asked for, whether or not the pull request merged. Do not settle the merge or retry the landing: both can complete the task instead.

For **Mark done**, the first matching row applies:

| Recorded state | Next step |
| --- | --- |
| The pull request merged, but the merge is not proven to be the accepted work: another branch, or commits nobody accepted | Inspect it with `orbit task reconcile-review inspect <task-id>`. The refusal does not offer to accept a shortfall, even when a criterion is unmet. |
| The accepted work merged, and a post-deploy measurement is owed | Measure it. See [A post-deploy measurement is owed](#a-post-deploy-measurement-is-owed). |
| The accepted work merged, and a criterion is unmet or partial that settlement cannot prove and no standing operator approval covers | Recover the claim. The refusal names the criterion and the proof still missing. See [the next section](#when-an-unmet-criteria-hold-refuses-the-settlement). |
| The accepted work merged, and nothing is owed, or settlement can still prove or accept what is | Run `orbit task settle-merged <task-id>`. If a check is missing or failed, its refusal names it. |
| The pull request has not merged, and a standing `completion.hold` blocks a stopped handoff with automatic workspace authorization | Review the pull request and merge it on GitHub. The dashboard hides **Try landing again**, and the owner refuses `orbit task retry-handoff`. |
| The pull request has not merged, and the stopped handoff still holds completion authority without a standing `completion.hold`, or has standing operator approval | Retry the landing with **Try landing again** on the owner, or `orbit task retry-handoff` with a reason and request key. See [Retry landing or recover the claim](../runbooks/RB-39-owner-landing.md#retry-landing-or-recover-the-claim). |
| The pull request has not merged, and an operator revoked the authority | Recover the claim on this owner. A retry is refused once authority is revoked. See [After revoking a claimed handoff](#after-revoking-a-claimed-handoff). |

#### A post-deploy measurement is owed

Record the result on this owner while the `handed_off` claim is still open — recovering the claim first is not required:

1. Measure on the deployed build.
2. Record the result as a task comment. Its first line is `post-deploy: met <N>` (or `post-deploy: failed <N>`), with the evidence below it. The claim, its reservation and the task status stay unchanged.
3. Once every owed criterion is met, run `orbit task settle-merged <task-id>` on this owner to complete the task.

When a criterion is also unmet or partial that settlement cannot prove, or the unmet-criteria report cannot be read, settlement still holds after the measurement is recorded; retry closing the task to see the `recover-claim` command that accepts the shortfall (`--status done`), or recover the claim with `--status blocked` or `--status backlog` to follow it up (for an unreadable report, use `--status blocked`). Recovering the claim to `review` before recording still works too.

#### Every other state

| Recorded state | Next step |
| --- | --- |
| The handoff awaits approval, or it is approved and its landing has not stopped | To complete the task, let that approval or landing job finish. To archive or reject it, withdraw the handoff: run the `revoke-handoff` and `recover-claim` commands in the refusal, then close the task. |
| A landing job still carries a handoff whose authority was revoked | Wait for that job to end, then close the task again. The refusal names no command. |
| The landing stopped or its authority was revoked, and the handoff delivered no pull request | Recover the claim to `blocked` or `backlog` with the command in the refusal, then close the task. |
| A merge intent is unresolved | Reconcile that landing first, as the unresolved-merge message above says. |
| A run on another machine holds the claim | Check that run on its machine. The owner cannot see whether it is still working. |
| No run is bound to the claim | Check the machine that holds it. Whether work started is unknown. |

#### What Orbit asks the forge

After a handoff there is no run to stop, so do not stop the follower or its drain. For a claim another machine holds, Orbit asks the forge once whether the handed-off pull request merged. It asks only when that handoff's landing stopped with its authority still held or its authority was revoked, and the handoff delivered a pull request. A handoff that awaits approval, that a dispatched owner landing job carries, or that delivered no pull request gets no forge read. If the forge cannot answer, the refusal says so.

### When an unmet-criteria hold refuses the settlement

Whether a report still holds a merged handoff depends on its completion authority.

**The landing stopped, with authority intact.** `orbit task settle-merged <task-id>` or the owner's pass observes `merged`, `required_checks` and `bubblewrap_tests` when the report owes them, and settles once nothing remains. If the refusal names a missing, skipped or failed check, run or fix that check on the merged head where you can, then settle again. These still hold the task:

- a criterion that is `unmet`, names no `owed_to` or owes `base_ci`, unless an operator approved the handoff;
- a report that cannot be read, approved or not;
- a merge whose code differs from the accepted work;
- an open operator decision, an outstanding post-deploy measurement, or a recorded completion hold;
- a `completion.hold` rule that matches the accepted diff, even after an approval. Review the change, then complete the task with the `recover-claim` command in the refusal.

A follower's handoff is held the same way, whether its landing stopped or its authority was revoked, and even when it owes nothing. Run the `recover-claim` command in the refusal. An operator's standing approval of the handoff releases a recorded hold and a rule on it, never an open decision ([holds](#holds)).

**An operator revoked the authority.** Settlement observes no post-handoff evidence and records no criterion met. While the newest report names any unmet or partial criterion (including one with `owed_to: "merged"`) or cannot be read, even the exact merged pull request stays in `review`.

When the hold cannot clear, recover the claim instead. With `--status done` it accepts the shortfall (or an unreadable report). `--status blocked` or `--status backlog` follows it up (or diagnoses an unreadable report).

```bash
orbit task recover-claim <claim-id> --phase handed_off --status done
```

### When the settlement is refused

Settlement is refused, with the reason, in these cases:

- An owner landing job still carries the handoff (its attempt is `dispatched`), or a merge intent is unresolved.
- The handoff's pull request is unmerged or merged into another branch, or only some other pull request merged.
- The handoff's authority was never revoked. Ordinary approval (`orbit task update <task-id> --approve`, dashboard **Approve**) is refused while its `handed_off` claim still protects the task. The owner's landing job completes that handoff. To withdraw it instead, revoke its authority and then recover the claim.

## After recovering a refused follower handoff

A refused follower handoff may have recorded no delivery pull request on the owner. If an operator then rebased and merged that pull request, first recover the stopped claim to `blocked` with `orbit task recover-claim`.

Use the follower's original published candidate for `--published-head`, before the operator's rebase. This is an explicit operator attestation when the refused handoff left no owner-held candidate. In the owning checkout, settle it with:

```bash
orbit task settle-merged <task-id> --recovered-claim <claim-id> --pull-request <number> --published-head <full-original-commit>
```

The owner reads the pull request's merged head and merge commit from the forge. It verifies the delivery branch, task identity and delivery author, and requires a merge into the original admission's landing branch.

These refuse settlement:

- a missing or expired receipt;
- a later claim;
- a live run;
- a dispatched landing attempt;
- an unresolved merge intent;
- an owed post-deploy criterion.

Existing preserved or accepted candidate evidence must agree with the supplied pull request, branch and original head.

History records the merge commit and both heads as `operator-rescued`, labeling the original head `operator-reported`. The task reaches `done` without `--force`; the recovered claim stays `revoked`. The follower's next settlement delivery sees that ended claim before observing the obsolete pull request head. It closes its local pending record with one warning, and does not retry it on later passes.

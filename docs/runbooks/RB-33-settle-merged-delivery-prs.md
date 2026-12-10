---
id: RB-33-settle-merged-delivery-prs
type: runbook
summary: Settle a delivery pull request merged outside Orbit, auto-land a green pull request nobody is left to merge, and settle revoked or recovered claimed handoffs.
reader: "an operator settling an externally merged delivery pull request or an unmerged green pull request"
question: "how do I settle a task whose delivery pull request merged outside Orbit or went green with no watcher?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: []
last_validated: 2026-12-09
---

# Settle or merge an orphaned delivery pull request

Use this runbook when a delivery pull request merged outside Orbit, when checks passed with no run left to merge it, or after revoking or recovering a claimed handoff. Start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run).

## A delivery pull request merged outside Orbit

When you merge a task's delivery pull request on GitHub yourself, no run observes
the merge, so the task stays `blocked`, `in-progress`, `review`, or `backlog`
after a requeue preserved its delivery. Orbit settles it
to `done` from the merge. Each pass of a running owner drain (`orbit run auto`) does
this after it reconciles stale runs, matching against the 100 most recently merged
pull requests. To settle a task now, or one whose pull request merged before
those 100, run this in the owning workspace's checkout:

```bash
orbit task settle-merged <task-id>   # read each pull request Orbit recorded for the task
orbit task settle-merged             # match every candidate against the recent merges
```

A task settles only when all of these hold:

- it is `blocked`, `in-progress` or `review`, or `backlog` after a requeue preserved
  the current failure-handoff candidate or owner publication. For a backlog task,
  the specification must still match and only the preserved pull request can settle
  it. A preserved owner publication must merge at its exact published head into the
  original landing branch, with no later discard or successor delivery.
- no run or unsettled execution claim of its own is live, and no live `run auto`
  leaf carries it. That run lands or fails the task itself. A handed-off claim
  whose completion authority an operator revoked is the one exception (see below);
- one of its delivery pull requests is merged into the task's target branch. A
  delivery pull request has an `orbit/<task-id>-…` head branch and a body naming the
  task. Its author is a delivery identity (`pr.delivery_authors`, else the forge
  login), or it is a follower handoff the owner accepted, or a pull request kept
  with a released or failed claim's candidate (including a before-landing evidence
  hold). A claim's pull request must merge into its recorded landing branch: the
  accepted handoff's branch, or the original admission receipt's branch for a
  released or failed claim. A missing or expired admission receipt cannot prove
  that branch. Other delivery pull requests must merge into the base branch of
  the task's delivery run, else the workspace base branch. A local delivery held
  after it published its pull request is pinned to that publication's number,
  branch and head. For a task outside backlog, the pull request may also have
  merged at the authenticated final candidate of an accepted, complete review.
  It may also merge after either that candidate or the published head was brought
  up to its base (such as with `gh pr update-branch`), when every added commit is
  a clean merge of commits already on the target branch before this merge. The
  landing note then names the verified starting head and the merged head.
  A merged head carrying any other commit does not settle the task;
- it owes no post-deploy acceptance criterion still awaiting an operator's met
  record. Merging the pull request does not discharge that measurement;
- its newest unmet-criteria report, if any, is readable and leaves no
  remaining shortfall after observed evidence. On ordinary external-merge
  settlement (unclaimed tasks and rescued claims after recovery), verifying the
  merge observes `merged` (never `required_checks` or `base_ci`), records each
  `merged`-owed partial in `unmet_criteria_met_by_pipeline`, and settles to
  `done` when none remain and no independent hold (such as post-deploy
  criteria) applies; when another criterion keeps the task held and
  post-deploy criteria are all met, the verified merge still records any
  `merged`-owed partial once per merge and refuses naming only the remaining
  criteria. For an unclaimed `review` task with no `unmet_criteria_held` on
  its current report whose newest delivery run (single-task or multi-task)
  never carried completion authority, the operator's merge releases the
  unmet-criteria hold (unreadable history and post-deploy criteria still
  hold). Stopped or revoked `handed_off` claim settlement observes no
  post-handoff evidence and records no criterion met, so any reported
  criterion (including `owed_to: "merged"`) or unreadable report refuses
  settlement. Any remaining `unmet` criterion, `partial` without `owed_to`,
  `partial` owed to unobserved evidence (`required_checks` or `base_ci`), or
  unreadable newest report refuses settlement and leaves the merged task in
  its current status. Approving an unclaimed `review` task releases the hold:
  `--approve` is refused while a local run still lists the task, or while an
  execution claim still protects it (a revoked handoff does; see
  [after revoking a claimed handoff](#after-revoking-a-claimed-handoff)). A
  `blocked` task cannot be approved. When an unclaimed `blocked` task has a
  readable shortfall, the refusal names a runnable route back to work:
  `orbit task update <task-id> --status in-progress --plan "<plan>"` (moving
  from `blocked` to `in-progress` requires a non-empty, non-placeholder
  execution plan) or `orbit task update <task-id> --status backlog` (plain
  `--status backlog` preserves a published pull request only while it stays open
  with passing required checks, so once it has merged — or when local
  preservation is refused — pass `--discard-candidate` to discard the
  candidate and start fresh). Changing status or clearing the plan leaves the
  report active until a later implementer handoff reports every criterion met
  (or the returned task reaches `review` and is approved). When the newest
  report on an unclaimed task cannot be read, settlement fails closed and
  returns only the unreadability reason, with no `orbit task update` command.
  See [unmet criteria hold](../config/11-review.md#unmet-criteria-hold).

The settlement records an `external_merge_settled` history entry from the old
status to `done`. Its landing note names the pull request, the branch and the merge
commit. A task with no execution summary gets one naming the same landing. The
settlement starts no work, so another task's execution claim on the same files does
not refuse it. The task's other open Orbit pull requests close as on any landing.
`orbit task settle-merged <task-id>` names the reason a task does not settle, such
as its own live claim or no merge into its target branch.
When reviewer validation cannot authenticate the published head, the refusal
names the missing evidence or the reviewed and expected published heads. Inspect
the delivery's review and validation records before resolving the discrepancy;
settlement never accepts a different reviewed head. Once the evidence is resolved,
run `orbit task settle-merged <task-id>` again in the owning workspace.

### A delivered pull request whose checks passed and nobody is left to merge it

A delivery run started with `--complete` (`completion: done`) can end with its
pull request open and the task in `review`: it held after a checks retrigger or
a rerun hold, or ended before the checks went green. An owner sweep tick
(`orbit clock tick` / `orbit sweep`) attempts the same merge and settlement as
`orbit.workflow.land` for owner workspaces it reaches before the per-tick
deadline. It needs all of these:

- the task is in `review`, no run or claim of its own is live, and no decision
  request is open;
- its newest delivery run carried `completion: done` and ended `success`, or
  `held` on a delivery hold a fresh forge read can clear (the codes listed under
  [a conflicting or red pull request no run is watching](./RB-32-unwatched-delivery-prs.md#a-conflicting-or-red-pull-request-no-run-is-watching));
- no `completion.hold` rule holds it (a matching rule records `completion_held`
  and leaves the merge to you), and the pre-landing review covers the pull
  request's head;
- its one open delivery pull request (several open ones record `ambiguous_delivery_pull_requests` and merge nothing) is mergeable with every required check passed. After a held run at least one required check must have passed on the head: a forge read that reports no required check (checks not started yet, or none readable) is not evidence, so a held delivery never merges before its checks ran;
- no unmet-criteria hold blocks the landing: the newest report is readable and
  leaves no criterion outside `required_checks` or `merged`. Owner auto-landing
  (and `orbit.workflow.land`) anticipates `required_checks` and `merged` before
  merging — so a task whose only partials are owed to them is not skipped or
  refused — then settles after merge with the evidence actually observed
  (`merged`, plus `required_checks` when at least one required check passed and
  none failed, is pending or went unreported; `orbit.workflow.land` settling an
  already-merged PR observes `merged` only). Any other criterion, unobserved
  evidence (`base_ci`, or checks unobserved after merge), an unreadable report,
  or an independent hold such as outstanding post-deploy criteria still holds.
  Under `workflow.distributed_completion = "done"`, an owner landing of a
  claimed PR handoff attaches observed `merged` and (when owed and readable)
  `required_checks` evidence, records matching partials met in
  `unmet_criteria_met_by_pipeline`, and reaches `done` when none remain and no
  post-deploy hold applies; unlike the sweep, any remaining criterion,
  unobserved evidence (including non-PR local/no-diff/already-landed landings),
  or unreadable report does not stop the merge — the owner lands the candidate
  and leaves the task in `review` with an `unmet_criteria_held` entry. Operator
  handoff approval (`review` policy / **Approve handoff**) is exempt from the
  unmet-criteria hold, while outstanding post-deploy criteria still hold. See
  [unmet criteria hold](../config/11-review.md#unmet-criteria-hold).

Before calling the forge, Orbit must write a `pr_merge` audit row with phase
`requested`; if that write fails, Orbit does not request the merge. After the
forge call, Orbit best-effort writes an outcome row with phase `merged`,
`auto_merge_enabled`, `refused`, `ambiguous` or `failed`. An outcome-row write
failure is logged but does not change the forge result, so the audit history
may contain only the `requested` row.

The rows include the step and pull request, and include a job run ID when one
is available. For example, an owner sweep row names the held or finished
delivery run and step `owner_sweep.auto_land`. A direct `orbit.workflow.land`
call can have no job run ID, so `--run <run-id>` is only a useful filter when
that ID is known. Inspect all pull request rows with
`orbit audit list --kind pull_request --json`; match the pull request number
and step in the row, then use `--run <run-id>` to narrow the listing when run
attribution is available.

Checks still running, or mergeability GitHub has not computed, are checked again
on a later tick that reaches the workspace before its deadline. An invocation
that finds the host sweep lock busy exits without running sweep phases. A
workspace reached after the per-tick deadline is skipped for that tick. A later
tick retries a skipped workspace only if it acquires the host sweep lock and
reaches that workspace before its deadline. It can be skipped again on
successive ticks, so there is no elapsed-time upper bound for work in a skipped
workspace. When Orbit does not merge, the task says why: a
`landing_follow_up` history entry with a typed `code` and the `owner` of the next
step, written once per code and pull request head:

| `code` | Meaning | Next step (`owner: operator`) |
|---|---|---|
| `completion_not_authorized` | The checks passed but the delivery never carried `--complete` (a `--complete` run that failed or held is not this case; its own hold or failure is the disposition) | Merge the pull request, then `orbit task settle-merged <task-id>` settles it: for an unclaimed `review` task with no `unmet_criteria_held` on its current report whose newest delivery run never carried `--complete`, your merge releases the unmet-criteria hold (independent holds such as outstanding post-deploy criteria or unreadable task history still apply). Where an unmet-criteria hold still applies (for example, a prior authorized completion recorded `unmet_criteria_held`, the task is not in `review`, or a stopped/revoked `handed_off` claim protects it), ordinary settlement discharges only `merged`-owed partials (stopped/revoked claims observe none) and leaves the task in its current status on any remaining criterion or unreadable report. Approving an unclaimed `review` task after reading the reasons completes it directly, with no further settlement step (a `blocked` task cannot be approved; move it back to work first); a later handoff that reports every criterion met also releases the hold (a `handed_off` claim keeps the write lock, so follow its settlement refusal and recover it instead; see [after revoking a claimed handoff](#after-revoking-a-claimed-handoff)). Settle again only after the report clears or the named blocking state is resolved |
| `pull_request_conflicting` | The pull request conflicts with its base | Fix PR, or rebase it |
| `required_checks_failed` | A required check failed on the head | Fix PR, or repair it |
| `publication_identity_changed` | The pull request no longer matches the revision the stopped run published; the entry names what differs. Orbit's own later pushes are that publication, not a change: an auto-fix push the run's lineage recorded, and a held completion retry's final-recovery republication of the same pull request | Check the new head, then discard the candidate with `orbit task update <task-id> --status backlog --discard-candidate`: this closes the moved pull request, and the next run implements fresh and publishes a new one |
| `review_not_settled` | The required pre-landing review does not cover the head | Requeue the task for review |
| `ambiguous_delivery_pull_requests` | Several open pull requests deliver the task, so Orbit merges none of them; the entry lists them and is written again only when that set changes | Close all but the pull request to land |
| `merge_refused` | The forge refused the merge; the entry quotes why | Read the reason and merge by hand |

A follow-up with any code but `completion_not_authorized` that still stands
thirty minutes after the owner pass first recorded it on the same pull request
and head (for `ambiguous_delivery_pull_requests`, the same set of open pull
requests) asks you: the pass files one human-crew task tagged
`landing-stop-decision`, related to the delivery task, and raises one decision
request on it as `owner-landing`. The delivery task records a
`landing_stop_asked` entry naming that holder; it never holds the request, so a
pull request that turns green still merges. The holder's description carries
the code and detail, the pull request and head, when the stop was first
recorded, the delivery run, the automatic repairs spent of three and the next
step above. The options:

| Option | Offered | Recommended |
|---|---|---|
| Repair it in place | `required_checks_failed` or `pull_request_conflicting` with a repair left | Whenever offered |
| Discard the candidate and run the task again | Always | `publication_identity_changed`, or a conflict or failed checks with no repair left |
| Finish it by hand | Always | `review_not_settled`, `merge_refused`, `ambiguous_delivery_pull_requests` |
| Leave it | Always | Never |

Answer it with `orbit decision answer` or on the operator's dashboard. The answer
records the choice and completes the holder. "Repair it in place" runs
`orbit.task.recover` `resume_delivery` and "Discard the candidate" runs its
`requeue` with `discard_candidate`, each through its own guards: a call a guard
refuses fails with the guard's reason and leaves the holder open. "Finish it by
hand" and "Leave it" run nothing; take the next step above yourself. The pass asks once per pull request and head: a request a decision cap
refused (five open per filer) or one that expired is raised again on the same
holder, and an answered stop never asks again on that head. It asks nothing for
`required_checks_failed` while the task holds a base hold for the head
(`pr_auto_fix_base_red`, or a `ci_base_suspect` not reclassified): the pass
reads the task's holds only, not the base branch's checks. Without a configured
human crew no holder can be filed and the stop stays an attention item. The
pass archives the holder once the delivery task leaves `review`, the pull
request closes or its head moves.

### After revoking a claimed handoff

Revoking a claimed handoff's completion authority (the dashboard's **Revoke
authority**, or `orbit task revoke-handoff <handoff-id> --candidate <commit> --base <commit> --reason <reason> --request <key>`)
cannot be undone, and nothing lands that handoff afterwards. Its
claim stays `handed_off` and keeps the task in `review`, so **Approve** and a plain
status write are both refused. The owner console's authority line names the way
out:

- If the handoff's pull request merged outside Orbit, `orbit task settle-merged
  <task-id>` (or the next `orbit run auto` pass) settles the task. It must be
  exactly the handoff's own pull request, merged into the handoff's landing
  branch and naming the task. One owner store write ends the claim as `revoked`
  and moves the task `review → done` with the usual landing note. The write grants
  no completion authority, records no merge intent or landing attempt, and leaves
  the revoked request revoked.
- Otherwise, recover the claim from the dashboard's claim panel (**Recover
  claim** with a target status: `blocked`, `backlog` or any other status the
  task lifecycle allows), or with `orbit task recover-claim <claim-id> --phase <phase> --status blocked --reason <reason> --request <key>`
  (or another `--status`).

An unmet-criteria hold still refuses that settlement, and stopped or revoked
`handed_off` claim settlement observes no post-handoff evidence and records no
criterion met. While the newest report names any unmet or partial criterion
(including one with `owed_to: "merged"`) or cannot be read, even the revoked
handoff's exact merged pull request stays in `review`. Recover the claim
instead: `orbit task recover-claim <claim-id> --phase handed_off --status done`
accepts the shortfall (or an unreadable report); `--status blocked` or
`--status backlog` follows it up (or diagnoses an unreadable report).

Settlement is refused, with the reason, while an owner landing job still carries
the handoff (its attempt is `dispatched`) or a merge intent is unresolved. It is
also refused when the handoff's pull request is unmerged or merged into another
branch, or when only some other pull request merged. A handoff whose authority was
never revoked is refused too: ordinary approval (`orbit task update <task-id>
--approve`, dashboard **Approve**) is refused while its `handed_off` claim still
protects the task. The owner's landing job completes that handoff; to withdraw
it instead, revoke its authority and then recover the claim.

### After recovering a refused follower handoff

A refused follower handoff may have recorded no delivery PR on the owner. If an
operator then rebased and merged that PR, first recover the stopped claim to
`blocked` with `orbit task recover-claim`. In the owning checkout, settle it with:

```bash
orbit task settle-merged <task-id> --recovered-claim <claim-id> --pull-request <number> --published-head <full-original-commit>
```

Use the follower's original published candidate for `--published-head`, before
the operator's rebase. This is an explicit operator attestation when the refused
handoff left no owner-held candidate. The owner reads the PR's merged head and
merge commit from the forge, verifies its delivery branch, task identity and
delivery author, and requires a merge into the original admission's landing
branch. A missing or expired receipt, a later claim, a live run, a dispatched
landing attempt, unresolved merge intent or an owed post-deploy criterion refuses
settlement. Existing preserved or accepted candidate evidence must agree with
the supplied PR, branch and original head.

History records the merge commit and both heads as `operator-rescued`, labeling
the original head `operator-reported`. The task reaches `done` without `--force`;
the recovered claim stays `revoked`. The follower's next settlement delivery sees
that ended claim before observing the obsolete PR head, closes its local pending
record with one warning, and does not retry it on later passes.

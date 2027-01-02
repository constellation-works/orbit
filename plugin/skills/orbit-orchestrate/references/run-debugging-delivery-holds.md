# Interpret delivery-refusal holds

## Contents

- [Delivery-refusal holds](#delivery-refusal-holds)
- [Read the code on a run](#read-the-code-on-a-run)
- [Codes and next steps](#codes-and-next-steps)
- [Start a new attempt](#start-a-new-attempt)

## Delivery-refusal holds

A fail-closed delivery decision ends the run `held`, never `failed`. The code
comes from a typed refusal, not diagnostic wording: read the code, not the
message. Retry, step recovery, final recovery and the failure handoff do not
run. The refusing action keeps its task transition and landing evidence; run
finalization leaves task status alone. Gate and auto parents pass a held child.
History lists the run `held`; reliability counts it as held, outside the
failure rate.

### Read the code on a run

```bash
orbit run show <run_id> --json
orbit run history --json
```

Run-show gives the code in the `run` object's `error_code`, what it means in
one plain sentence in `error_sentence`, detail in `error_message`, and `held`
in `run.state`. `error_sentence` is null for a code Orbit does not define and
for a failure without a code; read `error_message` then.

### Codes and next steps

Resolve the named refusal before a new delivery attempt; [Start a new
attempt](#start-a-new-attempt) says how for a task in `review`. Among delivery
holds, generic `orbit job resume` admits `operator_stopped`,
`delivery_forge_observation_unavailable`,
`delivery_check_evidence_inconclusive`, `delivery_merge_quota_unsent`,
`base_chase_exhausted`,
and local `review_budget_exhausted` (after an operator review reset). It never admits an explicit source-repair run.

When a held or review PR's red checks come from a base failure the base has
since fixed, an operator can refresh its head onto the base tip instead of
repairing the candidate:
[refresh a held or review pull request](loop-stalled-prs.md#refresh-a-held-or-review-pull-request).

The drain's auto-fix pass and the dashboard's **Fix PR** skip a task tagged
`no-auto-approve` (`opted_out`: a person decides its delivery), a PR Orbit did
not open, a task bound to another machine's run and a task a `completion.hold`
rule keeps in review. For those tasks every "auto-fix pass" step below never
happens; take the manual route.

Under an `--auto-fix` drain, a later pass (or the dashboard's **Fix PR**) hands
a `review` task held on a code marked *auto-fix pass* back to its completion
step, at most 3 times per PR, head and code, with growing waits. Once spent, the
pass lists the task under `auto_fix.skipped` with the hold code as reason; the
next step is yours.

Below, *green* means the published head, or a head from an Orbit-audited clean
base refresh of it, reports green required checks, or the forge confirms the
base has zero required status checks.

| Code | Decision | Next step |
|---|---|---|
| `delivery_head_changed` | The PR reports a head other than the one this run published, or a direct remote-branch read finds the published branch missing or at a different SHA—even while PR metadata still reports the expected head. A Git transport/read error is not evidence of branch movement and remains an unheld failure. | With an `auto_fix_stopped:` diagnostic, an `--auto-fix` pass (or **Fix PR**) hands the leaf back to completion once *green*. Otherwise, if the current head is neither the published head nor its audited refresh, compare it with the published candidate, then re-ship it. |
| `delivery_evidence_stale` | Pinned delivery identity is missing or unconfirmable, or merge evidence conflicts. Owner landing also records a stop and keeps the candidate in review when its recheck of verified `already-landed.json` finds a task scope mismatch (`already_landed_unverified: task scope changed at scope.<field>`). At the implement-side commit, that scope check holds when only comments were appended after capture. Other scope mismatches at commit fail the step. | For stale already-landed scope, revalidate against the current task and hand off again. *Auto-fix pass:* completion re-reads its pins. Once spent (or for a `no-auto-approve` task), re-establish the pinned identity, confirm merge evidence, then **land** the open PR if it is merge-ready, **settle** it if merged, else re-ship. |
| `delivery_repair_dispatched` | A repair was already admitted for the blocked head: a duplicate `--auto-fix` admission observing a possibly still live earlier run's repair; an in-budget check repair whose recovery was unsuccessful or whose decision admits no retry; or a no-edit repair whose one unchanged-head rerun is spent in CI history (nothing is rerun or refreshed). Not this hold: a clean no-edit repair (its failed checks rerun once on the unchanged head first); a scope or ledger refusal of a repair’s edits, commit or no-edit rerun record before the retry (fails the step); a check repair with no `step_failure_recovery` to route to (`delivery_check_repair_activity_absent`, no recovery ran). When the no-edit rerun failed again, completion first tries one base refresh ([A failed no-edit rerun](run-debugging-no-edit-rerun.md#a-failed-no-edit-rerun-refresh-before-hold)). Still `running` after it: pending recovery. `held` with this code: confirmed, and the reason says whether the refresh was refused or not attempted. | *Pending:* do not push or start an attempt; a new head is refused as `delivery_head_changed`. *Confirmed:* with `auto_fix_stopped:`, an `--auto-fix` pass (or **Fix PR**) hands back once *green*. With an unrepaired `pr_auto_fix_check_repair:` hold lacking `auto_fix_stopped:` or a post-recovery `pr_complete` wrapper, a pass (or **Fix PR**) retries through the per-PR ledger while blocker and budget remain, hands back once *green*, or reports `budget_exhausted` or a policy skip with budget left. Otherwise follow that section. Let a running repair finish, then inspect the hold reason and any recovery attempt. Rerun spent and checks still failing: repair, publish a new head, re-ship. Recovery unsuccessful, rerun not spent: configure `step_failure_recovery` if missing; a new authorized run can use remaining per-PR budget on the same head, or repair and publish a new head. |
| `delivery_pr_draft` | The PR is still a draft. | Mark it ready for review, then re-ship. |
| `delivery_pr_closed` | The PR closed unmerged. | Reopen it, then re-ship; for a new PR or a PR that stays closed, move the task to `backlog` with `--discard-candidate` (see below), then `orbit run ship`. |
| `delivery_task_not_promotable` | The task's status refuses promotion. | Move it to `backlog`, then re-ship. |
| `delivery_landing_conflict` | Landing needs a conflict repair, fresh validation and a new handoff. | Repair, revalidate, hand off again. |
| `delivery_completion_conflict` | Completion found the PR branch in merge conflict with no authorized repair (no recovery checkpoint, or the one conflict refresh already ran). The task stays in review. | Repair the conflict, or rebase onto the base and push, then re-ship. |
| `delivery_merge_in_progress` | GitHub has a merge in flight; landing's allowed read-only observations never saw the pinned head merged. The run holds and sends no other merge. | Check the PR on the forge. If merged, retry landing so merged evidence completes the handoff. Send no merge while one is in progress. Not handed back to completion. |
| `delivery_task_held` | A delivered task carries a hold, so nothing merged. | Wait for the hold's owner; never release another's hold to get a merge. Under an execution claim only the operator can set or release it; ask them. After the release a single-task PR or accepted handoff lands on the owner's next pass; `orbit job resume` refuses the held run. A person finishes a batch (review and merge the PR, `git fetch`, then `orbit task update <task-id> --approve` for each task) or a local delivery (merge the run's branch into the base, move the task to `review`, approve it). An operator source repair needs a new request. **No hold to wait for:** the same code means the delivery run could not be read, has no record on the landing host, belongs to another host, or records and binds no task; the refusal says which, and a release does not help. If a read failed, restore access; the owner's next pass or the same **Approve and land** answer can then go on. Otherwise a person checks that no task in the delivery has a hold and merges it: for a pull request, on the forge, then `orbit task settle-merged <task-id>` for each task; for a local delivery, as above. Landing an accepted handoff never reads the run, so another host's run is no reason to merge a follower's handoff by hand. |
| `delivery_merge_quota_unsent` | The host's GitHub quota guard refused a merge before sending; the hold names the exhausted resource and reset time. The candidate stays in review; task history records the unsent request. Earlier sent or uncertain attempts keep their provenance. | After the reset, once capacity returns, run `orbit job resume <run_id>` for an eligible ordinary owner delivery. A resident with recovery authority can also resume an eligible authenticated core-quota hold. Completion re-reads the PR, required checks, review and merge policy before requesting a merge on the same reviewed head. An early retry or continued exhaustion holds again. For an explicit source-repair run, generic resume is refused. After the reset, inspect the run and submit a new explicit source-repair request if it published a new head, review and merge it and settle the task, or explicitly discard the candidate. Replaying the original request key returns the stopped run. |
| `delivery_requirements_unsatisfied` | Required reviews or checks unsatisfied, none failed. Pending-only owner landings keep waiting within their check-wait budget; non-auto-fix completion with readable policy holds even when only a non-required check runs. Neither pinned nor unpinned completion arms auto-merge while waiting on pending checks: all runs wait for checks and merge synchronously once mergeable. With unreadable policy, non-auto-fix completion re-polls up to four polls without arming auto-merge. | Satisfy the named gate. A stopped authorized owner landing with typed `waiting_gate` evidence resumes automatically once a fresh observation confirms the gate cleared, at most three ordinary retries with 60/120/240-second minimum backoffs; explicit retries count (a `task_held` wait spends no retry and clears without backoff, though the reservation guard still applies). When reservation history is unreadable, the sweep immediately parks the automatic retry regardless of `waiting_gate`. When a readable bounding persisted base-update reservation (such as `absent_emission`; `base_inherited_refresh`, `inherited` and `auto_fix_landed` keep their own rules) has expired, the sweep also skips waiting-gate retries regardless of `waiting_gate`, unless a readable forge status shows the PR merged past that reservation's head (allowing a readback attempt to settle it). While parked, inspect the PR and reservation before explicit recovery with `orbit task recover-claim`. Use **Try landing again** or `orbit task retry-handoff` for other stops and after the automatic budget. *Auto-fix pass:* a held delivery leaf goes back to completion; other deliveries: **land** the PR once the gate is satisfied and it is merge-ready, else re-ship. |
| `delivery_base_checks_pending` | Failed checks are inherited from, or suspected to affect, the base, whose own result comes before candidate recovery. Under `--auto-fix`, it also ends a wait for another pull request's shared repair of the same failure when the completion deadline passes. | Wait for the base's result (or the leading shared repair); run no candidate recovery first. *Auto-fix pass:* completion re-reads the base, or skips as `shared_repair` while the leading repair is still live before handing the head back once it ends. |
| `delivery_candidate_rerun_pending` | The owner landing reached its deadline while observing a CI rerun it had reserved on the candidate. The stop records `waiting_gate: candidate_rerun_pending`, and the candidate stays in `review`. | Not an auto-fix pass code: an `--auto-fix` pass or **Fix PR** does not hand it back. The owner sweep retries it without an operator once the verified PR head is mergeable and its required and owner-owed checks pass, even while base CI stays red, within its three automatic retries. After those are spent, use **Try landing again** or `orbit task retry-handoff`. Do not resume the run or re-ship it. |
| `delivery_completion_budget_expired` | The completion budget expired unconfirmed; the PR was last seen unmerged and the task stays in review. Forge auto-merge that was already enabled (a hold does not cancel it; completion newly requests no auto-merge) or another actor may have merged since: the forge is authoritative. | *Auto-fix pass:* back to completion with a fresh budget. Otherwise, or once spent, check the forge: merged, **settle**; open and merge-ready, **land**; else re-ship. |

Genuine no-change evidence (`no-diff.json`) has its own verifier at commit and
owner landing. It checks the task ID, run lineage, tested head and validation
logs without comparing task scope or comments.

### Start a new attempt

A task in `review` cannot be shipped again as it is. Checked against the code:

- `orbit run ship <task-id>` admits only `backlog` and `in-progress`;
  `--complete` sets the completion policy, not admission, so it refuses a
  `review` task too.
- `orbit task requeue` refuses a task not `blocked`, naming the move below.
- For held runs, `orbit job resume` admits `operator_stopped`,
  `delivery_forge_observation_unavailable`,
  `delivery_check_evidence_inconclusive`, `delivery_merge_quota_unsent`,
  `base_chase_exhausted`, and local `review_budget_exhausted` (after an
  operator review reset). Generic resume refuses explicit source-repair runs
  for every code in this list.

**Re-ship** a `review` task:

```bash
orbit task update <task-id> --status backlog
orbit run ship <task-id>        # add --complete for it to merge too
```

The move to `backlog` authenticates the published PR as `orbit task requeue`
does and refuses, writing nothing, when it cannot (closed PR, moved head,
required checks not green, specification changed). Then discard the candidate
instead: `orbit task update <task-id> --status backlog --discard-candidate`
closes its open PRs and the next run implements fresh. An explicit `run ship`
ignores `no-auto-approve`.

Two shorter routes, when the PR is the deliverable:

- **Land** a still-open, merge-ready PR: MCP `orbit.workflow` action `land` with
  `task_id` (`orbit tool run orbit.workflow --input '{"action":"land","task_id":"<task-id>"}'`;
  operator authority, MCP and tool runs only). It starts no run: it reads the
  required checks, merges at that head and settles the task to `done`, or
  refuses with `task_landing_refused`.
- **Settle** a PR merged by hand: `orbit task settle-merged <task-id>`.

Check, repair and source holds are in [run-debugging-delivery-holds-checks.md](run-debugging-delivery-holds-checks.md).

# Operator attention: review waits

Review waits: `review_waiting`, `review_delivery_stalled` and `merge_settlement_refused`. The other attention kinds are in [attention-kinds.md](attention-kinds.md).

## Review waits

`review_waiting` also lists a `review` task, checked in order: a newest delivery run ended `held` on a `delivery_*` refusal, unless history after that run finished records that its candidate was discarded, that the task was requeued, or that a claim was handed off (that local refusal is then ignored), else a current `completion.hold` rule, else a current unmet-criteria hold. Each yields an item even without a settled review certificate.

A live newest delivery run (`pending`/`running`/`retrying`) suppresses `delivery_hold`/`completion_hold` checks (`current_review_hold` returns no hold) but not a separately checked unmet-criteria hold. A `review` task with no hold and no settled certificate awaiting approval/reset yields no `review_waiting` item.

`detail.waiting_on` is `delivery_hold`, `completion_hold` or `unmet_criteria_held`.

A delivery hold names `detail.code`, the PR (`detail.pr_number`/`refs.pr_number`), and the run (`detail.run_id`/`refs.run_id`).

For `delivery_forge_observation_unavailable` or `delivery_merge_quota_unsent` on a run without explicit source-repair admission (`__source_repair`), an operator reader gets `next.tool` `orbit.run` `resume` with `input` `{action: "resume", id: <run>, workspace: <ws>}`.

For delivery holds requiring run inspection, an operator reader gets `next.tool` `orbit.run` `show` (`orbit --workspace '<ws>' run show <run>`) with `input` `{action: "show", id: <run>, workspace: <ws>}`. For run actions, other readers get the operator command and summary without tool or input.

An explicit source-repair run cannot resume. Follow its one-attempt guidance.

For `delivery_task_held`, check `reason`; release only when due. Unclaimed tasks offer `orbit.task.update` (`hold: {}`). Claimed tasks refuse even operator MCP; ask the operator to run `orbit --workspace '<ws>' task update <id> --release-hold` alone on the owner.

If the read failed, restore access. With no hold, inspect the run; an authorized single-task PR or handoff retries on the next eligible pass (fresh checks, reservation guard). Never resume the held run.

A completion hold names `detail.rule`, `detail.field`, `detail.pattern`, and `detail.matched`; `next` merges the PR and approves the task when no claim is open. On one task, a delivery hold that still stands precedes a completion hold, which precedes an unmet-criteria hold.

A local `delivery_*` refusal does not stand when history after that run finished records a candidate discard (`candidate_discarded`), a requeue (`operator_requeued`) or a claim hand-off (`claim_handed_off`). A run held after those events still reports its own delivery hold. A live newest delivery run still yields no hold, and an unreadable delivery run is still an error.

For a `completion_hold` on a pull request with an open `handed_off` claim, `next` asks the operator to review and merge it on GitHub and `also` shows the task. A non-PR/local candidate names `recover_claim` after landing.

For `unmet_criteria_held` or `approval` with an open `handed_off` claim, `next` names `orbit --workspace '<ws>' task settle-merged <id>` with `orbit.task.recover` `recover_claim` (`--phase handed_off --status done`) in `also`, or names `recover_claim` directly for a non-PR/local candidate.

For `unmet_criteria_held` whose held criteria a merge cannot discharge (an `unmet` criterion, or a `partial` with no `owed_to` or owed to `base_ci`), `settle-merged` would be refused, so `next` names that `recover_claim` directly: its `summary` names the unmet criteria, and `orbit.task.show` is in `also`.

`settle-merged` stays first when completion authority is not revoked and every held criterion is a `partial` owed to `required_checks`, `bubblewrap_tests` or `merged`. A revoked `handed_off` claim observes no post-handoff evidence, so any `unmet_criteria_held` item on it names `recover_claim` directly.

A readable unmet-criteria report names `detail.run_id`, the `partial_only`/`landed`/`excluded` flags, and `detail.criteria`; `next` inspects the hold and approves, or accepts a partial shortfall only when `partial_only && landed && !excluded` (excluded tasks keep inspect-and-approve).

When the unmet-criteria report is unreadable, the item still reports `detail.waiting_on` `unmet_criteria_held` with `partial_only`, `landed`, and `excluded` all false, omits `detail.run_id` and `detail.criteria`, and `next` inspects the task (`orbit.task.show`).

Completion and unmet-criteria holds are low severity; a delivery hold is medium. Reading attention never resumes a run, merges a pull request, or approves a task. Settled-certificate cases are unchanged: `waiting_on` `approval` (approve the review) or `review_budget` (reset the budget).

`review_delivery_stalled` lists a `review` task with an open delivery PR and no active delivery/repair run. One of these qualifies:

- An owner landing stop or recorded base-suspect/base-red hold, at once — except a standing completion hold suppresses an owner landing stop while the handoff lacks operator approval and has no unresolved merge intent.
- A conflicting PR or failed required check, 30 minutes after the later of head-ref update and last completed check on that head.
- An open PR not reported as a draft whose newest delivery run ended `cancelled` or `interrupted` without a review of that head, an active review/reconciliation run or attempt, or a task, completion or unmet-criteria hold, 30 minutes after that run finished (`detail.blocker` `delivery_cancelled`, `detail.run_id`/`refs.run_id`, `detail.run_state`).


Severity starts medium, rising on age thresholds. The item names PR, head, and blocker; its action re-dispatches stopped landing (green base) or repairs the PR. The same state feeds the board pill/banner.

For `delivery_cancelled`, which awaits `operator`, the action instead inspects the PR to review it by hand: no Orbit resume step fits a cancelled delivery before review, and `resume_delivery` starts an unnecessary source repair.

`next` advises merging only when required checks are green (none pending or unreported, whether classic protection or a ruleset requires it), GitHub reports the PR mergeable and confirms it is not a draft. Otherwise it says not to merge yet and `detail.merge_blockers` lists what is missing.

That includes a skipped or neutral required check, which `orbit.workflow` `land` refuses too, and a GitHub answer that does not say what the rulesets require, such as when a ruleset requires a workflow. The item clears when a delivery, review or repair starts, the head receives a review, the PR closes/merges, or the task leaves `review`.

`merge_settlement_refused` lists a `review` task whose delivery PR has merged but the external-merge sweep refused to settle. Within an episode, consecutive same-reason/same-head refusals dedupe; an intervening different refusal re-arms a seen one (A → B → A: three entries; an immediate repeated A: none).

`refs` carries `task_id` and `pr_number`; `detail` carries `code`
(`not_approved`, `approval_insufficient`, `unmet_criteria_held`, `unverified_merged_head` or `settlement_refused`),
`pr_number`, `head_sha` and optional `merge_commit`.

A `settlement_refused` item carries optional `detail.operator_act` when a specific operator step stands against the refusal. An unrelated active hold or open decision does not set it by itself:

| `detail.operator_act` | Condition | `next` remedy |
|---|---|---|
| `check_proof` | The reason says `required checks lack passing proof` or `lacks passing hosted checks`. | Inspect the merged PR checks (`gh pr view <pr_number> --json url,state,headRefOid,mergeStateStatus,statusCheckRollup`), with direct `orbit.task.update` (`--approve`), `orbit task settle-merged <id>` and `orbit.task.show` in `also`. |
| `completion_hold` | A current completion hold is active and the reason names it by its summary or says `The operator answers the hold:`. | `orbit.task.update` (`orbit task update <id> --approve`), or `orbit.task.recover` (`orbit task recover-claim <claim_id> --phase handed_off --status done --reason '<reason>' --request '<key>'`) when an open `handed_off` claim protects the task, with `orbit.task.show` in `also`. |
| `open_decision` | The reason says `an operator decision is still open` or `The operator answers the decision`, and a current open request awaits the operator. | `orbit.decision` `show` (`orbit decision show <decision_id>`), with allowed `orbit decision answer` commands, `orbit task settle-merged <id>` and `orbit.task.show` in `also`. |
| `review_certificate` | The reason says `the required review does not cover` the merged head. | Inspect the merged PR (`gh pr view <pr_number> --json url,state,headRefOid,mergeStateStatus,statusCheckRollup`); linking again does not clear it. Direct `orbit.task.update` (`--approve`, certifying no head), `orbit task settle-merged <id>` and `orbit.task.show` are in `also`. |
| `recover_claim` | No row above applies, the reason names `recover-claim`, and an open `handed_off` claim protects the task (for example, a matching `completion.hold` rule on a stopped or revoked handoff). | `orbit.task.recover` (`orbit task recover-claim <claim_id> --phase handed_off --status done --reason '<reason>' --request '<key>'`), with `orbit.task.show` in `also`. |
| _(absent)_ | No row above applies. | `orbit task settle-merged <id>` in `next`, with `orbit.task.show` in `also`; the item awaits `agent`. |

While `detail.operator_act` is present, `awaits` is `operator`. When it clears, for example after the decision is answered,
`awaits` is `agent`; that change re-surfaces the item under `--since`.

Severity starts at medium and follows the regular age thresholds. For `not_approved` (a session link recorded after merge), `next` suggests reading the merged head and linking it (`orbit task update <id> --delivery-pr <pr_number> --delivery-head <head_sha>`, with `orbit.task.show` in `also`).

For `approval_insufficient`, `next` matches what actually clears the refusal:

- Recorded completion hold named by `The operator answers the hold:`: the same remedy as the `completion_hold` row above (or `orbit task settle-merged <id>` once the hold is no longer active).
- Open decision: the same remedy as the `open_decision` row above (or `orbit task settle-merged <id>` once the decision is no longer open).
- Matched `completion.hold` rule: for a manual or session-linked delivery, `orbit task update <id> --delivery-pr <pr_number> --delivery-head <head_sha>`, with `orbit.task.show` in `also`. When Orbit already recorded a managed delivery (where `--delivery-pr` is refused), `orbit.task.update` (`orbit task update <id> --approve`) in `review` (or `orbit.task.recover` `recover_claim` if a `handed_off` claim is open, or `orbit.task.show` outside `review`), with `orbit.task.show` in `also`.
- Missing review certificate: the same remedy as the `review_certificate` row above.
- Any other `approval_insufficient` refusal: `orbit.task.show`, with `orbit task settle-merged <id>` in `also`.

For `unmet_criteria_held`, `next` suggests approving or accepting an eligible partial shortfall (`orbit task update <id> --approve`, with `orbit task settle-merged <id>` in `also`).

For `unverified_merged_head`, `next` suggests reconciliation on the owner (`orbit task reconcile-review inspect <id>`) for a protected stopped follower handoff, or reviewing the merged PR head (`gh pr view <pr_number> --json url,state,headRefOid,mergeStateStatus,statusCheckRollup`, approval and settlement in `also`) for an unclaimed task.

The `settlement_refused` item takes its `next` remedy from the `detail.operator_act` table above, by the cause its reason names. It clears when the task leaves `review`.

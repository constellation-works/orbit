# Operator attention: item kinds

Contents:

- [Final-recovery wait](#final-recovery-wait)
- [Open act requests](#open-act-requests)
- [Review waits](#review-waits)
- [Untriaged friction](#untriaged-friction)
- [Runtime kinds](#runtime-kinds)
- [Red CI](attention-kinds-ci.md)
- [Host, fleet and provider kinds, and memory stalls](attention-kinds-hosts.md)

## Review waits

`review_waiting` also lists a `review` task, checked in order: a newest delivery run ended `held` on a `delivery_*` refusal, else a current `completion.hold` rule, else a current unmet-criteria hold. Each yields an item even without a settled review certificate.

A live newest delivery run (`pending`/`running`/`retrying`) suppresses `delivery_hold`/`completion_hold` checks (`current_review_hold` returns no hold) but not a separately checked unmet-criteria hold. A `review` task with no hold and no settled certificate awaiting approval/reset yields no `review_waiting` item.

`detail.waiting_on` is `delivery_hold`, `completion_hold` or `unmet_criteria_held`.

A delivery hold names `detail.code`, the PR (`detail.pr_number`/`refs.pr_number`), and the run (`detail.run_id`/`refs.run_id`).

For `delivery_forge_observation_unavailable` or `delivery_merge_quota_unsent` on a run without explicit source-repair admission (`__source_repair`), an operator reader gets `next.tool` `orbit.run` `resume` with `input` `{action: "resume", id: <run>, workspace: <ws>}`.

For delivery holds requiring run inspection, an operator reader gets `next.tool` `orbit.run` `show` (`orbit --workspace '<ws>' run show <run>`) with `input` `{action: "show", id: <run>, workspace: <ws>}`. For run actions, other readers get the operator command and summary without tool or input.

An explicit source-repair run cannot resume. Follow its one-attempt guidance.

For `delivery_task_held`, check `reason`; release only when due. Unclaimed tasks offer `orbit.task.update` (`hold: {}`). Claimed tasks refuse even operator MCP; ask the operator to run `orbit --workspace '<ws>' task update <id> --release-hold` alone on the owner.

If the read failed, restore access. With no hold, inspect the run; an authorized single-task PR or handoff retries on the next eligible pass (fresh checks, reservation guard). Never resume the held run.

A completion hold names `detail.rule`, `detail.field`, `detail.pattern`, and `detail.matched`; `next` merges the PR and approves the task when no claim is open. On one task, delivery holds precede completion holds, which precede unmet-criteria holds.

For a `completion_hold` on a pull request with an open `handed_off` claim, `next` asks the operator to review and merge it on GitHub and `also` shows the task. A non-PR/local candidate names `recover_claim` after landing.

For `unmet_criteria_held` or `approval` with an open `handed_off` claim, `next` names `orbit --workspace '<ws>' task settle-merged <id>` with `orbit.task.recover` `recover_claim` (`--phase handed_off --status done`) in `also`, or names `recover_claim` directly for a non-PR/local candidate.

For `unmet_criteria_held` whose held criteria a merge cannot discharge (an `unmet` criterion, or a `partial` with no `owed_to` or owed to `base_ci`), `settle-merged` would be refused, so `next` names that `recover_claim` directly: its `summary` names the unmet criteria, and `orbit.task.show` is in `also`.

`settle-merged` stays first when completion authority is not revoked and every held criterion is a `partial` owed to `required_checks`, `bubblewrap_tests` or `merged`. A revoked `handed_off` claim observes no post-handoff evidence, so any `unmet_criteria_held` item on it names `recover_claim` directly.

A readable unmet-criteria report names `detail.run_id`, the `partial_only`/`landed`/`excluded` flags, and `detail.criteria`; `next` inspects the hold and approves, or accepts a partial shortfall only when `partial_only && landed && !excluded` (excluded tasks keep inspect-and-approve).

When the unmet-criteria report is unreadable, the item still reports `detail.waiting_on` `unmet_criteria_held` with `partial_only`, `landed`, and `excluded` all false, omits `detail.run_id` and `detail.criteria`, and `next` inspects the task (`orbit.task.show`).

Completion and unmet-criteria holds are low severity; a delivery hold is medium. Reading attention never resumes a run, merges a pull request, or approves a task. Settled-certificate cases are unchanged: `waiting_on` `approval` (approve the review) or `review_budget` (reset the budget).

`review_delivery_stalled` lists a `review` task with an open delivery PR and no active delivery/repair. An owner landing stop or recorded base-suspect/base-red hold qualifies at once, except that a standing completion hold suppresses an owner landing stop while the handoff lacks operator approval and has no unresolved merge intent; a conflicting PR or failed required check after 30 minutes from the later of head-ref update and last completed check on that head; or an open, non-draft PR whose newest delivery run ended `cancelled` or `interrupted` without a review of that head, an active review/reconciliation run or attempt, or a task, completion or unmet-criteria hold, after 30 minutes from when that run finished (`detail.blocker` `delivery_cancelled`, `detail.run_id`/`refs.run_id`, `detail.run_state`).

Severity starts medium, rising on age thresholds. The item names PR, head, and blocker; its action re-dispatches stopped landing (green base), repairs the PR, or — for `delivery_cancelled`, which awaits `operator` — inspects the PR to review and merge it by hand (no Orbit resume step fits a cancelled delivery before review, and `resume_delivery` starts an unnecessary source repair). The same state feeds the board pill/banner. It clears when a delivery, review or repair starts, the head receives a review, the PR closes/merges, or the task leaves `review`.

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

## Untriaged friction

`friction_untriaged` lists friction records still `open`, with `since` at `created_at`, low severity (medium after the first age threshold), and `next` as `orbit.friction` action `update` with `status: triaged`. Triaged and resolved records are not listed.

## Runtime kinds

Runtime kinds read stored runs without reconciliation. `run_failed` reports recent failed/timed-out/interrupted runs, suppressing attempts superseded by a newer submission of the same job/task and runs named by a blocked item; on the owner, terminal-task runs are omitted. `detail.error_sentence` says in plain words what stopped the run: the run's own step code, else the sentence of the failed child run that its run page names as the root cause. It is null when neither has a code Orbit defines.

A replica cannot read owner task status, so a failed run naming a task is still listed and `run_failed` degrades as `source_unavailable` (replica task records are not authoritative; read the owner). A failed run naming no task is not degraded for that reason.

A superseded failed PR watcher is marked `detail.superseded` and directs the reader to the current task when the owner task points to a newer verified delivery. Current-attempt and unverified run IDs retain ordinary advice. `detail.held_claim` is true only while a claim for the run is live.

`detail.claimed_leaf` is true for a claimed-leaf run, including after the claim settled as `failed`, `landed`, or `revoked`; a settled claim never presents as held. Severity is high when `held_claim` is true.

`run_stuck` detects a gone
owner before reconciliation or a run beyond its bound:

- a run declaring a deadline (a drain's stamped/extended window, or an explicit input deadline/timeout) is stuck only past that deadline plus 120 minutes, or when pipeline `updated_at`/step activity stalls for 120 minutes — a drain in-window with an advancing pipeline is not stuck, and its item names `declared_deadline` and `last_progress_at`;
- a run declaring no bound is stuck beyond 120 minutes.

It also reports a live run stalled on its own memory limit (`detail.cause` `memory_pressure`), including a claimed run on another host: [memory stalls](attention-kinds-hosts.md#memory-stalls).

Each item carries `detail.owner_liveness`: `alive`, `stopped`, or `unknown`. `unknown` means the owner cannot be judged here (foreign PID namespace, unavailable probe); it evidences neither life nor death. Cause and recovery advice are unchanged.

`detail.current_step_id`/`detail.current_step_status` name the latest recorded step and state. `current_step_source` is `step_row` (persisted row), `audit` (no row, but the lifecycle audit trail records a step; null status in flight), or `none` (nothing recorded; both fields null). No step is inferred; no step output/log text is included.

Linux uses `/proc` start identity with PID-namespace fencing; macOS uses libproc with a bounded `ps` fallback. Unavailable identity is not proof of death; the age bound still applies. Active runs remain visible beyond the 48-hour failure window.

`claim_stale` uses owner-side claim inspection and says “possibly stale”: reservation expiry, a missing/terminal local bound run, unresolved merge intent, or invalidated landing are diagnostics. A remote run missing locally proves nothing.

When the reservation expired but the bound run is known alive (`detail.run_alive`), `next` inspects the run and offers no recovery.

Otherwise, recovery advice uses `orbit.task.recover` `recover_claim` (`claim_id`, `workspace` known); `needs` declares `reason`, `request_key`, `expected_phase`, and a lifecycle-allowed `status` (e.g. blocked/backlog). Read `detail.phase` and inspect the claim first.

The summary names who may call it: an operator, or a resident cycle holding `recover` after reservation expiry with no live run on the claiming host. Attention never executes recovery/resume/cancellation; generic resume advice keeps ordinary admission guards.

Host, fleet and provider kinds are in [attention-kinds-hosts.md](attention-kinds-hosts.md).

## Final-recovery wait

`final_recovery_wait` reports a backlog task held after final recovery; detail names the condition, wait reason, and expiry. Admission resumes when the dependency is done or base required checks pass, or (`provider: <name>` waits) any provider hold/outage ends and no live gating usage limit holds the provider (clears at reset or on a below-limit reading). A standing wait contributes no decision request.

## Open act requests

`act_open` reports one item per open `act_request` decision on every registered host (derived on each workspace owner like other task-level kinds, never duplicated as `decision_open`). Each carries `refs.decision_id`, holder `refs.task_id`, `detail.gate` (`act_request`), `detail.act_count`, and optional `detail.filer`.

Severity is high (`authority` tier). `next` links to `orbit.decision` `show` (`orbit --workspace '<ws>' decision show <id>`) so the operator inspects Orbit's card before answering, with allowed answers in `also`. It clears when the request is answered, superseded, or expired.

`act_failed` reports an act request a pre-approved `[[acts.allow]]` line settled with no press (`act:allow`) whose run failed, timed out, or ended without an outcome. It carries `refs.decision_id`, `detail.entry`, `detail.words`, `detail.state` (`failed`/`unknown`), and, when the run started, `detail.run_id` and `detail.code`. Severity is high; `next` is `orbit decision show <id>`. The item stays while its holder task is open.

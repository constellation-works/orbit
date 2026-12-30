---
id: RB-18-stuck-job-runs
type: runbook
summary: Inspect a stuck, interrupted, failed, or held Orbit job run, interpret its state, and choose the right recovery runbook.
reader: "an operator facing a stuck, interrupted, failed, or held Orbit job run"
question: "how do I inspect a stuck or held job run and pick the right recovery runbook?"
tags: [operations, jobs, runs, recovery, debugging]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**", "crates/orbit-runtime/src/stored/audit/run/trail.rs"]
related_features: [activity-job, auditability]
related_artifacts: [ORB-10070, ORB-10496, ORB-10801, ORB-17179, ORB-18166]
last_validated: 2026-12-09
created_date: 2026-07-16
---

# Recover Stuck Job Runs

Inspect the run first, read its state and failure details, and pick the matching recovery runbook below. Use this runbook when a run stays `pending` or `running`, a worker dies, or a `failed`, `timeout`, `interrupted`, or `held` run needs recovery.

```sh
orbit run history --limit 20        # recent runs; add -j <job_id> to filter
orbit run show   <run_id>           # per-step state table
orbit run logs   <run_id>           # raw stdout/stderr blobs (agent steps)
orbit run events <run_id>           # audit events for the run
orbit run trace  <run_id>           # parent/child event tree
```

**On this page**

- [Inspect the run](#inspect-the-run)
- [Choose a recovery runbook](#choose-a-recovery-runbook)
- [Interpret run states](#interpret-run-states)
- [Read `orbit run show` output](#read-orbit-run-show-output)
- [Read `orbit run settlements` output](#read-orbit-run-settlements-output)
- [A submitted run outlives its command](#a-submitted-run-outlives-its-command)
- [Historical agent invocations](#historical-agent-invocations)
- [Verify the recovery](#verify-the-recovery)
- [Moved sections](#moved-sections)

## Inspect the run

`orbit job` manages job definitions plus resume and replay. `orbit run` is the run observability surface.

A **job run** is one execution of a job or workflow. Its **worker** is the detached OS process running it.

**Warning — check the worker before changing state.** Before changing run state, confirm the recorded owner PID and whether that exact process is still alive. A long-running run is not necessarily stuck.

### Read provider stderr tails

When a provider exits unsuccessfully without a more specific diagnostic, the step error is `cli subprocess exited with code N`. It is followed by `stderr tail:` and the last four non-empty stderr lines.

The tail is redacted and capped at 1024 characters, plus a truncation indicator. It is context only: typed failure markers or check-repair phrases quoted in it do not change failure classification, recovery, incident grouping, or claim settlement. Use `orbit run logs <run_id>` for the full captured output.

### Wait on a run with `--wait`

`orbit run job`, `orbit run task-pilot`, and `orbit job resume` accept `--wait`. The default wait deadline is 3600 seconds. `--timeout-seconds` overrides it with a value from 0 to 86400 and requires `--wait`.

If the deadline expires, the CLI exits 1 and reports `wait_timeout=true` alongside the run's actual `state` in both text and JSON. The run continues independently. Inspect the reported run ID before resubmitting work.

A run whose own execution ends in `timeout` retains that state, and its JSON `wait_timeout` is `false`.

## Choose a recovery runbook

After inspecting the run, find what you see in this table and follow that runbook.

| What you see | Runbook | First command |
| --- | --- | --- |
| Run stays `pending` or `running`, agent blocked on stopped descendant, or worker died (`interrupted` / `operator_stopped`) | [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md) | `orbit run cancel <run_id> --confirm --reason "operator stopped this delivery"` |
| Run ended `interrupted`, `failed`, `timeout`, or resumable `held` (`delivery_forge_observation_unavailable`, `delivery_merge_quota_unsent`, `operator_stopped`), or needs a full replay | [Resume or replay a stopped run](./RB-26-resume-and-replay-runs.md) | `orbit job resume <run_id>` |
| Failure handoff opened a `[BLOCKED]` PR, escalated run published its own green PR, or transient lock blocked delivery | [Requeue a blocked task onto its published candidate](./RB-27-requeue-published-candidate.md) | `orbit task requeue <task-id> --reason '<why this candidate can continue>'` |
| Open PR from a kept inline failure, successful unmerged run, or held run needs explicit source edits or bounded rework | [Repair or rework a published pull request](./RB-28-source-repair-published-pr.md) | `orbit tool run orbit.run --input '{"action":"resume","id":"<run-id>","source_repair":{"action":"inspect","task_id":"<task-id>"}}'` |
| Source-repair reservation was stranded before admission, or a published source repair was cancelled, superseded, or footprint-held | [Recover a stranded or cancelled source repair](./RB-29-source-repair-recovery.md) | `orbit tool run orbit.run --input '{"action":"resume","id":"<run-id>","source_repair":{"action":"inspect","task_id":"<task-id>"}}'` |
| Task or delivery held for `baseline_red`, `provider_backoff`, `provider_limit`, or `[forge_unavailable]` | [Recover tasks held for a red base, provider, or forge](./RB-30-environment-and-provider-holds.md) | `orbit run readiness --json` |
| Task held for `owner_signoff_required`, `task_blocked_by_agent` (uncommitted worktree), or `landing_review_gate_settle` escalation | [Recover tasks held for owner sign-off, blockers, or landing review](./RB-31-operator-decision-holds.md) | `orbit run show <run-id> --json` |
| Delivery leaf died after opening its PR, or an open PR went red or conflicted with no live run watching (`auto_fix_stopped`) | [Recover an unwatched, conflicting, or red delivery pull request](./RB-32-unwatched-delivery-prs.md) | `orbit run show <drain-run> --step adopt_orphans --json` |
| Delivery PR merged outside Orbit, green PR has no watcher left to merge it, or claimed handoff was revoked/recovered | [Settle or merge an orphaned delivery pull request](./RB-33-settle-merged-delivery-prs.md) | `orbit task settle-merged <task-id>` |

## Interpret run states

A job run follows this state path, plus transient `retrying` and step-level `skipped`:

```text
pending → running → success | failed | timeout | cancelled | interrupted | held
```

A `held` run is resumable through its specific recovery path; it is not an ordinary failed terminal run.

`interrupted` means the run was orphaned: its owner process died through a crash, `SIGKILL`, or reboot without finalizing the run. A job that genuinely failed is `failed`; `interrupted` means the worker died.

### Setup errors and final bookkeeping

Setup errors after a run starts, including a replay input naming a crew that no longer exists, finalize the run as `failed` with the setup diagnostic.

Once execution succeeds, failures saving the final pipeline snapshot or step summary are logged as best-effort bookkeeping. The run still reaches `success`, though its summary may be incomplete. The terminal-state write remains required.

### Origin unavailable at `worktree_setup`

When `worktree_setup` cannot reach `origin` before admitting tasks, the run is held as `delivery_origin_unavailable` only while every task is still in `backlog`. A bounded origin probe also confirms transport failure before a fetch-lock timeout is held.

Authentication, permission, and missing-ref errors remain failures. Once `origin` answers, admit the same backlog task through a new run; do not resume the held run.

If a task is already in progress, ordinary run failure handling applies instead of leaving an unresumable hold. For a **claimed leaf** (a per-task run a follower host pulled from an owner), claim settlement applies.

### Undelivered dependency at `worktree_setup`

The same rule holds `worktree_setup` as `delivery_dependency_not_delivered` when a dependency is `done` without its commits on the base. That happens, for example, after a forced `done` before its pull request merged.

Backlog selection also withholds that task as `dependency_not_delivered`. Merge the dependency's pull request; the next admission runs the task. A task already in progress still fails.

### Completion and owner-landing holds

Completion and owner landing also end `held` on typed parked decisions. Their `delivery_*` diagnostic codes are listed in [delivery refusals](../config/30-validation-holds.md#delivery-refusals-are-held).

Common parked cases include:

- a reported head changed, a repair is already dispatched, the pull request is draft or closed, or the task refuses promotion;
- owner landing needs a validated conflict repair, or required reviews or checks are unsatisfied without a red check;
- `delivery_evidence_stale`: owner landing found a scope mismatch when rechecking verified `already-landed.json` evidence, so the candidate stays in `review`. At the implement-side commit, that report holds when only comments were appended after capture. Other scope mismatches at commit fail the step;
- `delivery_completion_budget_expired`: the completion budget expired while the task stays in `review` and the pull request was last seen unmerged; or
- `delivery_base_checks_pending`: failed checks need the base's own result before candidate recovery can proceed.

If the run verified genuine no-change evidence (`no-diff.json`), check the task ID, run lineage, tested head and validation logs. That verifier has no captured-scope or comment comparison at either step.

When `delivery_completion_budget_expired` occurs, the pull request may have merged since the run's last check, through forge auto-merge that was already enabled (a held run does not cancel it, and completion newly requests no auto-merge) or another actor. Check the **forge** (the hosted Git service).

### Candidate resume holds (`delivery_source_repair_decision`)

`candidate_resume` holds as `delivery_source_repair_decision` when a published candidate needs an operator to inspect explicit source repair or discard the candidate:

- no unique requeue binding, or a publication that predates the current binding;
- a pushed head that is not the reviewed publication head, or a retained local branch that moved; or
- a source that is not an exact owner-local single-task execution, or is live, discarded, changed, or lacks an applied requeue.

The refusal message is unchanged and names that next step. A task the run left `in-progress` is blocked under that message; a task in any other status stays as the refusing action left it. The blocked-task recovery backstop does not act on that block. The hold does not requeue, discard, or resume.

Untrusted publication preservation, a missing operator reservation, a changed remote or pull-request identity, and `source repair refused: local identity missing` still fail the run.

The task keeps the state the refusing action left it in, and gate or auto parents pass the held child. Missing or contradictory evidence and red candidate checks still fail.

### Forge-read and check-evidence holds

In auto-fix's primary observation, a permanent required-check evidence read failure, including a credential or permission refusal, holds as `delivery_check_evidence_inconclusive` before or after a completion mutation. It admits neither a repair agent nor a merge. A credential or permission refusal on the auto-fix base-tip or repair-admission recheck of required checks is instead an unheld `auto_fix_stopped` failure.

Permanent forge-read failures at other boundaries, including non-transport subprocess timeouts, remain failures. Eligible transient transport failures may use the [read-only recovery](./RB-26-resume-and-replay-runs.md#an-unchanged-published-completion-observation).

Completion's primary read transport failures that outlast its bounded retries hold as `delivery_forge_observation_unavailable` before a merge request is sent. The same hold applies after a completion rebase or a local base-refresh merge without a merge request, when the read may need to reconcile a branch that already changed.

In completion's primary observation, after a merge mutation in this invocation, or recorded merge, auto-merge, or unclassified completion-mutation provenance, a transient auto-fix required-check read holds as `delivery_check_evidence_inconclusive`. Failures at other post-merge-mutation observation boundaries remain failures.

The auto-fix base-tip comparison and repair-admission recheck of required checks is a separate route. A transient transport error or throttle that persists through the provider's bounded retries holds as `delivery_forge_observation_unavailable`, keeping a local `core` quota hold when one applies, with or without mutation provenance. An empty, truncated or unparsed answer that persists holds as `delivery_check_evidence_inconclusive`. No in-run observation retry follows, and the next auto-fix pass hands it back to completion.

### Resume eligibility across holds

Resolve outstanding decisions before a new delivery attempt. Use `orbit job resume` for a refused push, an unavailable forge, inconclusive check evidence, an unsent merge after quota returns, an exhausted base chase, a reset review budget or a host-manager stop. See [which holds allow resume](./RB-26-resume-and-replay-runs.md#check-that-the-runs-state-allows-a-resume) for conditions and exceptions.

## Read `orbit run show` output

This is the field reference `orbit run show --help` used to carry.

JSON shape:

```json
{"run":<job-run>,"pull_claim":<claim|null>,"crew_window":<window|null>,"claimed_leaves":[<leaf>],"refused_settlements":[<refusal>],"pull_occupancy":<occupied-and-reviewing|null>,"pull_breaker":<breaker|null>,"catalog_layers":[{"reference":"job:…|activity:…","layer":"workspace|shipped|plugin:<ns>|explicit","shadows":[…]}],"pipeline_state":<state|null>,"steps":[<step>],"steps_source":"record|audit","provider_processes":[{"pid":...,"liveness":"alive|exited|unknown","stopped_descendants":[...],"blocked_on_stopped_descendant":<descendant|null>,...}]}
```

With `-s`:

```json
{"run_id":...,"job_id":...,"step":<step>,"step_output":<json|null>}
```

### Run, review layer, and checkpoints

- `.run.state`: the `State:` line above, not a top-level `.state`.
- `.run.review_layer` (the `Review:` line): the before-landing review layer captured at submission, `{"timing":"none|before-pr|before-landing","source":...}`. `source` is `run-option` when `--review` added it, `claim` for a claimed leaf, or the deciding policy layer; absent if none was captured.
- `.pipeline_state`: the **checkpoint** document (saved step results), or `null` when none is kept.

A run that ended `success` or `cancelled` cannot be resumed by `orbit job resume`. So `.step_output_pointers` maps each step index whose output `.pipeline` holds to the JSON pointer of that entry, in place of its `.step_outputs` copy.

Fix PR is the one exception: it can resume a review delivery that ended `success`. Its resumed run copies those outputs back into `.step_outputs` and has no `.step_output_pointers`.

### Steps, catalog layers, and lock waits

`.steps` are the steps this view renders, and `.steps_source` says whether they came from the run record (`record`) or its audit trail (`audit`).

The `#` column of the table is one-based and `Duration` is human-readable (`3h 39m 51s`). `.steps[].step_index` stays zero-based and every duration stays in milliseconds.

A step from the audit trail is numbered in the order steps started. That is not the position `.pipeline_state.step_output_pointers` and `.step_outputs` key by when an earlier step was skipped (by `when:` or by resume). `-s` reads that step's output by its id, not by index.

A run whose record holds only a run-level step (an interrupted run's) shows its audit steps instead. The `Catalog:` lines name only layers other than `shipped` unless `--verbose` is given; `.catalog_layers` always lists every reference.

Step records expose `lock_wait_ms` for file and store mutex acquisition inside the synchronous leaf. Positive waits appear in the step table and detail; historical steps have `null` timing. Child-process waits are excluded.

### Provider processes and stopped descendants

An `Agent:` line marked `blocked=stopped-descendant` (`.provider_processes[].blocked_on_stopped_descendant`) is a live agent waiting on a descendant that stayed stopped past the supervisor's threshold and is still stopped.

`.provider_processes[].stopped_descendants` lists every such descendant the supervisor reported, and whether it ended it.

### Pull claim fields (`.pull_claim`)

`.pull_claim` (the `Claim:` line) names the owner task and claim a follower's claimed leaf executes. It also reports whether its outcome reached the owner, and its `failure_class` once a failure or release is recorded. It is `null` for every other run.

| `failure_class` | Effect on the owner's task |
| --- | --- |
| `candidate`, `task_input` | Blocks the owner's task. |
| `environment`, `owner_route` | Retains release evidence and holds it for an operator decision, with the leaf error in attention. |
| `operator_cancel`, `provider`, `baseline_red`, `transient`, `base_conflict` | Releases the task back to the backlog. |

### Auto-drain summary (`.drain_summary`)

`.drain_summary` is set for an auto **drain** (the coordinator loop that admits queued work) only, shown on the `Leaves:` line. A drain's own `.run.state` says the coordinator ran, not that its leaves shipped.

- Leaf counts: `admitted`, `succeeded`, `failed`, `running`, and `cancelled`.
- `held`: leaves that ended `held` with no task in review under a current hold, such as one the host manager stopped. The `held=` token appears only above zero.
- `held_in_review`, `held_in_review_by_reason`, and `held_leaves`: leaves whose task is in review under a `delivery_*` hold or current completion hold, counted outside `succeeded` and `failed`. The `held_in_review=` token and `Held in review:` lines appear only above zero.
- `failed_leaves`, and the backlog its last pass left `waiting`.
- `capacity` (the `Capacity:` line): workspace `active_leaf_runs`, `inherited_leaf_runs` outside this coordinator, and `max_active_leaf_runs`, sampled before the last admission wave.
- `resource_throttle` (the `Throttled:` line): present when host resource pressure held that pass; shown for pull drains too from `.pipeline_state.drain_last_pass`.

### Last admission pass (`.pipeline_state.drain_last_pass`)

In a pull drain, `.pipeline_state.drain_last_pass` records `last_pass_error`, `consecutive_pass_failures`, and a sticky `degraded` warning. After three consecutive failed passes, it stops admitting and keeps settling until its window closes.

A local drain records an admission pass deferred because a task-store lock stayed held past its deadline. That sets `last_pass_error_code` to `lock_busy`, and the `Admission pass deferred:` line names the holder in `last_pass_error`.

That deferred pass admits nothing and keeps the previous pass's waiting backlog with its `waiting_recorded_at`. The next pass retries after the poll interval; ten consecutive recorded deferred passes fail the drain with that error, and a pass that completes resets the count.

If SQLite also holds out the deferral or orphan-adoption diagnostic write, the worker warns and retries on the next iteration within the same drain window. The last durable diagnostic can be stale while writes are unavailable; an unsaved pass does not increment the durable counter.

Its `admission_refusal` (`.pipeline_state.drain_last_pass.admission_refusal`, the `Requests held:` line) says why the last pass requested no claim although the window was open:

| `admission_refusal` | Meaning |
| --- | --- |
| `circuit_open` | The failure breaker is open. |
| `circuit_half_open` | Waits for this drain's claims to settle before one probe claim. |
| `settlement_refused` | A non-delivery settlement was refused by the owner. |
| `delivery_settlement_refused` | A delivery settlement was refused by the owner. |
| `no_runnable_crew` | No crew is runnable in the window. |
| `host_suppressed` | The host is suppressed for this drain window. |
| `owner_busy_backoff` | A claimed leaf was released because the owner's store stayed locked. |
| Owner probe refusal | The owner refused the drain's probe request. |
| `before_pr_reviewer_unavailable` | Names review timing (before-PR or before-landing) and, for capacity backoff, when it lifts to resume requests. |

For `owner_busy_backoff`, no claim is requested for 5 minutes from when the release ended, and `.crew_window.owner_busy_backoff` names `until`. A third such episode in the window suppresses the host with `.crew_window.host_suppressed_by_busy_owner` set, whose remedy is on the owner.

### Admission pass counters (`.pipeline_state.drain_pass_counters`)

`.pipeline_state.drain_pass_counters` (the `Admission passes:` line) counts what limited every admission pass of a drain's lineage, local or pull, since `since`:

- `passes`, and `outcomes` with exactly one per pass, the first that applies in that drain's own order. A local pass records the first that applies of `admitted`, `failed`, `held`, `throttle`, `no_candidate`, `ceiling_full`, `gap_fit_held`, and `deferred`. A pull pass records the first that applies of `admitted`, `failed`, `held`, `throttle`, `gap_fit_held`, `ceiling_full`, and `no_candidate` (a stopped or otherwise unadvanced pull pass records `held` rather than `deferred`). The forecast is judged before a slot is allocated, so a pull pass with a full local ceiling and no forecast room counts as `gap_fit_held`. A full local ceiling blocks allocating a fresh pull request, so such a pass sends none. A pass that admits still probes the owner for the ship contract and reconciles existing requests before it checks the ceiling, so only an idle answer to a reconciled request can record `no_candidate`.
- `held_by_reason` and `throttle_by_resource` split those two.
- `waiting_by_reason` counts the passes in which a reason kept at least one task waiting, so its entries overlap.

The counters survive terminalization and resume. A pull pass whose window has closed only settles and is not counted.

### Pull breaker, claimed leaves, refused settlements, and crew window

`.pull_breaker` (the `Breaker:` line) is the **failure breaker** while it is open or half-open. It opens after three claims in a row settle as failures; released claims and Orbit's refusals of an implementer's handoff do not count.

It reports `failures`, their `failure_classes` newest first, `opened_at`, and `half_open_at`, when it admits one probe claim. A probe that succeeds closes it and one that fails reopens it with twice the wait. It is `null` while closed, and the text line is omitted.

A pull drain's `Throttled:` line is this host's own pressure; the owner's throttle never holds a pull claim.

`.claimed_leaves` lists a pull drain's launched leaves that are still running (the `Claimed leaves:` lines). Each entry carries its `stage`: `implementing`, or `reviewing` once in the before-landing review of its open pull request, when the drain admits a replacement beside it up to its concurrency. It is empty for every other run.

Full MCP run show/observe and HTTP run detail carry the same six pull-drain sections as CLI JSON: `pull_claim`, `claimed_leaves`, `refused_settlements`, `crew_window`, `pull_occupancy`, and `pull_breaker`. Occupancy reports `occupied` and `reviewing`, or `null` when unknown.

Unreadable sections are logged and rendered `null` or empty without hiding the run; CLI additionally warns on stderr when the checkpoint is unreadable. Recorded-only HTTP detail retains a stored breaker but leaves live sections empty.

`.refused_settlements` (the `Settlement refused:` lines) lists recorded outcomes the owner refused while still holding their claims, each with the owner's `reason`, `refusals`, `retry_after`, and `remedy`. Non-delivery refusals hold new claims, while delivery refusals hold only their own settlement. The drain retries each with backoff (at most every 15 minutes), and `orbit run auto --stop` retries it at once.

`.crew_window` (the `Crews:` lines) is a pull drain's runnable crews and the crews it excluded for its window, and is `null` for every other run:

- Excluded crews record `source` (`preflight`, `provider_unavailable`, `leaf_released`, or `provider_limit`) and `reason`.
- `auth_exclusions` records `provider`, `host`, `excluded_at`, `error_class`, `relogin_hint`, `credential_source`, and `next_probe_at`. Declared auth probes may re-admit these crews in the same window.
- A `provider_limit` exclusion, and a `provider_unavailable` one for model capacity, carry `until` (`(<source> until <time>)`) and lift automatically in the same window. Capacity backoff starts at 10 minutes and doubles with each repeat in the window, up to an hour.
- Other exclusions, provider authentication among them, last until the next drain.

A pull drain being cancelled gracefully stays `running` with `.run.drain_cancel` set (the `Cancelling:` line) until those leaves finish and settle.

## Read `orbit run settlements` output

On the owner, `orbit run settlements --json` lists the **settlements** (outcomes) claimed leaves reported back, and distinguishes a before-landing review refusal awaiting a recorded decision with `review_decision_pending: true`.

Its `kind` stays `fail` and `failure_class` stays `candidate`, so the claim remains failed and the task blocked until that decision, with no release-budget charge. Count these separately from leaf failures.

Older settlements without the flag read as `false`; absence is not evidence of a pending decision. A pending flag on any settlement other than a failed candidate stays a `failure` with reason `review_decision_pending_without_candidate_failure`.

Each settlement's typed `accounting` (`outcome`, `counts_as_failure`, `reason`) says how a failure scan counts it. Accounting changes no claim or task.

| `accounting.outcome` | `counts_as_failure` | `reason` and meaning |
| --- | --- | --- |
| `review_decision_hold` | `false` | Before-landing review refusal awaiting a recorded decision. |
| `evidence_hold` | `false` | Review released for evidence its host could not produce. |
| `operator_cancel` | `false` | Operator cancelled the launched leaf. |
| `upgrade_paused` | `false` | `upgrade_quiesce`: an Orbit upgrade paused the leaf. |
| `delivery_hold` | `false` | `delivery_stale_branch`: `worktree_setup` left a retained stale branch or untouched owner base checkout for inspection; `no_diff_expected_changed`: a tagged claim retained changes for operator correction. |
| `provider_limit_hold` | `false` | `provider_limit`: a provider release recorded a usage-limit root cause. |
| `provider_unavailable_hold` | `false` | `provider_unavailable`: a `provider` `release` with `evidence: provider_unavailable` and no `provider_limit` root code. |
| `git_object_link_hold` | `false` | `git_object_link_escape`: a `transient` release whose leaf recorded an external hard link in the executor's Git object store. |
| `policy_decision_hold` | `false` | `unresolved_policy_decision`: failed `candidate` whose `task_blocked_by_agent` root parses as that blocker kind with nonempty evidence. |
| `baseline_red` | `false` | `baseline_red`: a `release` with `failure_class` `baseline_red` and `evidence` `baseline_red`. |
| `complete_no_diff` | `false` | `final_recovery_completed`: failed `candidate` settlement with `evidence` `final_recovery` whose owning task history recorded an owner-verified `final_recovery_completed` transition for the claim's bound leaf run id. |
| `failure` | `true` | Counted leaf failure. |
| `unrecorded` | `true` | Legacy settlement recorded without typed accounting. |

Baseline-red evidence on any other settlement (a failed one, or one with a missing or mismatched kind or class) is malformed and counts as a `failure`. Unapplied, refused, escalated, or non-`complete_no_diff` `final_recovery` settlements have no matching `final_recovery_completed` history entry and stay counted as `failure`. Keep `accounting.counts_as_failure` as the typed failure test.

## A submitted run outlives its command

`orbit run job <job_id>` submits the run to a detached worker and returns as soon as it is durable [ORB-10801].

A zero exit means validation, persistence, and worker startup succeeded. It says nothing about the run's eventual outcome, which is why every submission prints the run id and the inspection commands above.

Add `--wait` to block on the run instead. That mode exits nonzero for any non-success outcome, including a `held` run, and prints the diagnostic.

A submission that reports `queued` is durable but has not started: the job is already at its `max_active_runs` limit and its worker is polling for a slot.

An unknown job or invalid asset fails during submission without leaving a startable run. If a run was persisted but its detached worker could not start, Orbit terminalizes it as `interrupted` with a startup diagnostic and worker-log path.

## Historical agent invocations

The operator invocation and explorer routes have been removed. Stored `agent_invoke_pipeline` and `agent_explore_pipeline` runs still read through `orbit run show <RUN_ID>` and `orbit run logs <RUN_ID>`.

A legacy trusted-host admission cannot authorize a new process or resume. Use a task workflow for new work.

<a id="verification"></a>

## Verify the recovery

Run `orbit run show <new_run_id>` and `orbit run events <new_run_id>`. Confirm the new attempt is linked, completed steps were skipped on resume, and the run reached its target terminal state.

Related: [Inspect the audit trail](./RB-01-audit-trail.md) · [Check Orbit health](./RB-10-health-checks.md).

## Moved sections

These sections moved out of RB-18 into their own runbooks; each anchor stays here so existing links continue to resolve.

- <a id="check-the-agent-subprocess-before-cancelling"></a>Check the agent subprocess before cancelling: moved to [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md#check-the-agent-subprocess-before-cancelling).
- <a id="understand-orphan-reconciliation"></a>Understand orphan reconciliation: moved to [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md#understand-orphan-reconciliation).
- <a id="how-the-worker-ended"></a>How the worker ended: moved to [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md#how-the-worker-ended).
- <a id="stop-evidence-without-an-exit-row"></a>Stop evidence without an exit row: moved to [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md#stop-evidence-without-an-exit-row).
- <a id="who-sent-the-signal"></a>Who sent the signal: moved to [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md#who-sent-the-signal).
- <a id="cancel-a-conclusively-stuck-run"></a>Cancel a conclusively stuck run: moved to [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md#cancel-a-conclusively-stuck-run).
- <a id="what-orbit-run-cancel-does"></a>What `orbit run cancel` does: moved to [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md#what-orbit-run-cancel-does).
- <a id="resume-from-checkpoints"></a>Resume from checkpoints: moved to [Resume or replay a stopped run](./RB-26-resume-and-replay-runs.md#resume-from-checkpoints).
- <a id="an-unchanged-published-completion-observation"></a>An unchanged published completion observation: moved to [Resume or replay a stopped run](./RB-26-resume-and-replay-runs.md#an-unchanged-published-completion-observation).
- <a id="answer-the-block-decision-of-a-held-forge-observation"></a>Answer the block decision of a held forge observation: moved to [Resume or replay a stopped run](./RB-26-resume-and-replay-runs.md#answer-the-block-decision-of-a-held-forge-observation).
- <a id="replay-from-the-beginning"></a>Replay from the beginning: moved to [Resume or replay a stopped run](./RB-26-resume-and-replay-runs.md#replay-from-the-beginning).
- <a id="requeue-a-failure-handoff-task-onto-its-published-candidate"></a>Requeue a failure-handoff task onto its published candidate: moved to [Requeue a blocked task onto its published candidate](./RB-27-requeue-published-candidate.md#requeue-a-failure-handoff-task-onto-its-published-candidate).
- <a id="an-escalated-run-that-published-its-own-pull-request"></a>An escalated run that published its own pull request: moved to [Requeue a blocked task onto its published candidate](./RB-27-requeue-published-candidate.md#an-escalated-run-that-published-its-own-pull-request).
- <a id="a-task-blocked-on-transient-infrastructure"></a>A task blocked on transient infrastructure: moved to [Requeue a blocked task onto its published candidate](./RB-27-requeue-published-candidate.md#a-task-blocked-on-transient-infrastructure).
- <a id="repair-a-kept-inline-publication-after-completion-expired"></a>Repair a kept inline publication after completion expired: moved to [Repair or rework a published pull request](./RB-28-source-repair-published-pr.md#repair-a-kept-inline-publication-after-completion-expired).
- <a id="adopt-final-recovery-edits-left-in-the-publishers-checkout"></a>Adopt final-recovery edits left in the publisher's checkout: moved to [Repair or rework a published pull request](./RB-28-source-repair-published-pr.md#adopt-final-recovery-edits-left-in-the-publishers-checkout).
- <a id="explicit-rework-of-a-successful-unmerged-publication"></a>Explicit rework of a successful unmerged publication: moved to [Repair or rework a published pull request](./RB-28-source-repair-published-pr.md#explicit-rework-of-a-successful-unmerged-publication).
- <a id="repair-a-held-runs-published-candidate"></a>Repair a held run's published candidate: moved to [Repair or rework a published pull request](./RB-28-source-repair-published-pr.md#repair-a-held-runs-published-candidate).
- <a id="a-source-repair-reservation-stranded-before-run-admission"></a>A source-repair reservation stranded before run admission: moved to [Recover a stranded or cancelled source repair](./RB-29-source-repair-recovery.md#a-source-repair-reservation-stranded-before-run-admission).
- <a id="a-cancelled-published-source-repair"></a>A cancelled published source repair: moved to [Recover a stranded or cancelled source repair](./RB-29-source-repair-recovery.md#a-cancelled-published-source-repair).
- <a id="a-task-held-for-a-red-base"></a>A task held for a red base: moved to [Recover tasks held for a red base, provider, or forge](./RB-30-environment-and-provider-holds.md#a-task-held-for-a-red-base).
- <a id="a-task-held-after-a-provider-failure"></a>A task held after a provider failure: moved to [Recover tasks held for a red base, provider, or forge](./RB-30-environment-and-provider-holds.md#a-task-held-after-a-provider-failure).
- <a id="a-task-waiting-on-a-provider-usage-limit"></a>A task waiting on a provider usage limit: moved to [Recover tasks held for a red base, provider, or forge](./RB-30-environment-and-provider-holds.md#a-task-waiting-on-a-provider-usage-limit).
- <a id="a-delivery-held-for-the-forge"></a>A delivery held for the forge: moved to [Recover tasks held for a red base, provider, or forge](./RB-30-environment-and-provider-holds.md#a-delivery-held-for-the-forge).
- <a id="a-task-held-for-owner-sign-off"></a>A task held for owner sign-off: moved to [Recover tasks held for owner sign-off, blockers, or landing review](./RB-31-operator-decision-holds.md#a-task-held-for-owner-sign-off).
- <a id="a-task-blocked-by-an-implementers-blocker"></a>A task blocked by an implementer's blocker: moved to [Recover tasks held for owner sign-off, blockers, or landing review](./RB-31-operator-decision-holds.md#a-task-blocked-by-an-implementers-blocker).
- <a id="a-delivery-held-at-the-landing-review-gate"></a>A delivery held at the landing review gate: moved to [Recover tasks held for owner sign-off, blockers, or landing review](./RB-31-operator-decision-holds.md#a-delivery-held-at-the-landing-review-gate).
- <a id="read-the-situation"></a>Read the situation: moved to [Recover tasks held for owner sign-off, blockers, or landing review](./RB-31-operator-decision-holds.md#read-the-situation).
- <a id="the-decision-rule"></a>The decision rule: moved to [Recover tasks held for owner sign-off, blockers, or landing review](./RB-31-operator-decision-holds.md#the-decision-rule).
- <a id="refusals-and-workarounds"></a>Refusals and workarounds: moved to [Recover tasks held for owner sign-off, blockers, or landing review](./RB-31-operator-decision-holds.md#refusals-and-workarounds).
- <a id="a-delivery-leaf-that-died-after-opening-its-pull-request"></a>A delivery leaf that died after opening its pull request: moved to [Recover an unwatched, conflicting, or red delivery pull request](./RB-32-unwatched-delivery-prs.md#a-delivery-leaf-that-died-after-opening-its-pull-request).
- <a id="a-conflicting-or-red-pull-request-no-run-is-watching"></a>A conflicting or red pull request no run is watching: moved to [Recover an unwatched, conflicting, or red delivery pull request](./RB-32-unwatched-delivery-prs.md#a-conflicting-or-red-pull-request-no-run-is-watching).
- <a id="fix-pr-from-the-dashboard"></a>Fix PR from the dashboard: moved to [Recover an unwatched, conflicting, or red delivery pull request](./RB-32-unwatched-delivery-prs.md#fix-pr-from-the-dashboard).
- <a id="a-delivery-pull-request-merged-outside-orbit"></a>A delivery pull request merged outside Orbit: moved to [Settle or merge an orphaned delivery pull request](./RB-33-settle-merged-delivery-prs.md#a-delivery-pull-request-merged-outside-orbit).
- <a id="a-delivered-pull-request-whose-checks-passed-and-nobody-is-left-to-merge-it"></a>A delivered pull request whose checks passed and nobody is left to merge it: moved to [Settle or merge an orphaned delivery pull request](./RB-33-settle-merged-delivery-prs.md#a-delivered-pull-request-whose-checks-passed-and-nobody-is-left-to-merge-it).
- <a id="after-revoking-a-claimed-handoff"></a>After revoking a claimed handoff: moved to [Settle or merge an orphaned delivery pull request](./RB-33-settle-merged-delivery-prs.md#after-revoking-a-claimed-handoff).
- <a id="after-recovering-a-refused-follower-handoff"></a>After recovering a refused follower handoff: moved to [Settle or merge an orphaned delivery pull request](./RB-33-settle-merged-delivery-prs.md#after-recovering-a-refused-follower-handoff).

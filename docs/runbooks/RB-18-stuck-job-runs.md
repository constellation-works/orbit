---
id: RB-18-stuck-job-runs
type: runbook
summary: Diagnose, cancel, resume, or replay pending and running Orbit job runs.
reader: "an operator facing a stuck, interrupted, failed, or held Orbit job run"
question: "how do I inspect a stuck or held job run and pick the right recovery runbook?"
tags: [operations, jobs, runs, recovery, debugging]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**", "crates/orbit-runtime/src/stored/audit/run/trail.rs"]
related_features: [activity-job, auditability]
related_artifacts: [ORB-10070, ORB-10496, ORB-10801, ORB-17179, ORB-18166]
last_validated: 2026-12-09
---

# Recover Stuck Job Runs

Use this runbook when a run remains `pending` or `running`, a worker dies, or a failed,
timed-out, or interrupted run needs to continue from its checkpoints.

## Inspect the run

`orbit job` manages job definitions plus resume and replay. `orbit run` is the run
observability surface.

```sh
orbit run history --limit 20        # recent runs; add -j <job_id> to filter
orbit run show   <run_id>           # per-step state table
orbit run logs   <run_id>           # raw stdout/stderr blobs (agent steps)
orbit run events <run_id>           # audit events for the run
orbit run trace  <run_id>           # parent/child event tree
```

When a provider exits unsuccessfully without a more specific diagnostic, the step
error is `cli subprocess exited with code N`, followed by `stderr tail:` and the
last four non-empty stderr lines. The tail is redacted and capped at 1024
characters (plus a truncation indicator). It is context only: typed failure
markers or check-repair phrases quoted in it do not change failure
classification, recovery, incident grouping or claim settlement. Use
`orbit run logs <run_id>` for the full captured output.

Before changing run state, confirm the recorded owner PID and whether that exact process
is still alive. A long-running run is not necessarily stuck.

`orbit run job`, `orbit run task-pilot`, and `orbit job resume` accept `--wait`.
The default wait deadline is 3600 seconds; `--timeout-seconds` overrides it with
a value from 0 to 86400 and requires `--wait`. If the deadline expires, the CLI
exits 1 and reports `wait_timeout=true` alongside the run's actual `state` in
both text and JSON. The run continues independently. Inspect the reported run
ID before resubmitting work. A run whose own execution ends in `timeout`
retains that state; its JSON `wait_timeout` is `false`.

### Read `orbit run show` output

This is the field reference `orbit run show --help` used to carry.

JSON shape: {"run":<job-run>,"pull_claim":<claim|null>,"crew_window":<window|null>,"claimed_leaves":[<leaf>],"refused_settlements":[<refusal>],"pull_occupancy":<occupied-and-reviewing|null>,"pull_breaker":<breaker|null>,"catalog_layers":[{"reference":"job:…|activity:…","layer":"workspace|shipped|plugin:<ns>|explicit","shadows":[…]}],"pipeline_state":<state|null>,"steps":[<step>],"steps_source":"record|audit","provider_processes":[{"pid":...,"liveness":"alive|exited|unknown","stopped_descendants":[...],"blocked_on_stopped_descendant":<descendant|null>,...}]} or {"run_id":...,"job_id":...,"step":<step>,"step_output":<json|null>} with -s.

The State: line above is `.run.state`, not a top-level `.state`;

`.run.review_layer` (the Review: line) is the review layer before landing a delivery run captured at submission, `{"timing":"none|before-pr|before-landing","source":...}`, where `source` is `run-option` when the run's `--review` added it, `claim` for a claimed leaf, and otherwise the policy layer that decided it; it is absent for a run that captured none.

`.pipeline_state` is the pipeline checkpoint document and is null for a run that keeps none; a run that ended `success` or `cancelled` cannot be resumed by `orbit job resume`, so `.step_output_pointers` maps each step index whose output `.pipeline` holds to the JSON pointer of that entry, in place of its `.step_outputs` copy. Fix PR is the one exception: it can resume a review delivery that ended `success`, and its resumed run copies those outputs back into `.step_outputs` and has no `.step_output_pointers`.

`.steps` are the steps this view renders, and `.steps_source` says whether they came from the run record or its audit trail. The `#` column of the table is one-based and Duration is human-readable (`3h 39m 51s`);

`.steps[].step_index` stays zero-based and every duration stays in milliseconds. A step from the audit trail is numbered in the order steps started, which is not the position `.pipeline_state.step_output_pointers` and `.step_outputs` key by when an earlier step was skipped (by `when:` or by resume); `-s` reads that step's output by its id, not by index. A run whose record holds only a run-level step (an interrupted run's) shows its audit steps instead. The Catalog: lines name only layers other than `shipped` unless `--verbose` is given;

`.catalog_layers` always lists every reference.

`.pull_claim` (the Claim: line) names the owner task and claim a follower's claimed leaf executes, whether its outcome reached the owner, and its `failure_class` once a failure or release is recorded (`candidate` and `task_input` block the owner's task; `environment` and `owner_route` retain release evidence but hold it for an operator decision, with the leaf error in attention; `operator_cancel`, `provider`, `baseline_red`, `transient` and `base_conflict` release it to the backlog); it is null for every other run.

`.drain_summary` is set for an auto drain only (the Leaves: line): admitted/succeeded/failed/running/cancelled leaf counts, plus `held_in_review`, `held_in_review_by_reason` and `held_leaves` for leaves whose task is in review under a `delivery_*` hold or a current completion hold (counted outside `succeeded` and outside `failed`; the printed `held_in_review=` token and the Held in review: lines appear only when the count is above zero), `failed_leaves`, and the backlog its last pass left `waiting`, plus `capacity` (workspace `active_leaf_runs`, `inherited_leaf_runs` outside this coordinator, and `max_active_leaf_runs`, sampled before the last admission wave; the Capacity: line) and `resource_throttle` when host resource pressure held that pass (the Throttled: line, shown for pull drains too from `.pipeline_state.drain_last_pass`); a drain's own `.run.state` says the coordinator ran, not that its leaves shipped.

`.pipeline_state.drain_last_pass` also records a pull drain's `last_pass_error`, `consecutive_pass_failures`, and sticky `degraded` warning; after three consecutive failed passes it stops admitting and keeps settling until its window closes. A local drain records there an admission pass it deferred because a task-store lock stayed held past its deadline (`last_pass_error_code` `lock_busy`, the Admission pass deferred: line, whose `last_pass_error` names the holder): that pass admits nothing, keeps the previous pass's waiting backlog with its `waiting_recorded_at`, and the next pass retries after the poll interval; ten consecutive recorded deferred passes fail the drain with that error, and a pass that completes resets the count. If SQLite also holds out the deferral or orphan-adoption diagnostic write, the worker warns and retries on the next iteration within the same drain window. The last durable diagnostic can be stale while writes are unavailable; an unsaved pass does not increment the durable counter.

On the owner, `orbit run settlements --json` distinguishes a before-landing review refusal
awaiting a recorded decision with `review_decision_pending: true`. Its `kind` stays `fail` and
`failure_class` stays `candidate`, so the claim remains failed and the task blocked until that
decision, with no release-budget charge. Count these separately from leaf failures. Older
settlements without the flag read as false; absence is not evidence of a pending decision.
Each settlement's typed `accounting` (`outcome`, `counts_as_failure`, `reason`) says how a
failure scan counts it: `review_decision_hold`, `evidence_hold`, `operator_cancel`,
`upgrade_paused` (reason `upgrade_quiesce`: an Orbit upgrade paused the leaf),
`delivery_hold` (reason `delivery_stale_branch`: `worktree_setup` left a retained stale branch or the owner base checkout untouched for operator inspection), and `provider_limit_hold` (reason `provider_limit`: a provider release recorded a usage-limit root cause) and `policy_decision_hold` (reason `unresolved_policy_decision`: a failed `candidate` settlement whose recorded `task_blocked_by_agent` root parses as that blocker kind with nonempty evidence; `counts_as_failure` is false) and `baseline_red` (reason `baseline_red`: a `release` with `failure_class` `baseline_red` and `evidence` `baseline_red`; `counts_as_failure` is false) are held, while `failure` and legacy `unrecorded` settlements count. Baseline-red evidence on any other settlement (a failed one, or one with a missing or mismatched kind or class) is malformed and counts as a `failure`. A pending flag on any
settlement other than a failed candidate stays a `failure` with reason
`review_decision_pending_without_candidate_failure`. Accounting changes no claim or task.

`.pipeline_state.drain_pass_counters` (the Admission passes: line) counts what limited every admission pass of a drain's lineage, local or pull, since `since`: `passes`, and `outcomes` with exactly one per pass, the first that applies of `admitted`, `failed`, `held`, `throttle`, `no_candidate`, `ceiling_full`, `gap_fit_held` and `deferred`; `held_by_reason` and `throttle_by_resource` split those two, and `waiting_by_reason` counts the passes in which a reason kept at least one task waiting, so its entries overlap. The counters survive terminalization and resume; a pull pass whose window has closed only settles and is not counted. Its `admission_refusal` (the Requests held: line) says why the last pass requested no claim although the window was open: `circuit_open` (the failure breaker is open), `circuit_half_open` (it waits for this drain's claims to settle before one probe claim), `settlement_refused`, `delivery_settlement_refused`, `no_runnable_crew`, `host_suppressed`, `owner_busy_backoff` (a claimed leaf was released because the owner's store stayed locked: no claim is requested for 5 minutes from when it ended, `.crew_window.owner_busy_backoff` names `until`, and a third such episode in the window suppresses the host with `.crew_window.host_suppressed_by_busy_owner` set, whose remedy is on the owner), or the owner's probe refusal; `before_pr_reviewer_unavailable` names the review's timing (before-PR or before-landing) and, while its crew is only backed off for capacity, the time it lifts, when requests resume by themselves.

`.pull_breaker` (the Breaker: line) is the failure breaker while it is open or half-open: it opens after three claims in a row settle as failures (released claims and Orbit's refusals of an implementer's handoff do not count), with `failures`, their `failure_classes` newest first, `opened_at` and `half_open_at`, when it admits one probe claim; a probe that succeeds closes it and one that fails reopens it with twice the wait. It is null while closed, and the text line is omitted. A pull drain's Throttled: line is this host's own pressure; the owner's throttle never holds a pull claim.

`.claimed_leaves` lists a pull drain's launched leaves that are still running (the Claimed leaves: lines), each with its `stage`: `implementing`, or `reviewing` once it is in the before-landing review of its open PR, when the drain admits a replacement beside it, up to its concurrency; it is empty for every other run;

Full MCP run show/observe and HTTP run detail carry the same six pull-drain
sections as CLI JSON: `pull_claim`, `claimed_leaves`, `refused_settlements`,
`crew_window`, `pull_occupancy` and `pull_breaker`. Occupancy reports
`occupied` and `reviewing`, or null when unknown. Unreadable sections are
logged and rendered null or empty without hiding the run; CLI additionally
warns on stderr when the checkpoint is unreadable. Recorded-only HTTP detail
retains a stored breaker but leaves live sections empty.

`.refused_settlements` (the Settlement refused: lines) lists recorded outcomes the owner refused while still holding their claims, each with the owner's `reason`, `refusals`, `retry_after` and `remedy`: non-delivery refusals hold new claims, while delivery refusals hold only their own settlement; the drain retries each with backoff (at most every 15 minutes), and `orbit run auto --stop` retries it at once;

`.crew_window` (the Crews: lines) is a pull drain's runnable crews and the crews it excluded for its window, each with `source` (`preflight`, `provider_unavailable`, `leaf_released` or `provider_limit`) and `reason`, and `auth_exclusions` (provider, host, excluded_at, error_class, relogin_hint, credential_source and next_probe_at). Declared auth probes may re-admit these crews in the same window. A `provider_limit` exclusion, and a `provider_unavailable` one for model capacity (a backoff of 10 minutes that doubles with each repeat in the window, up to an hour), carry `until` (the Crews: line reads `(<source> until <time>)`) and lift by themselves then, in the same window; other exclusions, provider authentication among them, last until the next drain. It is null for every other run; a pull drain being cancelled gracefully stays `running` with `.run.drain_cancel` set (the Cancelling: line) until those leaves finish and settle. An Agent: line marked `blocked=stopped-descendant` (`.provider_processes[].blocked_on_stopped_descendant`) is a live agent waiting on a descendant that has stayed stopped past the supervisor's threshold and is still stopped;

`.stopped_descendants` lists every such descendant the supervisor reported, and whether it ended it.

Step records expose `lock_wait_ms` for file and store mutex acquisition inside the synchronous leaf. Positive waits appear in the step table and detail; historical steps have null timing. Child-process waits are excluded.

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

## A submitted run outlives its command

`orbit run job <job_id>` / `orbit job run <job_id>` submit the run to a detached worker
and return as soon as it is durable [ORB-10801]. A zero exit means validation,
persistence, and worker startup succeeded — it says nothing about the run's eventual
outcome, which is why every submission prints the run id and the inspection commands
above. Add `--wait` to block on the run instead; that mode exits nonzero for any
non-success outcome, including a `held` run, and prints the diagnostic.

A submission that reports `queued` is durable but has not started: the job is already at
its `max_active_runs` limit and its worker is polling for a slot.

An unknown job or invalid asset fails during submission without leaving a startable run. If a
run was persisted but its detached worker could not start, Orbit terminalizes it as
`interrupted` with a startup diagnostic and worker-log path.

## Interpret run states

`pending → running → success | failed | timeout | cancelled | interrupted | held`
(plus transient `retrying` and step-level `skipped`). A `held` run is resumable through its
specific recovery path; it is not an ordinary failed terminal run.

When `worktree_setup` cannot reach origin before admitting tasks, the run is held as
`delivery_origin_unavailable` only while every task is still in backlog. A bounded origin
probe also confirms transport failure before a fetch-lock timeout is held; authentication,
permission and missing-ref errors remain failures. Once origin answers, admit the same
backlog task through a new run; do not resume the held run. If a task is already in progress,
ordinary run failure handling applies (or claim settlement for a claimed leaf) instead of
leaving it in an unresumable hold.

The same rule holds `worktree_setup` as `delivery_dependency_not_delivered` when a
dependency is `done` but its commits exist only on other refs than the base, such as a
forced `done` before its pull request merged. Backlog selection also withholds that task
as `dependency_not_delivered`, so merge the dependency's pull request; the next admission
runs the task. A task already in progress still fails.

Completion and owner landing also end `held` on typed parked decisions: a
reported head changed, a repair is already dispatched, the PR is draft or
closed, the task refuses promotion, owner landing needs a validated conflict
repair, required reviews/checks are unsatisfied without a red check, or an
already-landed or no-diff delivery's evidence went stale because the task's
scope changed after it was captured (`delivery_evidence_stale`; the candidate
stays in review). A
completion budget expiry is also held as `delivery_completion_budget_expired`:
the task stays in review, and the PR was unmerged at the last state the run
observed but may have merged since, through auto-merge (a held run does not
cancel it) or another actor, so check the forge. Failed checks that need the
base's own result are held as `delivery_base_checks_pending` until candidate
recovery can proceed. Their `delivery_*` diagnostic codes are listed in
[delivery refusals](../config/05-workflow-validation.md#delivery-refusals-are-held).
`candidate_resume` holds as `delivery_source_repair_decision` when a published
candidate needs an operator to inspect explicit source repair or discard the
candidate (no unique requeue binding, a publication that predates the current
binding, a pushed head that is not the reviewed publication head, a retained
local branch that moved, a source that is not an exact
owner-local single-task execution, or a source that is live, discarded,
changed, or lacks an applied requeue). The refusal message is unchanged and
names that next step. The task stays as the refusing action left it: the hold
does not requeue, discard, or resume. Untrusted publication preservation, a
missing operator reservation, a changed remote or pull-request identity, and
`source repair refused: local identity missing` still fail the run.
The task keeps the state the refusing action left it in, and gate/auto parents
pass the held child. Missing or contradictory evidence and red candidate
checks still fail. In auto-fix, a permanent required-check evidence read failure,
including a credential or permission refusal, holds as
`delivery_check_evidence_inconclusive` before or after a completion mutation;
it admits neither a repair agent nor a merge. Permanent forge-read failures at
other boundaries, including non-transport subprocess timeouts, remain failures;
eligible transient transport failures may use the [read-only recovery](./RB-26-resume-and-replay-runs.md#an-unchanged-published-completion-observation).
Completion's primary read transport failures that outlast its bounded retries
hold as `delivery_forge_observation_unavailable` before a merge or auto-merge
request is sent. The same hold applies after a completion rebase without a merge
request, when the read may need to reconcile a branch that already changed. In
completion's primary observation, after a merge or auto-merge mutation in this
invocation, or recorded merge, auto-merge or unclassified completion-mutation
provenance, a transient auto-fix required-check read holds as
`delivery_check_evidence_inconclusive`; failures at other post-merge-mutation
observation boundaries remain failures. The auto-fix base-tip comparison and
repair-admission recheck of required checks is a separate route: a read that
persists through the provider's bounded retries holds as
`delivery_check_evidence_inconclusive` with or without mutation provenance; no
in-run observation retry follows, and the next auto-fix pass hands it back to
completion. Resolve the decision
before a new delivery attempt; apart from
`delivery_forge_observation_unavailable`, which `orbit job resume` continues
once the forge answers, these holds do not add a generic checkpoint-resume path.

`interrupted` means the run was orphaned: its owner process died through a crash, SIGKILL,
or reboot without finalizing the run. A job that genuinely failed is `failed`;
`interrupted` means the worker died.

Setup errors after a run starts, including a replay input naming a crew that no longer
exists, finalize the run as `failed` with the setup diagnostic. Once execution succeeds,
failures saving the final pipeline snapshot or step summary are logged as best-effort
bookkeeping and the run still reaches `success`; its summary may be incomplete. The
terminal-state write remains required.

## Historical agent invocations

The operator invocation and explorer routes have been removed. Stored
`agent_invoke_pipeline` and `agent_explore_pipeline` runs still read through
`orbit run show <RUN_ID>` and `orbit run logs <RUN_ID>`. A legacy trusted-host
admission cannot authorize a new process or resume. Use a task workflow for
new work.

## Verification

Use `orbit run show <new_run_id>` and `orbit run events <new_run_id>` to confirm the new
attempt is linked, expected completed steps were skipped on resume, and the run reached the
intended terminal state.

Related: [Inspect the audit trail](./RB-01-audit-trail.md) ·
[Check Orbit health](./RB-10-health-checks.md).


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

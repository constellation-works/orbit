---
id: RB-18-stuck-job-runs
type: runbook
summary: Diagnose, cancel, resume, or replay pending and running Orbit job runs.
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

## Check the agent subprocess before cancelling

Two separate execution channels spawn agents, and they do not share a run store:

| Channel | Spawned by | Observable through |
| --- | --- | --- |
| ship pipeline (`workflow_ship`) `agent_implement` | the pipeline worker process | this runbook's surfaces below |

**Bridge `agent_run_list` does not cover the ship pipeline.** A `workflow_ship` implementation
agent is a direct child of the pipeline worker, so `agent_run_list` reports no matching run and
`busy=false` for a perfectly healthy one. Do not read that as a lost child [ORB-10496].

Ask the pipeline instead. `orbit run show` prints one `Agent:` line per provider subprocess that
has not reported an exit. `orbit run show --json` and `GET /api/runs/:id` both project those
children with `RunProviderProcess::to_json`, so the objects share keys — including `last_activity_at`, `latest_message`, `stopped_descendants`, and
`blocked_on_stopped_descendant` — and omit `run_id`, which the caller already has:

```text
$ orbit run show jrun-20260727-0241-2
Agent: provider=codex pid=154953 step=agent_implement liveness=alive started_at=2026-07-27T02:41:02+00:00
```

- `liveness=alive` — the child is still there and is the same process that was recorded.
  A step that has been running a long time with a live agent is working, not stuck.
- `liveness=exited` — the child is gone (or its PID was recycled by an unrelated process)
  while the step never recorded an exit. This is the lost-child case worth acting on.
- `liveness=unknown` — the host cannot probe liveness. Never read this as dead.
- `liveness=alive blocked=stopped-descendant` — the child is alive but waiting on a
  descendant that has stayed stopped (state `T`) past the supervisor's threshold and is still
  stopped, because the supervisor could not end it. The `stopped descendant:` line under it
  names the pid, command, how long it was stopped and why it was not ended. The agent makes no
  progress until that process goes: `kill -KILL <pid>` it (never the agent pid), after checking
  that the pid still names that command.

A descendant that stops itself — an interactive shell probe such as `bash -i` in a sandbox
without a terminal, or `kill -STOP $$` — would otherwise hold its parent's wait until the
activity's wall clock ends. The agent supervisor samples the child's process tree, and ends
with `SIGKILL` any descendant that stayed stopped for the whole threshold (10 minutes by
default; `ORBIT_STOPPED_DESCENDANT_THRESHOLD_MS` in the worker's environment overrides it).
It never ends the agent itself, anything while the agent is stopped too (an operator stopped
the whole group), a running or merely idle process, or a process outside the agent's tree.
Each one it ends is recorded as a `cli.invocation.stopped_descendant` event and printed under
the `Agent:` line as `stopped descendant: ... ended by the supervisor`; nested commands
supervised by `orbit-exec` (`proc.spawn`, host shell steps) append the same note to their
stderr. The watch reads `/proc`, so it is Linux only: on macOS a stopped descendant still
holds the agent until its wall clock ends, and `blocked=` is never shown there.

Liveness is probed when you ask, against the local process table, so it is only meaningful on
the host that ran the child; a historical run inspected elsewhere may report `exited` or
`unknown` depending on what that host can observe. `orbit run show --json` and
`GET /api/runs/:id` both return those full process records, and both put `input`, `pid`, and
`pid_start_time` on the run object. `orbit run events <run_id> --type cli.invocation.process`
still returns the raw audit events. An unreadable pipeline checkpoint does not fail
`orbit run show`: the command warns and reports `pipeline_state` as null, and the run record
stays readable. The HTTP detail already omits that section the same way.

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
eligible transient transport failures may use the read-only recovery below.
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

## Understand orphan reconciliation

Newly submitted runs record their owner `pid` plus a pid-start-time token. Pipeline workers
claim their queued run at startup, so `pending` runs may carry an owner too [ORB-10070]. A
reconcile pass probes the owner and any recorded provider child, then finalizes conclusively
orphaned runs to `interrupted`, releasing their task reservations:

- `running` runs with a dead owner and no live or unverifiable provider child;
- `pending` runs whose claimed worker died and have no live or unverifiable provider child; and
- `pending` runs never claimed within a 30-minute grace window, such as queued children
  stranded when their parent run was interrupted by a reboot.

The parent-side worker observer applies the same provider guard after an unexpected
worker exit. While a recorded provider is alive or unverifiable, the run stays
nonterminal and keeps its reservations. The observer retries once per second and
retains the original exit status and worker-log diagnostic until it can finalize.
It does not kill surviving providers. If the observer itself stops, lazy orphan
reconciliation remains available with its stale-owner diagnostic.

### How the worker ended

Only the observer, the worker's parent, can reap its exit status. It records a
`pipeline.worker.exited` audit row (`orbit audit list`) as soon as it reaps the worker,
before it settles the run: `exit_code` or `signal` and `signal_name`, `core_dumped`, and
on Linux the worker scope's `memory.events` `oom_kill` and `pids.events` `max` counters
while its cgroup still exists. On Linux an unreaped worker keeps its start identity, so
reconciliation cannot condemn a run while its observer is alive and has not reaped the
worker; once it has, the two race to settle the run. A run interrupted with
`reason=process_not_found` or `token_mismatch` then ends its diagnostic with a
`worker exit:` clause:

- `its supervisor reaped pid <pid> at <time>: killed by signal 9 (SIGKILL), sender
  unknown: …` (or `exited with code <n>`): the observer recorded the exit before
  reconciliation won.
- `no supervisor observed or recorded its exit status; …`: nobody had recorded an exit.
  The launching process had exited, so the init process or the user manager reaped the
  worker, or reconciliation won the race. What follows is what the worker's scope, recorded
  when the worker claimed the run, still reports: its systemd unit `state=…, result=…` and
  counters, or `worker scope '<unit>' was already gone` with the `journalctl --user -u <unit>`
  command that still has its end. A worker that ran in no scope (macOS, containment off, no
  user manager) reads `no worker scope evidence is available`; nothing is inferred.
- `…; afterwards its supervisor reaped pid <pid> at <time>: …`: reconciliation won the
  race to settle the run after the observer had already reaped the worker. The observer
  can record that exit afterward. Reconciliation uses a matching worker's recorded
  exit-observation time for `finished_at` when it falls within the run's lifetime.
  Otherwise it uses detection time and labels the duration as an upper bound in
  the diagnostic. The last audit activity is only a lower bound: a silent step
  can keep working long after it, and failed bookkeeping can leave no final event.
  The displayed reap-observation time is stamped when the observer records the
  reaped status, so it can be later than reconciliation's `Interrupted` write.
  That later timestamp does not mean the worker was still running when the run
  was interrupted. Historical records may still carry the old last-activity estimate;
  a short recorded duration alone does not establish an early interruption.

```text
job run marked interrupted because recorded worker process is no longer alive (reason=process_not_found, pid=4242, pid_start_time=…); worker exit: no supervisor observed or recorded its exit status; worker scope 'orbit-worker-jrun-20261019-1515-c3-1a2b3c4d.scope' was already gone: no unit result or counters remain (see `journalctl --user -u orbit-worker-jrun-20261019-1515-c3-1a2b3c4d.scope`); stop disposition unknown: the worker recorded no stop evidence
```

The clause names the exit. It does not decide which runs are finalized or when. A terminating signal sent by `systemd` (an operator shutdown, a service stop, or a scope stop), with no recorded memory or task-limit breach, settles `held` under `operator_stopped` when the exit row is available before finalization; that state is left out of failure counts. When no exit row exists, as when a reboot stops the submitting process together with its worker, the clause ends with the worker's stop disposition instead (see [Stop evidence without an exit row](#stop-evidence-without-an-exit-row)). If stale-owner reconciliation finalizes before the exit row exists and without valid stop evidence, it writes `interrupted` / `worker_terminated`, and a later `afterwards` clause does not rewrite that terminal state. A supervisor that finalizes a running worker's non-signal crash exit first writes `failed` without `worker_terminated`. Both crash outcomes count as failures. An unknown or unreadable sender, another command (including `orbit`), and a resource-limit breach also remain failures (`worker_resource_limit` when the scope records the breach).

#### Stop evidence without an exit row

A host shutdown signals the observer and its worker together, so nobody reaps the worker
and no `pipeline.worker.exited` row is written. On Linux the worker therefore also
creates `<run-id>.worker-stop` next to its log when it starts: a private (`0600`) regular
file, never opened through a link and held on a close-on-exec descriptor that no step or
provider inherits. Its first line binds it to the run id, the worker pid and that pid's
start identity. When a SIGTERM, SIGINT or SIGHUP arrives from another process, the
worker's handler appends the same sender line it writes to the log.

Reconciliation reads that file only when no exit row exists. It settles `held` under
`operator_stopped`, and keeps the candidate as below, only when every check passes:
the file is this user's, private and bounded; the header names this run, its recorded pid
and the same start identity; every line is well formed; the last signal line names that
pid and a captured signal sent by `systemd` running as root or as this user; and a worker
scope that still exists records no memory or task-limit breach. The clause then reads
`stop evidence: host manager sent signal 15, sent by pid <pid> (uid <uid>, command
'systemd') (exit time unobserved)`. The run waits for an explicit `orbit job resume`.

Anything else stays `interrupted` / `worker_terminated` and says `stop disposition
unknown: <reason>`: no file (as for a run that started before workers wrote one), a
malformed file, another run, pid or start identity, another sender or uid, or an
observed breach. The worker log's lines stay diagnostic: they never decide the
disposition. The evidence carries no exit time, so the finish time stays detection
time and the diagnostic keeps its `worker exit time unobserved` label. Evidence found
after a run settled changes nothing: reconciliation reads only runs that are still
`running`.

#### Who sent the signal

A signalled exit also names its sender. On Linux a worker catches SIGTERM, SIGINT and
SIGHUP for its whole life (unless it inherited them ignored or another handler owns
them). When another process sends one, the worker writes that process's pid, uid and
command name to its log and then dies from the same signal, so the reaped status
still matches that signal. The sender's command changes the outcome only when it
is `systemd`, as the previous section describes; every other sender leaves an
interrupted or failed run. The observer reads the line before it records
the exit. The `pipeline.worker.exited` row carries it as `signal_sender` (`pid`, `uid`,
and `command`, which is `null` if the sender had already exited). The diagnostic says
`sent by pid <pid> (uid <uid>, command '<name>')`, or `command unreadable`. When the observer settles the run
itself, that clause follows the status:

```text
held because the host manager stopped the worker; pipeline worker for run '…' exited with status signal: 15 (SIGTERM) (sent by pid 812 (uid 1000, command 'systemd')) after claiming the persisted run …
```

That example is a host-manager stop: the run is `held` with `operator_stopped`. Resume it with `orbit job resume`.

Before a stopped worker's run is finalized on either path — the supervisor for a worker it reaped with a terminating signal, reconciliation for a dead owner it found — it keeps the worker's candidate: `HEAD` plus any uncommitted changes, committed detached under `refs/orbit/rescue/<run-id>` in the worktree's repository. The run's diagnostic and its `rescue_candidate` pipeline record name that ref and commit, and `orbit run show` prints them, so the candidate survives the worktree's later removal; check it out from the ref to resume or salvage it. A clean worktree keeps just its `HEAD` under the same ref. A staged change that matches the working tree is part of that commit. When the index holds a version of a path that the working tree does not, one commit cannot keep both, so preservation records a failure and writes no ref; the branch, index and files stay as they were for manual salvage, and worktree GC keeps the checkout for the same reason. When nothing could be kept, the diagnostic says so instead of naming a ref.

On the supervisor path, preservation eligibility is the terminating signal itself, not the failure or hold classification: any signal the supervisor reaps — including a SIGKILL whose sender could not be captured — keeps the candidate before the run is terminalized. That does not relabel the exit: an unknown sender is still not a host-manager stop, so an unknown-sender SIGKILL still settles as an unclassified `failed` run, exactly as the previous section describes, only now with its candidate kept. Preservation still waits for provider liveness to clear, and it does not compete with an active cancellation request: when a cancellation owns the worker's exit, the cancelling caller terminalizes the run and the supervisor preserves nothing.

Look the pid up in `journalctl --user` or `journalctl -b` around the exit time to find
the unit or tool behind it. A signalled exit with no captured sender reads `sender
unknown: the worker captured none`; nothing is guessed. That covers SIGKILL, which no
process can catch, a signal the kernel generated, and any worker on macOS. It also
covers a signal that arrived before the worker installed its handler, or while a
supervised step was intercepting signals for its own children. Orbit forwards such a
signal itself, so the original sender is lost. An authorized `orbit run cancel` still
records the run `cancelled`; when its SIGTERM ended the worker, the worker's
`pipeline.worker.exited` row names the cancelling process as the sender.

For a claimed follower leaf, reconciliation samples this evidence immediately before
finalization records its claim release in the durable outbox. The owner receives that
sample in the release reason, with the `worker exit:` clause placed first so the
1024-byte reason bound retains the cause (or the explicit absence of an observed
status). Remaining scope and liveness detail is retained within that bound. Run
diagnostics can include a newer observation read after the interrupted write, or an
`afterwards` observation appended by the supervisor. Those later observations do not
replace the recorded release, even if delivery is still pending: retries send the
same settlement, preserve its failure class and apply it once at the owner. An
unavailable status in the release therefore describes what was known at the
settlement sample, not proof that no supervisor ever recorded an exit. Consult the
follower's run diagnostic and audit trail for evidence recorded later.

A process running a different executable than the one recorded for a live Orbit root (for
example, right after the binary was replaced while workers from the previous build are still
running) opens the state write-free. It can read every run record but finalizes and repairs
none of them, so `run history` and `run show` report stored records as they are rather than
failing; the next process that can write records reconciles them.

Reconciliation runs best-effort at workspace open and lazily on
`orbit run history` / `show` / `logs` / `events`. Pass `--no-reconcile` to any of those four
to read stored run records without finalizing anything; the run-failure-patterns
scan does this because it promises not to mutate run state. `orbit doctor` reports orphans
read-only. A run whose PID is alive but unverifiable is deliberately left alone.

Nested sandboxed activity commands are not a liveness authority for their host worker. When an
activity child carries truthy `ORBIT_MANAGED_RUN_CONTEXT` and a non-blank `ORBIT_RUN_ID`, its
workspace open deliberately skips the opportunistic orphan scan: Bubblewrap may place it in a
private PID namespace where the live host worker appears absent. Investigate and reconcile from
the host's top-level Orbit process instead. Do not remove the private PID namespace, enable a
bare fallback, or treat the child's inability to see the worker as evidence of an orphan.

Example after a worker was SIGKILLed mid-step:

```text
$ orbit run history --limit 1
RUN_ID                 ROLE       JOB_ID           ATTEMPT  STATE        ERROR
jrun-20260704-0927-t2  top-level  demo_sleep_long  1        interrupted  job run marked interrupted because recorded worker proces...
```

`ERROR` is the last column. It is present only when a listed run failed, was held, was interrupted,
or timed out with a recorded root cause or error, and each such row shows that text on one line,
capped at 60 characters. A run that echoes a root cause shows `root cause <leaf run>` instead of its own
error; `--json` carries the full records.

`ROLE` reads the run id itself. A directly submitted run and another run's child land in the
same minute stem, so the marked sequence — `-t2` for the second top-level submission of that
minute, `-c2` for a second child — is what keeps sibling runs from reading as one run tree.
A sequence is never handed out twice: archiving or deleting a run keeps its id reserved, so an
automation key, audit row, or parent dispatch that still names it never resolves to a later run.
Ids minted before role markers existed report `unmarked`; use `orbit run show <parent>`, which
names each child it dispatched, to establish their lineage.

For a failed pipeline, `orbit run show <top-level-run-id>` follows those child dispatches and
prints a `Root cause:` line with the failed leaf run ID, step, and complete error. If separate
branches failed, `Additional root cause:` lines list the other failed leaves in child dispatch
order. The parent and child wrapper errors remain in the usual run header and step records.
`orbit run show <top-level-run-id> --json` exposes the same details in `root_cause` and
`additional_root_causes`; `step` or `message` is null when a failed leaf has no corresponding
step detail. The compact child-dispatch lines can still shorten wrapper errors.

A gate or auto parent that failed only because a child did also records that leaf on itself. Its
`--json` `root_cause` is `{leaf_run_id, task_id, step, code}`, and a nested parent inherits the
leaf its child recorded. Its error names that leaf ("echoes leaf run …") rather than repeating the
leaf's text. Codes come from recorded error codes or the terminal run state,
never from command output. Required-validation messages contain a bounded
summary and task artifact paths for the candidate and base logs; read those
artifacts for the captured output. A run that failed on its own has `root_cause: null`. So one failed delivery no longer
reads as three failures. `orbit run history --state failed --incidents` shows one row per
incident, the leaf when it is listed, and the CASCADED column (`--json`: `cascaded_run_ids`)
counts the parents folded into it. An incident an Orbit upgrade paused (`upgrade_quiesce`, which
the clock resumes) is no failure: `--incidents` and `--failures` leave it out and report it as
the `upgrade_paused` count, while `process_not_found` and other interruptions stay listed.
`orbit run history --failures` folds further, to one row
per task and root cause: `RUN_ID` is the root-cause run even when that run is outside the
page, `STEP` and `CREW` are that run's, `CAUSE` is its error's first line with no
60-character cap, and `SHOW` is `orbit run show` for that run. `STEP` comes from
the root's failure checkpoint or audit trail, with stored activity steps and
the echo's recorded root-cause step as fallbacks. A job-level diagnostic names
the pipeline, so it never supplies `STEP`; without step evidence, the cell is
`-` (`null` in JSON). `--json` is
`{"failures":[...]}`. It cannot be combined with `--incidents`. A parent whose waited-on
children were all cancelled ends `cancelled`, with no run-level error code or
error message. Its summary step retains the cancellation explanation in
`agent_response_json.message`, and `orbit run show` keeps the guard step's audit
detail naming the cancelled child. A genuinely failed child still fails its
parent and records an error.

The dashboard's run detail follows that same child-dispatch chain in one response.
The failure box links every run id and task id in the message and adds a Root cause
line for the deepest failed or cancelled descendant. Opening a cancelled run names
who cancelled it, when, and the recorded reason, or says `no reason recorded`.

An auto drain dispatches its leaves detached and never observes their outcomes, so the drain's
own `State: success` only means the coordinator ran. `orbit run show <drain-run-id>` adds a
`Leaves:` line (admitted, succeeded, failed, running, cancelled, and `held_in_review` when a leaf's task is in review under a delivery hold or a current completion hold), a `WARNING:` with each failed
leaf, and a `Still waiting:` block naming the backlog tasks the drain's last pass never started
and what blocked them. The failed-leaf line names the root-cause run (the same id a retry would
resume), the task, that task's current status, the leaf's state, and its error. The retry line
is printed only while a named task is still `blocked` or its status cannot be read; a task that
was readmitted or completed no longer gets `orbit job resume` advice. `--json` carries the same
in `drain_summary` (null for a run that is not a drain): `run_id` stays the dispatched leaf and
`resume_run_id` is the root-cause run. The `Resume:` line on a failed run's own header is
unchanged: it names the child that did the work when the run being shown is itself resumable.

A run parked on task locks shows `Waiting on locks: file:src/lib.rs (held by ORB-1)`. The run
persists only the selectors; `orbit run show` resolves the holder from the live lock projection
when it renders (`--json`: `waiting_on_lock_holders`), so a holder that has since released drops
off the line. `orbit run readiness` names each conflicting holder as
`blocked-by=<task> (<status>) on <first file> +N more`, with additional files counted
per holder. Unfinished dependencies read `waits-on <task> (<status>)`. The drain's
`Still waiting:` block uses the same blocker wording and the `unmet_dependency`
text reason; its last-pass records carry blocker IDs but no filenames. Holder and
recorded-blocker statuses come from the current task-status projection; if a task
is unavailable, its ID still appears. JSON retains its existing payload and reason
codes, including `dependency_not_done` in drain records.

A failed, timed-out, or interrupted run ordinarily leaves its task `blocked`, which automation
skips. Typed holds use their own task states: a baseline-red or provider-failure hold returns the
task to `backlog`, while a forge hold keeps it `in-progress` as described below. An operator
cancellation returns its task to `backlog` with the cancellation reason, preserving the candidate
for a later resume; when the delivery already landed (a local fast-forward, or a merged pull request
on the task's delivery branch that the run opened, or a linked one that names the task and was
authored by a delivery identity: `pr.delivery_authors`, else the forge login, and none if that
cannot be read) the task moves to `review` instead. Pass `--block` to
`orbit run cancel` when the existing manual recovery flow is preferred; the dashboard cancel
uses the backlog default. `orbit task show
<task-id>`, local or routed to the host the id names, prints a `Next:` line for a blocked task:
the exact `orbit job resume <run-id>` when that run is resumable (`failed`, `timeout`,
`interrupted`), or the `orbit task update <task-id> --status backlog` command for other blocks.
`--json`, `orbit.task.show` and `GET /api/tasks/:id` carry the same object in `next_step`; it is
absent for a task that is not blocked by a run. The same show prints `Final Recovery:` when a
final-recovery decision is recorded, and those JSON surfaces carry `final_recovery` with
`run_id`, `decision`, `outcome` and `at`. A task list does not include these show-only fields.

For a blocked task, those same JSON surfaces also carry `block`: the latest
block or escalation's `reason`, `at`, classified `cause`, `run_id`,
`comment_index` (zero-based into `comments`) and recorded `next_action`.
Missing evidence is `null`; other statuses omit `block`. A final-recovery
escalation can update the explanation while the task remains blocked. It
supersedes the earlier run failure, but a later new block never reuses that
old escalation. Escalations offer requeue guidance rather than automatic resume.

The dashboard shows this explanation near the status in both the dock and full
page, including the recorded time, next step and a link to the escalation
comment or run. When no reason or time was recorded, it says so explicitly.
Long reasons are summarized in the callout; open the evidence for the full text.

The same task page shows a read-only Why stuck card for a blocked task and for
a task whose latest delivery run is held. The card lists the escalation note,
the landing-review verdict with its finding count, the latest run's root-cause
line, whether the pull request is mergeable or conflicting, and each required
check by name and state. A fact that cannot be read, including a pull request
with no open request or a forge that cannot answer, says unavailable instead of
leaving the row out. The card adds no action.

## Cancel a conclusively stuck run

After verifying that the owner is gone or that the run should no longer continue:

```sh
orbit run cancel <run_id> --confirm --reason "operator stopped this delivery"
orbit run cancel <run_id> --confirm --block --reason "hold for diagnosis"
```

Use `--block` only when the task should wait for manual recovery instead of
returning to the backlog with its candidate preserved. The choice reaches every task
the cancel stops: leaves a `--force` pull-drain cancel stops and children a cancel
cascades to follow it. A forced pull-drain leaf's claim is the exception: it is always
released to the owner's backlog, with or without `--block`.

This terminalizes the run on demand. Do not cancel solely because a legitimate step has
been `running` longer than expected.

Cancellation signals the run's owner process group only when the owner leads that
group. A foreground owner that shares its caller's group is signalled by PID alone,
and cancellation verifies only that owner's exit, leaving the caller and siblings
alive. It then stops every agent process the
run's audit trail still shows open (`provider processes stopped: N` counts the requested
run's own agents; each cascaded child run stops its own). Agents run in their
own process groups, so the owner signal alone never reaches them. A process is signalled
only while its recorded start token still matches, so a recycled pid is left alone; one
whose identity cannot be verified is never signalled. Unreadable provider audit
evidence, unknown provider liveness, an unverified identity, or an agent surviving
SIGKILL makes cancellation fail and keeps the run non-terminal with its reservation
and claim retained, even if the owner already stopped. Restore readable evidence or
confirm the provider has exited, then retry cancellation.

`--reason` is optional. The CLI and dashboard record a `run.cancelled` event with the
actor and any reason; inspect it with `orbit run events <run_id> --type run.cancelled`.

Cancellation is truthful about the race with completion: a run that reached a terminal
state before the signal landed reports `already_terminal` and keeps its real outcome
rather than being overwritten with `cancelled`.

### What `orbit run cancel` does

Cancels a job run that has not reached a terminal state: signals the owner process of a running run (TERM then KILL), stops the agent processes the run still has open, releases the run's task reservations, and finalizes the run as `cancelled`. The primary remediation for a stuck `pending` run with no live worker (orphan reconciliation also clears those on workspace open). A run that already finished returns a stable `already_terminal` result without replacing its outcome.

A running follower pull drain (`workspace_pull_pipeline`) is cancelled gracefully: it stops requesting work at once, returns the claims it had not launched to the owner's backlog, and keeps running — reported as `cancelling`, with the leaves it is waiting for — until every launched leaf has finished and its outcome reached the owner; then it ends `cancelled`. The command returns immediately; `orbit run show <run_id>` follows the wait. `--force` does not wait: it stops the drain and each of its running leaves, and returns every claim to the owner's backlog with a comment naming the drain and the reason. It touches only the leaves that drain carries. A leaf whose stop cannot be confirmed keeps its claim on the owner, is listed, and makes the command exit 1. A queued drain, or one whose worker is gone, is cancelled at once. Cancelling a drain that already ended delivers whatever it left behind, and `--force` also stops leaves it left running.

`--force` on a local auto drain (`workspace_auto_pipeline`) also cancels the task runs it started, which a plain cancel leaves running. A child whose stop cannot be confirmed is listed with its reason and makes the command exit 1. For any other run it changes nothing.

The dashboard's queued-window **Cancel** is queued-only (`POST /api/runs/<id>/cancel` with `queued_only: true`): it cancels the run only while it is still `pending`, deciding in the same store transaction that starts runs, and refuses a run that started first with 409 without recording, signalling or stopping anything. Cancel a running window from its run view or with `orbit run cancel`.

Cancelling a task leaf returns its task to the backlog with the reason and keeps the candidate available to resume, unless its delivery already landed: then the task moves to `review`, as for a merged pull request on the task's delivery branch that the run opened. A pull request the run did not open, but that is recorded on the task as linked, counts only when it merged into the task's delivery branch, its head branch and body name the task, and its author is a delivery identity: a `pr.delivery_authors` login, or the forge's authenticated login when that list is empty (case-insensitive). A linked pull request merged into another branch, one that does not deliver the task, or one authored by anyone else does not count. When the delivery identity cannot be read, no linked pull request counts and the run logs a warning. `--block` keeps the task blocked for the existing manual recovery flow, including for the leaves and children a `--force` or cascading cancel stops; a pull drain's released claims always return to the owner's backlog.

## Historical agent invocations

The operator invocation and explorer routes have been removed. Stored
`agent_invoke_pipeline` and `agent_explore_pipeline` runs still read through
`orbit run show <RUN_ID>` and `orbit run logs <RUN_ID>`. A legacy trusted-host
admission cannot authorize a new process or resume. Use a task workflow for
new work.

## Resume from checkpoints

The v2 executor checkpoints every completed top-level step into
`job_run_states.pipeline_state_json` (one row per run, beside `job_runs`) in
`~/.orbit/orbit.db`; there is no separate checkpoint file. Resume accepts runs in `interrupted`, `failed`, or `timeout`, a `held` run whose push the
forge refused ([A delivery held for the forge](#a-delivery-held-for-the-forge)),
a `held` run whose completion could not read the forge
(`delivery_forge_observation_unavailable`), a `held` run whose merge request
the local GitHub quota guard refused before sending it
(`delivery_merge_quota_unsent`), and a `held` run the host manager stopped
(`operator_stopped`). A `held` run an implementer's blocker stopped is
refused too, with its salvage steps ([a task blocked by an implementer's
blocker](#a-task-blocked-by-an-implementers-blocker)). Any other state errors
with `resume requires an interrupted, failed, or timed-out run`.

```sh
orbit job resume <run_id>
```

For `delivery_merge_quota_unsent`, wait for the recorded reset and available
quota. Resume re-observes the same pull request, reviewed head and current
gates before sending a merge. An early retry or continued exhaustion holds
again.

The command submits a detached worker and returns the new run ID. The worker
continues after the CLI exits. Use `orbit run show <new_run_id>` to inspect it,
or add `--wait` to block until it finishes and receive a nonzero exit status
if the run does not succeed.

Resume the run that did the failed work, not the wrapper around it. A ship or drain
coordinator fails only because a child run failed; resuming it re-checks that same failed
child result and fails again. `orbit run show <coordinator>` prints a `Resume:` line naming
the failed leaf whenever one can be resumed (`orbit job resume <leaf>`); the leaf carries
the worktree and checkpoints, and on success it hands the task to `review` like the
original run would have.

A resume reuses the worktree its checkpoints recorded. When that worktree no longer
exists, the resume is refused before the task or the run lineage changes, since the steps
it would rerun cannot start there. A blocked task whose run published a pull request is
requeued instead (`orbit task requeue`); its next run sets up a fresh worktree on the
published branch.

A **claimed** leaf cannot use this path, whether its claim is still live or
has settled. Resume would mint a different run that cannot inherit the
claim/run binding, so the command refuses and names deliberate recovery.
Inspect the claim on the owner with
`ORBIT_OPERATOR=1 orbit tool run orbit.drain.claims`, reconcile any uncertain
merge, and do not ship the same task again. See
[distributed-drain setup](./RB-07-distributed-drain.md).

When final recovery of a claimed leaf escalated an exhausted review budget,
the escalation's open decision request names the owner host and the exact
`orbit task requeue` command in its `human_action` (read it with
`orbit task show <task> --json` under `open_decisions[]`). The command has
`--root` (the owner's Orbit data directory) and `--workspace` (the registered
workspace), so it selects the checkout from any working directory. Run it on
the owner. The task's next claim continues the candidate the failed claim
kept, or implements the task afresh when that claim kept none, under a new
admission with its own review budget.

Resume starts a new linked run with `attempt + 1` and `retry_source_run_id` set.
Checkpointed steps are skipped and their outputs are replayed into the pipeline.

A run submitted from a direct job YAML file keeps that definition. Resume copies
the snapshot stored beside the source run onto the new run, and a later resume
of that new run copies it again. Deleting the original file, or installing a
catalog job with the same name, does not change which definition the resumed
run executes. A catalog-backed run still resolves its job name from the catalog.

```text
$ orbit job resume jrun-20260704-0927-2
$ orbit run events jrun-20260704-0928
│ 2026-07-04T09:28:15Z   -         run.started         cli:demo_sleep_long                                   │
│ 2026-07-04T09:28:15Z   nap_one   step.skipped        step=nap_one reason=resume: step already completed    │
│                                                      in checkpointed run (index 0)                         │
│ 2026-07-04T09:28:15Z   nap_two   step.started        nap_two                                               │
│ 2026-07-04T09:28:17Z   run.finished        success                                                         │
```

For PR workflows, the reused worktree checkpoint keeps the original run as
the task/candidate owner. Delivery and terminal failure handoff accept that
owner only when the active run's durable `retry_source_run_id` chain reaches
the checkpoint owner. Direct ownership still authorizes the original run.
An unrelated run, a broken lineage, or a task re-claimed by a superseding run
fails before Orbit commits, pushes, or updates the task.

A resumed run's own final recovery can commit a repair and resume the commit
step. Its receipt (exact before/after HEAD and worktree) is recorded in the
resumed run's state, not the owner's. The commit step accepts that HEAD only
when the receipt was recorded on a bounded same-job `retry_source_run_id` chain
from the executing run to the checkpoint owner, and the task is still bound to
that owner. Preparation, synchronization, native validation and configured
review then run again on the repaired candidate, on the same branch and PR.
A descendant of the repair, a copied receipt, or a run outside the lineage is
refused with `worktree_head_changed`. A task bound to any other run is refused
before the commit as well.

Resume also refuses before it creates a run when a task the source names is
bound to a different run, or to the same run id on another machine. The error
names that binding (run id and machine). Checkpoints, the worktree, and the
validation input are not reused, and the foreign claim is left as it is.
Continue the binding on the machine it names, or admit a new attempt after an
authorized rebind. `orbit job resume` does not rebind a foreign claim. A task
still bound to the source run, or to the checkpoint batch in its retry
lineage, resumes as before: the new run keeps that batch id in its checkpoints.

When a completion attempt was blocked after promotion, resume restores `review`
only when its reused host promotion checkpoint names the task and its latest
status history proves that this source run or an ancestor blocked it from
`review`. The checkpoint must be in the reused successful prefix; it remains
valid when a later non-completion step fails or the scan reaches the end of the
job. This includes re-review steps after PR completion. The submitted run must
carry `completion: done`, and the task must still belong to that retry lineage
and the same PR. The restoration records `resume_review_restored`, the
source and resumed run IDs, and the blocking run in task history. Repeating the
resume while the task is already in review adds no restoration event.

Early implementation retries still restore `in-progress`. A block the same
lineage wrote through its failure handoff (`pr_failure_handoff`,
`pr_conflict_blocked`, `validation_environment_blocked`,
`review_gate_escalation`) is readmitted the same way, including back to
`review` when the checkpoint rules above hold. An implementer-declared
blocker (`task_blocked_by_agent`) is not in that list: resume refuses it and
leaves the task blocked. Its candidate stays uncommitted in the run's worktree,
so save it before requeueing; see [a task blocked by an implementer's
blocker](#a-task-blocked-by-an-implementers-blocker).
Missing stage evidence,
an unrelated or superseding attempt, a manual block, and withdrawn or terminal
states cannot gain review through this repair. A merged PR alone is not review
authority: normal candidate, merge and task-completion guards still run after
restoration. Source checkpoints and prior task history remain unchanged.

A lineage has at most one live resume. While any run in the source's retry lineage
(its `retry_source_run_id` ancestors and everything descended from them) is `pending`,
`running`, or `retrying`, another resume of any member is refused on every surface — CLI,
MCP, and dashboard — with `already has a live resume in its retry lineage (<run_id>)`
(HTTP 409 / code `resume_run_in_flight`, with that `run_id` in the payload). All lineage
runs share one worktree, so a second one would edit it concurrently. The refusal is
atomic: concurrent requests, even from different processes, create exactly one run.
Watch or cancel the named run (`orbit run show <run_id>`, `orbit run cancel <run_id> --confirm`);
once it is terminal, resuming is allowed again. A later resume chains from the run you
name, using that run's checkpoints and `attempt + 1`. To continue from further along,
resume the latest attempt instead of the original source. A lineage run stuck as
`running` after its worker died (for example after a host reboot) is reconciled to
`interrupted` before the check, so it does not block recovery.

Resume first uses the run's pinned definition snapshot, when one was recorded. A run
started from a raw YAML path does not need that job registered under `resources/jobs/`,
and can resume after the original YAML file is gone. Only a run without a recorded
definition snapshot needs its job in the catalog (`orbit job list --all`). Referenced
activities still resolve through the current activity catalog.
A run with no successful checkpoints degrades to a full replay.

## An unchanged published completion observation

A transient read-only completion lookup can spend the run's one final-recovery
attempt by retrying completion in the same worker. It keeps the published commit
SHA, PR and successful checkpoints; it does not reimplement, recommit or repush the
candidate, or restart hosted CI. Final recovery must be enabled for the run.

An eligible lookup is one of completion's authenticated reads made before any
mutation: the PR status, required-check and merge-policy reads, and the
base-refresh and missing-prerequisite evidence reads, such as a commit's combined
status. Only a transient failure of the kind `classify` in
`crates/orbit-engine/src/executor/automation/vcs/operations/process.rs`
assigns qualifies: an HTTP 499 or HTTP 5xx answer, a GraphQL timeout, a TLS
handshake timeout, a connection the peer reset or one `gh` could not open,
including a REST call that never reached GraphQL, GitHub's `we couldn't
respond to your request in time` response, or a GraphQL response containing
`something went wrong while executing your query`. Invalid or truncated
evidence, a changed head, base, policy or identity, a credential, permission,
rate-limit, administrative-rule or other permanent refusal, or a permanent HTTP
4xx diagnostic keep their ordinary failure. If the completion budget expires
between reads or while waiting, completion instead returns the typed
`delivery_completion_budget_expired` hold: the task stays in review, and this
read-only final-recovery path is not dispatched. The PR state the hold reports is
the last one completion read, so the PR may have merged since, through auto-merge
(a hold does not cancel it) or another actor; check the forge. A provider
read that itself errors or exhausts its subprocess timeout is not reclassified
as a budget hold, even when the completion deadline has also passed: unless a
completion mutation started, a qualifying failure holds as
`delivery_forge_observation_unavailable` (below), and any other failure remains
a failure. A failed read never counts as passing required checks; the resumed
completion reads them again.

The host first authenticates the successful commit, preparation, synchronization,
push and PR chain, exact clean checkout on the published head and branch,
current task ownership and remote branch lease. A base that advanced after
publication does not refuse reuse: the receipts stay bound to the base they
judged, and the resumed completion applies its own base-freshness and
required-check handling to the published head. Native validation must have
captured the same task meaning, command list, resolved job, effective
validation environment and review policy. Every command needs its complete
successful host-written log and matching artifact hash. When `sync_base`
rewrote the candidate, the list is `workflow.post_sync_check_commands` followed
by the required commands, in that order, and each needs its log; the captured
policy binds the post-sync list too. A workspace with neither list has no log to
check: its `skipped_no_required_commands` capture must still carry the same
effective policy. With no required commands but post-sync checks on a rewritten
candidate, the post-sync receipts are what is checked. A missing capture, deferred result, known-red result or damaged receipt
grants no reuse. A configured review must have an unchanged successful
settlement and matching host certificate.

This continuation is limited to a failed observation before any merge, automatic
merge, post-publication rebase or repair mutation. A `delivery_preparation`
checkpoint from a `pr_prepare` step before the first push does not exclude reuse:
the published head and validation receipts must still match the completion
binding. A `delivery_preparation_refresh` checkpoint at `sync_base_preparation`
does not exclude reuse either when the host issued it in this run as a refresh
of the initial `prepare_branch` preparation: it names that preparation as its
source, matches its task IDs, workspace path and head, and leaves the candidate
head unchanged. The same receipt and binding checks apply to it. Enabling
automatic source repair does not exclude an otherwise unchanged original
publication. The host checks the existing
repair admissions/publications, source-repair, infrastructure and base-update
reservations, including pending or unreadable records. Any such task history
refuses this narrow continuation, even if the tree or head is unchanged. Merge,
auto-merge and local rebase attempts record write-ahead mutation provenance;
unknown replies keep it. Other rebase recovery checkpoints
(including a refresh that does not meet those conditions), reviewer fixes and a
`failure_activity_checkpoint` require governed recovery.
A retry descendant this process still owns is not that case: when the candidate,
policy and validation are unchanged, the same one in-worker observation retry
applies. A finished retry descendant is requeued under current policy, as a
stopped run below, rather than refused only because the record names a parent run.
Refusals identify mutation provenance, the checkpoint step, the failure-activity
checkpoint or the reviewer repair that prevented reuse. Native policy captures
from before this provenance contract cannot authorize reuse.

The retry waits 10 seconds before completion reads the PR again. Current hosted
checks, merge policy, PR identity and merge state are read again by ordinary
completion, which merges only the published head. Unknown mutation replies
retain the existing reconciliation path; they are not classified as read-only
failures. The original completion deadline and final-recovery charge survive
retries and checkpoint resumes, so a run retries once. A second failed
observation ends the run `held` as `delivery_forge_observation_unavailable`
without the failure handoff: the task and PR stay in review, nothing on the
forge changed, and `orbit job resume <run>` reads the forge again and continues
completion from its checkpoints once it answers. The same hold ends a run whose
job has no final recovery, a read after the completion budget expired, and a
read that repair, reservation or source-repair provenance kept from the
authenticated retry. In auto-fix, a transient required-check read in completion's primary observation after a
merge or auto-merge mutation in this run, or recorded merge, auto-merge or unclassified
completion-mutation provenance, instead holds as `delivery_check_evidence_inconclusive`,
allowing the next auto-fix pass to reread PR status and reconcile the mutation. A read-only
PR status, required-check or merge-capability transport failure after a completion rebase
without a merge or auto-merge request also holds as `delivery_forge_observation_unavailable` (still
refusing the unchanged-publication retry). Transport failures at other
observation boundaries after a merge or auto-merge request still fail. The auto-fix base-tip comparison and repair-admission recheck of required checks is the exception: a read that persists through the provider's bounded retries holds as `delivery_check_evidence_inconclusive` with or without mutation provenance; no in-run observation retry follows, and the next auto-fix pass hands it back to completion.
A permanent required-check evidence read failure in auto-fix, including a
credential or permission refusal, also holds as
`delivery_check_evidence_inconclusive` before or after mutation; it admits
neither a repair agent nor a merge. Permanent forge-read refusals at other
boundaries still fail. `gh`'s
`error connecting to api.github.com` and `dial tcp …: connect: network is
unreachable` count as transport failures.

Changed task meaning, policy, candidate, review repairs, publication,
a live foreign owner, lease or a dirty checkout refuses reuse of the in-worker
continuation, blocks the task with the refusal as its diagnosis and preserves
the publication for explicit governed source repair. The agent cannot override
that refusal by requesting the same stale prefix. A foreign execution whose
record is still running cannot acquire that continuation. A finished run is
not refused only because it is no longer the active owner, provided its owner
probe confirms the recorded worker is gone. When the only fault is a transient
completion observation and the published candidate, policy and validation are
unchanged, final recovery requeues that publication under current policy. A
finished record whose owner probes alive or unverifiable keeps the refusal.
That requeue is not a candidate-changed escalation and does not ask an
operator to inspect the publication and admit source repair. It does not
grant merge authority. When that requeue is successfully applied — or the
host parks the requeue for a human instead — the run ends `held` as
`delivery_forge_observation_unavailable`, preserving the recorded recovery
disposition and without the failure handoff; a failed application of the
decision keeps the ordinary failed outcome. A changed or unauthenticated
candidate is never retried: final recovery records its `candidate-changed`
escalation for human inspection, and when the host applies that escalation the
run ends `held` the same way, with the escalation and candidate preserved and
no failure handoff. A changed policy requeues as a policy change; a
non-transient error and every other escalation keep their ordinary failures. Authenticating the tail for a merge continuation still requires this
process to own the live run, with no retry parent. No successful receipt is
rewritten and no replacement PR is created by the continuation.

### Answer the block decision of a held forge observation

A requeue refuses a run held as `delivery_forge_observation_unavailable`,
because the run did not stop as a failed delivery. So when final recovery parks
such a run and blocks its task, the block-triage decision offers no
**Done — requeue** answer. It offers a single **Keep blocked — resume the held
run** answer (`dismiss`), which applies nothing. The decision's human action
names the next step: once the forge answers, run `orbit job resume <run>`. That
command reads the pull request again at its published head and readmits the task
on the same candidate. The task readout's `resume_command` names the same
command. It appears only while that run is the task's newest delivery, is
stopped `held` on the forge observation, is an exact owner-local single-task
execution of the task and has no discard recorded since it started.

A block decision raised before this change can still show a requeue. Answering
it with a requeue, or with a rewrite that keeps the candidate, is refused
without writing anything. The refusal names `orbit job resume <run>` and the
explicit `orbit task requeue <task> --discard-candidate`. Discarding stays an
explicit operator choice. Escalations of other failures keep their
**Done — requeue** answer and its guarded requeue.

## Requeue a failure-handoff task onto its published candidate

When the work is finished, open the task's block decision in the dashboard or list
it with `orbit decision list`. If **Approve and land** is offered, choose it there
or run `orbit decision answer <request-id> land`. This accepts the option's owner
sign-off, merges the handoff pull request and moves the task directly to `done`.
It does not start another run. Only the operator can choose it; automatic corpus
rules and agents cannot.

The answer is hidden while a required pre-landing review has not settled for the
exact candidate. Requeue remains the route to finish that review. At answer time,
Orbit refuses a missing receipt, changed task specification, live run, mismatched
PR head, closed or draft PR, failed or pending required checks, conflicting merge
or wrong target branch. Each refusal names the condition and leaves the request
open and the task unchanged. Forge branch protection still applies. A matching
`completion.hold` rule is recorded; this explicit human approval satisfies the hold.

A run whose failure handoff published a `[BLOCKED]` pull request leaves the
task `blocked`. When the candidate is sound (the failure was the environment,
not the work), requeue it as an operator decision:

```bash
orbit task requeue <task-id> --reason '<why this candidate can continue>'
```

The MCP equivalent is `orbit.task.recover` action `requeue` with `id`, `reason` and optional
`discard_candidate`; it needs operator authority and is unavailable inside a
managed run. An operator or agent return from `blocked` or `review` to
`backlog` is authenticated the same way: a plain
`orbit task update --status backlog` (and the same move through MCP, HTTP or
the dashboard) applies the requeue publication preflight in the shared core
operation before writing. A publication a
requeue would refuse (a specification changed after publication, or a pull
request or preserved candidate no handoff receipt binds) refuses the plain
update with the same message and discard/explicit-source-repair guidance,
and the task keeps its current status with nothing written to the task,
history or publication. Starting a fresh shipment does not bypass this
authentication. A publication a requeue
would accept is returned to `backlog` with the same `requeued` decision and
publication-preservation record a requeue writes, so its next run resumes
it; with no publication on record the task simply returns to `backlog`. A
plain update with `--discard-candidate` still discards the candidate and
closes the task's undelivered Orbit pull requests.

The requeue waits for the task's run to stop. Final recovery blocks the task
before the run's failure handoff publishes, so while the run is live the
requeue is refused and nothing changes; requeue once it has stopped. A claimed
task's run is a follower's leaf that the owner cannot probe, so while its
execution claim is unsettled the requeue is refused. The refusal identifies
the live linked run, live PR pipeline run, or unsettled execution claim and
its run ID. Run IDs are unique only within a machine's store: the task's
`job_run_machine` qualifies its `job_run_id`. When that binding names another
machine, the owner uses the claim's settlement and never a same-ID local
run, failure-handoff receipt, or publication checkpoint. Inspect the leaf on
its recorded execution host; a bare `orbit run show <run-id>` reads the
selected host's store. A settled claim fences the follower leaf, so an
unrelated same-ID owner run does not prevent requeue.

When `sync_base` fails, the handoff can still authenticate a published head
that matches the owner's host-recorded commit or the handoff's single
preservation commit directly above it. The publication identity and head
lease must still match. A head whose provenance depends on synchronization
requires a successful synchronization checkpoint. The successor prepares
against the current base under the normal bounded synchronization budget.

For an owner-local publication, requeue authenticates the handoff receipt
before taking the task's write lock: the
stopped run is this machine's own single-task delivery, conclusively stopped
and still the task's newest execution, its candidate was not discarded, and
the task specification is unchanged. Under the lock it re-checks that the task
is still blocked and unchanged, records a `requeued` decision that supersedes
the escalation, plus the publication-preservation record, and returns the task
to `backlog`. The decision is written only with that record: a discard, or a
requeue with nothing published, leaves the run's escalation as its recorded
outcome. Both records are written by `system`, because the next run trusts
only Orbit's own records; the operator's name and reason are on the status
change and its comment. A requeue after a re-block of the same stopped run
finds that identical record already on the task and appends no second one; the
`requeued` decision from the first requeue stands. The answer names the pull request, branch and head the
next run resumes. That run re-authenticates the same receipt and adopts the
branch without re-implementing (`resumed_carried`, `implement: false`). Commit,
validation, push and landing run afresh on the same pull request, which
later moves between `backlog` and `someday` do not close. Review follows the
successor run's own captured `review.timing`, not the requeue: with `off` (the
workspace default) `landing_review_gate_admit` reports `applies: false`
(`review_before_landing_off`) and the `landing_review` step is skipped; with
`before_landing` (for example `--review before-landing` on the successor run)
the published candidate is reviewed in its before-landing review; with the
supported legacy `before_pr` (or `--review before-pr`) it is gated at
`review_gate_admit` before push. That authentication of the publication is
independent of the successor's review timing: it preserves the publication and
does not select review. Its `[BLOCKED]` title
is not rewritten.

A refusal changes nothing. A specification edited since the publication is
reported with its exit: `orbit task update <task-id> --status backlog
--discard-candidate` on the operator CLI, since `orbit.task.update` does not
accept `discard_candidate`. That command records the discard, returns the task
to `backlog` and closes the task's undelivered Orbit-authored pull requests. It
is the equivalent route to a requeue's discard, without a recorded requeue
decision. An operator requeue carries the same discard across CLI, MCP, remote
and dashboard (`orbit task requeue <task-id> --discard-candidate --reason ...`,
`orbit.task.recover` action `requeue` with `discard_candidate: true`, or the
dashboard's requeue), including for any other open task carrying a stopped
published or retained candidate; terminal tasks (`done`/`archived`), live local
runs, unsettled claims, and non-blocked tasks with no discardable candidate are
refused without changing history. In the dashboard, a task
with a published or retained candidate offers **Discard candidate** in
open statuses by requesting `detail_candidate=true` for the open
task. Its detail then reports `published_candidate` when the evidence can be read.
Confirm the consequences and enter a reason. The action
records the dashboard actor and reason, discards the candidate, closes its
undelivered Orbit-authored pull requests, and returns the task to `backlog`.
A held run has already stopped; a live run or unsettled claim is refused and
left untouched. A forge closure failure is reported after the requeue and can
require manual cleanup. Answering a block-triage
decision option whose rewrite changes the description or acceptance criteria
of a task that holds a published or kept candidate discards that candidate with
the answer: it applies the rewrite, records the discard in the task history,
closes the task's undelivered Orbit pull requests and says so in the answer's
comment. An option that leaves the specification alone keeps the candidate
resumable. The next run implements fresh. A closure the forge refuses is
reported in the answer
(`discard_closure: incomplete`), and the requeue stands. Any other refusal of the
publication (an interrupted or timed-out run, a newer execution, a foreign
source) offers the same discard exit. Also refused, with
the same discard exit:

- a run that published through its own push and `pr_open` steps whose
  pull request is not ready to land (see
  [An escalated run that published its own pull request](#an-escalated-run-that-published-its-own-pull-request));
- a task last delivered by an owner pull-request run, with no handoff receipt,
  that still has a pull request or preserved candidate on record, which its
  next run would refuse to start from. A claimed delivery keeps its own
  candidate contract and is not refused this way: the requeue resumes the
  candidate the owner kept from the claim, as the
  [distributed drain runbook](RB-07-distributed-drain.md) describes;
- a stopped run whose publication an earlier requeue already preserved on the
  task, when the task has changed since in what its digest covers (its
  meaning, required tools, crew or complexity). That record no longer
  describes the task, and a second one would make the next run refuse, so use
  discard.

A final-recovery requeue preserves a run's own publication only when the run
is this machine's exact owner-local single-task execution, the identity the
next run's `candidate_resume` authenticates. Otherwise it blocks the task
instead of admitting a successor that would fail before implementation: the
diagnosis names the failed predicate, and a `final_recovery_unresumable_publication`
history entry records it as `reason` (`source_machine`, `task_machine`,
`claimed_input`, `task_set`, `local_pull`, `execution_claim`, `job_kind`,
`local_identity_missing` or `pr_checkpoint_missing`). For the identity
refusals, discard the candidate
(`orbit task update <task-id> --status backlog --discard-candidate`) so the
next run implements fresh, or use explicit source repair. Owner-source
refusals end with the same reason code, except
`local_identity_missing`, which keeps the retained `source repair refused:
local identity missing` refusal. That block is the requeue guard and is
unchanged. `pr_checkpoint_missing` means the run pushed without an
authenticated successful `pr_open` checkpoint, so the successor has no
authenticated pull request to adopt. For an initial publication without
inherited source-repair input, discard the candidate and retry fresh; explicit
source repair cannot admit it. The failed-open exception is limited to a
failed `pr_open` whose failed source already carries operator source-repair
input and whose failed attempt is authenticated. It does not widen source-
repair admission. A later `candidate_resume` that still meets an operator-decision
refusal (no unique requeue binding, a publication that predates the current
binding, a pushed head that is not the reviewed publication head, a retained
local branch that moved, a source that is not an exact
owner-local single-task execution, or a source that is live, discarded,
changed, or lacks an applied requeue) holds the run as
`delivery_source_repair_decision` with the same message and next step. It does
not requeue, discard, or resume. `local_identity_missing`, untrusted
preservation, a missing operator reservation, and a changed remote or
pull-request identity still fail that run.

The blocked-task backstop is stricter: its decision is recorded under the
recovery run, not the publishing run, so it can never preserve the failed
episode's publication. When that episode still holds a published candidate —
the publisher's own `push`/`pr_open` checkpoints, a failure-handoff
checkpoint with any decision other than `no_candidate` (an unknown or missing
decision stays fail-closed as a possibly published candidate), or a pull
request recorded for its pipeline run — a backstop
`requeue`, and a backstop `rerun_ci` that would requeue, are refused before
any forge rerun. The task stays `blocked`, no publication-preservation or
requeued record is written, and the escalation names the publishing run and
the supported route: an operator requeue (`orbit task requeue <task-id>`),
which preserves the publication under the publisher's own binding, or
explicit source repair (`orbit run` action `resume` with `source_repair` for
the publishing run), with `--discard-candidate` only to implement fresh. A
backstop requeue of an episode that published nothing — including a stopped
delivery whose failure handoff recorded `no_candidate` with no `push`/`pr_open`
or task pull request — is unchanged, as is
in-run final recovery of the publishing run itself.

### An escalated run that published its own pull request

A run can push and open its pull request through its own `push` and `pr_open`
steps and then stop without landing in any of four terminal owner-local states:

- `failed` after final recovery recorded a publication-preserving requeue, such
  as settling an expired wait for the base's required checks to turn green (the
  failure handoff does not run); or when its failure handoff kept the pull
  request open and unmerged (`review_completion_failure` or
  `landing_review_failure`) and final recovery escalated so the task stayed
  `blocked` with no `[BLOCKED]` pull request;
- `cancelled` after pushing and opening the pull request (no failure-handoff
  receipt);
- `held` for a before-landing review decision (`review_decision_pending`); or
- `success` with its pull request open (for example, a review-only run in
  `review`, or moved to `blocked`).

Requeue can carry a green candidate (or one on a forge-confirmed
zero-required-check base); explicit source repair can authorize repairs to that
same publication under fresh operator policy. The admission rules below govern
requeue only; source repair has the separate, stricter status and field
prerequisites described after them.

Once every required check has passed on the recorded head (or the forge
positively confirms the base branch configures no required status checks):

- from `blocked`, requeue the task with
  `orbit task requeue <task-id> --reason '<why the published head can land>'`
  (or `orbit task update <task-id> --status backlog`);
- from `review`, `orbit task requeue` is refused (`only a blocked task can be
  requeued; <task-id> is review`), so use the plain backlog return
  `orbit task update <task-id> --status backlog` (or append
  `--discard-candidate` to close the pull request and implement fresh).

A pull request that conflicts with its base is refused by both entry points, and
by a `block_triage` decision's requeue answer, whatever else holds; waiting does
not clear it. Whether explicit source repair on the publishing run
(`orbit.run` action `resume`, `source_repair` `inspect`, then `submit` the
returned binding with a `request_key` and a `diagnosis` naming the conflict)
is admitted, and which fields it requires, depends on both the task's status
and the source run's state:

- **Status prerequisites:** in `review`, source repair admits `held`
  (`review_decision_pending`), `cancelled`, `success`, and kept-inline `failed`
  publications. In `blocked`, source repair admits only a `held`
  (`review_decision_pending`) or kept-inline `failed` source (and supersedes an
  open requeue decision while keeping the candidate). Normally bound `success`
  and `cancelled` runs fail the source-repair status gate while the task is
  `blocked` (and `blocked` cannot transition back to `review`), so discard the
  candidate with `orbit task update <task-id> --status backlog
  --discard-candidate` (or `orbit task requeue <task-id> --discard-candidate`)
  to close the pull request and implement fresh.
- **Field prerequisites (`unmet_acceptance` and `policy_digest`):** a `held`
  (`review_decision_pending`) or `cancelled` source returns `policy_digest:
  null` on `inspect` and refuses rework fields on `submit`, so leave
  `unmet_acceptance` and `policy_digest` unset. A `success` or kept-inline
  `failed` source (`review_completion_failure` or `landing_review_failure`)
  returns a `policy_digest` on `inspect` and requires both `unmet_acceptance`
  evidence on the published candidate and that inspected `policy_digest` on
  `submit` (pass `"adopt_retained_edits": true` on `inspect` if a kept-inline
  `failed` run left uncommitted edits in its checkout).

Both entry points apply the same publication authentication, preserve PR repair
attempts, and cannot authorize repair or renew an expired completion deadline.
A `review` task with failed, pending, missing, or stale required checks stays in
`review`, and its refusal names
`orbit task update <task-id> --status backlog --discard-candidate` without
suggesting blocked-only `orbit task requeue`. The requeue resumes the pull
request only when all of these hold, and otherwise refuses with nothing written:

- the stopped run is this machine's own single-task delivery, conclusively
  stopped (`finished_at` set and worker stopped) in `failed`, `cancelled`, or
  `success` state, or `held` for a before-landing review decision
  (`review_decision_pending`), still the task's newest execution, and its
  candidate was not discarded;
- for a `failed` run whose failure handoff ran (and any non-failed run that
  recorded a `pr_failure_handoff` receipt naming itself), the receipt names
  this run and the task, keeps the pull request
  (`review_completion_failure` or `landing_review_failure`), and its recorded
  task specification still matches the task. A failed run whose final recovery
  already requeued the publication has no failure-handoff receipt; instead,
  task history must contain exactly one trusted, system-authored schema-v1
  non-handoff preservation for this run and record the final recovery outcome
  as `Requeued`. The task specification must still match the run, with no later
  edit to its description or acceptance criteria. The published-head identity
  and required-check conditions below still apply. For a `cancelled`, `success`,
  or `review_decision_pending` `held` run without such a receipt, task history
  likewise records no `task_fields_updated` edit to the task description or
  acceptance criteria at or after the run started;
- the run's checkpoints authenticate the branch, and the pull request is open
  and unmerged at the authenticated published head: the recorded pushed head,
  followed through any recorded `pr_auto_fix_pushed` entries and, only for a
  review-decision hold (a before-landing review that did not approve, which ends
  its run `held` with `review_decision_pending`), the host-attested reviewer
  fast-forward its failure handoff pushed ([review-gate.md](RB-16-review-gate.md)).
  That published identity must match the remote branch and pull request exactly.
  The retained local branch matches that published head, a host-certified clean
  base-chase tip, or, for a stopped failed run or review-decision hold, the
  attested reviewer repair its failure handoff preserved: a commit `R` above the
  published head `P`, recorded as `reviewer_preservation` with decision
  `preserved` and kept on `refs/orbit/candidates/<task>/<run>`
  ([review-gate.md](RB-16-review-gate.md#requeue-a-preserved-reviewer-commit)). The requeue answer's
  `resumes` object reports `P` as `head_sha`, `R` as `candidate_head_sha` and the
  ref as `candidate_ref`. `P` stays the remote branch and pull request head, and
  the successor adopts `R` and publishes it under a lease on `P`. A
  `preserve_failed` or `commit_refused` handoff preserves no such commit and is
  not a candidate (see [review-gate.md](RB-16-review-gate.md));
- the pull request does not conflict with its base, and the forge reports every
  required check on exactly that published head as passed: none failed, none
  unfinished, and none configured by classic branch protection or a readable
  ruleset missing from the head's results (`required checks have not reported
  on the recorded head: <names>`). Checks on another head describe a different
  candidate and are refused. The required-check policy then decides which of
  these cases applies:
  - unknown policy (classic branch protection or a repository or organization
    ruleset is unreadable or truncated) is refused as `required check policy is
    unreadable`, even when every reported check passed;
  - readable policy that requires status checks, with no required check
    reported as passed on the head, is refused as `the recorded head reports no
    required check, so none has passed`;
  - readable policy that requires status checks, with at least one required
    check passed but a configured check the head never reported, is refused as
    `required checks have not reported on the recorded head: <names>`;
  - readable policy that positively confirms the base branch configures no
    required status checks (neither classic branch protection
    `requiredStatusChecks` nor a repository or organization ruleset requires
    any) is accepted with no required check reported.

Requeue resolves the task's bound execution, and that execution must be the
stopped `failed`, `cancelled`, or `success` run, or `review_decision_pending`
`held` run, that published the candidate, still the task's newest execution. A
footprint-held run that adopted the publication and recommitted it is bound to
the task after terminal cleanup, and it is none of those admitted source states,
so requeue refuses it. Its identical-tree commit is not a requeue input. The
next ordinary delivery adopts the publication through that run instead (see
*A cancelled published source repair*).

It writes the same `requeued` decision and publication-preservation record a
final-recovery requeue writes, and the answer's `resumes.source` is
`pipeline`. The next run sets up a fresh worktree, adopts the branch and pull
request without re-implementing (`resumed_carried`), then validates, pushes
and lands it afresh. Review follows the successor run's own captured
`review.timing`, not the requeue: with `off` (the workspace default)
`landing_review_gate_admit` reports `applies: false` (`review_before_landing_off`)
and the `landing_review` step is skipped; with `before_landing` (for example
`--review before-landing` on the successor run) the published candidate is
reviewed in its before-landing review; with the supported legacy `before_pr`
(or `--review before-pr`) it is gated at `review_gate_admit` before push.
Requeue authentication preserves the publication independently of that timing;
it does not select review for the successor. The stopped run's worktree does not
have to exist.

When checks are still running, requeue once they pass. When the candidate
needs source changes, use the explicit repair protocol below. A pull
request that already merged is settled with `orbit task settle-merged
<task-id>`; a closed one, an unexplained moved head or remote drift (a head that
moved to anything other than a recorded auto-fix or an attested reviewer
commit), or a changed specification leaves `--discard-candidate` as the exit. A
run whose receipt was written before the receipt named its run and
specification is refused the same way.

Do not resume such a run with `orbit job resume`. Its checkpoints reuse the
stopped run's worktree, and a resume whose recorded worktree no longer exists
is refused before the task or the lineage changes.

### Repair a kept inline publication after completion expired

Use `orbit.run` action `resume` with `source_repair` on the owning host when
the run published through its own host steps but its candidate needs repair.
This works with red hosted checks and an expired completion budget. It grants
one new repair attempt on the original branch and PR; it neither renews the
old completion deadline nor resumes the old completion authority.

Select the **original publishing run** explicitly, even when the task now names
a later failed attempt with no publication. Use `orbit.run` action `list` and
the original run's checkpoints and failure receipt to identify it; do not pick
the newest run merely because it is the current binding. Stop all delivery
attempts first. Inspect with:

```json
{
  "action": "resume",
  "id": "<original-publishing-run>",
  "source_repair": {"action": "inspect", "task_id": "<task>"}
}
```

Inspection requires a conclusively stopped owner-local single-task publisher
with settled final recovery (or the in-place `resume` shape below) and a
kept-publication receipt naming that run, task and unchanged task
specification. The receipt is scope and preservation
evidence, not a publication or validation certificate. Original successful host
commit, preparation, synchronization, review corrections, push and PR
checkpoints must authenticate the published head P and candidate. The origin
repository and current open, unmerged PR must match the bound identity; the
remote branch and PR must name the bound branch and both heads must equal P
exactly, with automatic merge disabled, unless explicit operator source repair
authenticates a **base-only merge** commit M on the remote branch and PR head
(two-parent merge with first parent P, second parent an advancing commit on the
first-parent lineage of `origin/<base_branch>`, exact clean merge tree equal to
`git merge-tree --write-tree --no-messages P M^2`, unchanged task specification
and no discard since the source started). For a verified base-only merge,
`binding.head_sha` is M (the remote lease), `binding.candidate_head_sha` is P,
`binding.base_only_merge` binds `(P, M^2, M^{tree})`, and the local branch must
be at P or M. Normally the retained local branch
also points to P. It may instead
point to an unpublished candidate tip T when the source run's current
host-certified clean base-chase checkpoints form an unambiguous chain from P
to T and T still contains the last chase's target base. The binding records T
as `candidate_head_sha`; publication uses a lease on P. Any other local branch
movement is refused. Missing, contradictory or
ambiguous evidence refuses before any source effect; no replacement PR is
created. A dirty retained checkout also needs explicit reconciliation: adopt
its edits (below) or discard them.

The lineage check is separate from the publication checks above, and it runs
first. Every newer execution of the task must be an acknowledged replacement: a
conclusively stopped, cancelled, failed-before-source (with settled final
recovery) or held-before-source owner-local run. For an inline
publication, a completion retry whose publication checkpoints match the original
is also acknowledged. So is a held completion retry, such as an out-of-run auto-fix
hand-back, whose own final-recovery `resume` republished the same pull request
from the original's worktree: inspection binds that retry and its republished
head, which must descend from the head Orbit itself last published (the
original's push or a recorded auto-fix push) through the receipt's repair
commit. The task must be bound to the newest of them. A
footprint-held run passed candidate adoption and recorded its own `commit`
checkpoint, so it is neither a held-before-source replacement nor a matching
completion retry. Inspection therefore refuses before the branch is bound, and the
identical-tree recommit is not an input here. The next ordinary delivery adopts
it instead (see *A cancelled published source repair*).

**Final recovery resumed the run in place, then it failed again.** A final-recovery
`resume` continues the same run, so a later completion failure leaves the run
`failed` with an applied `resume` receipt, not an escalated or requeued one, and
final recovery does not run a second time. The task stays in `review` with the
PR open, often red, after Orbit's own auto-fix attempts. Inspect that same
publishing run. The host's receipt on the run's checkpoints must be an applied
`resume` for this task, keyed to this run, that carried no host repair commit,
beside the kept-publication receipt. The binding's head is the PR's current published
head, reached only through the `pr_auto_fix_pushed` entries the run recorded from the
originally pushed head; any other move, whether another run or actor recorded it or
nothing did, refuses as drift. This route never admits a host-attested reviewer
fast-forward. An incomplete before-landing review pushes its reviewer commit in its
failure handoff, but that run ends `held` with `review_decision_pending`, not
`failed`, and this in-place repair admits only a `failed` run. That push belongs to
the stopped review-decision hold route, where requeue resumes the pull request at the
attested reviewer head ([review-gate.md](RB-16-review-gate.md)).
Submit with the usual explicit `unmet_acceptance` and inspected `policy_digest`.
The repair is review-only: `completion: "review"`, `auto_fix: false`, no merge or
completion authority, no historical deadline renewed and no auto-fix ledger entry
rewritten. The attempt counts against the PR's shared repair budget of three,
so this route is available only while that budget has a slot remaining. With
two auto-fixes spent, one slot remains and this explicit generation is the
third attempt. A PR whose auto-fix spent all three attempts is refused and gets
no explicit generation. Retry it with the identical key to replay; a replay
returns the existing admission and spends no further slot. Never edit the
receipt, ledger or binding by hand.

The returned `binding.superseded` names the task binding being acknowledged
and digests the complete stopped delivery lineage within the 64-run inspection
window. Every intervening replacement must meet the cancelled/empty failed
successor contract below. Completion-only checkpoint retries must trace back
to the original publisher and preserve its exact publication prefix and final
and rebase recovery checkpoints. A supported completion-repair grant may have
cleared and renewed the deadline before its reader failed. Inspection matches
that grant's task, source, PR, head, blocker and drain against its unique host
start record; copied input alone grants nothing. Later plain retries must
preserve the renewed deadline and marker. An inherited failure receipt must
match its actual origin's complete receipt, belong to the original publication,
and remain unchanged through every intervening parent. No old receipt or run
is rewritten to make this proof fit.

The grant records permission, not proof that a repair ran. Admission still
requires bounded host step-start audits, unchanged non-null outputs and
publication checkpoints, no repair-agent admission or mutation provenance, and
no source-work step or dirty or divergent shared checkout. Missing or ambiguous
grant, receipt-origin or parent history refuses. A held retry is acceptable only after its worker
has conclusively stopped. Active, foreign, claimed, missing, changed or
candidate-producing members refuse; none is silently skipped to find an older
usable publication. A change to a member invalidates the inspected binding.

Review `binding`, `review` and `policy_digest`, then submit the exact objects
using the existing [bounded rework payload](#explicit-rework-of-a-successful-unmerged-publication)
with this original run's `id`, a fresh `request_key`, a concrete `diagnosis`
and `unmet_acceptance` evidence naming the failed check and published head.
Keep the task specification unchanged; changed scope requires separate
reconciliation. The operator testimony authorizes the repair; inspection does
not certify the diagnosis or waive hosted checks.

The append-only reservation captures current validation/review policy and
operator provenance before admission. The new run has `completion: review`
and `auto_fix: false`, inherits no successful checkpoints, and must implement,
validate and undergo configured review afresh. Publication remains lease
checked and reuses the original PR. The lineage and current policy are checked
again before source effects. Replay the identical key and payload after an
unknown reply; a divergent payload or another key on that reserved head refuses.
Original failure evidence, receipts, deadlines and retained candidates stay
intact. This repair grants no completion, merge or automatic-fix authority.

The operational case remains ORB-19689 / PR #6851; ORB-19771 owns its
post-deployment inspection, submission and recovery. After deploying this change
to its owner, an operator still needs to verify the stopped lineage, inspect
the original publishing run ending `0437-c18`, review the exact current PR head
and submit the repair with fresh policy and the red help-entrypoint evidence.
Then observe the same-PR repair's native validation, configured review and
hosted checks; make any subsequent landing decision separately. The offline
fixtures require no live owner credentials and do not perform that recovery.

#### Adopt final-recovery edits left in the publisher's checkout

Final recovery can fix a candidate-specific failure (a lint error, say) and
then escalate while the base is red, leaving that fix uncommitted in the
original publishing run's checkout. Plain inspection refuses with `inline
publication left uncommitted work`, and green requeue cannot accept the old
red head. Do not copy the patch, archive the worktree or edit it by hand.
Inspect the same original publishing run with explicit adoption:

```json
{
  "action": "resume",
  "id": "<original-publishing-run>",
  "source_repair": {"action": "inspect", "task_id": "<task>", "adopt_retained_edits": true}
}
```

Inspection stays read-only: it reads the checkout's status and its
`git diff --binary --full-index HEAD` with optional locks off and writes
nothing. Every check above still applies. In addition, the reply's
`binding.retained_patch` records the patch's `sha256`, size in `bytes`, its
`base_sha` (the checkout's `HEAD`) and the changed `paths`. The reply's
top-level `retained_patch` carries the exact patch text when the patch is valid
UTF-8. A patch with other bytes (for example a Latin-1 edit) arrives instead as
`retained_patch_base64`: decode it and confirm the byte count and SHA-256 equal
`binding.retained_patch.bytes` and `.sha256` (`base64 -d | sha256sum`), then
review the decoded bytes before submitting. Inspection refuses when:

- the source is not a failed kept inline publication whose final recovery
  settled (escalated or requeued) or applied its `resume` in place;
- the checkout is missing, clean, holds an untracked or unmerged path, has a
  Git link (submodule) in its index, has a truncated listing, or its patch
  exceeds 8 MiB. Git links are refused even when apparently clean because
  inspection does not enter nested checkouts to verify their state; reconcile
  such edits manually;
- the checkout's `HEAD` is not the binding's candidate head.

Submit the inspected binding unchanged with the usual `request_key`,
`diagnosis`, `unmet_acceptance` and `policy_digest`. Leave
`adopt_retained_edits` out of the submit: the binding carries the choice.
Submit reads the checkout again and compares the whole binding, so any of
these refuses before a reservation, push or task lifecycle change: a stale
or unreadable patch, a changed PR head or remote lease, an unsettled claim, a
live owner, or a foreign or rebound scope. Replaying the identical payload
returns the original successor and spends no second repair attempt. The
attempt counts against the PR's shared repair budget like any other.

The successor is the same review-only repair as above, on the same branch and
PR under the lease on the published head. Its `candidate_resume` squash-merges
the candidate, asks the host for the bound bytes (reread from the original
checkout and checked against `sha256`), checks the digest again and applies
them with `git apply --3way`. The implementer then starts from the candidate
plus those edits, as uncommitted changes. It is told the source run, digest
and paths, and the delivery commit, validation and configured review cover
them. A patch that no longer applies refuses the run, and so does a candidate
that conflicts with the moved base: the bytes never land over conflict
markers. A three-way conflict inside the patch goes to the implementer as a
`conflict` repair; for a binary or unmarked conflict, `candidate_resume` saves
the conflicting sides under `.orbit/tmp/` and names them in the repair output
so both versions stay recoverable after the index is reset. If a side cannot be
saved, the successor is refused with the index left unreset: the refusal names the
conflicting paths still unmerged, the sides already saved and that the source
checkout and recorded patch are untouched. Inspect the source repair again for a
fresh successor. The task history entry
`source_repair_retained_patch_applied` names the request key, source run,
patch digest and successor run. The original checkout and its edits stay
intact. Leave it for worktree GC after the successor publishes.

### A task blocked on transient infrastructure

A deterministic delivery step (worktree, locks, commit, branch, push, pull
request, review gate, completion) that lost only to a busy lock (`lock_busy`,
a file-lock timeout) or a locked task store did not judge the candidate. Final
recovery classifies it without an agent, blocks the task with a
`transient_infra_blocked` history entry, and the failure handoff still
publishes the candidate. A validation step's failure is never classified this
way, even when its output quotes the same text, and neither is a claimed
leaf's: its task belongs to its owner, and its recovery agent decides as
before. `orbit task recheck-blocked` lists these blocks with their class, pull
request, whether the probe passes now, how many requeues they have taken, and
what holds one (`held`).

The probe is a proxy, not a replay: it checks that the task store takes an
immediate write transaction and that the task's own write lock is then free.
It cannot take the lock that actually timed out, which may have been another
file lock or a remote owner's, so a condition that persists elsewhere can
recur after a requeue.

The owner's clock tick, and `orbit task recheck-blocked --confirm`, requeue a
cleared block onto its candidate through the same records as the operator
requeue, so the next run resumes the same pull request. `recheck-blocked`
reports what holds a block (`held`). Two holds are temporary, and the clock
retries once they pass:

- its run, or an execution claim of the task, has not conclusively stopped
  (its failure handoff may still publish);
- the last attempt hit a transient error (the remote, the forge or the store
  did not answer). It is recorded as `transient_infra_requeue_deferred` and
  retried no sooner than ten minutes later.

The others leave the block for an operator `orbit task requeue`:

- someone other than Orbit's automation commented on or wrote to the task
  after the block: a human's call stands;
- an attempt found that its publication does not authenticate. That refusal is
  recorded once (`transient_infra_requeue_refused`), so the forge is not asked
  again on every tick;
- five attempts in a row hit transient errors.

Each publication (or, when nothing was published, each task) takes at most
two such requeues; after that the task stays blocked for an operator. A
claimed worker that could not reach its owner (`owner_route_unavailable`) is
held for an operator decision immediately: final recovery skips it, release
evidence preserves host suppression, and the owner blocks the task rather
than retrying it. Resolve the route and explicitly requeue the task.

## Explicit rework of a successful unmerged publication

A successful owner PR run can still leave an acceptance criterion unmet, such
as a complete hosted Check exceeding its required runtime. An operator on the
owning host can authorize bounded source rework through the same explicit
source-repair protocol. A changed task description alone grants no continuation.
Generic resume and automatic candidate reuse do not acquire this authority.

First update the task's canonical remaining specification and record the
diagnosis and evidence for the unmet acceptance on the published candidate.
Inspect the original **successful publishing run**, using its `id` with
`orbit.run` action `resume` and
`source_repair: {action: "inspect", task_id: "<task>"}`. The task must remain
in review and bound to that exact stopped, owner-local single-task run. A newer
binding, a live or foreign owner, a claimed delivery, or a merged/closed PR
refuses inspection. Original host publication checkpoints, candidate/base,
retained branch, repository, PR identity and remote branch lease must meet the
inspection checks above, including the certified P-to-T exception.

Review the returned `binding`, `review` and `policy_digest`. Submit the exact
binding and policy digest with `action: "submit"`, a new `request_key`, a
`diagnosis` describing the bounded implementation work, and `unmet_acceptance`
identifying the criterion and evidence (for example, the measured Check
duration and hosted run/job on this candidate). Both text fields accept
1–32768 bytes. For example, the submit payload is:

```json
{
  "action": "resume",
  "id": "<successful-publishing-run>",
  "source_repair": {
    "action": "submit",
    "task_id": "<task>",
    "request_key": "bounded-rework-1",
    "binding": "<exact binding object from inspect>",
    "policy_digest": "<current digest from inspect>",
    "diagnosis": "Repair the remaining bounded source behavior on this PR.",
    "unmet_acceptance": "Criterion and observed evidence on the published head."
  }
}
```

Replace the `binding` placeholder with the returned JSON object, preserving all
fields. This is an explicit operator decision about the current task
meaning; evidence text is retained as operator testimony, not independently
certified by the recovery endpoint. Scope, publication, authority or policy
drift requires another inspection. Policy covers the current resolved delivery
definition, native gates, validation environment, crews and configured review;
it is checked again before applying or publishing the admitted source.

When the successful publisher was itself an operator repair, its original
reservation, unique run link, successful branch adoption and immutable
predecessor still authenticate the publication. That historical admission is
provenance; a new operator decision binds the current specification separately.
It does not reuse the old admission as authority for changed work.

The append-only reservation binds that evidence and diagnosis, the inspected
publication and current task meaning, the operator and current policy. Repeat
an identical request key and payload after a lost reply to recover its one
durable continuation. A divergent payload or another key for the reserved head
cannot create a second worker. A replay reports the existing attempt, including
a stopped attempt, and never restarts it.

The continuation adopts the authenticated branch and original PR and requires
fresh implementation. It inherits no validation, review or completion
checkpoints. The current `workflow.required_validation_commands` list is captured
with the review policy and applied to the new candidate. An explicitly empty
list is supported, including workspaces that rely on hosted required PR checks:
native validation records `skipped_no_required_commands` with no command receipts,
not a passing check. A nonempty list must run successfully and retain fresh
candidate-bound evidence. Changing the policy invalidates the admission; an
empty list does not waive configured review or hosted required checks. Hosted
checks and ordinary review remain required for acceptance. Previous green
correctness checks do not establish rework acceptance. Completion stays at
`review`, automatic repair is disabled, and this authorization grants no merge.
The original successful execution, performance observations, receipts and
retained checkout stay intact. No replacement PR, synthetic failure or
cancellation, checkpoint edits, or release/install action is involved.

## A source-repair reservation stranded before run admission

Before submitting source repair, author the task's real execution plan through
normal task updates. A blocked or review task cannot enter `in-progress` with
an empty plan or the unauthored-plan placeholder. Source repair now preflights
these lifecycle prerequisites before reserving an attempt, charging the repair
budget, changing task state or submitting a worker. Lifecycle guards remain in
force.

An older binary may already have persisted `source_repair_reserved` before
refusing that transition. An ordinary submit cannot reuse its old consent after
the plan changes, and a new key cannot spend another attempt on the same head.
On the owning host, an authenticated operator can reconcile this **unbound**
reservation explicitly:

1. Preserve the original request, reservation and receipts. Correct only the
   missing or placeholder plan through a legitimate task update. Leave the
   original publishing run, stopped successors, PR and branch untouched.
2. Inspect the original publishing run again with `source_repair.action: inspect`.
   Review its fresh `binding`, `review`, `policy_digest`, immutable `reservations`
   and `reservation_digests` (a map from original request key to payload digest).
3. Submit `action: reconcile` through the same operator `orbit.run` action `resume`
   route. Supply the **original** request key, its `reservation_digest`, the fresh
   binding, and the original diagnosis, unmet-acceptance evidence and policy
   digest. This is a new authorization of the corrected plan, not a retry of old
   consent. For successful or kept inline publications, both rework fields remain
   mandatory.

```json
{
  "action": "resume",
  "id": "<original-publishing-run>",
  "source_repair": {
    "action": "reconcile",
    "task_id": "<task>",
    "request_key": "<original-key>",
    "reservation_digest": "<reservation_digests[original-key] from inspect>",
    "binding": "<fresh binding object from inspect>",
    "policy_digest": "<unchanged current digest from inspect>",
    "diagnosis": "<original diagnosis>",
    "unmet_acceptance": "<original unmet-acceptance evidence>"
  }
}
```

Replace the binding placeholder with the returned object. The host accepts
only correction of an empty or placeholder plan: every other meaning field,
original source/head/PR/lease, complete stopped lineage, policy, authenticated
actor and provenance must still match. A reservation without its original full
policy digest cannot establish unchanged policy and refuses reconciliation.
A valid earlier plan cannot be replaced
through this operation. Changed or uncertain evidence refuses without starting
work or altering the reservation.

The append-only `source_repair_reconciled` event retains both the immutable
original reservation and the fresh authorization. It keeps the original key,
payload, history and budget charge; original completion deadlines and receipts
are untouched. The run uses the fresh binding and freshly captured review
admission, stays `completion: review` with `auto_fix: false`, and owes current
native validation, review and hosted checks. It reuses the same PR.

After a lost reply, replay the **identical reconciliation payload**, even if
inspection is no longer available because the admitted worker rebound the task.
Concurrent requests and interrupted worker-start replies resolve the same run;
they never launch another worker or add another reservation or charge. Missing,
contradictory, ambiguous or truncated run-link evidence refuses safely. If the
original reservation already admitted a run, replay its original submit payload
instead; reconciliation does not restart a stopped attempt. No raw store or
receipt edits, plan rollback, candidate discard, replacement PR, merge or deploy
is part of this recovery.

## A cancelled published source repair

A transient completion-observation failure can requeue an owner-local task
whose candidate is already published. Final recovery records the task meaning
with its requeue decision. The next admission authenticates the successful host
commit, preparation, synchronization, review correction (if any), push and PR
checkpoints, then checks the retained branch, remote lease and exact open PR.
The remote branch and PR must both match the authenticated published head P.
The retained branch may instead point to a candidate tip T only when the
source run's current host-certified clean base-chase chain connects P to T and
T still contains the last chase's target base. The successor adopts T as its
candidate and publishes under a lease on P; unexplained local movement or
remote/PR drift is refused.
If setup lost its reply after rebinding the task, admission selects only the
immediate preceding owner PR run from durable task-bound history; it never
searches past a newer attempt for a usable publication.
It adopts that PR's branch and skips implementation when the candidate applies
cleanly. Conflicts require repair. Current validation, review and completion
policy still apply; old successful checks confer no approval, and review and
recovery budgets retain their existing charges. The original execution records
and retained checkout remain available; branch adoption renames the old local
branch aside without changing its commit or files.

If Orbit's own auto-fix moved the published branch before the requeue, or an
incomplete before-landing review's failure handoff pushed its reviewer commit as
a fast-forward, the next run adopts the authenticated published head reached
through those steps: the `pr_auto_fix_pushed` records written by Orbit for the
same run and pull request, followed by any host-attested reviewer push receipt.
When an auto-fix repair changed files the task does not declare, the next run's
commit adds them to the task's context files as usual, and that addition does
not void the adoption. A published branch move with no such recorded provenance
is an unexplained move and is refused as drift.

A requeue that kept its publication does not wait behind other tasks' context
locks. In a PR-mode workspace, `orbit run readiness` and the dashboard show
the task as eligible and `resuming published delivery (PR #N)`
(`published_delivery` in JSON), even while another task holds one of its
files. Its gate takes a reservation that holds no files
(`footprint_deferred: true`, naming the holders it did not wait on), unless
the run carries an operator's explicit ship (`operator_readiness_override`):
the gate then un-defers that footprint (`footprint_deferred: false`) and
records a `readiness_overridden` event naming the holders it overrode. The
run then re-applies the unchanged published patch, which is not an edit.
Before the first agent that may edit, a run without that mark takes the
task's footprint locks and waits while another task holds them. Those agents
are an implementer repairing a conflicting re-application, a reviewer fix,
and step, conflict or check repair. Read-only reviewers and the
final-recovery decision do not wait. If the locks stay held for the gate's
wait (`max_wait_seconds`, default one hour), the agent is refused with
`footprint_unavailable`, naming the holders. That refusal is a hold, not a
failure: no editor started, so the run ends `held` under the
`footprint_unavailable` code, the published branch and pull request are
untouched, and the task returns to the backlog
(`footprint_unavailable_requeued`) for a later admission once the holders
release. A shipped run skips that wait and the `footprint_unavailable` hold:
its `acquire_deferred_footprint` returns immediately and its editing agents
work beside the local holders. The task stays bound to the held run; admission and the next run's
adoption look through it to the publication it adopted, so readiness still
reports `published_delivery` and the next run reuses the same branch and pull
request. Nothing needs an operator unless the same holders keep the locks
across admissions, or the held run had already pushed or opened a pull request
itself (then the next run refuses as for any newer publishing attempt). A run that stops while it waits is different: its refusal
(`run stopped while … waited`) carries no code and still fails.
Another resumed run that still waits for its own footprint holds no file and is
no holder, so two overlapping resumed runs take the footprint one after the
other instead of refusing each other; the run that took it excludes the other
until it ends. The run's reservation is released when the run ends.

A footprint-held run that adopted the publication may instead have recommitted
the unchanged published patch. The retained branch then names a different commit
with the identical tree (same content, different timestamp). On automatic
adoption, the next ordinary delivery accepts that tip and keeps the published
head P as its candidate, but only when that held run's own `commit` checkpoint
names the tip and the held run neither pushed nor opened a pull request itself. Any
other branch move is still refused. Green requeue and explicit source repair do
not accept this tip; see *An escalated run that published its own pull request*
and *Repair a kept inline publication after completion expired*.

A missing task-meaning binding, changed task/head, incomplete publication,
foreign source or ambiguous association stops admission. It never authorizes
fresh replacement implementation for that known publication. Reconcile a
merged/closed PR or uncertain merge intent explicitly before trying again.

An operator discard (`--discard-candidate`) of a publishing run keeps
governing after attempts that stopped without publishing, so no second
discard is needed. The next run implements fresh, reusing neither the
discarded head nor its PR, only when the host records prove the whole chain.
Every attempt between the discard and the new run must be a conclusively
stopped (failed or cancelled), owner-local single-task attempt with no
preservation record, push, PR or publishing failure handoff, and with no
`commit` checkpoint and no uncommitted work in its checkout. A successor with a
commit checkpoint or uncommitted work does not prove the discard still governs:
the next run would implement fresh over that commit or work, so the legacy
refusal below applies and the candidate is reconciled explicitly. Its
authenticated worktree checkpoint must name the next older run as its prior
run, and its authenticated `resume_candidate` checkpoint must record a fresh
outcome. The first attempt after the discard must record that it refused the
discarded publisher's candidate (`candidate_discarded`) or found none. The
publisher must be stopped, owner-local and without a preservation record.
Anything else, including a newer execution, keeps the refusal below. A new
publication after the discard goes through the normal adoption checks.

For a publication requeued before preservation bindings were introduced, use
explicit source repair against the **original publishing run**. Inspection also
accepts an owner-local failed source with a durable applied final-recovery
requeue. A refusal that reports no publication evidence for the predecessor
does not identify that predecessor as the publisher: select the older publishing
run from `orbit.run` action `list` and inspect it explicitly. Stop any newer
attempt before inspection. If the task now names a newer replacement, inspection
binds every owner run that bound the task after the publishing run, up to the
current binding, in `binding.superseded`: it names the current binding and digests each
run's entire stopped execution and checkpoints. Each must be a single-task
`task_pr_pipeline` run of the same task on the same machine, created after the
source, conclusively stopped, unclaimed and with no local pull record, and have
no commit, push, PR or landing-push checkpoint, step or step-start audit row.
Gate and auto-dispatch wrappers are not bindings and are skipped. A run is
either:

- **cancelled**. Its retained files are left intact;
- **failed before producing source**, with a settled final recovery
  (escalated or requeued). It stopped at or before candidate adoption: no step
  after `resume_candidate` has a state or a step-start audit row, adoption did
  not succeed or record output, its failure handoff (if any) recorded
  `no_candidate`, and its retained worktree has no uncommitted changes. A failed
  run that reached implementation or left work behind is a resume candidate;
  resume or discard it explicitly instead; or
- **held before producing source**. It conclusively stopped `held` at or before
  candidate adoption under the same pre-adoption, audit, no-handoff and clean
  worktree guards without running final recovery. A held run that passed
  candidate adoption (such as a footprint-held run) or left uncommitted work is
  still refused; its receipts and historical run state are never edited.

Missing, live, foreign, claimed, unsettled or candidate-producing runs anywhere
in that chain refuse inspection, as does a publishing run older than the
task's 64 most recent runs.
Review the returned original head, branch, PR and successor binding, then submit
that exact binding with a new request key and a diagnosis. A change to any run
in the chain invalidates it. Do not reconstruct checkpoints, fabricate a
cancellation, clear the newer run link, or restart the replacement. A lost
submission reply is reconciled by replaying the identical request key and
payload.

A stopped, escalated owner publication can also be inspected when its terminal
hook recorded a blocked-publication receipt. The retained head must be the
original host candidate or one preservation commit on an authenticated parent.
A before-PR reviewer correction qualifies only with successful host settlement
bound to the synchronized implementation and base, plus successful host
validation of that exact reviewer head and branch before publication. A push
alone provides no validation. Inspection checks the original PR, branch and
remote lease; submission requires fresh validation and configured review and
grants no merge approval. Source receipts stay unchanged. Completion-preservation
receipts are a distinct contract and cannot substitute for blocked-publication
evidence; a direct final-recovery requeue suppresses the terminal hook. A kept
inline publication uses green requeue or fresh explicit repair, as
[An escalated run that published its own pull request](#an-escalated-run-that-published-its-own-pull-request)
describes.

A generic resume whose own final-recovery repair was refused at the commit
boundary, and whose terminal hook then pushed that repair and opened or kept
the PR, is recovered the same way: inspect the **stopped resumed run**, not its
checkpoint owner. Inspection requires the task to remain bound to the owner
and authenticates the resumed run's applied `resume` receipt for this task.
The published head must be the receipt's exact repair, made from the owner's
latest authenticated host candidate in the same worktree. The resumed run must
not have passed its own commit boundary. Every run from it back to the owner
must be a stopped run of the same job. The returned
`binding.checkpoint_owner` names the owner and digests its run, steps,
checkpoints and definition. Submit that binding as usual. A changed owner
invalidates it before admission, and the admitted run refuses before source
effects. The new run adopts the same branch and PR and revalidates the
candidate from scratch. Source and owner receipts stay unchanged.

An operator source-repair admission authorizes one attempt. Generic resume
cannot restart that attempt. If a repair publishes a new head on the original
PR and is then cancelled with its task still in review, inspect the cancelled
repair run through `orbit.run` action `resume` with
`source_repair: {action: "inspect", task_id: "<task>"}` and the run's `id`.
Submit that fresh binding with a new `request_key` and a diagnosis of the
remaining work to authorize another attempt.

After a confirmed source-repair replacement push, publication can wait for PR
metadata that still names exactly the push receipt's previous head. Each read
must retain the admitted owner, task scope, PR identity and merge intent, and
an independent origin branch read must name the candidate, including when
metadata catches up. Only a successful, matching, leased replacement push from
this run supplies the previous head; unknown outcomes and foreign heads refuse.
The bound is three re-reads with five-second waits (15 seconds reserved wait),
shared across repeated calls in that run. Git/provider operation deadlines
remain separate. Once a candidate is observed, regression to its previous head
refuses. Settling performs reads only: it cannot push again or create a PR.

The task history's `source_repair_publication_observed` entries retain waiting
and converged observations with cumulative `settling` counters, reserved delay,
independent `remote_branch` evidence and the authenticated push hash. Delay is
recorded before waiting, so interruption cannot replenish the budget. Automation
replays the typed `source_repair_publication` decision on each history entry;
only older entries without a decision replay the diagnostic JSON note. Editing
the note on a typed entry does not change its reservation. Original pipeline
receipts are unchanged. A later exact candidate read can reconcile an
exhausted wait without repeating the push.

If publication refuses the PR identity after pushing, inspect the task history's
`source_repair_publication_refused` entries. Each entry retains a versioned JSON
record with named `mismatches` (`field`, `expected`, `observed`), the admitted
source/task digests and binding hash, the checked-out `published_head`, and the
PR read's operation, selector and timestamps. `successful_push` quotes only a
matching successful step/checkpoint from this run; null means that provenance
could not be confirmed. It never infers publication from caller input.
Entries are retained per refused read, even when the ordinary handoff comment
for that run and phase already exists.

Missing fields are distinguished from present values and unreadable responses.
Merge absence requires explicit null `mergeCommit` and `mergedAt` GraphQL
metadata; a REST provisional `merge_commit_sha` supplies no merge evidence.
Evidence retains only selected identity fields, redacts secrets and URL
credentials/query payloads, and bounds each string to 512 UTF-8 bytes (long
values carry a prefix, byte count and truncation marker). Arbitrary provider
objects and error streams are not copied. The refusal names the failing fields
and still forbids creating or replacing the PR. A diagnostic record does not
authorize retry, replacement, merge or a change in completion policy; reconcile
it against the reservation and exact publication before further operator action.

Inspection and submission corroborate the authenticated publication against the
task's PR references, regardless of their order. Historical references are
preserved. The current PR number must be recorded on that task; when its
reference includes a URL, it must match the authenticated repository and PR.
A reference giving that number a different URL, or that URL a different number,
refuses recovery even alongside a matching reference.
Key-only references remain supported because repository authority comes from
the host checkpoints, origin and provider. The association is checked again
before applying the admitted source.

Inspection selects the final authenticated host publication, including a
reviewer's correction before PR creation or before landing. A correction must
extend the head its successful review settlement identifies, and successful
host validation must name that exact corrected head. A before-landing push must
also retain the original publication's lease and PR binding. Missing, failed or
inconsistent review, validation or publication evidence refuses recovery; a
local or remote head change alone never authorizes it.

Inspection authenticates the repair's successful `resume_candidate` branch
adoption against its immutable operator admission, durable reservation and run
link. Its temporary setup branch may differ from the original PR branch. The
task must still belong to that exact stopped owner-local run, and the retained
branch, published lease, repository and open PR must agree. Missing or changed
adoption or admission evidence refuses recovery. An old request only returns
its existing run; it never restarts a cancelled worker. Requests for an already
reserved published head are refused, and cancelled attempts keep their charge
against the shared per-PR repair budget.

## A task held for a red base

Sometimes a run stops at `validate` with `[baseline_red]` and ends `held`, not
`failed`; its diagnostic step carries code `baseline_red`, and the gate and auto
parents waiting on it pass it as held. That means a required
command also fails on the base, exactly as it fails on the candidate, and the
candidate fails a test the base does not, names no failing test to compare,
or names a failure that is not a test (a build or lint error).
A candidate whose failing tests all fail on the base too is not held: it
proceeds, with a `known_red_validation` history event naming those tests. Do not
resume or replay that run, and do not unblock the task. No `[BLOCKED]` PR was
opened. The task is in `backlog` under a `baseline_red_hold` history event, and
its candidate is kept. `orbit run readiness --json` reports the task with
`reason: "baseline_red_hold"`. Its `detail` names the red base commit and,
when the hold records any, the failures reproduced there. Matching
identity-less validation failures can show a diagnostic SHA-256 fingerprint as
the failure identity. A hold that recorded output but no failure identity
instead shows up to five trailing output lines, as `no failing test named; the
output ends ...`. A hold with no recorded failure details has neither
identities nor output lines. That is a hold written before failure records
existed, or one whose base run printed no retained output. Its `detail` adds
no failure clause for the held base, so it names no failing test; reproduce the
held command at the base commit to see what fails there.

The hold also carries the candidate to `refs/orbit/candidates/<task>/<run>` on
`origin`, so a claim on any host can resume it. The hold comment is one line
that names the run; it does not say where the candidate is. Read that from the
task's `candidate_held` history entry (`orbit task show <task>`): `durable_ref`
names the ref when the push succeeded, and `carry_failure` holds the push error
when it was refused. A refused push leaves the candidate on the host that ran
it, and a claim elsewhere implements fresh.

Fix the base instead: land a repair of the failing command on the integration
branch. For a hold that records failures, the owner's clock tick has already
filed one `baseline-red-repair` task for it, naming the failing tests (or, for
an output-only hold, its output tail), the first red base and every task the
same failures hold; find it with `orbit task list --tag baseline-red-repair`
and work that task rather than filing another. A hold with no recorded failure
details files none. After the ref advances, the owner's clock tick dispatches one
`baseline_hold_refresh_pipeline` run, which runs the held command on the new
tip and records a `baseline_red_hold_verdict` history event; the hold lifts
only when that check passes. The tick itself never runs the command, so a
long check does not stall routines or auto-tasks. A failing or inconclusive
check keeps the task in the backlog. Admission and readiness only read that
verdict, so a task stays held until a refresh run has checked the new tip; a
stopped clock (`orbit clock status`) leaves it held. Find the refresh runs
with `orbit run history -j baseline_hold_refresh_pipeline`; only one runs per
workspace at a time, and a tip whose check was inconclusive gets a new run
after the last one ends. The next delivery then resumes the kept candidate. A
claimed leaf on a follower releases its claim the same way, and the owner
withholds the task from pulls until its own refresh run sees the base pass.
Both runs' logs are attached to the task: `validation/<run>/<n>.json` and
`validation/<run>/<n>.baseline.json`. See
[configuration reference](../config/05-workflow-validation.md#a-red-base-is-held-not-blocked).

## A task held after a provider failure

A local run that ends with `[provider_capacity]`, `[provider_unavailable]` or
`[provider_refusal]` failed on its provider, not on the work. The task is not
blocked. It is in `backlog` under a `provider_failure_hold` history event. The
event's note names the excluded crews and the `not_before` time. The candidate
is committed on the run's branch, and no `[BLOCKED]` PR was opened. Do not
unblock or replay anything. A claimed leaf on a follower that a provider
refused is held the same way: its claim is released as a `provider` failure,
and the owner records the hold, naming the leaf run.

Until `not_before`, the drain gives the task to a crew the hold does not
exclude. A refusal excludes every crew of the refusing provider. When no crew
is left, `orbit run readiness --json` reports the task with
`reason: "provider_backoff"` and the release time.

To run the task sooner, set its `crew` to one the hold does not exclude, or
move it through another status: any later status change lifts the hold. If a
provider keeps refusing the content, pin the task to a crew on another
provider. See
[configuration reference](../config/07-crew-recovery.md#provider-failure-holds).

A `[provider_unavailable]` failure (an expired login, say) is the host's. Its
hold names the host's machine, so a follower whose login works may still pull
the task on that crew. The host also records a crew outage for every crew
sharing that provider account: until the hold's backoff ends, its local
drain draws no task onto those crews or their `@<effort>` references, and
moving the held task through another status does not lift that. Sign the
provider in again on the host; tasks draw the crew once the outage lapses
(30 minutes after the first failure, longer when the failed task was held
before).

## A task held for owner sign-off

A run that ends `held` with code `owner_signoff_required` stopped because its
implementer needs recorded owner approval that no agent can record (for
example, a stable-tier breaking change). Nothing failed. The task is
`blocked` with the declared message under a `workflow run held:` note, which
the blocked-task recovery backstop does not act on, and its system comment (and
`candidate_held` history entry) names the run, failed step, branch and
candidate head. The candidate is committed on the run's branch, and the
handoff tries to push it to `refs/orbit/candidates/<task>/<run>` on `origin`.
If the push succeeds, another host can fetch it; if it fails, the comment
identifies the host-local candidate and another host cannot fetch it. No PR
was opened.

Record the approval on the task (for example, an operator comment or decision
approving the change the implementer named). Then move the task back to
`backlog` (or `in-progress`) and start a new delivery run. The handoff tries
to push the candidate to its durable ref on `origin`, so a successful push
lets that run resume it from any host. If the system comment says the
candidate is host-local, recover or push the named head before routing a run
to another host; it cannot fetch a host-local candidate and would implement
afresh. Do not run `orbit job resume <held_run_id>`: resume refuses held runs
of this kind.
See [configuration reference](../config/05-workflow-validation.md#owner-sign-off-holds-the-run-owner_signoff_required).

## A task blocked by an implementer's blocker

An implementer that cannot proceed declares a blocker, and its run ends `held`
under `task_blocked_by_agent` with the blocker kind. Nothing was committed or
pushed, and no PR was opened. The task is `blocked`, and its one-line system
comment names only the run; inspect it with `orbit run show <run-id> --json`.
The status note records the blocker kind, run ID, failed step, candidate head,
and branch, and says no PR was opened. It does not include the worktree or
salvage instructions. Find those in the run's `pr_failure_handoff` step output,
under `worktree` and `recovery`. The output also records the failed step,
candidate head, and branch. The candidate is uncommitted in that worktree, and
no other copy exists.

`orbit job resume <held_run_id>` refuses this run by design, and no later run
reuses its uncommitted files. Once the blocker is resolved, keep the candidate
before anything else:

1. Leave the worktree in place.
2. From your checkout, inspect its changes and stage only the intended paths:
   `git -C <worktree> add -A -- <paths>`, then save them with
   `git -C <worktree> diff --cached --binary HEAD > .orbit/tmp/<task-id>-salvage.patch`.
3. Attach the patch with `orbit task artifact put <task-id> .orbit/tmp/<task-id>-salvage.patch`,
   and name it in a task comment, which the next run's prompt carries.
4. Once the run has stopped, return the task to backlog with `orbit task requeue <task-id>
   --discard-candidate --reason '<why it can continue>'`. Requeue is refused while the run still
   runs, and a plain requeue refuses while the recorded worktree stays dirty or cannot be
   verified; explicit discard records that the next run starts fresh. The next run
   starts fresh from the base.

The refusal from `orbit job resume` repeats these steps with the run's own
worktree and branch. See [configuration reference](../config/05-workflow-validation.md#agent-declared-blockers-stop-the-run).

## A task waiting on a provider usage limit

`orbit run readiness` reports `provider_limit` when every crew the task may
run as belongs to a provider this host reads at or above its usage threshold,
or exhausted. The task's line carries the detail: the provider, window, used
percent, threshold, gate deadline (`until`), and the crews skipped. A
`Provider limits:` line above the tasks names each gated window, its gate
deadline, and its skipped crews, and `orbit doctor` warns on the provider's
`provider-limits:<provider>` row.

A ledger budget reading is recomputed on each read and gates until its calculated
spend expiry, even when non-exhausted; the six-hour cap does not apply.
For an exhausted reading, the gate deadline is the provider reset (or its
backoff/window lifetime without a reset), unless a newer gating reading of the
same account below 100% covering the limited model removes the older `error` row
and releases older usage-limit task holds for its covered crews on that host.
The sweep clock reads Antigravity (`/usage`) and Grok (its billing API) directly
at most once every five minutes while the host has an enabled crew on them;
Claude, Codex and Muse refresh after runs. For a stored non-exhausted reading
(below exhaustion, even at or above threshold), the gate deadline—and its
effect on weekly usage pressure—ends at the earlier of that lifetime and six
hours after observation, while the reading itself stays visible (with `gated`
false) until its reset or lifetime; stale readings with no other qualifying
weekly window leave pressure neutral (`1`). Nothing failed and nothing needs
repair: the wait lifts by itself at the next admission pass after the gate
deadline or once a fresh reading clears an older failure. A stored reading can
then be refreshed by a run (or by the sweep clock for Antigravity and Grok)
without claiming the provider account has already reset; a ledger gate waits for
spend expiry.

To run it sooner, give the pool an unlimited member, set the task's `crew` to
a crew on another provider, or raise the threshold
(`workflow.provider_limit_overrides` for that provider; the default is a fixed 90%). To keep using a provider whose plan window is exhausted
while paid credits remain, set that provider's override to `off`
(`["codex:off"]`). Readings stay recorded and shown: readiness JSON lists
them with `threshold` `off` and `gated` false, and `orbit doctor`'s
`provider-limits:<provider>` row says gating is off. No reading then limits
a crew. A later run that actually fails on a usage limit still records the
task's provider failure hold, which is the signal that paid credits have run
out. Removing the `off` entry gates the same readings again. A task whose crew was drawn from a purpose pool moves to another enabled
member of that pool. An explicitly
crewed task waits by default; with
`workflow.provider_limit_explicit_crews = "pool"` it is drawn from its
complexity pool instead. See
[configuration reference](../config/20-provider-limits.md#provider-usage-limits).

## A delivery held for the forge

Sometimes GitHub refuses every push for a while: `! [remote rejected] <branch> ->
<branch> (Internal Server Error)`, `Service Unavailable`, `Bad Gateway`, `Gateway
Timeout`, `missing necessary objects`, or `remote: Internal Server Error`. Reads and API calls can keep working.
GitHub's `remote: fatal error in commit_refs` and `remote: fatal error in commit_refs_rules`
also qualify when accompanied by a `(failure)` ref rejection;
`(failure)` alone does not.
The push step treats these as transient. It makes up to 6 attempts, waiting 10 s
after the first refusal and doubling to a 160 s cap between attempts, with jitter:
at most about 5 minutes of waiting in all. A
`missing necessary objects` rejection is retried with `--no-thin`, so the next
pack does not depend on thin-pack bases the server advertised while refs were
moving. The step's output
records `push_attempts` and `push_waited_ms`, including that retry. A refusal that names a policy
(protected branch, `GH013`, a hook, authentication, non-fast-forward) is permanent and fails at once,
including when that refusal is printed beside an internal `commit_refs` failure
or `missing necessary objects`.

When the budget runs out, the run does not fail. It ends `held` at that step:
`orbit run show <run_id>` names `[forge_unavailable]` and the pushed head. Step
recovery, final recovery and the failure handoff do not run. The task stays
`in-progress` with one comment explaining the hold. The candidate, its worktree and
its review are kept. Do not unblock, replay or re-run the task.

Each `orbit clock tick` resumes the held run from its checkpoints. The resumed run
skips implementation and review, pushes the same head, and continues to the pull
request. If the forge still refuses, the resumed run holds again, and the next tick
resumes that one. The clock retries for 2 hours from the first hold. After that, it
expires that hold once and blocks only in-progress tasks still coupled to that run,
including a resumed attempt that retains its checkpoint's earlier batch binding.
The `forge_unavailable_expired` history event names the held run. The run stays
`held`, with its expiry recorded, so later ticks leave it alone. A task re-queued
and admitted under an unrelated run is also left alone, even if its old hold has
not yet expired. Once pushes work again, `orbit job resume <held_run_id>` re-admits
tasks still owned by that lineage and pushes the kept candidate; the resumed run
gets its own expiry acknowledgement if it holds again. A cancel (`orbit run cancel`)
stops a push that is waiting between attempts.

A claimed leaf on a follower does not wait for the clock: the clock never resumes a
claimed run. Its pipeline sets `forge_retry.window_ms`, so the push keeps retrying
the same head inside the run, holding the claim, for up to 2 hours from the first
refusal. When the forge accepts, the leaf continues to the pull request. When the
window closes first, the run holds and the leaf releases its claim to the owner as a
`transient` failure naming the head it kept. That release does not stop the drain
offering the crew or the host, and the task's next claim on that follower continues
the kept candidate ([distributed drain](RB-07-distributed-drain.md)).

## A delivery held at the landing review gate

During delivery, the pipeline runs the before-landing review gate at step
`landing_review_gate_settle`. When final recovery escalates from this step
(recording the task history event `final_recovery_escalated`), the delivery run
ends `held` or the task becomes `blocked` with an open pull request.

Unlike a transient forge failure (see [A delivery held for the forge](#a-delivery-held-for-the-forge)),
a run held at the landing review gate requires an operator decision.

### Read the situation

Before deciding how to recover the task, gather three pieces of evidence:

1. **Review verdict and findings:** Inspect the captured logs for the review gate step:
   ```bash
   orbit run logs <run-id> -s landing_review_gate_settle
   ```
   Check whether the reviewer issued `verdict complete`, `verdict incomplete`,
   or `verdict reject`, and note the finding count (such as 0 findings versus
   concrete defect findings).
2. **Escalation note in task history:** Inspect the task's history entries:
   ```bash
   orbit task show <task-id>
   ```
   Look for the `final_recovery_escalated` event under `History:` and read its note,
   which details why final recovery escalated rather than settling or retrying
   automatically.
3. **Pull request required checks:** Inspect the open pull request on the forge (such
   as GitHub CI check status). Confirm whether all required checks are passing on
   the candidate head.

### The decision rule

The evidence determines which recovery path to take:

- **0 findings, every required check green, and the failure unrelated to the diff:**
  The reviewer returned `verdict incomplete` with 0 findings because of an
  environmental or baseline condition rather than a defect in the candidate diff—such
  as an empty `workflow.required_validation_commands`, a host-resident baseline
  failure on a specific runner (see [A task held for a red base](#a-task-held-for-a-red-base)),
  or `validation_contradicted` from a reproduction check using a reverted fix. If every
  required check on the pull request is green, merge the pull request directly on the
  forge, then settle the task to `done`:
  ```bash
  orbit task settle-merged <task-id>
  ```
  See [A delivery pull request merged outside Orbit](#a-delivery-pull-request-merged-outside-orbit)
  for settlement rules.
- **A real finding:**
  The reviewer returned `verdict reject` with a genuine defect (such as an unbounded
  scan or a summary-only finding where the implementation omitted required deliverables).
  Steer the agent by appending an operator comment explaining the correction, then requeue:
  ```bash
  orbit task update <task-id> --comment '<guidance on fixing the finding>'
  orbit task requeue <task-id> --reason '<why the task is requeued>'
  ```
  See [Requeue a failure-handoff task onto its published candidate](#requeue-a-failure-handoff-task-onto-its-published-candidate)
  and [An escalated run that published its own pull request](#an-escalated-run-that-published-its-own-pull-request).
- **Unreachable criteria:**
  The escalation arose from acceptance criteria the leaf cannot measure or reach inside
  an isolated execution worktree (such as live-drain throughput numbers or deployed-service
  metrics). Re-scope the task's acceptance criteria to what the leaf's own build can
  demonstrate, keep the existing candidate as an attached patch artifact, and update the
  criteria:
  ```bash
  orbit task artifact put <task-id> .orbit/tmp/<patch-file> --path <artifact-name>
  orbit task update <task-id> --acceptance-criteria '<scoped-criterion-1>' --acceptance-criteria '<scoped-criterion-2>'
  ```
  (or attach via `orbit task update <task-id> --artifact <path=content>`). Then requeue or
  re-run the task under the reachable criteria.

### Refusals and workarounds

An operator attempting to recover a held or blocked delivery may meet two common refusals:

- **A held run without a review-decision hold refuses source-repair requeue:**
  Green requeue of a `held` run requires a finished run, a stopped worker, and recorded steps
  that identify the before-landing review-decision hold. In
  that case, `orbit task requeue <task-id>` authenticates the candidate and resumes its pull
  request when it remains open at the authenticated published head — the recorded head, or a
  head advanced by recorded auto-fix (`pr_auto_fix_pushed`) or an attested reviewer commit
  ([review-gate.md](RB-16-review-gate.md)) — with every required check passed (or a forge-confirmed
  zero-required-check base). An unfinished run, an
  unexplained moved head, or a held run without that recorded decision still refuses candidate
  preservation. **Workaround:** If the candidate should be retired, save its patch first as a
  task artifact using `orbit task artifact put` (or `orbit task update --artifact`), then discard
  the candidate to implement fresh:
  ```bash
  orbit task requeue <task-id> --discard-candidate --reason '<reason for fresh run>'
  ```
  (or `orbit task update <task-id> --status backlog --discard-candidate`).
- **A task in `review` cannot be requeued without discarding:**
  `orbit task requeue` without `--discard-candidate` accepts only tasks currently in `blocked` status (`only a blocked task can be requeued; <task-id> is review`).
  When the task's published candidate is unchanged and its PR is open at the
  recorded head with every required check green (or zero required checks
  confirmed by the forge), return it to `backlog` with
  `orbit task update <task-id> --status backlog` to preserve and resume that
  publication.
  To continue editing a held run's published candidate, use
  [explicit source repair](#repair-a-held-runs-published-candidate).
  To retire the stopped candidate and implement afresh, discard it with
  `orbit task requeue <task-id> --discard-candidate --reason '<reason>'` (or
  move the task to `backlog` with `orbit task update <task-id> --status backlog --discard-candidate`).
  This discards the preserved candidate, closes any unmerged Orbit pull request, and returns
  the task to `backlog` for fresh execution. If no live run watches the pull request, see
  also [A conflicting or red pull request no run is watching](#a-conflicting-or-red-pull-request-no-run-is-watching).

## Repair a held run's published candidate

When a task PR pipeline ends `held` after publication, for example
at `complete_pr` because required-check evidence was unavailable, use
explicit source repair if the candidate needs changes. On the owning host,
use `orbit run` action `resume` with `source_repair.action: inspect` and the
held publishing run's ID. Then submit the exact returned binding with
`source_repair.action: submit`, a fresh `request_key` and a concrete
`diagnosis`. The task can be in `review` or `blocked` and needs an execution
plan.

The recorded worker must have conclusively stopped, and the run must still
be the task's latest owner-local single-task execution. Orbit requires
successful host publication checkpoints and verifies the existing open,
unmerged PR against the published branch head. A missing publication
checkpoint, a discarded candidate or an unexplained head change refuses
repair. If a validation retry advanced the synchronized head, Orbit verifies
the repair commit's parent and its task, run, step and activity trailers, the
validate checkpoint that binds the repaired head, the host's failed validation
at the parent, and successful validation receipts for the exact repair commit.
The same validation-repair verification applies to blocked-PR failure handoffs.
Any later reviewer correction still needs its own settlement and validation.
Inspection leaves open decisions in place.

The new attempt adopts the PR branch and reapplies the authenticated
candidate to the current base for fresh implementation, validation and
configured review. It uses the PR's shared repair budget and stops for review.

## A delivery leaf that died after opening its pull request

An owner-local delivery leaf (`task_pr_pipeline`) watches the pull request it
opened: `--complete` merges it, and `--auto-fix` repairs its failed required checks
and conflicts. If the leaf's worker dies after `pr_open` and the task already moved
to `review`, orphan reconciliation finalizes the run `interrupted`, or `held`
with `operator_stopped` when the host manager sent the terminating signal, and
the task waits in `review`. Nothing is watching the pull request at that point. A leaf that died
before promoting its task leaves the task `blocked` with a `workflow_run_interrupted`
history entry; the blocked-task recovery backstop ([final recovery pool](../config/07-crew-recovery.md#final-recovery-pool)) decides that one,
not the drain.

Each pass of a running owner drain (`orbit run auto`) adopts such a leaf before it
admits new work, including one held because the host manager stopped its worker.
It resumes that run from its checkpoints, as
`orbit job resume` would, so the resumed run continues landing review, completion
and auto-fix on the same pull request and head. The retry lineage carries the
run's repair ledger and authority. Completion still refuses a head the run did not
publish. A leaf is adopted only when all of these hold:

- its run ended within the last 24 hours. For an interrupted run, its last
  recorded activity also bounds this window when available, so a late orphan
  detection does not extend it. It did not stop at an upgrade boundary (the
  clock resumes those), and it is not a claimed execution;
- its worker is dead and no retry has resumed it yet;
- it is an original attempt, not itself a resume: a leaf that dies again after a
  drain or an operator resumed it is left for you to resume. The test reads the run
  records, so it holds even if the adoption's audit row was lost;
- its `pr_open` succeeded and that pull request is still open on the same branch;
- every task it carries is still in `review`, checked again just before the resume
  is submitted;
- the drain holds the `--complete` and `--auto-fix` grants the leaf was started
  with;
- checkpoint resume accepts it.

Adopted leaves take free drain slots. A stopped drain, or a pass held by host
resource pressure, adopts nothing. Each adoption, and each final refusal, is decided
once and recorded in the audit log as `pipeline.run.orphan_adoption`. The final
refusals are:

- `pull_request_not_open`
- `task_moved` (the task left `review` or no longer exists)
- `no_pull_request`
- `no_task`
- `claimed_execution`
- `resumed_attempt`
- `not_resumable` (checkpoint resume refused it)

To see why a leaf was left alone, read the drain's latest `adopt_orphans` step output
with `orbit run show <drain-run> --step adopt_orphans --json` (the `step_output`
field). Each completed pass replaces this checkpoint immediately, including
while the enclosing drain loop is still running. The following are not decisions; a later
pass considers the leaf again:

- `authority`: a missing grant;
- `store_unreadable`: an unreadable store;
- `forge_unreadable`: an unreadable forge. After the first failed read, a pass
  defers its remaining leaves without asking the forge again, so an unreachable
  GitHub delays admission by at most one read. In the separate out-of-run
  auto-fix scan, GitHub's `UNKNOWN` mergeability answer is a per-pull-request
  `mergeability_unknown` skip, so other repair candidates are still checked;
- `resume_unplannable`: a resume that could not be planned for a reason other than
  validation, including an activity catalog that does not load (a file caught
  mid-edit);
- `resume_failed`: a failed submission.

The step never ends the drain. When it cannot read its candidates or the drain's
slots, its output carries a `pass_error` and the pass goes on to admission.

When a leaf is not adopted, resume it yourself with `orbit job resume <leaf-run>`,
or requeue the task. When an operator moves the task back to `backlog`, any of its
pull requests that no live run is delivering are closed
([`[pr]` rules](../config/12-delivery.md#pr--pull-requests)). A claimed leaf on a follower is
never adopted this way: its claim's release keeps the candidate and pull request,
and the task's next claim continues them ([distributed drain](RB-07-distributed-drain.md)).

## A conflicting or red pull request no run is watching

A delivery leaf's completion step repairs its pull request only while it runs.
When the leaf ends without completing (its completion deadline ran out, final
recovery escalated or requeued the task, its worker died after a resume), the
pull request can go red or conflict with its base while nothing watches it.

A drain started with `orbit run auto --auto-fix` repairs it. After adoption, each
pass takes every task in `review`, `blocked` or `backlog` that records a GitHub
pull request, however long ago its run ended and however many deliveries ran
since, looks at that task's newest `task_pr_pipeline` run and hands the task back
to that run's completion step when all of these hold. No window of recent runs
bounds the pass; a task whose newest run finished is left alone:

- the run carries only that task, ended `failed`, `timeout` or `interrupted`,
  and is not a claimed execution. A leaf that finished (a review-only handoff)
  or was cancelled is not resumed;
- the task is in `review`, or in `blocked` or `backlog` because that run's
  lineage put it there (a delivery failure handoff, an interruption, or a final
  recovery escalation or requeue);
- no run of the task is live and no claim of it is unsettled;
- the drain holds `--complete` when the run was started with it;
- the run opened the pull request the task records, on the task's `orbit/<task>-`
  branch, and the forge reports it open on that branch, naming the task and
  authored by a delivery identity (`pr.delivery_authors`, else the authenticated
  `gh` login);
- it conflicts with its base or a required check failed on its current head;
- the pull request's auto-fix ledger would admit a repair of that head and
  blocker, and no earlier hand-back covered them.

The hand-back is a checkpoint resume of the run, rewound to the first
`pr_complete` round after the last publication (`git_push`) the run checkpointed, with `auto_fix` and deferred footprint locks
granted and the repair recorded under `out_of_run_auto_fix` in its input. When a
reviewed head conflicted and a re-review republished it (`re_push`, `re_push_2`),
the rerun round is the one that completes that publication, so it pins the head
the pull request carries. The last round (`complete_reviewed_pr_2`) has no
re-review left, so a reviewed head that conflicts there ends `review_gate_stale`,
and a red one ends `auto_fix_stopped`; resume it as the operator, below. The
task returns to `review`. The watcher
admits the repair against the pull request's attempt ledger, and the
`workflow.purpose_crews.auto_fix` crew takes the task's footprint locks before it
edits, then pushes to the same branch. Completion then merges only when the run
holds `--complete`; a review-only run leaves the repaired pull request in
`review`. Each hand-back is recorded in task history as `pr_auto_fix_out_of_run`.
The per-head/blocker limit prevents concurrent repairs: while an attempt is
live, or its run's end cannot be confirmed, another run cannot repair that same
head and blocker. Once the run is confirmed ended without publishing a new
head, its admitted attempt still counts toward the PR's three-attempt budget,
but a later run may try the same head and blocker while budget remains.

**A held `auto_fix_stopped` task.** The stopped leaf is `held`, not failed, so
`orbit task update <id> --status backlog` refuses it (`is held, not a conclusively
stopped failed delivery`), and `orbit task requeue` without `--discard-candidate`
takes only a blocked task. When every delivery run of the task is held, that
refusal names the keeping route on the newest held run (a completion retry
before the run it retried): the `resume_delivery` command below.
`orbit run cancel` does not stop a held run: it emits both
`pipeline.run.cancel.requested` and `pipeline.run.cancel.completed` audit
records with the same `request_id`. The completion record reports
`outcome: already_terminal` and `observed_state: held`. The command returns
the successful `already_terminal` result and exits 0; the run remains held. It
cancels pending, running and retrying runs. As the operator,
resume it without a resident cycle:

```
orbit tool run orbit.task.recover --input \
  '{"action":"resume_delivery","id":"<task>","run_id":"<held run>","diagnosis":"<cause and remaining work>"}'
```

This starts a repair leaf on the kept candidate for a task in `review` or
`blocked`, and records you and your diagnosis in the repair reservation. It
counts against the pull request's three-attempt repair budget and, like any
source repair, needs the run to be conclusively stopped. A caller without the
operator override is refused with this command in the reason.

An out-of-run hand-back reserves its head and blocker until the resumed run
admits an attempt. If that run ends without admitting one, the same head and
blocker are not handed back again. This prevents a hand-back that never reaches
repair admission from looping; blocker hand-backs are also capped at three per
PR.

Repairs take free drain slots after adoption. A pass held by host resource
pressure starts none, and a pull request found unblocked is not read again for
five minutes. `orbit run readiness` lists live repairs and the latest pass's
skipped candidates under `out_of_run_auto_fix`. Skipped entries have
`state: "skipped"`, `reason`, `detail`, `pr_number`, `task_ids`, `source_run_id`,
`drain_run_id`, `drain_live` and `observed_at`. A `blocker` is present when the
pass verified a conflict or failed required checks; it is null for a refusal
before the forge read, such as an operator hold or no capacity. These entries
are a snapshot of the latest pass, not a fresh forge query. When no drain is live, readiness labels the most recent drain's snapshot
as ended. `orbit run show <run>` shows a live repair in the resumed run's input.

For the full persisted pass, including every skip and any `pass_error`, run
`orbit run show <drain-run> --step adopt_orphans --json` and read
`step_output.auto_fix.skipped`. Each entry names `task_id`, `pr_number`,
`source_run_id`, `blocker`, `reason` and `detail`. The reasons are:

- `no_capacity`: no free leaf slot remains after adoption and earlier repairs;
- `resource_throttled`: host resource pressure holds this pass;
- `operator_hold`: an operator blocked or requeued the task. Release it first;
- `opted_out`: the task is tagged `no-auto-approve`;
- `authority`: the run was started with `--complete` and the drain was not;
- `not_orbit_pull_request`: a branch, body or author that is not Orbit's;
- `pull_request_not_recorded`, `pull_request_not_open` or `no_pull_request`;
- `failure_handoff`: the run published its pull request through its failure
  handoff instead of `pr_open`, so the drain cannot resume it. When the
  published candidate is sound, run
  `orbit task requeue <task-id> --reason '<why this candidate can continue>'`;
- `no_blocker` and `checked_recently`: nothing to repair;
- `mergeability_unknown`: GitHub is still calculating this pull request's
  mergeability; other candidates in the pass are still checked;
- `already_repaired`, `already_started` or `budget_exhausted`: the ledger refused.
  Every refusal of a pull request that may need a repair ends with its repair
  attempts spent and remaining, says the budget is spent, or states that
  repair attempts are unavailable when the task ledger cannot be read. A repair
  that published no new head leaves its head repairable while attempts remain;
- `live_run` or `claimed_execution`: another run or machine owns the delivery;
- `not_resumable`: checkpoint resume refused the run, for example one that
  stopped before its completion step;
- `store_unreadable`, `forge_unreadable`, `resume_unplannable`, `resume_failed`
  and `task_moved`: a later pass tries again.
- `publication_identity_changed`: the pull request no longer matches the head
  the held run published in its newest completion round, including a re-review
  republication, or an Orbit-audited refresh of that head. Other replacement
  heads stay outside the held run's repair authority;
- `completion_held`: a `completion.hold` rule keeps the held task in review
  for a person;
- a delivery hold code, such as `delivery_check_evidence_inconclusive`: a held
  leaf is waiting out its backoff, or has been handed back 3 times on this head
  for this hold (the detail says which). The same code is also the reason while
  a `delivery_check_runs_absent` head still reports no required check run and
  the forge has not positively confirmed zero required checks on the base branch
  (including when policy requires checks or is missing or unreadable); that
  detail says the hand-back ceiling is not spent. Once spent, resolve it as the
  run-debugging delivery-refusal table describes.

**Held leaves.** A held leaf with typed code `delivery_head_changed` or
`delivery_repair_dispatched` and an `auto_fix_stopped:` diagnostic in its
message is handed back once the published or Orbit-refreshed head has no conflict, no pending,
unreported or failed required checks, readable classic and ruleset policy, and
every configured check reported on that head. It must have either at least one
passed required check or a
forge-confirmed zero-required-check base branch (neither classic branch
protection nor rulesets require status checks; missing or unreadable policy
stays skipped under `auto_fix_stopped`). Readiness
reports `checks_green_after_hold`.
Completion checks the current review, required checks and branch protection.
It accepts a refreshed head only when its exact first-parent history from
the publication matches Orbit's successful refresh audits and consists of
clean base merges. The green-check hand-back skips the held-leaf backoff and
still counts toward the hand-back ceiling.

A held leaf with typed code `delivery_repair_dispatched` whose `step_failure_recovery`
failed or admitted no retry before publishing (carrying `pr_auto_fix_check_repair:`
without `auto_fix_stopped:` or a post-recovery `pr_complete` wrapper) is likewise
observed by an `--auto-fix` drain pass (and **Fix PR**) without waiting for the
held-leaf backoff: while a blocker remains it retries through the per-PR ledger
for its remaining attempts (or skips under `budget_exhausted`, `operator_hold`,
`opted_out`, or `completion_held` with its spent/remaining attempt count in
readiness), and once every required check the base branch configures reports
green on the published or Orbit-refreshed head with readable classic and ruleset policy (an
unreadable policy or a required check still unreported keeps it waiting), it
hands back to completion as `checks_green_after_hold`.

A task in `review` whose newest leaf ended `held` with its pull
request open is handed back the same way when the hold is one a fresh forge
read can clear: `delivery_check_evidence_inconclusive`,
`delivery_completion_budget_expired`, `delivery_evidence_stale`,
`delivery_requirements_unsatisfied`, `delivery_base_checks_pending`,
`delivery_forge_observation_unavailable`, or `delivery_check_runs_absent`
once the published or Orbit-refreshed head reports a pending or passed required check or the forge
positively confirms the base branch configures no required status checks. Until
that check exists or zero required checks are confirmed — missing or unreadable
policy is never treated as zero required checks — the pass lists
`delivery_check_runs_absent` under that code and spends no hand-back. Completion
reruns with a fresh budget
and repairs only what its own watcher then finds. A conflict or failed
required check on the pull request goes through the ledger above; otherwise
the hand-back spends no repair budget, and the record, started entry and
resumed run's `out_of_run_auto_fix` input carry `hold_code` with a null
`blocker`. A drain pass hands a held leaf back no earlier than 5 minutes after
it held, doubled for each earlier hand-back of that pull request for that code,
and at most 3 times per pull request, head and code. Other holds, such as
`delivery_head_changed` or `delivery_repair_dispatched` without an
`auto_fix_stopped:` or unrepaired `pr_auto_fix_check_repair:` diagnostic, `delivery_pr_draft`,
`delivery_landing_repair_requeue` or `base_chase_exhausted`, keep their own next
step; the pass does not list them.

A task in `review` whose newest leaf succeeded without `--complete` is handed
back the same way, so a pull request that goes red or conflicting after its
run ended is repaired without an operator. The drain adopts it only while the
pull request still carries the head that leaf published (or an Orbit-audited
clean refresh of it); a head that moved on is listed as
`publication_identity_changed` and left alone.

A write-free pass reports `hold_reason: "write_free"` and does not scan or
persist candidates. A stopped drain or a host shutdown hold also starts no
scan. A drain without `--auto-fix` never repairs out of run and reports
`hold_reason: "auto_fix_not_granted"` under `auto_fix`. To repair one
task's pull request without starting a drain, use **Fix PR** in the dashboard
(below). Otherwise repair the pull request yourself, or requeue the task.

### Fix PR from the dashboard

The task details panel shows **Fix PR** beside approve, reject and archive on a
`review` task that records a pull request. It starts the hand-back described
above for that one task, through the same checks, ledger, budget, footprint
locks and `pr_auto_fix_out_of_run` record, with no drain. The record and the
resumed run's `out_of_run_auto_fix` input name no `drain_run_id`. When the panel
opens, it reads the pull request's state from GitHub
(`GET /api/tasks/<task>/auto-fix`), skipping the drain's five-minute recheck.
That reading is cached for 60 seconds; a dashboard refresh after the cache
interval reads it again, so a pull request whose checks or mergeability
changed is re-evaluated without reopening the task.
The button is enabled only when the pull request conflicts with its base or a
required check failed on its head, or when the task's newest leaf is held on a
hold the drain would hand back (Fix PR skips the drain's backoff but not its
ceiling). Otherwise it is disabled, and its title names
the reason: no blocker, mergeability still being calculated, budget spent, a
repair already running, and so on.

The action needs an operator session, governed as `auto_drain.auto_fix`. It
grants repair only. The resumed leaf keeps its own `completion`, so a pull
request whose leaf lacked `--complete` stays in `review` after the repair. A
leaf started with `--complete` is resumed only when the session also holds
`auto_drain.complete`; without it the reason is `authority`.

A refused start (`POST /api/tasks/<task>/auto-fix`) answers `409` with
`code: "task_auto_fix_<reason>"`, `reason` and `error`, and starts nothing. The
reasons are those listed above, except `no_capacity` and `checked_recently`,
which a single-task start never reports. These are added:

- `no_delivery_leaf`: the task has no `task_pr_pipeline` run of its own;
- `leaf_not_stopped`: the newest delivery merged (it was started with
  `--complete`) or was cancelled. Unlike a drain pass, Fix PR also hands back
  a delivery that succeeded without `--complete` and so left its pull request
  in review (a dashboard ship or `orbit run ship`): it resumes at the
  completion step under the delivery's own `completion`;
- `live_run`: also when the newest delivery, or an earlier repair, is still
  running;
- `task_status` or `no_pull_request`: the task is not delivered, or records no
  pull request;
- `write_free`: the dashboard is read-only;
- `replica_checkout`: this checkout is a replica, so repair on its owner;
- `claimed_execution`: also when the task is bound to another machine's run (a
  follower);
- `resource_throttled`: host resource pressure holds new runs.

A session without the operator capability gets `403` `authorization_denied`
naming `auto_drain.auto_fix`. An unknown task gets `404`.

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
  [a conflicting or red pull request no run is watching](#a-conflicting-or-red-pull-request-no-run-is-watching));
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

Answer it with `orbit decision answer` or on the dashboard. The answer records
the choice and completes the holder; it applies nothing, so take the act
through its own entry point (Fix PR, the discard requeue, or the next step
above). The pass asks once per pull request and head: a request a decision cap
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

## Replay from the beginning

When checkpoint outputs are invalid or the run must start from step zero:

```sh
orbit job replay <run_id>
```

Replay runs in the foreground and exits nonzero unless the new run succeeds.
For `orbit run job` and `orbit job resume`, add `--wait` to wait for the terminal
outcome and exit nonzero unless it succeeds. A run that ends `held` exits nonzero
because delivery is still waiting on evidence or the forge.

## Verification

Use `orbit run show <new_run_id>` and `orbit run events <new_run_id>` to confirm the new
attempt is linked, expected completed steps were skipped on resume, and the run reached the
intended terminal state.

Related: [Inspect the audit trail](./RB-01-audit-trail.md) ·
[Check Orbit health](./RB-10-health-checks.md).

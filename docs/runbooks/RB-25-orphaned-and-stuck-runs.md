---
id: RB-25-orphaned-and-stuck-runs
type: runbook
summary: Check agent subprocess liveness, read orphan reconciliation and worker exit evidence, and cancel a conclusively stuck job run.
reader: "an operator facing a pending or running job run whose worker may have died or hung"
question: "is this run still working, how did its worker end, and how do I cancel it safely?"
tags: [operations, jobs, runs, recovery, debugging]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**", "crates/orbit-runtime/src/stored/audit/run/trail.rs"]
related_features: [activity-job, auditability]
related_artifacts: [ORB-10070, ORB-10496]
last_validated: 2026-12-09
---

# Diagnose and cancel stuck or orphaned runs

Use this runbook when a run stays `pending` or `running`, an agent appears stuck, or a worker exited unexpectedly. Start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run) to confirm the run ID and state.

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
task to `backlog`, while a forge hold keeps it `in-progress` as described in [A delivery held for the forge](./RB-30-environment-and-provider-holds.md#a-delivery-held-for-the-forge). An operator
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

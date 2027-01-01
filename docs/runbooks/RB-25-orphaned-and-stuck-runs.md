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
created_date: 2026-12-10
---

# Diagnose and cancel stuck or orphaned runs

Inspect the run to tell whether a `pending` or `running` job is still working, how its worker ended, and how to cancel it. Use this when a run stays `pending` or `running`, an agent looks stuck, or a worker exited unexpectedly.

```sh
orbit run show <run_id>
```

Replace `<run_id>` with the run you are checking. To confirm the run ID and state first, see [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run).

**On this page**

- [Check whether the agent is still alive](#check-whether-the-agent-is-still-alive)
- [Cancel a conclusively stuck run](#cancel-a-conclusively-stuck-run)
- [Understand orphan reconciliation](#understand-orphan-reconciliation)
- [How the worker ended](#how-the-worker-ended)
- [Read run history and root causes](#read-run-history-and-root-causes)
- [Why a task stays blocked](#why-a-task-stays-blocked)

<a id="check-the-agent-subprocess-before-cancelling"></a>

## Check whether the agent is still alive

Check the agent before you cancel anything. Pipeline workers spawn provider subprocesses, such as `codex`, to do an implementation step's work. Inspect each subprocess's recorded liveness with `orbit run show <run_id>`, which prints one `Agent:` line per provider subprocess that has not reported an exit:

```text
$ orbit run show jrun-20260727-0241-2
Agent: provider=codex pid=154953 step=agent_implement liveness=alive started_at=2026-07-27T02:41:02+00:00
```

### Read the liveness value

| Value | What it means |
| --- | --- |
| `liveness=alive` | The child is still there and is the same process that was recorded. A step that has been running a long time with a live agent is working, not stuck. |
| `liveness=exited` | The child is gone, or its PID was recycled by an unrelated process, while the step never recorded an exit. This is the lost-child case worth acting on. |
| `liveness=unknown` | The host cannot probe liveness. Never read this as dead. |
| `liveness=alive blocked=stopped-descendant` | The child is alive but waiting on a stopped descendant. See [Unblock an agent waiting on a stopped descendant](#unblock-an-agent-waiting-on-a-stopped-descendant). |

### Unblock an agent waiting on a stopped descendant

The child is waiting on a descendant that has stayed stopped (state `T`) past the supervisor's threshold. It is still stopped because the supervisor could not end it. The `stopped descendant:` line under the `Agent:` line names the pid, command, how long it was stopped and why it was not ended. The agent makes no progress until that process goes.

Never signal the agent pid. Signal only the stopped descendant:

1. Check that the descendant's pid still names the command the line reported.
2. End it:

   ```sh
   kill -KILL <pid>
   ```

### How the supervisor handles stopped descendants

A descendant that stops itself would otherwise hold its parent's wait until the activity's wall clock ends. Examples are an interactive shell probe such as `bash -i` in a sandbox without a terminal, or `kill -STOP $$`.

The agent supervisor samples the child's process tree. It ends with `SIGKILL` any descendant that stayed stopped for the whole threshold. The threshold is 10 minutes by default, and `ORBIT_STOPPED_DESCENDANT_THRESHOLD_MS` in the worker's environment overrides it.

The supervisor never ends:

- the agent itself;
- anything while the agent is stopped too, as when an operator stopped the whole group;
- a running or merely idle process; or
- a process outside the agent's tree.

Each descendant it ends is recorded as a `cli.invocation.stopped_descendant` event. It is printed under the `Agent:` line as `stopped descendant: ... ended by the supervisor`. Nested commands supervised by `orbit-exec` (`proc.spawn`, host shell steps) append the same note to their stderr.

The watch reads `/proc`, so it is Linux only. On macOS a stopped descendant still holds the agent until its wall clock ends, and `blocked=` is never shown there.

### Where the liveness data comes from

Liveness is probed when you ask, against the local process table. It is only meaningful on the host that ran the child. A historical run inspected elsewhere may report `exited` or `unknown`, depending on what that host can observe.

`orbit run show --json` and `GET /api/runs/:id` both return the full process records, projected with `RunProviderProcess::to_json`. The objects share keys, including `last_activity_at`, `latest_message`, `stopped_descendants` and `blocked_on_stopped_descendant`. They omit `run_id`, which the caller already has. Both also put `input`, `pid` and `pid_start_time` on the run object.

This command still returns the raw audit events:

```sh
orbit run events <run_id> --type cli.invocation.process
```

An unreadable pipeline checkpoint does not fail `orbit run show`. The command warns and reports `pipeline_state` as null, and the run record stays readable. The HTTP detail already omits that section the same way.

## Cancel a conclusively stuck run

Cancel only after verifying that the owner is gone or that the run should no longer continue. Do not cancel solely because a legitimate step has been `running` longer than expected.

Cancelling terminalizes the run on demand. Cancel and return the task to the backlog with its candidate preserved:

```sh
orbit run cancel <run_id> --confirm --reason "operator stopped this delivery"
```

Or cancel and keep the task blocked for manual recovery:

```sh
orbit run cancel <run_id> --confirm --block --reason "hold for diagnosis"
```

Use `--block` only when the task should wait for manual recovery instead of returning to the backlog with its candidate preserved. The choice reaches every task the cancel stops: leaves a `--force` pull-drain cancel stops and children a cancel cascades to follow it. A forced pull-drain leaf's claim is the exception. It is always released to the owner's backlog, with or without `--block`.

`--reason` is optional. The CLI and dashboard record a `run.cancelled` event with the actor and any reason. Inspect it with:

```sh
orbit run events <run_id> --type run.cancelled
```

Cancellation is truthful about the race with completion. A run that reached a terminal state before the signal landed reports `already_terminal` and keeps its real outcome rather than being overwritten with `cancelled`.

### What `orbit run cancel` does

It cancels a job run that has not reached a terminal state. It is the primary remediation for a stuck `pending` run with no live worker. Orphan reconciliation also clears those on workspace open. It does four things:

1. Signals the owner process of a running run (TERM, then KILL).
2. Stops the agent processes and the shell and script step processes the run still has open.
3. Releases the run's task reservations.
4. Finalizes the run as `cancelled`.

A run that already finished returns a stable `already_terminal` result without replacing its outcome.

Cancellation signals the run's owner process group only when the owner leads that group. A foreground owner that shares its caller's group is signalled by PID alone. Cancellation then verifies only that owner's exit, leaving the caller and siblings alive.

It then stops every agent process and every shell or script step process the run's audit trail still shows open, with everything each process started in its own process group. Each runs in its own process group, so the owner signal alone never reaches it. Every open process gets TERM first and 2 seconds to clean up, then KILL. Its group is identified before the worker is signalled, so a program that ignores TERM is stopped even when the agent or shell that started it ends first.

`provider processes stopped: N` counts the requested run's own stopped agents (leaving shell and script steps out), and each cascaded child run stops its own. Shell and script steps are recorded by a `step.process.started` event, written before the process runs its program, and `step.process.finished` closes it, so `orbit run events <run_id> --type step.process.started` lists those PIDs. A run whose worker is older than this record leaves none: look for its leftovers by hand. A process that moved itself into a session or process group of its own is not found either.

A process is signalled only while its recorded start token still matches, so a recycled pid is left alone. One whose identity cannot be verified is never signalled.

These make cancellation fail and keep the run non-terminal, with its reservation and claim retained, even if the owner already stopped:

- unreadable audit evidence of either kind of process;
- unknown liveness;
- an unverified identity;
- a process surviving SIGKILL; or
- an agent's or step's process group that still runs although the process that led it was gone before the cancel (`leader_alive=false, group_alive=true`).

Restore readable evidence or confirm the process has exited, then retry cancellation.

Orbit does not signal a group whose leader is gone, because nothing proves any more whose group it is. Orphan reconciliation leaves the run open for the same reason. List the group with the `pgid` from the error:

```bash
ps -axo pid,pgid,lstart,command | awk -v group=<pgid> '$2 == group'
```

Compare each command and start time with the agent or step: `orbit run events <run_id> --type cli.invocation.process` and `orbit run events <run_id> --type step.process.started` show when each process started.

- **They are the run's.** Stop them by PID and cancel again.
- **They are not.** The number was given to another program after the run's group had ended. Do not stop them. The run can be cancelled, and orphan reconciliation closes it, once they have ended. No command closes it earlier. If the run cannot wait, restart the host as a last resort.

### Cancel a drain

A drain is a long-running coordinator run that launches task runs, called leaves. In a [distributed drain](./RB-07-distributed-drain.md), a follower pulls work from the owner. Cancelling the two kinds of drain differs:

- **Running follower pull drain** (`workspace_pull_pipeline`): cancelled gracefully. It stops requesting work at once and returns the claims it had not launched to the owner's backlog. It keeps running, reported as `cancelling` with the leaves it is waiting for, until every launched leaf has finished and its outcome reached the owner. Then it ends `cancelled`.
- **Queued pull drain, or one whose worker is gone**: cancelled at once.
- **Local auto drain** (`workspace_auto_pipeline`) with `--force`: also cancels the task runs it started, which a plain cancel leaves running. For any other run `--force` changes nothing.

For a graceful pull-drain cancel, the command returns immediately. `orbit run show <run_id>` follows the wait.

`--force` on a pull drain does not wait. It stops the drain and each of its running leaves. It returns every claim to the owner's backlog with a comment naming the drain and the reason. It touches only the leaves that drain carries.

A leaf or child whose stop cannot be confirmed is listed with its reason and makes the command exit 1. On a pull drain, such a leaf also keeps its claim on the owner. Cancelling a drain that already ended delivers whatever it left behind, and `--force` also stops leaves it left running.

The dashboard's queued-window **Cancel** is queued-only (`POST /api/runs/<id>/cancel` with `queued_only: true`). It cancels the run only while it is still `pending`, deciding in the same store transaction that starts runs. It refuses a run that started first with 409, without recording, signalling or stopping anything. Cancel a running window from its run view or with `orbit run cancel`.

### What happens to the task after a cancel

Cancelling a task leaf returns its task to the backlog with the reason and keeps the candidate available to resume. The dashboard cancel uses this backlog default. Pass `--block` to `orbit run cancel` when the existing manual recovery flow is preferred. It keeps the task blocked, including for the leaves and children a `--force` or cascading cancel stops. A pull drain's released claims always return to the owner's backlog.

If the delivery already landed, the task moves to `review` instead. A delivery counts as landed in any of these cases:

- a local fast-forward;
- a merged pull request on the task's delivery branch that the run opened; or
- a merged pull request recorded on the task as linked, under the rules below.

A linked pull request counts only when all of these hold:

- it merged into the task's delivery branch;
- its head branch and body name the task; and
- its author is a delivery identity: a `pr.delivery_authors` login, or the forge's authenticated login when that list is empty (case-insensitive).

A linked pull request merged into another branch, one that does not deliver the task, or one authored by anyone else does not count. When the delivery identity cannot be read, no linked pull request counts and the run logs a warning.

## Understand orphan reconciliation

An orphaned run is one whose owner process is gone. Newly submitted runs record their owner `pid` plus a pid-start-time token. Pipeline workers claim their queued run at startup, so `pending` runs may carry an owner too [ORB-10070].

A reconcile pass probes the owner and checks two kinds of recorded process evidence: provider children and the recorded processes of open shell or script steps. It finalizes conclusively orphaned runs to `interrupted`, releasing their task reservations, only when that evidence is readable and shows no live or unverifiable process of either kind. Unreadable process evidence also defers finalization.

| Run | Finalized when |
| --- | --- |
| `running` | On Unix, after any two-second startup grace measured from a recorded `started_at`, the owner is dead, the process evidence is readable, and there is no live or unverifiable provider child or recorded shell or script step process. |
| `pending`, claimed | The claimed worker died, the process evidence is readable, and there is no live or unverifiable provider child or recorded shell or script step process. |
| `pending`, never claimed | It stayed unclaimed for a 30-minute grace window, such as queued children stranded when their parent run was interrupted by a reboot. |

On Unix, orphan reconciliation defers a `running` run with a recorded `started_at` during its two-second startup grace, measured from `started_at`, before evaluating whether the vanished owner and cleared provider and step-process evidence permit finalization. Even when the worker is already gone, a freshly started run can remain `running` until that window passes, including during reconciliation triggered on workspace open. After the grace, a live or unverifiable shell or script step process, or unreadable process evidence, still defers finalization. That deferral is expected, not a stuck reconciler.

A recorded agent or shell/script step can keep a run open even after its leader has exited. On Unix, the programs an agent or step started may still be running in the process group its leader led after the leader has exited; reconciliation treats that surviving group as live, so the run stays nonterminal until the group ends. This is the same surviving-group case as in [What `orbit run cancel` does](#what-orbit-run-cancel-does). Follow the diagnosis there to tell the run's own programs from a recycled group number.

### What the worker observer does

The parent-side worker observer applies the same guard after an unexpected worker exit. While a recorded provider or shell or script step process is alive or unverifiable, or their evidence is unreadable, the run stays nonterminal and keeps its reservations.

The observer retries once per second. It retains the original exit status and worker-log diagnostic until it can finalize. It does not kill surviving providers or step processes. If the observer itself stops, lazy orphan reconciliation remains available with its stale-owner diagnostic.

### When reconciliation runs

Reconciliation runs best-effort at workspace open and lazily on `orbit run history` / `show` / `logs` / `events`. Pass `--no-reconcile` to any of those four to read stored run records without finalizing anything. The run-failure-patterns scan does this because it promises not to mutate run state.

`orbit doctor` reports orphans read-only. A run whose PID is alive but unverifiable is deliberately left alone.

### When a different binary opens the state

A process running a different executable than the one recorded for a live Orbit root opens the state write-free. This happens right after the binary was replaced, while workers from the previous build are still running.

Such a process can read every run record but finalizes and repairs none of them. `run history` and `run show` report stored records as they are rather than failing. The next process that can write records reconciles them.

### Reconcile from the host, not from a sandboxed child

Nested sandboxed activity commands are not a liveness authority for their host worker. When an activity child carries truthy `ORBIT_MANAGED_RUN_CONTEXT` and a non-blank `ORBIT_RUN_ID`, its workspace open deliberately skips the opportunistic orphan scan. Bubblewrap may place it in a private PID namespace where the live host worker appears absent.

Investigate and reconcile from the host's top-level Orbit process instead. Do not remove the private PID namespace, enable a bare fallback, or treat the child's inability to see the worker as evidence of an orphan.

### Example after a worker was SIGKILLed mid-step

```text
$ orbit run history --limit 1
RUN_ID                 ROLE       JOB_ID           ATTEMPT  STATE        ERROR
jrun-20260704-0927-t2  top-level  demo_sleep_long  1        interrupted  job run marked interrupted because recorded worker proces...
```

## How the worker ended

Only the observer, the worker's parent, can reap the worker's exit status. It records a `pipeline.worker.exited` audit row (`orbit audit list`) as soon as it reaps the worker, before it settles the run. The row carries:

- `exit_code`, or `signal` and `signal_name`;
- `core_dumped`; and
- on Linux, the worker scope's `memory.events` `oom_kill` and `pids.events` `max` counters, while its cgroup still exists.

On Linux an unreaped worker keeps its start identity. Reconciliation therefore cannot condemn a run while its observer is alive and has not reaped the worker. Once the observer has reaped it, the two race to settle the run.

A run interrupted with `reason=process_not_found` or `token_mismatch` then ends its diagnostic with a `worker exit:` clause. It reads one of three ways:

| Clause | What happened |
| --- | --- |
| `its supervisor reaped pid <pid> at <time>: killed by signal 9 (SIGKILL), sender unknown: …` (or `exited with code <n>`) | The observer recorded the exit before reconciliation won. |
| `no supervisor observed or recorded its exit status; …` | Nobody had recorded an exit. See [When nobody recorded an exit](#when-nobody-recorded-an-exit). |
| `…; afterwards its supervisor reaped pid <pid> at <time>: …` | Reconciliation won the race after the observer had reaped the worker. See [When reconciliation won the race](#when-reconciliation-won-the-race). |

```text
job run marked interrupted because recorded worker process is no longer alive (reason=process_not_found, pid=4242, pid_start_time=…); worker exit: no supervisor observed or recorded its exit status; worker scope 'orbit-worker-jrun-20261019-1515-c3-1a2b3c4d.scope' was already gone: no unit result or counters remain (see `journalctl --user -u orbit-worker-jrun-20261019-1515-c3-1a2b3c4d.scope`); stop disposition unknown: the worker recorded no stop evidence
```

### Which state the run settles in

The clause names the exit. It does not decide which runs are finalized or when. The state depends on the evidence available:

| Evidence | The run settles as |
| --- | --- |
| A terminating signal sent by `systemd` (an operator shutdown, a service stop or a scope stop), no recorded memory or task-limit breach, and the exit row available before finalization | `held` under `operator_stopped`. This state is left out of failure counts. |
| No exit row, as when a reboot stops the submitting process together with its worker | The clause ends with the worker's stop disposition instead. See [Stop evidence without an exit row](#stop-evidence-without-an-exit-row). |
| Stale-owner reconciliation finalizes before the exit row exists, without valid stop evidence | `interrupted` / `worker_terminated`. A later `afterwards` clause does not rewrite that terminal state. |
| A supervisor finalizes a running worker's non-signal crash exit first | `failed`, without `worker_terminated`. |
| An unknown or unreadable sender, another command (including `orbit`), or a resource-limit breach | `failed`, or `worker_resource_limit` when the scope records the breach. |

Both crash outcomes count as failures. Resume a `held` run with `orbit job resume`.

### When nobody recorded an exit

The launching process had exited, so the init process or the user manager reaped the worker, or reconciliation won the race. The clause then carries what the worker's scope, recorded when the worker claimed the run, still reports:

- its systemd unit `state=…, result=…` and counters; or
- `worker scope '<unit>' was already gone`, with the `journalctl --user -u <unit>` command that still has its end.

A worker that ran in no scope (macOS, containment off, no user manager), or whose recorded scope belongs to another run, reads `no worker scope evidence is available`. When a validated worker log entry predates the current host boot, the clause also says the host rebooted after the worker started.

### When reconciliation won the race

The observer can record the exit afterward. Reconciliation uses a matching worker's recorded exit-observation time for `finished_at` when it falls within the run's lifetime. Otherwise it uses detection time and labels the duration as an upper bound in the diagnostic.

The last audit activity is only a lower bound. A silent step can keep working long after it, and failed bookkeeping can leave no final event.

The displayed reap-observation time is stamped when the observer records the reaped status. It can be later than reconciliation's `Interrupted` write. That later timestamp does not mean the worker was still running when the run was interrupted.

Historical records may still carry the old last-activity estimate. A short recorded duration alone does not establish an early interruption.

### Stop evidence without an exit row

A host shutdown signals the observer and its worker together, so nobody reaps the worker and no `pipeline.worker.exited` row is written. On Linux the worker therefore also creates `<run-id>.worker-stop` next to its log when it starts.

That file is private (`0600`) and regular, never opened through a link, and held on a close-on-exec descriptor that no step or provider inherits. Its first line binds it to the run id, the worker pid and that pid's start identity. When a SIGTERM, SIGINT or SIGHUP arrives from another process, the worker's handler appends the same sender line it writes to the log, including the sender's unified (`0::`) cgroup path read while the sender is alive (`sender_cgroup=`, sanitized and bounded).

Reconciliation reads that file only when no exit row exists. It settles `held` under `operator_stopped`, and keeps the candidate as described in [Find the candidate kept from a dead worker](#find-the-candidate-kept-from-a-dead-worker), only when every check passes:

- the file is this user's, private and bounded;
- the header names this run, its recorded pid and the same start identity;
- every line is well formed;
- the last signal line names that pid and a captured signal sent by `systemd` running as root or as this user; and
- a worker scope that still exists records no memory or task-limit breach.

The sender's cgroup is diagnostic only and never changes the stop disposition. Older stop-evidence files without a cgroup field still parse and report `cgroup not recorded`.

The clause then reads `stop evidence: host manager sent signal 15, sent by pid <pid> (uid <uid>, command 'systemd'), cgroup '<path>' (exit time unobserved)` (or `cgroup not recorded` when absent or unreadable). The run waits for an explicit `orbit job resume`.

Anything else stays `interrupted` / `worker_terminated` and says `stop disposition unknown: <reason>`. The reasons are:

- no file, as for a run that started before workers wrote one;
- a malformed file;
- another run, pid or start identity;
- another sender or uid; or
- an observed breach.

The worker log's lines stay diagnostic. They never decide the disposition. The evidence carries no exit time, so the finish time stays detection time and the diagnostic keeps its `worker exit time unobserved` label. Evidence found after a run settled changes nothing: reconciliation reads only runs that are still `running`.

### Who sent the signal

A signalled exit also names its sender. On Linux a worker catches SIGTERM, SIGINT and SIGHUP for its whole life, unless it inherited them ignored or another handler owns them. When another process sends one, the worker writes that process's pid, uid, unified (`0::`) cgroup path (`sender_cgroup=`, sanitized and bounded) and command name to its log. It then dies from the same signal, so the reaped status still matches that signal.

The sender's command changes the outcome only when it is `systemd`, as [Which state the run settles in](#which-state-the-run-settles-in) describes. The sender's cgroup is diagnostic only and never changes the disposition. Every other sender leaves an interrupted or failed run.

The observer reads the line before it records the exit. The `pipeline.worker.exited` row carries it as `signal_sender` (`pid`, `uid`, `command`, which is `null` if the sender had already exited, and `cgroup`, which is `null` if absent, unreadable or recorded before this field existed). The diagnostic says `sent by pid <pid> (uid <uid>, command '<name>'), cgroup '<path>'`, using `command unreadable` or `cgroup not recorded` when missing. When the observer settles the run itself, that clause follows the status:

```text
held because the host manager stopped the worker; pipeline worker for run '…' exited with status signal: 15 (SIGTERM) (sent by pid 812 (uid 1000, command 'systemd'), cgroup '/init.scope') after claiming the persisted run …
```

That example is a host-manager stop: the run is `held` with `operator_stopped`. Resume it with `orbit job resume`.

To find the unit or tool behind a pid, look it up in `journalctl --user` or `journalctl -b` around the exit time.

A signalled exit with no captured sender reads `sender unknown: the worker captured none`. Nothing is guessed. That covers:

- SIGKILL, which no process can catch;
- a signal the kernel generated;
- any worker on macOS;
- a signal that arrived before the worker installed its handler; and
- a signal that arrived while a supervised step was intercepting signals for its own children. Orbit forwards such a signal itself, so the original sender is lost.

An authorized `orbit run cancel` still records the run `cancelled`. When its SIGTERM ended the worker, the worker's `pipeline.worker.exited` row names the cancelling process as the sender.

### Find the candidate kept from a dead worker

Before a stopped worker's run is finalized, Orbit keeps the worker's candidate: `HEAD` plus any uncommitted changes, committed detached under `refs/orbit/rescue/<run-id>` in the worktree's repository. This happens on either path: the supervisor for a worker it reaped with a terminating signal, or reconciliation for a dead owner it found.

The run's diagnostic and its `rescue_candidate` pipeline record name that ref and commit, and `orbit run show` prints them. The candidate survives the worktree's later removal. Check it out from the ref to resume or salvage it. A clean worktree keeps just its `HEAD` under the same ref. A staged change that matches the working tree is part of that commit.

Warning: when the index holds a version of a path that the working tree does not, one commit cannot keep both. Preservation then records a failure and writes no ref. The branch, index and files stay as they were for manual salvage, and worktree GC keeps the checkout for the same reason. When nothing could be kept, the diagnostic says so instead of naming a ref.

On the supervisor path, preservation eligibility is the terminating signal itself, not the failure or hold classification. Any signal the supervisor reaps keeps the candidate before the run is terminalized. That includes a SIGKILL whose sender could not be captured.

This does not relabel the exit. An unknown sender is still not a host-manager stop, so an unknown-sender SIGKILL still settles as an unclassified `failed` run, as [Which state the run settles in](#which-state-the-run-settles-in) describes, only now with its candidate kept.

Preservation still waits for provider liveness to clear. It does not compete with an active cancellation request: when a cancellation owns the worker's exit, the cancelling caller terminalizes the run and the supervisor preserves nothing.

### How a claimed follower leaf records the exit

For a claimed follower leaf, reconciliation samples this evidence immediately before finalization records its claim release in the durable outbox. The owner receives that sample in the release reason. The `worker exit:` clause comes first, so the 1024-byte reason bound retains the cause, or the explicit absence of an observed status. Remaining scope and liveness detail is retained within that bound.

Run diagnostics can include a newer observation read after the interrupted write, or an `afterwards` observation appended by the supervisor. Those later observations do not replace the recorded release, even if delivery is still pending. Retries send the same settlement, preserve its failure class and apply it once at the owner.

An unavailable status in the release therefore describes what was known at the settlement sample. It is not proof that no supervisor ever recorded an exit. Consult the follower's run diagnostic and audit trail for evidence recorded later.

## Read run history and root causes

Use these surfaces to read a failed run's cause after it stopped.

### Read the run history table

`ERROR` is the last column. It is present only when a listed run failed, was held, was interrupted, or timed out with a recorded root cause or error. Each such row shows that text on one line, capped at 60 characters. A run that echoes a root cause shows `root cause <leaf run>` instead of its own error. `--json` carries the full records.

`ROLE` reads the run id itself. A directly submitted run and another run's child land in the same minute stem. The marked sequence keeps sibling runs from reading as one run tree: `-t2` for the second top-level submission of that minute, `-c2` for a second child.

A sequence is never handed out twice. Archiving or deleting a run keeps its id reserved, so an automation key, audit row, or parent dispatch that still names it never resolves to a later run. Ids minted before role markers existed report `unmarked`. Use `orbit run show <parent>`, which names each child it dispatched, to establish their lineage.

### Find the root cause of a failed pipeline

For a failed pipeline, `orbit run show <top-level-run-id>` follows the child dispatches. It prints a `Root cause:` line with the failed leaf run ID, step, and complete error. If separate branches failed, `Additional root cause:` lines list the other failed leaves in child dispatch order. The parent and child wrapper errors remain in the usual run header and step records.

`orbit run show <top-level-run-id> --json` exposes the same details in `root_cause` and `additional_root_causes`. `step` or `message` is null when a failed leaf has no corresponding step detail. The compact child-dispatch lines can still shorten wrapper errors.

A gate or auto parent that failed only because a child did also records that leaf on itself. Its `--json` `root_cause` is `{leaf_run_id, task_id, step, code}`, and a nested parent inherits the leaf its child recorded. Its error names that leaf ("echoes leaf run …") rather than repeating the leaf's text.

Codes come from recorded error codes or the terminal run state, never from command output. Required-validation messages contain a bounded summary and task artifact paths for the candidate and base logs. Read those artifacts for the captured output. A run that failed on its own has `root_cause: null`. So one failed delivery no longer reads as three failures.

A parent whose waited-on children were all cancelled ends `cancelled`, with no run-level error code or error message. Its summary step retains the cancellation explanation in `agent_response_json.message`, and `orbit run show` keeps the guard step's audit detail naming the cancelled child. A genuinely failed child still fails its parent and records an error.

The dashboard's run detail follows that same child-dispatch chain in one response. The failure box links every run id and task id in the message and adds a Root cause line for the deepest failed or cancelled descendant. Opening a cancelled run names who cancelled it, when, and the recorded reason, or says `no reason recorded`.

### Fold failures into incidents

`orbit run history --state failed --incidents` shows one row per incident, the leaf when it is listed. The CASCADED column (`--json`: `cascaded_run_ids`) counts the parents folded into it.

An incident an Orbit upgrade paused (`upgrade_quiesce`, which the clock resumes) is no failure. `--incidents` and `--failures` leave it out and report it as the `upgrade_paused` count. `process_not_found` and other interruptions stay listed.

`orbit run history --failures` folds further, to one row per task and root cause:

| Column | What it shows |
| --- | --- |
| `RUN_ID` | The root-cause run, even when that run is outside the page. |
| `STEP` | That run's step, from its failure checkpoint or audit trail, with stored activity steps and the echo's recorded root-cause step as fallbacks. |
| `CREW` | That run's crew. |
| `CAUSE` | Its error's first line, with no 60-character cap. |
| `SHOW` | `orbit run show` for that run. |

A job-level diagnostic names the pipeline, so it never supplies `STEP`. Without step evidence, the cell is `-` (`null` in JSON). `--json` is `{"failures":[...]}`. `--failures` cannot be combined with `--incidents`.

### Read what a drain's leaves did

An auto drain dispatches its leaves detached and never observes their outcomes, so the drain's own `State: success` only means the coordinator ran. `orbit run show <drain-run-id>` adds these:

- A `Leaves:` line: admitted, succeeded, failed, running and cancelled counts, `held` when a leaf ended held for another reason, such as a host-manager stop, and `held_in_review` when a leaf's task is in review under a delivery hold or a current completion hold.
- A `WARNING:` with each failed leaf.
- A `Still waiting:` block naming the backlog tasks the drain's last pass never started and what blocked them.

The failed-leaf line names the root-cause run (the same id a retry would resume), the task, that task's current status, the leaf's state, and its error. The retry line is printed only while a named task is still `blocked` or its status cannot be read. A task that was readmitted or completed no longer gets `orbit job resume` advice.

`--json` carries the same in `drain_summary`, which is null for a run that is not a drain. `run_id` stays the dispatched leaf and `resume_run_id` is the root-cause run. The `Resume:` line on a failed run's own header is unchanged: it names the child that did the work when the run being shown is itself resumable.

### Read what a run is waiting on

A run parked on task locks shows `Waiting on locks: file:src/lib.rs (held by ORB-1)`. The run persists only the selectors. `orbit run show` resolves the holder from the live lock projection when it renders (`--json`: `waiting_on_lock_holders`), so a holder that has since released drops off the line.

`orbit run readiness` names each conflicting holder as `blocked-by=<task> (<status>) on <first file> +N more`, with additional files counted per holder. Unfinished dependencies read `waits-on <task> (<status>)`.

The drain's `Still waiting:` block uses the same blocker wording and the `unmet_dependency` text reason. Its last-pass records carry blocker IDs but no filenames. Holder and recorded-blocker statuses come from the current task-status projection. If a task is unavailable, its ID still appears. JSON retains its existing payload and reason codes, including `dependency_not_done` in drain records.

## Why a task stays blocked

A failed, timed-out, or interrupted run ordinarily leaves its task `blocked`, which automation skips. Typed holds use their own task states:

- a baseline-red or provider-failure hold returns the task to `backlog`; and
- a forge hold keeps it `in-progress`, as described in [A delivery held for the forge](./RB-30-environment-and-provider-holds.md#a-delivery-held-for-the-forge).

An operator cancellation has its own outcome. See [What happens to the task after a cancel](#what-happens-to-the-task-after-a-cancel).

### Find the next step for a blocked task

`orbit task show <task-id>`, local or routed to the host the id names, prints a `Next:` line for a blocked task whose current block came from a failed or interrupted run, or a final-recovery escalation. The requeue command depends on what currently prevents a safe return to the backlog:

- `orbit run cancel <live-run-id> --confirm` when a non-terminal run still owns or blocks the task. This choice suppresses resume guidance until the live run is cancelled.
- `orbit task update <task-id> --status backlog --discard-candidate` when a preserved candidate cannot be resumed.
- `orbit task update <task-id> --status backlog` otherwise.

A resume command is available for a local run in `failed`, `timeout`, or `interrupted`, for an operator-stopped `held` run (its last step error is `operator_stopped`), or for a held delivery whose read-only forge observation can be resumed from local evidence. When resume is available, `Next:` gives both `orbit job resume <run-id>` and the requeue command, so the operator can retry the failed work or return the task to the backlog.

`--json`, `orbit.task.show` and `GET /api/tasks/:id` carry the same object in `next_step`:

- `run_id` identifies the blocking run.
- `requeue_command` gives the command, and `requeue` gives its registered tool call with `tool`, `input`, and `needs` when operator input is required:
  - For a live run, `requeue` uses `orbit.pipeline.cancel` with `run_id` and `confirm: true`.
  - For a preserved candidate, it uses `orbit.task.recover` with `action: "requeue"`, task `id`, and `discard_candidate: true`; `needs` is `["reason"]`.
  - Otherwise, it uses `orbit.task.update` with the task `id` and `status: "backlog"`.
- When a resume is available, `resume_command` gives the command and `resume` gives its tool call: `tool` is `orbit.run` and `input` has `action: "resume"` and the target run `id`.

`next_step` is absent when the task is not blocked, or its current block is not a run failure or final-recovery escalation.

The same show prints `Final Recovery:` when a final-recovery decision is recorded. Those JSON surfaces carry `final_recovery` with `run_id`, `decision`, `outcome` and `at`. A task list does not include these show-only fields.

### Read why a task was blocked

For a blocked task, those same JSON surfaces also carry `block`: the latest block or escalation's `reason`, `at`, classified `cause`, `run_id`, `comment_index` (zero-based into `comments`) and recorded `next_action`. Missing evidence is `null`. Other statuses omit `block`.

For a final-recovery escalation, `reason` is one line, `final recovery (run_id=<id>) escalated: <summary>`, and the escalation comment and history note are as short. The full diagnosis is on the `final_recovery_decided` history entry, at `decision.outcome.escalation.diagnosis`. Escalations recorded before that field keep their diagnosis as the reason.

A final-recovery escalation can update the explanation while the task remains blocked. It supersedes the earlier run failure, but a later new block never reuses that old escalation. Escalations offer requeue guidance rather than automatic resume.

### See the explanation in the dashboard

The dashboard shows this explanation near the status in both the dock and full page. It includes the recorded time, next step and a link to the escalation comment or run. When no reason or time was recorded, it says so explicitly. Long reasons are summarized in the callout. Open the evidence for the full text; for a final-recovery escalation, Details shows the full diagnosis.

The same task page shows a Why stuck card for a blocked task and for a task whose latest delivery run is held. The card lists:

- the escalation note;
- the landing-review verdict with its finding count;
- the latest run's root-cause line;
- whether the pull request is mergeable or conflicting; and
- each required check by name and state.

A task that a run blocked also lists its Next steps, each with its command: `requeue`, and `resume` when that run can be resumed. A step whose call is an Orbit write has a Run button, which only the operator can press. Run opens the call's card with a field for each input the step needs; its Run button makes the call once, as the operator. Nothing runs until that dialog's Run is pressed, and a call that changed since its card was read runs nothing. A step that only reads, or names no Orbit call, stays as text. A held delivery that is not blocked shows no Next steps.

When a blocked task's delivery history cannot be read, the card shows one Run evidence row that says unavailable and why; the page still opens.

A fact that cannot be read says unavailable instead of leaving the row out. That includes a pull request with no open request or a forge that cannot answer.

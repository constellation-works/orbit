# Cancel or diagnose a job run

## Cancelling

```bash
orbit run cancel <run_id> --confirm
```

This stops a pending, running or retrying run, releases its task reservations and
marks it `cancelled`; without `--confirm` it changes nothing. A finished run is
`already_terminal`. A cancelled task leaf returns its task to the backlog unless
`--block`, or `review` if its delivery landed.

A delivery has landed when it fast-forwarded locally, or when a merged pull request into its target branch was opened by the run or is a linked one that names the task and was authored by a delivery identity (`pr.delivery_authors`, else the forge login).

A pull drain waits for running leaves unless `--force`, which also stops a local drain's child runs and returns a pull drain's claims to the owner's backlog. The command exits 1 when a stop cannot be confirmed.

For a stuck rather than slow run, diagnose before killing:
[run-debugging-live-processes.md](run-debugging-live-processes.md) covers matching a
run id to its process group and the safe termination order.

## Diagnosis

- A failed, stuck or cancelled `jrun-*` id →
  [run-debugging-triage.md](run-debugging-triage.md): run bundle, audit trail, logs
  and blobs, failure classification, task and git state, kill procedure, report
  format.
- A known failure signature, once the failing step is identified →
  [common-failures.md](common-failures.md).
- Host-level incident, service warning, or missing run output →
  [operational-logs-triage.md](../../orbit-setup/references/operational-logs-triage.md).

**Safety, up front:**

- Files under `.orbit/state/job-runs/` and `.orbit/state/audit/` are evidence.
  Never edit them to "fix" a run.
- Never kill a process before matching run id → `pid`/`pgid`/task id(s)/command;
  terminate only that run id's process group. Never kill a parent auto or gate run
  without verifying it owns the same task(s).
- Top-level `state: failed` is not a diagnosis; find the first failed step or
  activity.
- Task state and run state are the durable handoff; never parse agent prose instead.
- If Orbit's own tooling or diagnostics mislead you, record friction
  ([friction.md](../../orbit/references/friction.md)).

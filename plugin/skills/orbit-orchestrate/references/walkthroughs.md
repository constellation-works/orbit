# Common orchestration decisions

## Contents

- [Correct a running task's course](#correct-a-running-tasks-course)
- [Missing context](#missing-context)
- [Duplicate or already-landed warning](#duplicate-or-already-landed-warning)
- [Dependency or file lock](#dependency-or-file-lock)
- [Missing operator capability](#missing-operator-capability)
- [CI reports a failure after the fix merged](#ci-reports-a-failure-after-the-fix-merged)
- [Provider limits change during a window](#provider-limits-change-during-a-window)
- [Window expires or the user stops](#window-expires-or-the-user-stops)

## Correct a running task's course

First check that the acceptance criteria still describe the right outcome. For a
correction within that scope, add an operator comment while the run is active:

```bash
orbit task update <task-id> --comment "Keep the existing scope; focus the implementation on the retry path."
```

For a claimed task, comment on the owner's task: comment-only operator writes are
admitted during an active execution claim (other unscoped edits stay refused), and
the leaf reads the owner's comment log.

The comment reaches the run's next task-context prompt, oldest first, at most once
per run; it does not interrupt the current step. Verify in
`orbit task show <task-id>`: the run and step's `steering_delivered` history event lists it under
`delivered` (under `truncated`, it was not carried in full). The delivery watermark
is internal host state; the history event is the operator's receipt.

Agent narrative in the execution summary may help diagnose but is not needed to
confirm delivery.

Before `commit`, the owner PR and local pipelines and their claimed variants gate
on undelivered comments. Each refusal spends a steering round and sends the
uncommitted candidate back through the implementer, up to
`workflow.mid_run_steering.max_rounds` (default `2`, allowed `1`–`10`). When
rounds run out, or a round carries none of the outstanding comments, the task is
held with `steering_unconsumed` and no candidate is committed.

Read the outstanding comments and decide: requeue, reply with more guidance, or
accept the candidate through the normal review record.

If the scope or acceptance criteria changed, use a fresh run: steering does not
change the task meaning digest. Stop the old run if its candidate must not proceed
(cancel the child run to stop it immediately), wait for run and claim to settle,
update the task, and requeue with the old candidate discarded. A live task cannot
be requeued.

The setting is off by default; enable `[workflow.mid_run_steering].enabled = true`,
preferably between drains. Runs already in flight have no watermark, so
post-dispatch comments become outstanding at their next prompt or gate unless an
inherited candidate or claim watermark supplies the baseline. The
`task_pr_pipeline`, `task_local_pipeline`,
`task_claimed_pr_pipeline`, and `task_claimed_local_pipeline` all gate before
`commit`.

## Missing context

A new task has empty `context_files`. Run zero-input
`orbit run job task_pilot_pipeline`; discovery does not need its ID. Inspect the
applied task IDs, then the task's persisted selectors. If another pilot owns it,
observe that run. To re-audit existing context, pass explicit `task_ids`. Do not
invent selectors or erase valid ones to steer discovery.

## Duplicate or already-landed warning

Read the cited task and commit through the authoritative tools. If the work is
delivered, reject the duplicate with evidence. If the proposal covers a real
remaining gap, narrow its description and explain the distinction before
promotion. A warning is an assessment to verify, not an output to enforce.

## Dependency or file lock

`orbit run readiness --json` names an unmet prerequisite or conflicting task. A
valid prepared task can wait in backlog on its dependency. For a live lock holder,
observe its run and keep independent work moving. Do not remove selectors or
dependencies to bypass admission. Release a stale reservation only after
confirming the owning run is inactive, via the supported lock operation in
[common-failures.md](common-failures.md).

## Missing operator capability

Check the connected server's advertised tools and schemas. A missing option may
have an authorized administrative equivalent on the same host; a denied capability
is no permission to bypass that boundary. With no supported route, report the
specific gap. A managed leaf worker cannot dispatch follow-up runs. See
[tool-surface-routing.md](../../orbit/references/tool-surface-routing.md).

## CI reports a failure after the fix merged

Compare the failing SHA with the fix's merged commit. If the report describes the
same resolved defect, link and reject the duplicate instead of preparing an
identical repair. If current evidence still fails, file a bounded follow-up with
it. The CI sweep may already have piloted and promoted a repair; inspect it before
submitting anything.

## Provider limits change during a window

The user excludes a provider from future work but leaves current workers alone.
Inspect effective crews, including the complexity pools pilot and recovery draw
from. Update queued task crews only within the requested scope. `--allow-crew`
permits its listed crews; it neither remaps excluded tasks nor stops running
workers.

Do not launch a fresh full-duration drain beside the old one. Check the installed
CLI for supported live controls. If replacement is required and authorized,
establish the original deadline, confirm how to stop new admissions without
cancelling existing children, and verify the old coordinator stopped before
starting its replacement. Use only the remaining duration and keep completion
authority (`--complete` when originally authorized), scope and capacity.

If that cannot be done safely, leave the run unchanged and report the limitation;
no fresh window is implied.

## Window expires or the user stops

Verify the coordinator's terminal state and remaining child runs. Admitted workers
may finish under their original authority; do not cancel them just because the
window expired. Start no additional work beyond existing authorization. If the
user ends supervision, stop and hand off the live runs, pending repairs/deployment
and unchanged routines. A stop does not claim all work finished.

# Mid-run steering

Steer with a comment when the admitted scope and acceptance criteria are still
right; don't cancel a run just to add guidance. Steering arrives at the next
prompt that includes task context, never inside a running step. Post an
operator comment while the run is in flight:

```bash
orbit task update <task-id> --comment "Please prioritize the existing acceptance criteria for the retry path."
```

For a claimed task, write to the owner's task record: the owner admits an
operator's comment-only update during the execution claim, and the claimed leaf
reads and records delivery through it. The operator is a person's own terminal,
a command with `ORBIT_OPERATOR=1`, or a dashboard with an operator session
(`orbit web serve --operator`). Any other comment and other unscoped edits stay
refused during the claim. Automation and agent comments are not steering.

The run carries outstanding operator comments, oldest first, in its next safe
task-context prompt, each at most once per run. Verify with `orbit task show
<task-id>`: find the run and step's `steering_delivered` event and confirm the
comment is under `delivered`; one under `truncated` was not carried in full.

The delivery watermark is internal pipeline state; the event is the
operator-facing receipt. Agent narrative in the execution summary may help
diagnose but is not needed to confirm delivery.

When steering is enabled, `task_pr_pipeline` and `task_local_pipeline`, plus
`task_claimed_pr_pipeline` and `task_claimed_local_pipeline`, check for
undelivered comments before `commit`. An outstanding comment sends the
uncommitted candidate through a bounded steering round, up to `max_rounds`.

If the limit is spent, or the last round delivers none of the remaining
comments, the task is held as `steering_unconsumed` and the run stops
uncommitted. Inspect the comments, then requeue, reply with clarification, or
accept the candidate through the normal review record.

Configure steering for the workspace:

```toml
[workflow.mid_run_steering]
enabled = true
max_rounds = 2
```

`enabled` defaults to `false`; `max_rounds` defaults to `2` and accepts
`1` through `10`. Settings refresh at prompt and gate checkpoints. Enabling
with runs in flight leaves missing watermarks absent, so operator comments since
dispatch are outstanding at the next prompt or gate unless an inherited
candidate or claim watermark sets the baseline; prefer enabling between drains.
Disabling takes effect at the next checkpoint, leaving watermark and round
state inert.

Steering cannot change the task's specification: a changed title, description
or acceptance criteria changes the task meaning digest. If the old-scope
candidate must not continue, cancel the live child run if needed, wait for it
and its claim to settle, then update the task and requeue for fresh
implementation with the old candidate discarded. See
[failed runs](orchestration-failed-runs.md#failed-runs) for requeue mechanics.

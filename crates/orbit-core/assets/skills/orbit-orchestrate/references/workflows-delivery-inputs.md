# Read pipeline delivery inputs

## The `completion` input

The owner's delivery pipelines take a `completion` input, default `review`:
the leaves `task_pr_pipeline` and `task_local_pipeline`, and the
[shipped pipelines](workflows-shipped-pipelines.md) that dispatch them,
`task_gate_pipeline`, `task_auto_pipeline` and `workspace_auto_pipeline`. The
claimed leaves take none; see
[Claimed leaves take no `completion`](#claimed-leaves-take-no-completion).

`orbit run ship --complete` / `orbit run auto --complete` set it to `done`, and
it propagates unchanged through `workspace_auto_pipeline` →
`task_auto_pipeline` → `task_gate_pipeline` → the delivery leaves. The drain
reads it from its own input each iteration, so work discovered mid-window
inherits the same authorization.

Under `completion: done`, the delivery leaves gain a terminal step
(`task_complete`, or `pr_complete` in PR mode) that performs the guarded
`review -> done` transition: in local mode only after the merge and push steps
succeeded, in PR mode only after the PR is verified merged. A run submitted
without the flag carries no `completion` key, so its persisted input matches a
pre-`--complete` submission.

Authorization semantics: [orchestration-completion.md](orchestration-completion.md).

### Claimed leaves take no `completion`

`task_claimed_pr_pipeline` and `task_claimed_local_pipeline` run a
distributed-drain claim. They take no `completion` input and never merge or
complete their task: each ends at a handoff to the owner. At handoff
acceptance, the owner's `workflow.distributed_completion` setting controls
whether acceptance alone authorizes landing automatically:

- `review` (default): acceptance alone does not authorize landing; each
  handoff waits for explicit operator approval, and that approval authorizes
  the owner's `task_landing_pipeline` to land it and complete the task.
- `done`: accepting the handoff authorizes the owner's `task_landing_pipeline`
  to land it and complete the task, as `--complete` does for owner tasks.

`task_landing_pipeline` takes no `completion` input either; it runs on either
durable authorization — the automatic authorization recorded at acceptance
under `done`, or the recorded operator approval under `review`.

`orbit run auto --pull` refuses `--complete` and `--auto-fix` before it contacts
the owner. `workspace_pull_pipeline` takes no `completion` input, so a pulled
task completes through that same owner landing pipeline on one of those two
authorizations, never on a pull-side completion input. The distributed-drain
setup is in
[distributed-drain-setup.md](../../orbit/references/setup/distributed-drain-setup.md).

### The `auto_fix` input

`orbit run auto --auto-fix` sets `auto_fix: true` on the drain, which forwards
it to every leaf like `completion`; without the flag the key is absent. In
`task_pr_pipeline` it runs `pr_complete` even under `completion: review`, as a
watcher that never merges or completes the task and returns once the PR is
mergeable or merged elsewhere.

A failed required check fails the step with a marked hand-off that the executor
routes to the job's `step_failure_recovery`; a conflict goes to the step's
existing `pr_conflict_recovery`. Both draw their crew from
`workflow.purpose_crews.auto_fix`, else `workflow.low_complexity_crews`. The
retried `pr_complete` validates and publishes the repair, then watches the new
head.

A reviewed head goes through the `re_review_*` round instead. See
[orchestration-auto-fix.md](orchestration-auto-fix.md#auto-fix-authorization).

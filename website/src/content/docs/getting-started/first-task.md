---
title: First task
description: "Take one task through its whole life: your agent files it, you approve and ship it, then you review the pull request and close it."
reader: "an engineer who has finished the Quickstart setup"
question: "how does one task go from request to merged pull request?"
---

Take one task from request to merged pull request: your agent files it, you
approve and ship it from the dashboard, and you review what comes back. The
same flow runs [from the terminal](#from-the-terminal).

## Before you start

Finish the [Quickstart](/getting-started/) setup: Orbit connected to your
agent in this repository, and the dashboard open with `orbit web serve --operator`. Use a
repository where a throwaway change is fine.

## 1. Ask for a change

Ask your agent for something small and checkable:

> Add orbit-hello.txt at the repository root containing "hello from orbit".
> File it as an Orbit task.

The agent files a task with a title, a complexity, and acceptance criteria,
which the run checks its work against. The task lands in `proposed`. Nothing
runs yet.

## 2. Approve it

In the dashboard, the task appears in **Tasks** under **Awaiting approval**.
Open it, read the description and criteria, and click **Approve**. It moves to
`backlog`. If the task is wrong, click **reject**, or ask your agent to fix it
first.

The **Context files** tab lists the files and directories the task expects to
change. Orbit locks those paths for the run, so a task that overlaps them
waits. Some file types, such as Markdown, can skip the lock; see
[What `orbit init` seeds](/reference/config/#what-orbit-init-seeds).

![Task cards showing a proposed task with Approve, an in-progress task with View run, and backlog tasks with Ship.](../../../assets/dashboard/dashboard-approve-ship.png)

You can also tell your agent to approve it. Either way, the task's history
records the approval.

## 3. Ship it

Click **Ship** on the task. Orbit gives the task an isolated worktree and runs
an agent in the sandbox to plan, make, and check the change. Click **View
run** to follow each step live.

![A synthetic successful task_pr_pipeline run for Update the dashboard walkthrough, with a Jobs › History back link and a 21-step timeline.](../../../assets/dashboard/dashboard-run-detail.png)

In the default `pr` ship mode, the run ends by opening a pull request. Asking
your agent to ship the task starts the same run.

A second agent reviews the change when `review.timing` is on.
`orbit workspace init` sets it to `before_landing` for a pull-request
workspace when `luna`, `haiku`, or `muse-ember` is enabled, and to `off`
otherwise. [Review layers](/concepts/tasks/#review-layers) explains the
choices.

## 4. Review and close it

A successful run stops with the task in `review` and the pull request open.
The task's detail shows the plan, the execution summary, and the reviewer's
verdict when review is on.

Review the pull request and merge it on GitHub. Then close the task one of two
ways:

- Click **Approve** on the task.
- Let Orbit settle it. Each `orbit run auto` delivery window, and
  `orbit task settle-merged <id>`, moves a task to `done` once its pull
  request has merged. [A few tasks stay open](#when-a-merged-task-stays-open).

Neither route merges anything for you. Merging stays your decision unless you
[let runs merge](/getting-started/workflows/#completing-work-with---complete).

### When a merged task stays open

Settling leaves a task in `review` after its pull request merges when:

- a live run or claim still holds it;
- a post-deploy criterion is not yet recorded; or
- on a completion-authorized delivery (or a stopped or revoked claimed
  handoff), its implementer reported an acceptance criterion unmet or partly
  met that observed pipeline evidence did not clear, or left a report Orbit
  cannot read.

When a `review` task is unclaimed, has no prior unmet-criteria hold on that
report, and its newest delivery run never carried `--complete`, merging the
pull request on GitHub is your decision and settlement ignores the
unmet-criteria report (outstanding post-deploy criteria still hold). On an
authorized delivery, a `partial` criterion owed to pipeline evidence the route
observed — `merged` on ordinary external settlement, or `merged` and
`required_checks` on `--complete`, auto-landing, and claimed PR owner
landing — is recorded met automatically; the task reaches `done` once none
remain and no independent hold applies. A stopped claimed handoff whose
authority is intact observes the pipeline evidence its report owes on the
merged head, so a criterion that evidence clears is recorded met; an
operator's approval of that handoff accepts a readable shortfall. A revoked
claimed handoff observes no pipeline evidence and still holds on any reported
criterion.

When a shortfall still holds, the task stays in `review` until you approve it
after reading the reasons, recover the claim if one owns it, or a later
handoff reports every criterion met.

Approve refuses a task that a local run or an execution claim still holds,
including a handoff whose authority you revoked.

### If the run fails

The run's detail opens on the step it stopped at and the error it recorded.
Fix the cause, then click **Resume** to restart from that step. Or ask your
agent what went wrong: the `orbit-orchestrate` skill reads the run's evidence
and matches it to a known failure.

## From the terminal

The same task, end to end:

```bash
TASK_ID=$(orbit task add --title "Create orbit-hello.txt" \
  --acceptance-criteria "orbit-hello.txt exists at the repository root." \
  --acceptance-criteria "It contains the text 'hello from orbit'." \
  --complexity low --workspace . \
  --context file:orbit-hello.txt --allow-missing-context)
orbit task lint "$TASK_ID"               # flag vague criteria or unusable scope
orbit task update "$TASK_ID" --approve   # proposed → backlog
orbit run ship "$TASK_ID"                # prints a run ID and returns
orbit run show <RUN_ID>                  # follow the run
orbit task update "$TASK_ID" --approve   # after you merge: review → done
orbit task settle-merged "$TASK_ID"      # or let Orbit settle it once merged
```

- `orbit task add` prints the new task ID. `--title` and `--complexity` are
  required.
- `--context` names the files and directories the task expects to change, and
  Orbit locks them for the run. `--allow-missing-context` covers a file the
  task will create, as here. A task with no context holds no file lock, and
  `orbit task add` warns about it.
- The context is a starting point, not a limit. A run that changes other files
  still delivers, and Orbit adds them to the task's context.
- `--approve` takes the next approval step: `proposed` to `backlog`, then
  `review` to `done`.

`orbit task show "$TASK_ID"` shows the task, and `orbit audit list` shows the
recorded events. `orbit task artifact put "$TASK_ID" <file>` attaches a report
or other output; see [Task artifacts](/concepts/tasks/#task-artifacts).

## Next

- [Delivery workflows](/getting-started/workflows/): ship many tasks at once,
  and let runs merge.
- [Use the dashboard](/how-to/dashboard/): everything the dashboard can do.
- [Run a delivery window](/how-to/continuous-delivery/): drain a whole
  backlog.

# Diagnose a blocked run before retrying

## Contents

- [Diagnose failed runs before retrying](#diagnose-failed-runs-before-retrying)

## Diagnose failed runs before retrying

```bash
orbit task show <task-id>
orbit run show <run-id> --json
orbit run logs <run-id> --step <step-id> --json
```

A failed run can leave its task `blocked` with the failure attached. The owner's
clock can dispatch final recovery for an eligible block; inspect its decision and
the current task state first. See [automation-built-in.md](../../orbit-setup/references/automation-built-in.md#built-in-final-recovery-of-blocked-tasks).
If the task stays blocked, read the evidence yourself and return it to `backlog`
only once you know why it failed and that a rerun can succeed.

A sandbox denial or provider failure is not inherently transient; repeated identical
failures need a repair or configuration correction before another attempt.

A task blocked by an implementer's blocker (`task_blocked_by_agent`), or during
validation before its candidate was committed, can keep its candidate only as
uncommitted files in the run's worktree. Resume refuses that held run and no
later run reuses those files, so save them before you requeue.

Once the blocker is resolved, leave the worktree in place and, from your
checkout, save its intended paths with `git -C <worktree> add -A -- <paths>`,
then save them with `git -C <worktree> diff --cached --binary HEAD >
.orbit/tmp/<task-id>-salvage.patch`.

Attach the patch with `orbit task artifact put <task-id>
.orbit/tmp/<task-id>-salvage.patch`, name it in a task comment, then return the
task to backlog with `orbit task requeue <task-id> --discard-candidate --reason
'<why it can continue>'`.

The `orbit job resume` refusal names the run's worktree and branch; the one-line
blocker comment points to `orbit run show <run-id> --json`, whose
`pr_failure_handoff` step output (`worktree`, `branch`, `recovery`) names them.
Plain requeue refuses when the recorded worktree is dirty or cannot be verified.
Explicit discard records that the next run starts fresh.

Requeue waits until the run has stopped, so retry it then.

Every return from `blocked` to `backlog` is authenticated the same way.

`orbit task requeue`, a plain `orbit task update --status backlog`, and the same
move through MCP, HTTP or the dashboard all run one publication pre-flight in the
shared core operation before writing. A task whose specification changed after its
run published a pull request, or with a pull request or preserved candidate no
handoff receipt binds, is refused with the same discard/explicit-source-repair
guidance and stays `blocked` with nothing written.

When the read-only check permits it, `orbit job resume <run>` creates a new run in the
stopped run's retry lineage, using the named run's checkpoints. If the check is
unavailable or refuses resume, inspect the run first.

Ordinary publication requeue always needs a successful `pr_open` checkpoint, so it
cannot adopt a run that pushed without one. The failed-open exception applies only to
explicit source repair: the failed source run must already carry operator source-repair
input and an authenticated failed `pr_open` attempt.

To start over instead, discard the candidate with
`orbit task requeue <task-id> --discard-candidate --reason '<why the candidate should be discarded>'`.
That route does not resume the stopped run; the next run implements fresh.

An authenticated failure-handoff publication (or none on record) returns to
`backlog`, recording the requeue's preservation when there is one to resume; an
update with `--discard-candidate` still discards the candidate and closes its pull
requests so the next run implements fresh.

When a blocked task's failure-handoff pull request is green (for example after a
transient failure such as `upgrade_pending`), requeue the task
(`orbit task requeue <task-id> --reason '<why it can continue>'`, or
`orbit.task.recover` action `requeue` with `id` and `reason`) rather than calling
`resume_delivery`.

Requeue preserves and adopts the failure-handoff candidate and pull request so
the next run delivers it without re-implementing; a resident cycle reaches it
under its `dispatch` right.

When the finished candidate has a failure-handoff pull request, the operator can
choose **Approve and land** on its block decision, or run
`orbit decision answer <request-id> land`, to merge the green handoff and complete the
task without another run. Agents, drains and automatic corpus rules cannot choose
this answer, and it is offered only once a required pre-landing review has settled
for the exact candidate.

At answer time a missing receipt, live run, changed specification, closed or
draft PR, moved head, failed or pending required check, wrong target or
conflicting merge refuses it, leaving the request open and nothing changed. A
matching `completion.hold` rule is recorded and the human approval satisfies it.
Requeue keeps its normal meaning.

If the operator requeues first and then merges that handoff PR on the forge,
external-merge settlement also completes the preserved backlog task, with no
forced status transition.

When the latest review left a finding open and the reviewed candidate can still
return to the backlog, the block decision also offers an answer that accepts those
findings and resumes the same candidate, leaving description and acceptance criteria
unchanged. The successor delivery validates the candidate and follows its selected
review policy, running a fresh independent review only when that policy calls for
one. The normal landing gates still apply.

An option whose rewrite would change the description or acceptance criteria says
the reviewed candidate is discarded, and choosing it discards the candidate even
when required checks have not passed. A run that has not stopped is refused until it
stops; that refusal is not the rewrite. On the dashboard the refusal stays on the
decision card across a detail refresh until dismissed or expired.

When a run stops on a rebase conflict, final recovery can repair the conflict files
and resume. The next conflict recovery adopts those repairs and continues the
stopped rebase, so don't abort it or stage files by hand. Adoption still refuses
leftover conflict markers, whitespace errors, an untouched conflict, and a moved
HEAD or index.

A tool observation timing out does not mean a live process stopped: re-poll the same
run and inspect current process liveness. Conversely, a stale lock file alone does
not prove a worker is alive. Follow [run-debugging-triage.md](run-debugging-triage.md)
before process-level intervention, and never weaken protected-path policies to make
a retry pass.

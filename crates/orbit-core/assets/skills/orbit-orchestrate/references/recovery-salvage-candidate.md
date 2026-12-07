# Recover a partial implementation or review

## Salvage an incomplete candidate

A run that stopped with a candidate — a failed or cancelled run, an
interrupted review, or a blocked claim — is no reason to start over. Orbit
keeps what it can: a claimed leaf's candidate stays with its released claim;
a reviewer stopped mid-review leaves its uncommitted repair as a marked commit
at `refs/orbit/candidates/<task>/<run>-review`; the attempt's report stays on
the task. The task's next claim continues from those automatically.

An owner-local delivery leaf that died after opening its pull request, with its
task in `review`, is resumed on that pull request once by the owner drain's next
pass, when that drain holds the leaf's `--complete` and `--auto-fix` grants.

An `--auto-fix` drain also hands a conflicting or red pull request of a task
with no live run back to its stopped leaf's completion step, unless an operator
holds the task.

This includes a leaf that succeeded at review without `--complete` whose pull
request later conflicts or fails a required check, but only while the pull
request carries the head that leaf published, or an Orbit-audited clean refresh
of it. A head moved any other way is listed as `publication_identity_changed`
and left alone. When you must decide what happens next:

1. **Diagnose the preserved worktree.** On the host that owns it (`orbit run
   show <run-id> --json` names it), read it yourself or run your provider's
   CLI read-only in it, to a verdict:
   - Is the candidate salvageable?
   - Which review findings still hold?
   - What work remains?
   - Is a design decision needed?

   Point it at the candidate head, the kept repair ref and the task's
   `review-report.json`, and record the answer on the task as a comment or
   remaining work. The diagnosis is read-only: no commit, push, pull request
   edit or task change. Tell any agent you run, and check afterwards that it
   complied.
2. **Route by cause.**
   - **Transient** (host restart, provider outage, a killed worker, a forge
     refusal): resume the run with `orbit job resume <run-id>` where
     resumable, or requeue the task. A completion held on unreadable or
     throttled check evidence resumes this way, re-observing the existing
     pull request and checking its head before proceeding.
   - **Defects** (findings that hold, missing work): record them as remaining
     work, return the task to `backlog` and re-ship it. The next run resumes
     and repairs the kept candidate rather than re-implementing.
   - **Design decision** (approach, scope or acceptance criteria in doubt):
     escalate to the human who owns it, with the diagnosis attached, and do
     not dispatch until decided.
3. **Last resort.** Use operator subagents or a manual rebase only when the
   routes above cannot recover the candidate, for example because the kept
   ref cannot be fetched or the repair no longer applies. Record on the task
   what was done, by whom, and the resulting commits.

An owner's own run stopped mid-review keeps the same marked commit and ref,
named in a task comment, but its next run does not apply that repair
automatically. To keep it, follow the steps above and fold the repair into
the remaining work. Discard a candidate only deliberately, with
`orbit task update <task-id> --discard-candidate --status backlog`.

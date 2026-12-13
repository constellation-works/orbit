---
title: Recover a failed delivery
description: "Find why a delivery run failed, retry or requeue blocked tasks, handle review and merge decisions, and repair cancelled pull requests."
reader: "an operator whose delivery run failed or stopped"
question: "a delivery failed; what now?"
---

Find why the delivery failed before you retry, fix any code, review, or
dependency problem, and then resume the run or return the task to the backlog.

Ask your agent first. The `orbit-orchestrate` skill reads the run evidence,
matches it to a known failure, and files a repair task when the code needs
fixing. For general failure tracing across doctor, run output, host logs, and
audit events, see [Investigate failures from the terminal](/how-to/diagnostics/).

## 1. Find the failure

In **Jobs › History**, filter to **Failed** and open the run; it opens on
the failed step and its error. From the CLI:

```bash
orbit run history --failures      # one row per task and root cause
orbit run show "$AUTO_RUN_ID"     # the window's failed children
orbit run logs "$CHILD_RUN_ID"
```

## 2. Check the recovery steps

A failure the agent declares itself goes through step recovery before the task
becomes `blocked`. Read those steps before you decide what the task needs.

## 3. Retry deliberately

`orbit task show "$TASK_ID"` prints the exact command on its `Next:` line.
Once the cause is fixed, retry one of two ways:

- Click **Resume** on the failed run in **Jobs**
  (`orbit job resume <run-id>`) to continue from its first unsuccessful step.
- Move the task back to `backlog` in **Tasks**
  (`orbit task update "$TASK_ID" --status backlog`) so a later window runs it
  again and resumes any saved candidate.

A task that you cancelled with `--block` also needs the move back to
`backlog`.

## If the block was infrastructure

A task blocked by a missing provider launcher or a transient infrastructure
failure can return to the backlog once the cause clears:

```bash
orbit task recheck-blocked             # report which blocks have cleared
orbit task recheck-blocked --confirm   # return those tasks to backlog
```

A task blocked by its own failure stays blocked. Each published candidate is
requeued this way at most twice; after that, use `orbit task requeue`. A host
or environment failure that keeps recurring needs the host fixed, not another
attempt.

## If a provider refused the task

A run whose provider refused the request is held, not failed: the provider's
content policy refused the task, so the work was not judged. There is no
failure to fix and nothing to resume — the task is already back in `backlog`
under a `provider_failure_hold` note. The held run does not appear as a failed
run; Incidents reads its deferral row as `deferred`.

Identify it by the held run's diagnostic (`provider_refusal`, with a
`[provider_refusal] provider=<name>` marker naming the refusing provider) and
the task's hold note, which names the excluded crews and the `not_before` time
until which they may not run the task again.

On a local run, the hold excludes every crew of the refusing provider on every
machine for a day, since the same content would be refused again on any of
them. Admission draws the task's next crew from what is left — another
provider's crew may take it at once — and defers the task until `not_before`
when every crew it could run as is excluded.

On a claimed run, the leaf does not end held: it releases its claim, and the
owner records the same hold with that release, built from the owner's own crews
and the task's history rather than from the leaf's payload. Read the owner's
task hold, not the leaf: the leaf's release reason names the refusing provider,
while the owner's hold names the excluded crews and `not_before`, and the task
is re-admitted away from that provider's crews the same way as a local hold.

Respond by letting another provider's crew take the task, or — when the
refusal is about the task's content — editing the content and letting admission
retry. Sending the same content to the same provider before the hold lapses is
refused again.

## If the blocked task offers Approve and land

A blocked task whose failed run handed off a pull request can offer **Approve
and land** on its block decision (`orbit decision answer <request-id> land`).
Only an operator can choose it.

Orbit merges and completes the task only when the pull request is open, not a
draft, still at the handed-off head, free of conflicts, and free of failed or
pending required checks. Otherwise it refuses and leaves the request open.

## If the blocked task has an open review finding

When a reviewed candidate can still return to the backlog, its block decision
offers an answer that accepts the open findings and resumes that same
candidate. Choosing it does not change the task's description or acceptance
criteria.

The successor delivery validates the candidate and follows its selected review
policy; a fresh independent review runs only when that policy calls for one.
The normal landing gates still apply.

:::caution
An option that would change the description or acceptance criteria says that
the reviewed candidate is discarded. Choosing it discards the candidate and
closes its pull request, including when required checks have not passed.
:::

A delivery that is still running is refused until that run stops; the refusal
is not caused by the option's rewrite. On the dashboard that refusal stays on
the decision card until you dismiss it or it expires.

## If a run is stuck pending

A run stuck `pending` with no live worker still holds its task reservations.
Cancel it in **Jobs** or with `orbit run cancel "$RUN_ID" --confirm`. The
[orphaned and stuck runs runbook](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-25-orphaned-and-stuck-runs.md)
explains how to tell a stuck run from a slow one.

## Resume a held delivery after automatic repair stops

When automatic repair stops and leaves a task in `blocked` or in `review`
with a stopped published run, an operator on the owning host can resume that
same delivery without a resident cycle. Use this route for a held or failed
run you want to continue — for example a held review after an auto-fix hold —
rather than the cancelled-PR inspect/submit route below. The task must be
`blocked` or in `review` when you first call; the source must be that task's
exact stopped owner-local single-task `task_pr_pipeline` run.

Call `orbit.task.recover` with `action: "resume_delivery"` and its three
required fields, `id`, `run_id`, and `diagnosis`:

```bash
orbit tool run orbit.task.recover --input \
  '{"action":"resume_delivery","id":"<task-id>","run_id":"<stopped-run-id>","diagnosis":"Observed failure, published head, and remaining source work."}'
```

The `diagnosis` (1–32768 bytes) must name the observed failures and the
remaining source work. It is the audited reason recorded on the repair
reservation. On a successful publication it also supplies the rework consent:
your diagnosis becomes the evidence and the policy digest inspected now is
recorded alongside it.

What happens next:

- Orbit starts a source-repair leaf that continues the preserved candidate on
  the current base and may edit it. The leaf submits through the normal
  pull-request pipeline with `completion: review` and auto-fix off, reruns
  fresh validation and review where their gates apply, and stops at `review`
  with handoff still at `review`. Landing still needs a separate merge.
- The request is bound to the source run as `operator-resume:<run-id>`.
  Repeating the call replays the recorded run, so a lost reply is safe to
  retry; it answers with that run even after the task has left
  `blocked`/`review` or a newer run is bound. A changed payload under the same
  key is refused.
- Each pull request has a shared repair budget of three attempts, counting
  existing automatic repairs and source-repair reservations on that pull
  request. A fourth reservation is refused.
  Ordinarily, a fresh reservation on the same published head is refused; replay
  the same request key only to recover a run after a lost reply. There is one
  exception: if a repair failed before implementation began with an
  authenticated `blocked_adoption_conflict` handoff and final recovery left the
  task `blocked`, make a fresh `resume_delivery` request targeting that failed
  repair run's ID. Orbit verifies the conflict handoff and unchanged pull
  request head. The new source run ID gives the request a fresh key, and its
  reservation counts against the same three-attempt budget.

Admission limits:

- Owner-local only: the source must be conclusively stopped on this machine,
  unclaimed, for this single task; foreign, rebound, claimed, pulled, or
  still-active deliveries are refused, as are tasks with an unsettled
  execution claim. Only some refusals append a `requeue` direction. Orbit adds
  it only when the task is still `blocked` and bound to that exact stopped run,
  no other delivery is active and no claim is unsettled, and either the run
  published no candidate or Orbit verifies that its failure handoff published
  an adoptable `[BLOCKED]` pull request. A review-state refusal gets no such
  hint; neither does a pipeline-published pull request or an unverified or
  unadoptable failure handoff.
- Unlike a resident recovery, the pull request need not conflict with its
  base, there is no 24-hour per-task limit, and no review-policy restriction.
- Only an operator holding the override can call this outside a cycle;
  managed runs are refused. Claimed (worker) executions cannot apply operator
  source repair.

## Repair a cancelled owner-local published PR

`orbit job resume` refuses cancelled runs. When you cancelled an owner-local
PR run after it published, and its task is still in `review`, an operator on
the owning host can authorize the remaining work on the same branch and pull
request. The pull request must be open and unmerged, with automatic merge
disabled.

First update the task so its description, acceptance criteria, and
`context_files` describe the work you authorize. Then inspect:

```bash
orbit tool run orbit.run --input \
  '{"action":"resume","id":"<cancelled-run-id>","source_repair":{"action":"inspect","task_id":"<task-id>"}}'
```

Copy the whole returned `binding` object into a request file, unchanged, and
submit it:

```json
{
  "action": "resume",
  "id": "<cancelled-run-id>",
  "source_repair": {
    "action": "submit",
    "task_id": "<task-id>",
    "request_key": "published-source-repair-1",
    "binding": { "<replace with the entire inspected binding>": "" },
    "diagnosis": "Name the failing CI job or source defect, its published head, and the source edits you authorize."
  }
}
```

```bash
orbit tool run orbit.run --input-file source-repair-request.json
```

Repeating the identical request returns the same run, so a lost reply is safe
to retry. A changed payload under the same `request_key` is refused, and each
pull request has a bounded repair budget. If the workspace has an exclusive
claim, add its `claim_token` as a top-level field in both requests.

The new run continues the saved candidate, reruns your required validation,
and stops at `review` with auto-fix off. The
[source-repair recovery runbook](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-29-source-repair-recovery.md)
covers refusals and edge cases.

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
  again and resumes a saved candidate when the hold is still eligible (see
  [Whether a held candidate resumes](#whether-a-held-candidate-resumes)).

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

## Where a held candidate is

A held run keeps its candidate as a commit on the run's branch, then pushes it to
`refs/orbit/candidates/<task>/<run>` on `origin`. A successful push is what lets
a run on another host continue the candidate, since that run fetches the ref
from `origin`. When origin refuses the push, the candidate stays on the machine
that held it:

- A run on that machine resumes the candidate when the hold is still eligible
  (see [Whether a held candidate resumes](#whether-a-held-candidate-resumes)).
- A run on any other host implements the task afresh. The task history records
  the choice as `fresh:` with `reason=not_durable`.

This holds for provider, red-base and owner sign-off holds alike. Read the
task's `candidate_held` history entry to tell which kind you have:

- **Pushed.** `durable_ref` names the ref on `origin`, and the note ends with
  `durable at <ref>`.
- **Host-local.** `durable_ref` is absent, `carry_failure` holds the push
  diagnostic, and the note ends with `host-local: <diagnostic>`. `machine_id`
  names the holding machine when the host has a machine identity. When it is
  absent, the candidate is on the host that ran the run.

The history row that `orbit task show "$TASK_ID"` prints for the hold is a
shortened preview. Its summary keeps the first 75 characters and appends an
ellipsis when the summary is longer, so the summary in the row can be 76
characters. The timestamp, writer, provenance and event come before that
summary and are not counted in the limit. The marker, the run and the branch
fill the preview before the location, so the row often ends before `durable at`
or `host-local:`. For the full push result, read the entry's `decision` in the
JSON output. It carries `durable_ref`, `carry_failure` and `machine_id` when
they are recorded:

```bash
orbit task show "$TASK_ID" --json
```

The baseline-red hold comment does not say where the candidate is, so check the
entry for that hold. To confirm that origin holds a pushed candidate, run:

```bash
git ls-remote --exit-code origin "refs/orbit/candidates/$TASK_ID/$RUN_ID"
```

Exit status 0 means origin has the ref, so a host whose object store lacks the
candidate commit can fetch it from there. Exit status 2 means origin does not
have the ref. That is all the check verifies: it does not show whether the
commit is still on any machine, or whether the hold can still be resumed. A
host without the commit cannot fetch it from `origin` without that ref, so a
run there implements the task afresh. A host-local hold has no ref on `origin`,
so this check reads 2 for it too. Any other exit status means origin gave no
answer, so the check says nothing about the ref.

### Whether a held candidate resumes

A run on the machine that holds the commit resumes the candidate only when both
of these are true:

- **The commit is available.** That machine's object store has it, or Orbit can
  fetch it from `origin` by the candidate's durable ref or its branch. Exit
  status 2 does not by itself mean the commit is gone.
- **The hold is still eligible.** Orbit refuses the candidate, and the run
  implements the task afresh, when an operator discarded it since the hold, when
  the task's description or acceptance criteria changed since the run recorded
  them, or when the hold does not record the spec it was made against. Orbit
  makes this check before it looks for the commit, so a refused candidate is not
  reused even when its commit is present. A later run on any host also
  supersedes the hold.

A run on another host resumes the candidate only when the push to `origin`
reached it, as described above.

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

The held run's candidate follows the push rule in
[Where a held candidate is](#where-a-held-candidate-is): a crew on another host
continues it only when the push reached `origin`.

## If a provider failed the run

A run that fails because its provider was at capacity, the login failed, or the
account hit a usage limit did not judge the work, so it is held the same way as
a refusal: the task returns to `backlog` under a `provider_failure_hold` note,
the failing crews are kept out of the draw for a while, and another crew may
take the task. Most of these clear by themselves.

Identify the kind from the held run's diagnostic code or the `[…]` marker in its
step error:

| Marker | What happened | Crews kept out | First backoff |
| --- | --- | --- | --- |
| `[provider_capacity]` | The selected model was at capacity. | The run's crew and its `<crew>@<effort>` references. When the failing step used another provider or account, that account's crews instead. | 15 minutes |
| `[provider_unavailable]` | The provider is unusable on this host, such as after a failed login. | The same crews as capacity, on this host only. | 30 minutes |
| `[provider_limit]` | The account hit a usage limit. | For a named model, Orbit keeps out crews on the failing account and provider whose configured model contains that name as a case-insensitive substring. If none match (or no model is named), it keeps out every crew on that account and provider. | Until the reported reset |
| `[provider_refusal]` | The provider's content policy refused the task. | Every crew of the provider, as above. | 24 hours |

A crew that sets `env` is an account of its own; every other crew of a provider
shares its default login. The marker names it as `account=<crew>` when it is the
failing one.

How long the hold lasts:

- **Capacity.** The first backoff is 15 minutes. It doubles for each earlier
  provider-failure hold on the task in the last 24 hours, with the exponent
  capped at six: six earlier holds give `15 minutes × 2^6 = 960 minutes`
  (16 hours), and seven give the same 16 hours. Capacity's effective maximum
  is therefore 16 hours.
- **Unavailable.** The first backoff is 30 minutes. The same doubling reaches
  the 24-hour cap.
- **Refusal.** The backoff is 24 hours.
- **An overlapping hold.** A new hold carries forward the exclusions of a
  still-standing earlier hold and keeps the later `not_before`. A capacity
  failure can therefore leave the task held longer than its 16-hour backoff
  when an earlier hold, such as a usage-limit hold with a later reset, is
  still in effect.
- **Usage limit with a reset time.** Until that reset, never less than 5 minutes
  or more than 7 days after the failure. A newer usage reading below 100% for
  the same account on this host can release the crews sooner.
- **Usage limit with no reset time.** Starts at 30 minutes and doubles for each
  earlier usage-limit hold on that account in the last 24 hours, up to 6 hours.

Read the hold on the task (`orbit task show "$TASK_ID"`): the `provider_failure_hold`
note names the class, provider, excluded crews, `not_before`, and the run. The
held run reads `held`, not failed. Orbit commits the candidate on the run's
branch, opens no `[BLOCKED]` pull request, and pushes the candidate to
`refs/orbit/candidates/<task>/<run>` on `origin`. A successful push lets a claim
on another host continue the candidate; a refused push keeps it on this host.
[Where a held candidate is](#where-a-held-candidate-is) explains how to tell
which. The next run resumes it: on any host after a successful push, and only on
this host otherwise, and only while the hold is still eligible. Do not unblock
the task or resume the held run.

Until `not_before`, admission draws the task's crew from the crews the hold
does not exclude. When none is left, `orbit run readiness --json` reports
`reason: "provider_backoff"` with the release time.

To run the task sooner:

- Start it with an explicit `crew` on the run input, which ignores the hold, or
  set the task's `crew` to one the hold does not exclude, such as a crew on
  another provider.
- Move the task to another status; any later status change ends the hold.
- For a usage limit on a crew you named for the task, the
  `workflow.provider_limit_explicit_crews` setting decides whether the task
  waits or draws again from its complexity pool; see the
  [configuration reference](/reference/config/).

### When a login fails on this host

A `[provider_unavailable]` hold belongs to the host. It excludes its crews only
on that machine, so a follower with a working login may still pull the task.
The host also records an outage for every crew that shares the failed account.
Until the hold's backoff ends, its local drain draws no task onto those crews,
and moving the held task through another status does not lift that outage.
Sign the provider in again on the host; tasks draw those crews once the outage
lapses, 30 minutes after the first failure or longer when the task was held
before. Other hosts are not affected.

### On a pull drain

A follower that pulls tasks from the owner reports the same failures when its
claimed leaf ends:

| Failure | What the follower does |
| --- | --- |
| Authentication | Releases the claim and excludes every crew of that provider account for the drain window. A declared `auth_probe` can re-admit them in the same window. |
| Capacity | Excludes only the leaf's crew and its `@<effort>` references, for 10 minutes, doubling up to an hour. |
| Usage limit | Releases the claim as a `provider` failure. The release does not count against the task's release budget, and the follower's own limit record keeps the provider's crews out until the reading lapses. |
| Refusal | Releases the claim as a `provider` failure. The owner records the hold. |

For the full rules, including the task-pilot routine and the usage-limit
messages Orbit recognizes, see
[provider failure holds and recovery](https://github.com/constellation-works/orbit/blob/main/docs/config/07-crew-recovery.md#provider-failure-holds)
and the
[operator runbook](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-30-environment-and-provider-holds.md#a-task-held-after-a-provider-failure).

## If validation or landing held the run

Validation and delivery failures that say nothing about the candidate hold the
run instead of spending rework budget. Open the run with `orbit run show` or
read the task note, find the code or marker below, and follow its next step.
`orbit run readiness` also shows the latest held delivery with its run,
refusal, and suggested next step.

### Validation holds

- **A missing tool (`validation_environment`).** A command failed because a
  tool is not on `PATH` (exit status 127, `command not found`, a missing cargo
  subcommand). The step error carries `[validation_environment]` and names the
  tool and the searched `PATH`. The task is blocked under
  `validation_environment_blocked` with the candidate kept in its worktree, and
  no review, rework, or recovery budget is spent. Fix the environment, check
  `orbit doctor`, then `orbit job resume <run>`. A validation run that the
  process supervisor stopped (output capture, a signal, a child killed without
  an exit code) is the same kind: the candidate was not judged.
- **A network flake.** Network-inconclusive output (HTTP status `000`, a curl
  connect, resolve, timeout, or TLS error, a DNS failure) reruns the command up
  to twice, after 2 and 6 seconds. If the candidate still shows it and the base
  passes, the failure is transient because the candidate was not judged. Nothing
  is for you to do; retry once the network is healthy.
- **A red base (`baseline_red`).** A command that still fails is rerun on the
  base. When it fails there the same way, the run ends `held` with
  `[baseline_red]` and the task returns to `backlog` under `baseline_red_hold`,
  not `blocked`; the candidate is kept and pushed to
  `refs/orbit/candidates/<task>/<run>`. A refused push leaves it on the machine
  that ran the run; [Where a held candidate is](#where-a-held-candidate-is)
  explains how to tell. When every failure is a test that also
  fails on the base, the candidate proceeds as known red instead. Do not resume
  the run. `orbit run readiness --json` reports `reason: "baseline_red_hold"`
  with the failing tests, and the owner files a `baseline-red-repair` task
  (`orbit task list --tag baseline-red-repair`). Land that repair; the hold lifts
  after a refresh run passes the command on the new base tip.

### Holds that need a person

- **An agent-declared blocker (`task_blocked_by_agent`).** The implementer
  could not proceed and returned a blocker with a kind and the reason. The run
  ends `held` and the task is `blocked`, with the worktree left as the
  implementer left it. `orbit job resume` refuses the run. Resolve the cause,
  save any uncommitted work from the worktree, and once the run has stopped
  return the task with `orbit task requeue`; the next run starts fresh. A blocker
  that names an Orbit upgrade refusal is the host's state, not the task's, and
  returns the task to `backlog` instead.
- **Owner sign-off (`owner_signoff_required`).** The implementer needs approval
  it cannot record, such as a stable-tier breaking change with none on the task.
  The run ends `held` and the task is blocked under `workflow run held:`. The
  candidate is committed and pushed to its candidate ref when origin accepts the
  push, and no pull request is opened. `orbit job resume` refuses the run. Record
  the approval on the task, move it back to `backlog`, and start a new delivery
  run. That run resumes the held candidate on any host after a successful push,
  if the hold is still eligible. After a refused push, only a run on the holding
  machine resumes it, and only if the hold is still eligible; a run elsewhere
  implements the task afresh. See
  [Where a held candidate is](#where-a-held-candidate-is).

### Delivery refusals

A fail-closed delivery decision ends the run `held` with a typed code, and the
task keeps the status the refusing action left, usually `review`. Retry, step
recovery, and final recovery do not run, and the held run is counted as held,
not failed.

| Code | What it means |
| --- | --- |
| `delivery_head_changed` | The pull request's head differs from the one this run published. |
| `delivery_evidence_stale` | The pinned delivery identity is missing or unconfirmed, or the merge evidence contradicts itself. |
| `delivery_pr_draft` | The pull request is still a draft. |
| `delivery_pr_closed` | The pull request closed without merging. |
| `delivery_task_not_promotable` | The task's current status refuses promotion. |
| `delivery_landing_conflict` | Landing needs a conflict repair with fresh validation and a new handoff. |
| `delivery_completion_conflict` | The branch conflicts and no repair is admitted. Repair the conflict or rebase, then start a new delivery attempt. |
| `delivery_requirements_unsatisfied` | Required reviews or checks are unsatisfied, with none failed. |
| `delivery_base_checks_pending` | Failed checks are inherited from the base; wait for the base's own result. |
| `delivery_candidate_rerun_pending` | The owner landing reached its deadline while it observed a CI rerun it had reserved on the candidate. The candidate stays in `review`, and the owner sweep retries it automatically; see [Stopped owner landings](#stopped-owner-landings). |
| `delivery_repair_dispatched` | A repair is already admitted for this head. Let it finish; a new head would be refused as `delivery_head_changed`. |
| `delivery_check_runs_absent` | The head reported no workflow run for five minutes, after one automatic re-request of checks. Confirm the forge runs workflows, then start the checks by hand or push a new head. |
| `delivery_completion_budget_expired` | The completion deadline passed with the pull request unmerged. Check the forge: forge auto-merge that was already enabled, or another actor, may have merged it since; completion newly requests no auto-merge. |
| `delivery_merge_in_progress` | GitHub already has a merge in flight. Check the pull request and do not send another merge. |
| `delivery_task_held` | A task of the delivery is held, or could not be read directly before the merge. Restore access if the read failed. Release a standing hold when its conditions are met. An authorized single-task pull request or [owner landing](#stopped-owner-landings) can then proceed after fresh checks. A person finishes any other delivery: review and merge the pull request (then run `git fetch`) or the local run's branch, move a local delivery's task to `review`, and run `orbit task update <task-id> --approve` for each task. |
| `delivery_merge_quota_unsent` | The local GitHub quota guard refused the merge before it was sent. |
| `delivery_check_evidence_inconclusive` | Check or pull request status could not be read conclusively. |
| `delivery_forge_observation_unavailable` | Forge reads could not be completed, or a GitHub quota refusal with a known reset stopped `pr_open` (lookups, repo views, `pr create`, draft-body edits, or marking a draft ready). |
| `delivery_runner_or_network` | A failed job's log shows the runner or the network failed, not the candidate. No repair runs. The next auto-fix pass rereads the job. |
| `base_chase_exhausted` | The base branch advanced again after the per-run limit of base follows. |
| `delivery_landing_repair_requeue` | A required check failed because of the candidate. The task returns to `backlog` with the candidate kept, or is blocked once the landing repair budget is spent. |
| `delivery_origin_unavailable`, `delivery_dependency_not_delivered`, `delivery_stale_branch` | Worktree setup could not start: origin was unreachable, a `done` dependency is not in the base yet, or a retained branch does not match the base. Backlog tasks stay there and a later admission retries. |
| `delivery_source_repair_decision`, `review_budget_exhausted` | A published candidate needs an operator decision: inspect source repair or discard the candidate, or reset the spent review budget. |

Resolve the named refusal before you start a new delivery attempt. For an
eligible ordinary delivery, use `orbit job resume <run>` for
`delivery_forge_observation_unavailable`, `delivery_check_evidence_inconclusive`,
`delivery_merge_quota_unsent`, `base_chase_exhausted`, or a local
`review_budget_exhausted` after a review reset. For an unsent merge or a
completion hold whose local `core` quota record could not be saved, resume the
ordinary local run after the reset named in the hold.

An explicit source-repair request authorizes one attempt. Generic resume
refuses that run for every hold listed above, including an unsent merge, and
replaying its `request_key` returns the stopped run. Inspect the held run. If
it published a new head, you can submit a new explicit request after any quota
reset. You can also review and merge the pull request and run
`orbit task settle-merged <task-id>`, or discard the candidate with
`orbit task update <task-id> --status backlog --discard-candidate`.

An `--auto-fix` drain pass or the dashboard's **Fix PR** hands several `review`-state completion holds back to completion on its own once a fresh read clears them. It does not handle an `in-progress` `pr_open` quota hold. A stopped owner landing follows its own rules; see [Stopped owner landings](#stopped-owner-landings).

#### PR-open quota holds

When a GitHub quota refusal with a known reset stops `pr_open` — whether a local quota guard refusal or a GitHub rate-limit response on PR lookups, repo views, `pr create`, draft-body edits, or marking a draft ready — an owner-local run ends `held` as `delivery_forge_observation_unavailable` and the task stays `in-progress`.

For an ordinary local run, `orbit clock tick` resumes the held run once automatically after the recorded reset passes, skipping the already-pushed commit and reusing an open pull request before creating one. You can also run `orbit job resume <run>` manually after the reset; if the typed hold record could not be stored, only manual resume applies.

An explicit source-repair run held before `pr_open` succeeded cannot be resumed with `orbit job resume` or inspected for a new source-repair attempt. Once it stops, either review and merge the pushed pull request and run `orbit task settle-merged <task-id>` (which accepts the `in-progress` task), or discard the candidate with `orbit task requeue <task-id> --discard-candidate --reason '<why>'`.

For the full detail and the codes not listed here, see
[validation holds and failure handling](https://github.com/constellation-works/orbit/blob/main/docs/config/30-validation-holds.md).

### Stopped owner landings

The owner sweep retries a stopped owner landing without an operator only when
the stop records a typed `waiting_gate`, that gate has cleared, and no expired
bounding base-update reservation parks the pull request. Any other stop waits
for an operator, even when the forge is green now. A stop recorded before the
gate field existed has none, so it waits too.

The stop's `waiting_gate` takes one of six values. Each one records the stop
code shown, and the sweep waits until that gate's own check clears:

| `waiting_gate` | Stop code | Waits for |
| --- | --- | --- |
| `base_checks_pending` | `delivery_base_checks_pending` | The base's own checks to turn green. |
| `candidate_rerun_pending` | `delivery_candidate_rerun_pending` | A CI rerun reserved on the candidate to yield passing checks. See the paragraph below the list. |
| `required_checks_pending` | `delivery_requirements_unsatisfied` | Required and owner-owed checks on the candidate to finish and pass. |
| `job_logs_unavailable` | `delivery_forge_observation_unavailable` | Failed-job logs to become readable, so the failure can be classified. |
| `forge_observation_unavailable` | `delivery_forge_observation_unavailable` | The forge to answer read-only observation queries again. |
| `task_held` | `delivery_task_held` | A readable task with no recorded hold. |

The sweep retries a stop only when all of these hold:

- **The stop names a waiting gate.** Its evidence carries a `waiting_gate` from
  the table above.
- **The stop is not repairable or a requeue.** The owner's automatic repair
  handles a repairable stop instead.
- **The handoff is still authorized.** A revoked or merged handoff is never
  retried, and no landing job for it may still be running.
- **The retry is due.** For forge gates, subtract prior `task_held` stops
  from the attempt number. The sweep waits at least 60, 120 and 240 seconds
  after counted attempts 1, 2 and 3. Explicit retries count toward the same
  three retries. A task hold spends no retry and skips both backoff and the
  ceiling, even at counted attempt 4 or later.
- **No expired bounding base-update reservation parks the pull request.** A
  persisted base-update reservation that bounds later attempts (such as
  `absent_emission`; inherited and `auto_fix_landed` / `base_inherited_refresh`
  reservations keep their own retry rules) keeps its original absolute
  deadline. Once that deadline passes, or when the reservation history cannot
  be read, the sweep skips waiting-gate retries regardless of which
  `waiting_gate` the stop recorded. With readable history, the sweep can still
  open a readback attempt to verify and settle a pull request that the
  forge reports merged past the expired reservation’s head.
  An unmerged pull request or a merge of the unchanged reserved head stays
  parked in `review` with its attempt and automatic retry budget intact;
  inspect the pull request and reservation before explicit recovery with
  `orbit task recover-claim`.
- **A fresh read clears the gate.** For `task_held`, restore task access
  if the read failed. If the hold still stands, an operator on the owner
  runs `orbit task update <task-id> --release-hold` alone once its conditions
  are met. The next eligible sweep opens a new attempt. For forge gates the
  sweep observes the recorded condition on the forge. Every new attempt
  rechecks the candidate and all merge requirements.

A `candidate_rerun_pending` stop waits on the pull request, not the base. The
landing reached its deadline while it observed a CI rerun it had reserved for
the candidate, so the stop is not a candidate failure and the candidate stays in
`review`. The sweep wakes the landing once the verified pull request head is
mergeable and its required and owner-owed checks have passed. Base CI does not
have to be green: a candidate can wake while the base stays red. The new attempt
then rechecks the candidate and every gate before it merges.

Completion auto-fix does not handle this stop. An `--auto-fix` drain pass and
**Fix PR** hand a held run back to completion in three cases:

- A refusal that a fresh forge read can clear, listed below.
- An auto-fix stop (`auto_fix_stopped`) whose published head now reports every
  required check green. This applies to any refusal code except
  `base_chase_exhausted` and `delivery_candidate_rerun_pending`.
- `delivery_repair_dispatched` after a check repair whose recovery ran without
  repairing or publishing anything.

The refusals that a fresh forge read can clear are
`delivery_check_evidence_inconclusive`, `delivery_runner_or_network`,
`delivery_completion_budget_expired`, `delivery_evidence_stale`,
`delivery_requirements_unsatisfied`, `delivery_base_checks_pending`,
`delivery_forge_observation_unavailable` and `delivery_check_runs_absent`. The
last of these is handed back only once the head reports a pending or passed
required check, or the forge confirms that no check is required.

`delivery_candidate_rerun_pending` is not handed back. The owner sweep retries
that stop, not the auto-fix pass.

For any other stop, such as a conflict, a candidate failure or a review refusal,
the sweep does not retry. Resolve the cause the stop names, then retry with
**Try landing again** or `orbit task retry-handoff`. The retry names the attempt,
candidate and base commits accepted for that handoff. The request must match
that exact stopped attempt and those immutable commit pins. Before reserving the
retry, Orbit reads the pull request's current forge head again. That head may
have advanced through provider-only base merges: when Orbit independently
verifies that each merge is clean and contains no source changes, it can resume
the same accepted handoff with the original pins. The landing attempt still
runs every check again. If the current head includes unreviewed source changes,
repair and validate them, then create a fresh handoff. Use the same retry route
for a forge gate once its retries are spent, or to run it sooner. An expired
bounding reservation keeps its original deadline, so use the inspection and
`orbit task recover-claim` recovery path above instead of expecting a retry to
clear it.

### Review budgets, baseline dispositions, and revoked handoffs

Three operator-only decisions sit behind a stopped delivery. Run them on the
task's owner workspace with trusted operator authority; a managed run is
refused. Each records an audited reason, so name the evidence you relied on,
not just the outcome you want.

**Reset a spent review budget.** Use this when a delivery stops with
`review_budget_exhausted` (see [Delivery refusals](#delivery-refusals)) and
the candidate still deserves a fresh review attempt, but its review lineage
has spent the budget captured for it. Copy the exact lineage key from the
refusal or the review manifest; the task must belong to that lineage.

```bash
TASK_ID='task-id-from-review-refusal'
LINEAGE_KEY='exact-lineage-key-from-refusal-or-manifest'
REASON='Why this lineage gets a renewed budget'
orbit task review-reset "$TASK_ID" --lineage "$LINEAGE_KEY" --reason "$REASON"
```

The reset closes any open review attempt without a verdict, records the
decision with the previous budget and consumption, preserves every earlier
attempt, and zeroes the consumption of that one lineage. By default the
renewed budget is the budget captured for the lineage. Add
`--adopt-configured-budget` only when you deliberately want the current
configured limits instead:

```bash
TASK_ID='task-id-from-review-refusal'
LINEAGE_KEY='exact-lineage-key-from-refusal-or-manifest'
REASON='Adopt the configured review limits'
orbit task review-reset "$TASK_ID" --lineage "$LINEAGE_KEY" \
  --reason "$REASON" --adopt-configured-budget
```

Resetting approves nothing and touches no other lineage. After a local
`review_budget_exhausted` hold, the held run resumes with
`orbit job resume <run>` once the reset is recorded. A lost reply has no replay
key. If the task has a settled review projection for this lineage, the task
show reads the current ledger's remaining budget:

```bash
TASK_ID='task-id-from-review-refusal'
orbit task show "$TASK_ID" --json | jq '.review | {lineage_key, remaining, attempts}'
```

Confirm the `lineage_key` matches and the remaining budget is restored. The
projection is absent until review evidence exists, so it cannot confirm every
reset. If it is absent or the outcome is still unclear, the CLI cannot confirm
the decision. Keep the run held and have the owner verify the ledger before
deciding whether to retry: a second successful call appends another audited
decision and resets the lineage again.

**Accept a baseline failure during reconciliation.** Use this only inside a
review reconciliation that is already waiting for a baseline disposition —
for a recovered follower delivery whose pull request merged, first run
`inspect` and `submit`, then read the outcome (see
[Attention](/how-to/attention/), which names the same steps for an
unverified merged head). Request JSON to see both lists, even when filtering
to a single reconciliation.

```bash
TASK_ID='task-id-from-the-reconciliation'
RECONCILIATION_ID='reconciliation-id-from-status'
orbit task reconcile-review status \
  "$TASK_ID" --json \
  --reconciliation "$RECONCILIATION_ID"
```

`reconciliations[].record.outcome.commands` keeps the original list of
commands awaiting disposition. Subtract the commands listed at
`reconciliations[].record.dispositions[].command` to see what remains.
The record omits `dispositions` when it is empty.

Choose one of the remaining commands and record its remediation.

```bash
TASK_ID='task-id-from-the-reconciliation'
RECONCILIATION_ID='reconciliation-id-from-status'
COMMAND='exact remaining command from the status JSON'
REMEDIATION_COMMIT='full-remediation-commit'
REASON='Why this pre-existing failure is accepted'
orbit task reconcile-review accept-baseline "$TASK_ID" \
  --reconciliation "$RECONCILIATION_ID" --command "$COMMAND" \
  --remediation "$REMEDIATION_COMMIT" --reason "$REASON"
```

The command must be one the reconciliation is waiting on, with its failure
recorded as reproduced on the base. The remediation must be a commit Orbit
can read in the owner checkout, on the landing branch, that contains the
commit the provider reports the pull request landed as — for a squash
landing that is the landed commit, not the pull request head — and is not
already part of the merged head. Orbit reruns the same command at that
remediation. If it passes, the disposition is recorded with your reason;
if it fails, no disposition is recorded, and the failed check and its log
stay on the reconciliation for you to inspect before landing a fix and
naming its commit. When every waiting command is disposed, the
reconciliation is accepted with disposition and the task can complete from
review; validation of the merged head itself stays recorded as incomplete.
Repeating the same command with the same remediation returns the recorded
disposition, while a different remediation for an already disposed command
is refused. If the reconciliation predates binding the landed commit, or
the delivery changed since it was observed, submit a new reconciliation
with a new request key and dispose its failures instead.

**Revoke an accepted handoff.** Use this when an accepted follower handoff
must no longer be allowed to land — its pending landing authority is
cancelled before any landing job acts on it. Name the accepted handoff and
the exact candidate and base commits it was accepted with, plus a durable
request key:

```bash
HANDOFF_ID='accepted-handoff-id'
CANDIDATE_COMMIT='full-candidate-commit'
BASE_COMMIT='full-base-commit'
REASON='Why landing authority is withdrawn'
REQUEST_KEY='operator-chosen-durable-key'
orbit task revoke-handoff "$HANDOFF_ID" --candidate "$CANDIDATE_COMMIT" \
  --base "$BASE_COMMIT" --reason "$REASON" --request "$REQUEST_KEY"
```

The expected commits must match the accepted handoff; a mismatch is refused
rather than revoking a different handoff. An unresolved merge intent must be
reconciled first, and a handoff whose landing already completed is refused,
not revoked after the fact. A successful revocation invalidates that
handoff's completion authority and leaves the task in `review` — the owner
sweep never retries a revoked handoff. It does not by itself move the task
or settle the claim; use `orbit task recover-claim` for that (see
[Stop, cancel, and settle](/how-to/distributed-drain/#stop-cancel-and-settle)).
Reuse the same request key with the same inputs to replay the revocation
after a lost reply.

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

## Deliver with a pull request you opened

Link a pull request you opened by hand to its task, and Orbit settles the task
once that pull request merges. Use this when the run ended before it published
a pull request, or when you delivered the change yourself.

Orbit settles a task only from a pull request it can prove is that task's
delivery. Until you link yours, `orbit task settle-merged` refuses with
`Orbit recorded no delivery pull request for it`.

1. Get the full head commit of the pull request:

   ```bash
   HEAD_SHA="$(gh pr view 123 --json headRefOid --jq .headRefOid)"
   ```

2. Link the pull request from a terminal in the owning workspace's checkout:

   ```bash
   orbit task update "$TASK_ID" --status review \
     --delivery-pr 123 --delivery-head "$HEAD_SHA"
   ```

   Leave out `--status review` when the task is already `blocked` or
   `in-progress`. `--delivery-head` takes the full 40-character commit.

By default, only an operator can link a pull request. Run the command
yourself, or use an MCP session the operator started with operator authority
that identifies its agent. A link from that session is still an agent's link:
it names its agent, approves no `completion.hold` rule, and never replaces the
operator's own link of the same head. Only a link the operator writes themself,
in their own name, answers a matching rule. Managed runs, follower workers,
routines, plugin backends, automation, unattributed callers, and — by default —
agent sessions are refused.

When the operator turns on
[`machine.delivery.agent_link`](https://github.com/constellation-works/orbit/blob/main/docs/config/02-machine.md#let-agent-sessions-link-pull-requests)
on the task's owning host (`false` by default; only the operator's own
`orbit config set --global machine.delivery.agent_link true` changes it), an
identified agent session that holds `agent` authority (not `operator`), reports
its agent and model, is bound to no run, and is not a follower worker, routine
or plugin backend may also link with `orbit.task.update` (`delivery_pr` and
`delivery_head`). The setting opens that one operation and nothing else. A
session's link never replaces an operator's link, and it must be written while
the pull request is open for the merge to settle on it; see
[When the linked task settles](#when-the-linked-task-settles) and
[the settlement runbook](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-33-settle-merged-delivery-prs.md#a-session-the-host-lets-link).

The link checks these before it writes:

- After the update, the task is `blocked`, `in-progress` or `review`, and no
  live run or claim of its own carries it.
- The pull request is open or merged in this repository, at exactly the head
  you gave.
- The pull request targets the task's delivery branch. A link cannot move the
  delivery to another branch.
- Orbit has not already recorded a delivery of its own for the task. If it
  has, settle that delivery instead.

The same command cannot also change the task's description, acceptance
criteria or run, or attach artifacts. Make those changes in an earlier update,
then link in a second one. Linking the same head again records nothing only when the existing link is
unchanged and still stands. An agent session repeating a link for the same pull
request and head after the merge also records nothing when its earlier link was
written while open and still stands, so that earlier link is kept. If the link
has gone stale — for example, the description or acceptance criteria changed
since it was recorded — linking the same head again records a new link.
Linking another head or pull request likewise records a new link and names the
one it replaces.

### When the linked task settles

Merge the pull request yourself. Orbit never merges or refreshes a linked pull
request. Then either wait for the next owner clock tick
(`orbit clock tick`) or settle the task now:

```bash
orbit task settle-merged "$TASK_ID"
```

The task settles only when all of these hold:

- The linked pull request is merged in this repository, from the linked
  branch, at exactly the linked head, into the linked base. A merge of any
  other head does not settle it, even after a base refresh. Review the merged
  head, then link it again.
- The link still stands. It goes stale when the task's description or
  acceptance criteria change, a run is bound to the task afterwards, the task
  leaves `blocked`, `in-progress` or `review`, the delivery branch changes, or
  the workspace's repository changes. Link the delivered head again.
- The forge reports every required check on the merged head as passed. Where
  the base branch requires no checks and the forge flags none required, every
  check reported on the merged head must still pass; only a head reporting no
  check settles without one. Missing or unreadable check evidence keeps the
  task open.
- Any review Orbit requires covers the merged head. A comment that says the
  head was reviewed does not count.
- Completion holds keep the task open. So do open decision requests, except a
  blocked task's triage question (`block_triage`). This exception applies to
  both operator and agent-session links. Unmet acceptance criteria and
  post-deploy criteria still hold the task.

An agent session's link is narrower than an operator's — it does not approve
the head — and leaves the task open with a recorded `merge_settlement_refused`
when:

- the link was not written while the pull request was open (`not_approved`,
  including when the merge time is not after the link time — the operator must
  read and link the merged head);
- a [`completion.hold`](https://github.com/constellation-works/orbit/blob/main/docs/config/11-review.md#completionhold--keep-risky-completions-in-review)
  rule matches the linked diff (`approval_insufficient` — the operator must
  read and link the merged head);
- a hold is recorded on the task, a decision request other than a blocked task's
  triage question (`block_triage`) is open, or a required review does not cover
  the head. These refusals use `approval_insufficient` and apply to an
  operator's link too.

If Orbit cannot read what a session's link is held to (such as the pull
request's diff), it records nothing and retries on a later pass. See
[A session the host lets link](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-33-settle-merged-delivery-prs.md#a-session-the-host-lets-link)
for the full settlement conditions and mixed-version compatibility note.

### When Orbit may close a pull request you opened

Orbit may close a pull request you opened by hand, whether or not you linked
it, when all three tests pass:

1. Its head branch is the one the branch name template gives the task. By
   default that is `orbit/<task-id>-…`.
2. Its body names the task.
3. Its author is a login listed in `pr.delivery_authors`, or it is the delivery
   pull request of a follower handoff Orbit accepted. With no logins listed, the
   login `gh` uses on this machine counts, so a pull request you open under your
   own login can pass. Set the logins in the
   [pull request settings](/reference/config/#pull-requests-commits-and-branches).

A pull request that fails any test is never closed. Orbit never closes another
task's pull request or a merged one, and it never deletes a branch.

Orbit closes the matching pull requests when:

- the task reaches `done`, except the landing pull request, which stays open;
- the task is rejected or archived;
- the task goes from active work back to `backlog` or `someday`, unless a later
  run can still continue the pull request;
- a newer delivery attempt for the task opens its own pull request.

The first three cases are terminal and requeue closures: they happen only for
a task with a recorded pull request or an accepted follower pull request.
Linking a pull request you opened by hand records only a history entry, not a
recorded pull request, so when no run published a pull request for the task,
those transitions close nothing.

Starting a run, or blocking the task, closes nothing.

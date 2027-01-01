---
title: Routine YAML
description: "Fields, defaults and examples for routine definitions."
reader: "An operator writing a scheduling definition."
question: "What can I put in a routine file?"
---

A routine file defines a trigger, a job target and a run policy.

## Routine definitions

A routine fires a job from `orbit job list`. To run an activity or a script, wrap it in a one-step job.

```yaml
schemaVersion: 1
name: weekly-report
description: Run the weekly report job.
enabled: false
trigger:
  cron: "0 9 * * 1"
  missed_run: skip
target: job:weekly_report_pipeline
policy:
  timeout_minutes: 60
  overlap: forbid
  retries:
    max: 0
    backoff_minutes: 2
```

`job:weekly_report_pipeline` is a placeholder: replace it with a name from `orbit job list`, or add a
job you wrote to the workspace's job catalog first. A target missing from a successfully loaded
catalog fails to load unless it names a known retired job, which is reported as retired. Definitions
from inactive plugins are skipped and shown as inactive.

A cron routine runs on every machine that has this checkout registered as an owner and the clock on.

| Field | Default | Meaning |
|---|---|---|
| `schemaVersion`, `name`, `description`, `enabled` | — | As in an [auto-task definition](/reference/auto-task-yaml/). |
| `trigger` | Required | See [One trigger](#one-trigger). |
| `target` | Required | `job:<name>`. |
| `policy.timeout_minutes` | `60` | 1 through 10080 (7 days). After this, an in-flight fire is recorded as timed out and stops blocking `overlap: forbid`. |
| `policy.overlap` | `forbid` | `forbid` skips a fire while one is in flight. `allow` dispatches anyway. |
| `policy.retries.max` | `0` | Re-dispatches after the first fire fails. |
| `policy.retries.backoff_minutes` | `2` | Minutes before a re-dispatch. At most 10080. |

The top-level `hosts:` key was removed. Delete it from the definition; files that still contain it are rejected.

`orbit doctor` warns when an enabled cron routine's last success is older than three times its schedule interval. After three fires in a row fail with the same error class, this host stops firing that routine until a successful trial or an operator reset closes the breaker; see [Recover a tripped routine](/how-to/recurring-work/#recover-a-tripped-routine).

`orbit clock tick --dry-run --verbose` prints the decision for every routine and auto-task without dispatching any of them. It is not write-free: it still persists the validation status of registered checkouts and opens the host's scheduler store, creating or migrating it when needed.

### One trigger

`trigger` carries exactly one of these forms:

| Form | Rule |
|---|---|
| `cron` | Five-field cron in the host's local time. |
| `state` | See [State triggers](#state-triggers). `policy.overlap` must be `forbid`. |
| `deliveries_landed` | The [delivery trigger](/reference/scheduling-yaml/#delivery-triggers) object. `policy.overlap` must be `forbid`. |
| `condition` | The [condition trigger](/reference/scheduling-yaml/#condition-triggers) object. It takes no `when` guard. |

| Field | Default | Meaning |
|---|---|---|
| `trigger.missed_run` | `skip` | For cron slots missed while the machine was down. `skip` records each missed slot with why it was missed (routine off, workspace not loaded, no scheduler pass in time, or not known) and dispatches nothing. `catch_up_once` fires one make-up run. |
| `trigger.when`, `trigger.guard_miss` | None | See [Guard a schedule with `when`](/reference/scheduling-yaml/#guard-a-schedule-with-when). |

### State triggers

A state trigger watches for members of its `kind` (tasks, open decision requests, resident mandates or warn notices), waits out a debounce and starts the job that `kind` names. Only `owner_machine` evaluates it.

| Field | Meaning |
|---|---|
| `kind` | Which tasks qualify, and which job `target` must name. |
| `owner_machine` | Required machine id from `orbit host list`. `orbit workspace init` writes this host's id. |
| `branch` | Required. No leading `-` and no spaces. Init writes the registered base branch. |
| `debounce_minutes` | Greater than 0. A member is due once it has stayed unchanged this long. |
| `max_wait_minutes` | At least `debounce_minutes`. A member that keeps changing is due once it has waited this long. |
| `max_items` | Candidates considered for admission per evaluation, 1 through 50. The oldest due members up to this count are considered; the rest wait for a later evaluation. |
| `batch_size` | Members admitted to one attempt, 1 through `max_items`. Default 5, capped by `max_items`: with `max_items: 3`, an omitted value admits 3. |
| `retries` | Extra attempts after one that closed without accepted evidence, 0 through 5. Each retry waits 5 minutes. `policy.retries.max` caps it. |
| `deadline_minutes` | 1 through 1440. The retry budget ends this long after admission. |

`max_items` does not limit memory. Each state routine keeps at most 1,000 distinct members in its working set (pending, assessed and withheld, each counted once) and at most 1,000 failed records. Those limits are fixed. At capacity, a member not yet in the set waits in the source until room opens, and members already in it keep updating.

| `kind` | Required `target` | What it watches |
|---|---|---|
| `preparation_eligible` | `job:task_pilot_pipeline` | Proposed or backlog tasks that need a task-pilot assessment. |
| `resident_due` | `job:resident_cycle_pipeline` | Resident mandates that are due. `batch_size` is optional; if set it must be 1, and omitted it admits one mandate per cycle. |
| `decision_requested` | `job:decision_request_pipeline` (not shipped) | Open decision requests Orbit has not recorded as notified. One member per request; none while the decision channel is off. |
| `act_requested` | `job:act_council_pipeline` | Open act requests the host's `[acts]` table lets a council approve. One member per request; none while `acts.machine_approval` is `off`. `batch_size` must be 1. |
| `notice_standing` | `job:notice_standing_pipeline` (not shipped) | Warn notices that an operator did not post and that have stood for `decision_channel.notice_after`. One member per notice. |
| `pilot_warnings_held`, `block_escalated` | Retired trigger | An old file is skipped as retired regardless of its job catalog. |
| `finding_unverified` | `job:finding_verification_pipeline` | Legacy finding verification; observes no members even when its job resolves. See the removed-job rule below. |
| `execution_failed` | `job:task_triage_pipeline` | Legacy execution-failure triage; see the removed-job rule below. |

`decision_requested` is implemented: while the decision channel is on, a routine of this kind observes each open decision request as its own member keyed by its request ID, so simultaneous open requests on one task (for example, multiple plugin subjects on one task or holder) are queued, notified, retried and retired independently. Observation covers every open request on a task in `blocked`, `backlog`, `proposed` or `review`, plus any open `plugin_request` on any other open task (such as a `someday` plugin holder or an `in-progress` task); non-plugin requests outside those four statuses stay unobserved. While the decision channel is off, the routine observes and retains no members. Its target, `job:decision_request_pipeline`, is not shipped. That name belongs to the notification job the decision channel's transport plugin will ship in a later release.

Until then, in a workspace whose job catalog has no job of that name, a routine with this kind fails to load with `no such job in its catalog`. It is not reported as retired, and it never runs.

A workspace that defines a job with that name in its own catalog makes the routine load; the job's steps are then the workspace's own.

Orbit treats a successful run as evidence that each open request in the batch was notified. A failed run may have sent a notification before a later step failed; Orbit has no delivery receipt, so it retries still-open requests within the routine's budget. A workspace transport that needs duplicate suppression can use each request's stable ID. Before another attempt, Orbit checks each request's state again and retires any request that is no longer open, such as when it has been answered, superseded, expired or withdrawn; assessing, retrying or retiring one request leaves other open requests on the same task intact.

`notice_standing` is implemented: a routine of this kind observes each warn notice that has stood for `decision_channel.notice_after` (default `60m`; `off` observes none). Its target, `job:notice_standing_pipeline`, is not shipped. That name belongs to the notification job the decision channel's transport plugin will ship in a later release.

Until then, in a workspace whose job catalog has no job of that name, a routine with this kind fails to load with `no such job in its catalog`. It is not reported as retired, and it never runs.

A workspace that defines a job with that name in its own catalog makes the routine load; the job's steps are then the workspace's own.

A routine that targets a removed job is skipped as retired when a successfully loaded workspace job catalog has no job by that name. This includes the former stock targets `finding_verification_pipeline` and `task_triage_pipeline`. If the workspace catalog defines a valid job with the expected name, it takes precedence over removed-job retirement and a valid routine using it loads as active. Retired trigger kinds remain retired even when their target resolves. `orbit workspace sync` removes an unedited seeded copy; delete a file you wrote yourself. Enabled state routines in the same source with the same target and trigger kind are duplicate owners: the sweep skips both with `duplicate_routine_ownership`. Different state kinds can share a target.

`eligibility` and `freshness` are legal only on `preparation_eligible`.

| Field | Default | Meaning |
|---|---|---|
| `eligibility.statuses` | `[proposed, backlog]` | A non-empty subset of those two. |
| `eligibility.exclude_tags` | `[no-pilot]` | Tasks with any of these tags are skipped. The seeded `task_pilot` routine explicitly lists `[no-diff-expected, no-diff-needed, no-pilot]`; a custom preparation routine that omits `exclude_tags` excludes only `no-pilot`, so it still pilots `no-diff-expected` and its alias `no-diff-needed` unless it lists them. |
| `eligibility.require_tags` | `[]` | Tags a task must carry. A tag cannot be both required and excluded. |
| `eligibility.task_types` | `[]` | Task types to admit. Empty admits every type. |
| `freshness.material_fields` | Config value | A non-empty list from `title`, `description`, `criteria`, `plan`, `selectors`, `tags`, `crew`, `tools`, `type`, `complexity`, `relations`, `dependencies` and `instructions`. |
| `freshness.source_sensitivity` | Config value | `ignore`, `context_files` or `any`. |

`freshness` overrides [`workflow.task_pilot_freshness`](/reference/config/#settable-keys) for that routine only. Changing either block does not re-pilot a task that already has an assessment; use `orbit task repilot`.

### Blocked tasks: final recovery decides

Final recovery inside a pipeline handles that run's failure. The separate owner-side backstop covers block episodes outside that path, such as a crashed or interrupted run or a gate failure before a leaf starts. Before dispatching an agent, it rechecks deterministic outcomes: a superseded delivery attempt, an external merge, now-green checks that failed as inherited from the base, or cleared infrastructure can settle without an agent.

Only unresolved episodes with no prior final-recovery decision are considered for backstop dispatch. A block older than 72 hours, a later human touch, or an unexplained later edit makes it ineligible for a new backstop agent run; the age and touch limits do not prevent the earlier deterministic recheck. The backstop also runs only on the task-record owner when final-recovery dispatch is enabled. An eligible recovery may settle the task or request human action; a card appears only when the recovery outcome requires a human answer. Answer it from the dashboard or with `orbit decision answer`. The backstop cannot resume the ended run in place (`resume`); it can offer `resume_run` or `rerun_ci` when applicable.

### Delivery routine

A routine can watch landings instead of a clock. `policy.overlap` stays `forbid`, and `policy.retries.max` caps the trigger's `retries`, so set them equal when you want a retry.

```yaml
trigger:
  deliveries_landed:
    branch: main
    threshold: 3
    max_wait_minutes: 360
    coverage: landed_code_review_v1
    retries: 1
target: job:weekly_report_pipeline
policy:
  retries:
    max: 1
```

The owner, baseline and exclusion rules of [delivery triggers](/reference/scheduling-yaml/#delivery-triggers) apply. The routine submits the job and files no task.


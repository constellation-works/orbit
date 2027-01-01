---
title: Job YAML
description: "Fields, defaults, step bodies, wiring, modifiers and examples for hand-authored job YAML files."
reader: "an engineer writing or checking a job YAML file"
question: "what can I put in a job file?"
---

A job file is a `schemaVersion: 2` or `3` YAML manifest with `kind: Job`, a `metadata.name`, and a `spec` holding its state, run limit, and ordered `steps`.

A [job](/concepts/activities-jobs/) chains activities, scripts, and auto-task steps into a workflow. Save custom jobs under `.orbit/resources/jobs/`. In the examples below, `example_action`, `assess_a`, and `assess_b` stand for an action and activities in your catalog.

## Job envelope

Every job file shares this top-level shape:

```yaml
schemaVersion: 2
kind: Job
metadata:
  name: example_job
spec:
  state: enabled
  max_active_runs: 1
  kind: workflow
  steps:
    - id: run_action
      target: activity:deterministic_reference
```

Set `schemaVersion` to `2`, or `3` for a job with [auto-task steps](#auto-task-steps).

| Field | Default | Meaning |
|---|---|---|
| `state` | Required | `enabled` or `disabled`. |
| `kind` | `workflow` | `workflow` or `subroutine`. |
| `max_active_runs` | `1` | How many runs of this job may be active at once. |
| `steps` | Required | The steps, in order. See [Step bodies](#step-bodies). |
| `default_input` | None | Defaults under the run's input. See [Input and output wiring](#input-and-output-wiring). |
| `recovery_activity`, `final_recovery_activity`, `failure_activity` | None | See [Recovery hooks](#recovery-hooks). |
| `task_delivery`, `owns_task_worktree`, `steering_gate` | None, `false`, none | See [Custom task-delivery jobs](#custom-task-delivery-jobs). |
| `expire_when` | None | Outer deadline for a job with auto-task steps. |

### Custom task-delivery jobs

A workspace or plugin job opts into task delivery with `spec.task_delivery`. While a run is live, it holds the delivery slot of every task in its `input.task_ids`, and `orbit run ship` refuses to dispatch those tasks again.

```yaml
schemaVersion: 2
kind: Job
metadata:
  name: custom_delivery
spec:
  state: enabled
  kind: workflow
  max_active_runs: 1
  task_delivery:
    modes: [pr]
  owns_task_worktree: true
  default_input:
    task_ids: []
  # Supply your complete delivery steps here.
```

These fields grant no permission to dispatch, skip review, or merge.

| Field | Default | Meaning |
|---|---|---|
| `task_delivery.modes` | `[]` | Ship modes (`pr`, `local`) a task may select this job for. An empty list or `task_delivery: {}` holds slots without selection. |
| `owns_task_worktree` | `false` | Set `true` only when the job creates and owns a task worktree. Opts into guarded cleanup after delivery. |

To route a task to `custom_delivery`, give it one `delivery:custom_delivery` tag. The job must be in the active catalog, have `kind: workflow`, and list the requested ship mode. Without a delivery tag, shipping uses `task_pr_pipeline` or `task_local_pipeline`.

Shipping refuses a malformed tag, two different delivery tags, an unavailable job, or a mode mismatch. It never falls back to the default pipeline. Tasks shipped together must select the same route. See [Delivery workflows](/getting-started/workflows/#ship-one-task).

A job containing `git_commit` with `scope: all` (the default) accepts one task per run. To deliver several tasks, use `scope: per_task`.

#### Steering gate

When [mid-run steering](/reference/config/#settable-keys) is enabled, a steering gate reruns the implementer if an operator comment arrived before the commit:

```yaml
spec:
  steering_gate:
    before: commit
    round: implement_bundle
    candidate: resume_candidate
```

| Field | Meaning |
|---|---|
| `before` | Required. Top-level step that must not start while an operator comment is undelivered. |
| `round` | Required. Earlier top-level step that dispatches the implementer again. |
| `candidate` | Optional. Step before `round` describing a carried candidate. If its output has `implement: false`, it must include non-empty `source_run_id`. |

A new operator comment reruns the job from `round`, even if that step's `when` is false. `workflow.mid_run_steering.max_rounds` bounds the reruns. When the rounds run out, or a round delivers none of the comments, delivery holds as `steering_unconsumed`.

## Step bodies

Every step has an `id` and exactly one body key.

| Body key | Runs |
|---|---|
| `target: activity:<name>` | A catalog [activity](/reference/activity-yaml/). |
| `target: script:<name>` | A workspace script. See [Job scripts](/reference/job-scripts/). |
| `target: auto-task:<name>` | One task from an auto-task definition. See [Auto-task steps](#auto-task-steps). |
| `spec` | An inline activity spec. |
| `parallel` | A fixed set of branches, at once. |
| `fan_out` with `fan_in` | One worker per item of a runtime list. |
| `loop` | A body repeated per item or until a condition holds. |

A step may also carry these fields:

| Field | Meaning |
|---|---|
| `stage` | The display stage this step starts: an id string, or `{ id, label }`. Following steps inherit it. |
| `when`, `retry` | See [Modifiers](#modifiers). |
| `recovery_activity` | See [Recovery hooks](#recovery-hooks). |
| `default_input` | On `target` and `spec` steps. See [Input and output wiring](#input-and-output-wiring). |
| `fsProfile` | On `spec` steps: the filesystem profile for the inline activity. |

`timeout_seconds` on a `target` or `spec` step is not a dispatch deadline. Bound an agent step with its activity's `wall_clock_timeout_seconds`.

Reference a catalog activity, or inline one:

```yaml
- id: assess
  target: activity:agent_assess_diff
- id: run_action
  spec:
    type: deterministic
    action: example_action
    config: {}
```

Run branches in parallel:

```yaml
- id: parallel_assessment
  parallel:
    join: { mode: all }
    branches:
      - id: branch_a
        target: activity:assess_a
      - id: branch_b
        target: activity:assess_b
```

### Join modes

`parallel.join` and `fan_in.join` accept the same modes. A failed join stops the steps after it.

| Mode | Succeeds when |
|---|---|
| `{ mode: all }` | Every branch or worker succeeds, or the block is empty. |
| `{ mode: any }` | At least one succeeds. An empty block fails. |
| `{ mode: quorum, n: 2 }` | At least `n` succeed. `n` is positive and at most a parallel block's branch count. |

## Fan-out and fan-in

Fan-out runs the same step once per item of a list known only at run time.

```yaml
- id: triagers
  fan_out:
    items: "{{ steps.prepare.output.partitions }}"
    max_workers: 5
    worker:
      id: triager
      target: activity:triage_escalation
      default_input:
        task_ids: "{{ item.task_ids }}"
  fan_in:
    join: { mode: any }
    collect: triage_results
    errors: triage_errors
```

| Field | Default | Meaning |
|---|---|---|
| `fan_out.items` | Required | Template rendering to a JSON array, at most 256 items. Non-JSON text is split on commas or whitespace. |
| `fan_out.max_workers` | `4` | How many workers run at once. Every item still gets a worker. |
| `fan_out.worker` | Required | Full step with its own `id` and a `target` or `spec` body. Inside it, `{{ item }}` is the current item. |
| `fan_in.join` | Required | A [join mode](#join-modes). |
| `fan_in.collect` | None | Extra pipeline key for collected outputs, read as `{{ steps.triage_results.output }}`. Also recorded under the step's `id`. |
| `fan_in.errors` | None | Pipeline key for an error array in output order. Must differ from the step's `id` and `collect`. |

A worker sees the pipeline as it was at dispatch, and its outputs do not reach sibling workers. The collected output has one slot per item in dispatch order. A failed worker's slot is `null`, and its slot in the errors array holds the failure message.

## Loops

A loop repeats its body once per item or until a condition holds. `max_iterations` is always required.

Once per item:

```yaml
- id: mark_review
  loop:
    items: "{{ input.task_ids }}"
    max_iterations: 100
    steps:
      - id: mark_review_one
        target: activity:update_task
        default_input:
          task_id: "{{ item }}"
```

Until a condition holds:

```yaml
- id: drain
  loop:
    max_iterations: 6000
    fail_when_exhausted: true
    break_when: "{{ steps.refill.output.done }} == true"
    steps:
      - id: window
        target: activity:drain_window
      - id: refill
        target: activity:pull_refill
```

| Field | Meaning |
|---|---|
| `max_iterations` | Required. Most passes through the body. A rendered `items` list longer than this is refused. |
| `steps` | Required. Body steps, run in order. They share the job's pipeline state. |
| `items` | Template rendering to a list. The body runs once per item. |
| `break_when` | A [`when`](#when-conditional-steps) expression, checked after each full pass. |
| `timeout_seconds` | Template rendering to non-negative seconds. Caps elapsed time without interrupting a running pass. |
| `interval_seconds` | Wait between passes that did not break, capped by the remaining timeout. |
| `fail_when_exhausted` | `false` by default. Fails with `loop_exhausted` if `break_when` never holds before iterations finish. Timeouts never trigger it. |

A failed body step ends the loop and fails the step. A loop records `{ iterations, broke, timed_out, last_output }` under its step id.

When `break_when` is set but never holds, finishing the planned iterations succeeds with `broke: false` by default. Set `fail_when_exhausted: true` to fail with `loop_exhausted` instead. A timeout still succeeds even then. The shipped pull drain opts in, so hitting its 6000-iteration ceiling without `break_when` holding fails the run.

## Input and output wiring

A step passes data to its activity with `default_input`. Every string in the mapping renders as a template before dispatch.

```yaml
- id: apply
  target: activity:apply_results
  default_input:
    prepared: "{{ steps.prepare.output }}"
    workspace_path: "{{ input.workspace_path }}"
```

| Token | Resolves to |
|---|---|
| `{{ input.<path> }}` | The run's input, after the job's `default_input` merge. |
| `{{ steps.<id>.output.<path> }}` | A completed step's output. `{{ steps.<id>.output }}` forwards the whole object. |
| `{{ steps.<id>.state.<path> }}` | A completed step's recorded state, when it recorded any. |
| `{{ steps.<id>.files }}` | The files a script step kept. See [Output files](/reference/job-scripts/#output-files). |
| `{{ item }}`, `{{ item.<path> }}` | The current fan-out or loop item. |
| `{{ iteration }}` | The current 0-based worker or loop index. |

Template rendering follows four rules:

- A token that is the whole string keeps its JSON type, so `"618"` stays a string.
- A token inside longer text renders to text. Text that parses as JSON, such as a number, `true`, or an array, becomes that JSON value.
- A token naming an unknown namespace, a missing key, or a step with no recorded data fails the step.
- A step with no `default_input` receives the run's input unchanged. `default_input: "{{ input }}"` forwards it without rendering anything inside it.

The job's `spec.default_input` supplies defaults for the run's input. Explicit run input wins key by key.

## Modifiers

### `when`: conditional steps

`when` is a boolean expression, evaluated once before any retry. A step whose `when` is false is skipped: it succeeds without running and records no output. A later step reading its output fails with `no data recorded for step`. A resumed run does not run a skipped step again.

```yaml
- id: push
  when: "{{ input.auto_push }} == true"
  target: activity:git_push
```

The expression grammar allows only these forms:

- `true` and `false`.
- `<value> == <value>` and `<value> != <value>`. Each side renders first, then compares as trimmed text.
- `&&` and `||`. `&&` binds tighter.
- A lone template that renders to `true` or `false`.

Anything else fails the step when the expression is evaluated.

### `retry`

Add `retry` to repeat a step body after transient failures:

```yaml
retry:
  max_attempts: 3
  initial_backoff_ms: 500
  backoff_cap_ms: 5000
  backoff_strategy: exponential
```

| Field | Default | Meaning |
|---|---|---|
| `max_attempts` | Required | Total attempts for the step body. |
| `initial_backoff_ms` | `1000` | First wait between attempts. Waits use full jitter. |
| `backoff_cap_ms` | `60000` | Longest wait. |
| `backoff_strategy` | `exponential` | `exponential` or `linear`. |

A denied tool, an unknown deterministic action, and a validation error are not retried.

### Recovery hooks

A recovery hook names a catalog activity to run after a step fails.

| Field | Where | Behavior |
|---|---|---|
| `recovery_activity` | A step, or the job's `spec` | Runs once after step retries are exhausted, then the step runs once more. Step level overrides job level. |
| `final_recovery_activity` | The job's `spec` | Runs after step recovery, at most once per run, with one response-only correction for a successful agent dispatch whose decision is malformed, unless a non-resume carries repair evidence, which is refused immediately. A failed correction or still-invalid decision escalates; deterministic hooks are not corrected. An escalation goes on to `failure_activity`. |
| `failure_activity` | The job's `spec` | Best-effort hook run once after a step failure. Use it for notification and cleanup, not repair. |

`final_recovery_activity` returns one decision: `resume`, `complete_no_diff`, `reject`, `archive`, `requeue`, or `escalate`.

```yaml
spec:
  failure_activity: notify_failure
  steps:
    - id: validate
      recovery_activity: step_failure_recovery
      target: activity:candidate_validate
```

## Auto-task steps

`target: auto-task:<name>` binds one task from that [auto-task](/concepts/scheduling/#auto-task) definition and waits for its accepted completion. A job using it must declare `schemaVersion: 3`. Under `schemaVersion: 2`, an `auto-task:` target, a wait key, or `spec.expire_when` fails to load.

```yaml
schemaVersion: 3
kind: Job
metadata:
  name: release-readiness
spec:
  state: disabled
  expire_when: "now >= job.started_at + duration('24h')"
  steps:
    - id: qa
      target: auto-task:qa-full-sweep
      wait_until: "board.empty"
      require_result: release-readiness/v1
      reuse_when: >-
        result.status == 'passed' && result.revision == job.source_revision
        && now - result.completed_at <= duration('24h')
    - id: security
      target: auto-task:security-review
      wait_until: "self.prev.status == 'done' && board.empty"
      expire_when: "now >= self.wait_started_at + duration('8h')"
```

An auto-task step admits only `id`, `stage`, `when`, `target`, and the four wait keys below. Those wait keys are refused on any other step.

| Field | Meaning |
|---|---|
| `when` | Evaluated once; false skips the step. Skipped steps are not accepted evidence, so use `wait_until` for prerequisites. |
| `wait_until` | Readiness predicate. False or unknown waits. Absent means ready when the job reaches the step. |
| `expire_when` | True ends the unfinished step as `timeout`. |
| `reuse_when` | Predicate over the auto-task's latest accepted `result`. True settles on it instead of filing a task, after Orbit checks it. |
| `require_result` | Result contract. `release-readiness/v1` is the only registered value; it must match `completion.contract`. See [Completion evidence](/reference/scheduling-yaml/#completion-evidence). |
| `spec.expire_when` | Required on the job: `now >= job.started_at + duration('<d>')` or `now >= timestamp('<RFC3339>')`, at most 168h after admission. |

A job holds at most 32 auto-task steps, and none inside a `loop` or `fan_out`.

### What a wait expression reads

Wait predicates use the [condition trigger](/reference/scheduling-yaml/#condition-triggers) language and limits.

| Read | Fields |
|---|---|
| `now` | The evaluation time. |
| `job` | `started_at`, `source_revision`. Pinned when any step sets `require_result`; otherwise test with `has()`. |
| `self` | `wait_started_at`, `status`, optional `task_id`, and `prev` (`status`, optional `end_time`). `prev` is absent on first steps and parallel branches. |
| `steps['<id>']` | `status`, optional `end_time` and `task_id`. Literal id of an earlier step in this or an enclosing list, or an earlier parallel branch. |
| `board`, `tasks['<ID>']` | The condition fields, plus `board.empty`: no backlog, in-progress, or review task. |
| `result` | In `reuse_when` only: `status`, `revision`, `completed_at`, `contract`, `definition_digest`, `task_id`, optional `run_id`. |

A step status is `waiting`, `queued`, `running`, `done`, `held`, `failed`, `timeout`, `cancelled`, or `skipped`. A misspelled status literal fails to load.

Run `orbit automation explain job:<name>` to inspect the checked steps and each resolved auto-task.

### How an auto-task job runs

An enabled job with auto-task steps runs only as a detached submission, such as `orbit run job <name>`, `orbit run job <path>`, or a routine. In-process foreground execution refuses it.

Each run freezes the job definition, so edits affect later runs only. Deadlines count from admission, including time spent queued.

When the job reaches an auto-task step, it takes the first rule that applies:

1. Settles on its bound task's outcome: a completed task is `done`, and an archived, rejected, or deleted task ends the step.
2. Ends as `timeout` once its own or the job's `expire_when` holds.
3. Waits while `wait_until` is false or unknown, or the auto-task is missing, disabled, or held by its own guard. With `require_result`, it also waits until the definition declares the same contract and its adapter script is granted.
4. Reuses the latest accepted result when `reuse_when` is true and the result covers the pinned revision, is within the contract's maximum age, and still passes the evidence checks.
5. Binds an open task of the definition under `skip_if_open`, or files one task. A step files at most one task per run. With `require_result`, a finished task counts only after Orbit checks its evidence and the adapter answers `passed`.

While a step waits, the run stays `running` and counts against `max_active_runs`, but holds no worker, worktree, or drain slot. The scheduler resumes it within about a minute. After the run ends or the step expires, any task the step filed stays in the backlog.

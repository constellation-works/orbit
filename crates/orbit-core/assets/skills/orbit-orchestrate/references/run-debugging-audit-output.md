# Interpret run-audit JSON

## Contents

- [Run-audit command output](#run-audit-command-output)
  - [Step indexes, selectors and units](#step-indexes-selectors-and-units)
  - [`orbit run show --json`](#orbit-run-show---json)
  - [`orbit run logs --json`](#orbit-run-logs---json)
  - [`orbit run events --json`](#orbit-run-events---json)
  - [`orbit run trace --json`](#orbit-run-trace---json)

## Run-audit command output

`orbit run show`, `logs`, `events` and `trace` are four projections of one run.
Each `--json` output is one object, except `logs --follow`, which is JSONL.

### Step indexes, selectors and units

- In the `orbit run show` summary table, `#` is one-based
  (`step_index + 1`); `step_index` in JSON is zero-based (`steps[]`,
  `provider_processes[]` and the `-s` step record).
- In the `orbit run events` table, `STEP` is the event's textual `step_id`
  (the activity ID, or `-` when absent), not a one-based step number.
- `duration_ms` and `lock_wait_ms` are milliseconds; the table formats them.
- `-s`/`--step` on `show`, `logs` and `events` accepts an activity `step.id`
  from the v2 job YAML, a bare number as a zero-based step index, or a legacy
  target ID stored on the run.

### `orbit run show --json`

Without `-s`, the object holds:

- `run`: the job run record; `run.state` is the table's `State:` line,
  `run.agent_invocation` carries the invocation's `outcome`, `answer` and
  `progress`, and an auto pipeline adds `run.auto_concurrency`.
- Additional fields:

  | Additional run-show fields |
  |---|
  | `recovery_attempts` (`state` is `unavailable`, `not_attempted` or `recorded`; see [Inspect recovery evidence](run-debugging-recovery-evidence.md#inspect-recovery-evidence-before-falling-back-to-audit-files)), `tag_instructions`, `pull_claim` and `crew_window`, `claimed_leaves`, `refused_settlements`, `pull_occupancy` (`occupied` and `reviewing`), `pull_breaker` (null while closed), `catalog_layers` (each job or activity reference and the layer that resolved it), `drain_summary`, `waiting_on_lock_holders`. |

  Drain, claim and window fields are null or empty unless the run is a pull
  drain or claimed leaf.
- `pipeline_state`: the run's checkpoint, null (and said in the table) when
  unreadable.
- `steps`: one entry per step, with `step_index`, `target_id`, `target_type`,
  `state`, `started_at`, `finished_at`, `duration_ms`, `lock_wait_ms`,
  `exit_code`, `error_sentence`, `error_code`, `error_message`, `outcome` and
  `agent_response_json`, plus `agent_executions`, one per launch, with
  `provider`, `model`, `crew` and `reasoning_effort`. `steps_source` is
  `record` when the run record holds the steps, `audit` when rebuilt from the
  audit trail.
- `root_cause` (first failed leaf, or null) and `additional_root_causes`.
- `provider_processes`: one per provider child an agent step spawned:
  `pid`, `provider`, `step_id`, `step_index`, `liveness` (`alive`, `exited`
  or `unknown`), `finished`, `exit_code`, `duration_ms` and
  `stopped_descendants`.
- `script_executions`: every script-step attempt, refusals included.
- `worker_resource_limit`: only when the resource watchdog recorded evidence
  for the run.

The full MCP `orbit.run` tool's `show` and `observe` actions and HTTP run detail
carry the same six pull-drain fields: `pull_claim`, `claimed_leaves`,
`refused_settlements`, `crew_window`, `pull_occupancy` and `pull_breaker`.
Unreadable sections are logged and stay null or empty; unknown occupancy is
null. Recorded-only HTTP detail keeps the stored breaker with empty live
sections. The bounded MCP view keeps its smaller profile.

With `-s STEP --json` the object is `{"run_id", "job_id", "step",
"step_output"}`: `step` holds the step's record fields, `step_output` its
checkpoint output or null.

### `orbit run logs --json`

The object is `{"run_id", "job_id", "records"}`, one record per provider CLI
invocation, with `step_id`, `provider`, `stdout_blob_ref`, `stderr_blob_ref`,
`stdout` and `stderr`: the full captured text, untruncated. Stderr also goes to
the terminal's stderr, keeping stdout parseable.

When no invocation was audited (the run never reached step execution),
`records` is `[]` and the object carries `worker_log_path`, the pipeline worker
log, or null if none exists.

With `--follow` in a JSON mode, output is JSONL, one record per line:
`{"run_id", "provider", "stream", "text"}`, where `stream` is `stdout` or
`stderr`. The worker-log fallback is `provider: "worker"`, `stream: "stderr"`.
Live lines come from the retained redacted tracing feed; each completed
invocation's capture fills what the feed missed.

With `--step`, captures are emitted as each invocation finishes. Follow stops at
any terminal run outcome; Ctrl-C stops observing without cancelling the run.
Outside JSON mode, stdout goes to stdout and stderr to stderr.

### `orbit run events --json`

The object is `{"run_id", "job_id", "events"}`, each a stored v2 audit event as
recorded, with `step_id` added when missing and the owning step is known.
`--type` matches the exact `event_type`, such as `step.started` or
`cli.invocation.finished`.

### `orbit run trace --json`

The object is `{"run_id", "job_id", "roots", "orphans"}`. A node is
`{"event", "children"}`, `event` being an audit event as `run events` prints
it. `roots` are parentless events; children follow `parent_event_id`. An event
whose named parent is absent from the run is an orphan rooting its own tree in
`orphans`. An event that would reappear on its own path is a childless leaf.

Text output indents the same trees, with an `Orphans:` section. A run with no
events prints `No audit events recorded.`; the JSON keeps empty `roots` and
`orphans`.

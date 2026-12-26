# Inspect and run a job

## Dispatch and scheduling

Execution mechanics. For deciding *what* to dispatch see
[orchestration-dispatch.md](orchestration-dispatch.md); for scheduling,
[automation-scheduler.md](../../orbit-setup/references/automation-scheduler.md).

## Concepts

- **Job** — a deterministic, multi-step pipeline from the installed catalog.
  Version 2 YAML composes activities; version 3 also admits `auto-task:<name>`
  steps with durable waits and accepted results (see
  [auto-task workflows](workflows-auto-tasks.md#version-3-auto-task-workflows)). Discover with
  `orbit job list` / `orbit job show <id>`.
- **Activity** — one named step definition referenced by a job's step list
  (`agent_implement`, `task_pilot`, `git_commit`, `git_push`, `pr_open`,
  `worktree_setup`, `reserve_locks`, ...), never invoked directly by CLI.
  `orbit job show <id>` names the activity each step runs.
- **Run** — one execution, with a `jrun-*` id, a durable state bundle under
  `.orbit/state/job-runs/`, and an audit trail.

For a task-backed agent activity using `tools` as an allowlist, Orbit computes
`effective_tools = deduplicate(activity.tools union task.required_tools)`. Task
requirements are immutable after creation; the activity list is the baseline,
kept exactly when the task list is empty. An agent activity selecting a batch
unions every selected task's requirements into that list.

Admission rejects invalid required names before provider launch; the run
envelope, `ORBIT_ACTIVITY_TOOLS` and audit evidence carry the effective list.

A deny-list activity, like the shipped `agent_implement`, exposes registered
agent-facing tools except those `tool_disallow_list` covers; a task requirement
never overrides it. Filing refuses an unliftable covered requirement (a mutating
tool, an always-operator-only tool, or a name a wildcard entry still covers),
and a stored one still refuses dispatch when covered.

A read/repeat-safe exact denial can still be required, since a grant could lift
it. Tool inclusion bypasses no later role, capability, policy, sandbox,
subprocess or authentication check.

## Running a job

```bash
orbit job list                                   # catalog
orbit job show <job_id>
orbit run job <job_id> --input key=value --json
orbit run job <job_id> --input crew=<name> --json # override the run's crew for this run
orbit run job <job_id> --wait                    # block until terminal; nonzero unless it succeeded
orbit run history --json
orbit run history -j <job_id>
orbit run show <run_id> --json
```

`run job` has no `--crew` flag; crew is always a run input, picking the run's
resolved crew (`resolved_run_crew` in `orbit run show
--json`). An activity can still route elsewhere via an explicit activity `crew`
or a `crew_config_key` pool, which overrides even an explicit request. Read
`activity_provenance` for what actually dispatched
([run-debugging-agent-processes.md](run-debugging-agent-processes.md#verify-model-routing-before-reading-logs)).

**Runs are asynchronous by default.** `orbit run job` submits to a detached
worker and returns once the run is durable, printing the run id and inspection
commands, *not* the eventual outcome. Add `--wait` to block.

An MCP session with the `pipelines` toolset (`--toolset pipelines` or
`machine.mcp.toolsets` in the operator profile; included in `resident`) submits
a catalog job with `orbit_pipeline_invoke` (CLI: `orbit run job <job_id>`):
required `job_name`, and `input` unless `default_input` is true. That form also
requires `workspace`, forbids `input` and `priority`, and is operator-only via
the `orbit.routine.control` floor (refused for managed runs and live resident
cycles). It returns a run ID.

When an `execution.env.pass` variable or enabled crew's `[crews.<name>] env`
source is unset, a direct job start still succeeds and reports the names:
`orbit_pipeline_invoke` (explicit `input` and `default_input: true`) and
`POST /api/jobs/{id}/run` return them in `warning` (one per line, omitted when
set). The dashboard and MCP Control Center render `warning` with the receipt.

`orbit run job` / `orbit job run` prints those warnings to stderr and omits
`warning` from stdout JSON. Host-authorized child submissions omit `warning`
and do not record unset names on the child run; the unset names are recorded on
the run whose submission started the process (such as the parent drain or a
direct start).

Explicit `input` admits an operator, a host-authorized child admission, or a
live resident cycle holding `jobs` in the target workspace. Residents cannot
invoke drain jobs (`workspace_auto_pipeline`, `workspace_pull_pipeline`),
`resident_cycle_pipeline`, `store_gc_pipeline` (raise an `orbit` act), or jobs
needing their own admission route. Other managed runs need a child admission.

MCP has no wait: `orbit.pipeline.wait` is CLI-only (`orbit tool run
orbit.pipeline.wait` with `run_ids`). Operators poll `orbit_run` action `show`
from MCP (denied for agent sessions); a host shell polls
`orbit run show <run_id> --json`.

Equivalent catalog commands exist as `orbit job list|show|run|replay|resume`.
`replay` re-runs from step 0 against the current definition; `resume` creates a
new linked run from persisted checkpoints where resumable, keeping the original
attempt. Read both run records; a resume does not rewrite failed history.

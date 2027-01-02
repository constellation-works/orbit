# CLI command details
## Contents

- [Lock reservations](#lock-reservations)
- [Automation explain](#automation-explain)
- [Agent scorecards](#agent-scorecards)
- [CI failures](#ci-failures)
- [Codebase analytics](#codebase-analytics)
- [Lock contention](#lock-contention)
- [Run job](#run-job)
- [Run ship](#run-ship)
- [Plugins](#plugins)

Details for the corresponding Orbit CLI commands.

## Lock reservations

Examples:
  orbit task locks reserve --task <TASK_ID>
  orbit task locks reserve --file dir:src --ttl 2h
  orbit task locks reserve --file file:README.md --json

Reserving is how work outside the task pipeline takes the same locks the
pipeline takes: an editor session, a manual migration, a long refactor. The
claim is atomic and either grants the whole surface or grants nothing and
reports who holds the overlap.

`--task` reserves that task's declared context surface, pruned and expanded
exactly as conflict admission expands it. `--file` reserves selectors
directly. Exactly one of the two — they are mutually exclusive forms.

Reservations expire on their own, so the TTL is the safety net for a session
that dies holding one. Release early with `orbit task locks release <id>
--confirm`; a denied reservation exits 3.

Reserving requires the `operator` or `runner` capability, same as releasing:
a caller that can lock a surface out from under everyone else must be the same
caller trusted to clear it. From a plain shell, set `ORBIT_OPERATOR=1`.

## Automation explain

Explain reads the task store, the drain's eligibility view, open runs and the
condition's stored state, and writes nothing. A task-scope condition is matched
against an aggregate sample of tasks selected by its status or tag prefilter,
capped at 200 per explain. `--subject` separately evaluates the requested task's
clause tree; that task may be outside the aggregate sample or the prefilter.

Tracking shows arm states and holds, any stall, recent fires with their upstream
chain, and `self`. job:<name> shows a job's auto-task steps as checked at load,
with each named auto-task resolved; it evaluates no wait.

Examples:
  orbit automation explain release-prep
  orbit automation explain routine:release-on-prep-done --subject <task-id> --json
  orbit automation explain job:release-readiness

## Agent scorecards

The table shows each row's units, score and term counts; --json carries every rate per 100
units and the term definitions. Follow a row to its tasks with
`orbit agent show --role <role> --crew <crew> --model <model> --effort <effort> --window <window>`,
taking the row's model and effort and this scorecard's window. `--effort` also takes
`provider_default` for a null effort and `unknown` for work with no recorded effort.

`--per-task` (implementers only) exports one row per implemented task for offline analysis;
use --json for the machine-readable export.

## CI failures

Classes: code (the failure cites a file the head changed, or the same head failed the
same check again on a rerun), flaky (the same head later passed the same check),
infrastructure (a declared infrastructure signature, the runner or network, a
provider-stopped job (cancelled or timed_out), a dependency-handoff step failure of the
whole failed set, or a base that fails the same check) and unknown (no cause established).
--json carries each
record's evidence and its audited class changes.

A dependency-handoff step failure is `infrastructure` only when every failed check is
answered by an unsuccessful workflow job, those jobs all belong to one run, and each
unsuccessful job in that run has a failure conclusion and one failed step that matches
`workflow.ci_infrastructure_retry.handoff_steps`. An ordinary workflow job failure is
classified from that job's log. A job the provider stopped (`cancelled` or `timed_out`)
is classified from its conclusion without reading its log.

## Codebase analytics

"Touched" means a task's declared footprint, not the landed diff. Regressions count
against the paths their links record as sites, not the whole footprint.
Follow a ranked path to its tasks with `orbit codebase show <path>`.
Files absent from the checkout are marked; use --rollup dir for directory history.

## Lock contention

Examples:
  orbit task locks contention
  orbit task locks contention --limit 25
  orbit task locks contention --json

TASKS counts pending tasks whose lock surface overlaps that selector; a
selector claimed by one task constrains nothing and is not listed.

GROUPS counts clusters of pending tasks linked by overlapping surfaces.
Tasks in different groups can never block each other, so the group count
is a floor on how many dispatch can admit at once — not a ceiling, since
two tasks inside one group are often compatible and merely linked through
a third.

Surfaces are the ones conflict admission reserves: declared selectors,
including valid ones whose target no longer exists. A task declaring
nothing locks nothing and is counted apart.

## Run job

Examples:
  orbit run job task_auto_pipeline
  orbit run job task_auto_pipeline --input mode=local
  orbit run job task_pilot_pipeline --wait
  orbit run job task_pilot_pipeline --input crew=luna --json

There is no `--crew` flag: crew selection is a run input, `--input crew=<name>`.
That picks this run's resolved crew; an activity with an explicit `crew` or
`crew_config_key` pool still routes there instead. Check `activity_provenance` in
`orbit run show <RUN_ID> --json` for what actually dispatched.

By default the run is submitted to a detached worker, and the command returns as soon as it is
durable. `--wait` blocks until the run reaches a terminal outcome or the wait deadline
(`--timeout-seconds`, 3600 seconds by default).
Inspect it with `orbit run history -j <JOB_ID>` and `orbit run show <RUN_ID>`.

## Run ship

Examples:
  orbit run ship
  orbit run ship T123
  orbit run ship T123 T456 --mode local
  orbit run ship T123 --base main
  orbit run ship T123 --allow-crew sol
  orbit run ship T123 --complete
  orbit run ship T123 --ignore-dependency-delivery
  orbit run ship T123 --review before-landing

Named tasks ship even when a drain would wait on them (a pending
scheduled start, unassessed complexity, no context files, or
context locks another in-flight task holds); task history
records which readiness gates and lock holders it overrode.
Shipment is asynchronous: prints the run ID and returns before
the work completes. Follow it with `orbit run show <RUN_ID>`.
Details: the orbit-orchestrate skill, references/orchestration-dispatch.md.

## Plugins

Examples:
  orbit plugin scaffold demo
  orbit plugin validate ./demo --render
  orbit plugin test ./demo --case status_reports_ready
  orbit plugin test ./demo --update-goldens
  orbit plugin add ./demo --enable
  orbit plugin secret set demo api_token < token.txt
  orbit plugin list

A plugin source keeps its plugin in a `.orbit-plugin/` directory holding
`plugin.yaml`; that directory is the plugin root and the only tree installed.
Plugins install once per machine under the Orbit global root. A checkout only
pins them in `plugins.yaml` under `.orbit/`, per-checkout state that git ignores with the
rest of `.orbit/`; a plugin tree is never vendored into a checkout.

Golden input and output strings may use {{workspace}} and {{plugin_root}};
expect.error.code matches a backend's structured error code, or invalid_input
when Orbit refuses the input against the tool's input_schema.

More command details: [CLI command help details](cli-command-help-details.md).

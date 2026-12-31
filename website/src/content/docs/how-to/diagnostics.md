---
title: Investigate failures from the terminal
description: "Trace a failed run or a denied tool call through doctor, run output, host logs and audit events."
reader: "an operator whose run failed or whose tool call was denied"
question: "where do I look, and in what order, to find why it failed?"
---

When a run fails or a tool call is denied, work through four sources in
order: `orbit doctor`, the run's captured output, the host log, and the audit
log. Keep the scope small: one host, one workspace, one run, a short time
window. To resume, replay or cancel a run, see
[Runs and errors](/how-to/dashboard/runs/#runs-and-errors).

## Establish the scope and check health

Run these on the machine that executed the work. Selecting a workspace does
not move the investigation to another host; for that, see
[Run Orbit across hosts](/how-to/multi-host/).

```bash
orbit workspace list --json
orbit --workspace my-project doctor
```

Note the workspace's `ws_*` ID for audit filtering. Doctor lists findings and names the check deferred to `--deep`.

| Command | Use it for |
|---|---|
| `orbit doctor --all` | Run all regular checks and print the full table. |
| `orbit doctor --deep` | Run deferred checks and scan every SQLite page. |
| `orbit doctor --json` | Run all regular checks and emit the complete rows for scripts. |
| `orbit doctor providers` | Provider CLI and sandbox readiness. |
| `orbit doctor --check <name>` | One check with its full message and remediation. |

:::caution
Review a finding before you use a `--fix-*` option. Some change or delete
state.
:::

## Separate run output from host logs

Copy the run ID from the dashboard's Runs view. Always name it: without an
ID, these commands select the most recently scheduled run on the machine.

```bash
RUN_ID='replace-with-your-run-id'
orbit --workspace my-project run show "$RUN_ID" --no-reconcile
orbit --workspace my-project run logs "$RUN_ID" --no-reconcile
```

`run show` gives the run's state and a step summary. `run logs` prints the
captured stdout and stderr; narrow it with `--step <step-id>`.

Keep `--no-reconcile` while you investigate. Without it, reading a stale run
can finalize it as interrupted, release its reservations, and settle its pull
claims.

The host log shows what Orbit's processes were doing around the failure:

```bash
orbit log --since 30m --level warn --lines 100
orbit log --since 30m --target orbit.policy --lines 100
```

`--level warn` includes errors. `--target` matches a tracing target prefix.
The log is host-wide: `--workspace` does not filter it. A short tail is a
sample, not proof that nothing failed earlier.

These commands print and exit. Add `--follow` to keep watching: `orbit log`
runs until Ctrl-C, and `run logs` ends when the run does. Ctrl-C stops the
watching, not the run.

## Find the relevant audit events

The audit log records command and tool outcomes, with timing and
attribution. `--status` takes one value per query: `success`, `failure` or
`denied`.

```bash
orbit audit list --since 30m --status failure --limit 100 --json
orbit audit list --since 30m --status denied --limit 100 --json
```

A mutating tool call reserves its audit record before it runs. If the
reservation cannot be written, the call is refused before it runs, nothing
changes, and the error names the audit database: a busy or locked one can
clear by itself, so the call can be retried; a read-only one must be made
writable first. A reservation stays pending while its process is alive,
which can outlast a call that finished without recording its row. A call
whose process ends before its
outcome is recorded leaves the reservation, and whether its change was made
is not known: `orbit audit stats` lists it as unresolved, `orbit doctor`
warns about it, and `orbit gc audit --confirm` marks it. Each names the
call's tool and its target, the ids its input named. Check the named
call's effect yourself; Orbit records no outcome for it and never runs it
again.

Inside an agent's run, a nested `orbit` writes no audit row itself. It
reports each call it made locally to the run's host, which keeps the report
under the run, apart from the audit log: `orbit audit list --reported` lists
them. A report is what the agent's process said, not proof of what happened,
and Orbit never acts on one. No audit listing, export or total includes
reports; `audit stats` prints their count on its own line. A call that runs
in the agent's process reserves nothing, so if that process ends first,
nothing is reported.

The audit log is host-wide too. The global `--workspace` selector does not
filter it; only `--workspace-id` does. Run an unscoped query as well: a
failure before Orbit resolved the workspace has no workspace ID.

Then narrow by run or tool. Filters combine, so drop one if a query returns
nothing.

```bash
WORKSPACE_ID='ws_replace_with_your_workspace_id'
orbit audit list --since 30m --workspace-id "$WORKSPACE_ID" \
  --run "$RUN_ID" --limit 100 --json
orbit audit list --since '2026-10-24T18:00:00Z' \
  --tool orbit.task.show --status failure --limit 100 --json
orbit audit stats --since 30m --tool orbit.task.show
```

- `--since` takes a duration or an RFC 3339 timestamp. There is no upper
  bound flag.
- Results are newest first, 100 rows by default. If you hit the limit, narrow
  the query before you draw conclusions.
- `--tool` takes the exact name from an event's `tool_name` field.
- `stats` accepts only `--since` and `--tool`.

For calls across machines, `audit list` also filters by `--caller-machine`,
`--process-machine`, `--transport local|ssh-mcp`, `--capability`,
`--origin-session`, `--mcp-call` and `--lease`. In an event, `role` is
authenticated; `self_reported_actor` is an unverified claim by the caller.

### Settle a call with no recorded outcome

Settle a call when `orbit audit stats` lists it as unresolved, or as having an
unknown step, and you have checked what the call did. Settling records your
finding in the audit log. Orbit does not run the call again.

List the calls. The text output shows unresolved calls under `Reserved calls`
and calls with an unknown step under `Calls with an unknown step`. The JSON
output holds them in `reservations` and `held_calls`:

```bash
orbit audit stats
orbit audit stats --json
```

Each line gives the call's time, tool and execution ID, and its target when it
has one. The steps under a call show what Orbit recorded before the call ended.
A step with no receipt does not show whether its change was made, so check the
change itself.

Then settle the call with the finding that matches what you found:

```bash
EXECUTION_ID='replace-with-the-execution-id'
orbit audit resolve "$EXECUTION_ID" --finding made \
  --note 'Checked the task record: the status change is present.'
```

| Finding | Use it when |
|---|---|
| `made` | The whole change was made. |
| `not-made` | None of the change was made. |
| `partial` | Part of the change was made. Name the part in `--note`. |

`--note` is required. Write what you checked to reach the finding.

- For a call with no recorded outcome, Orbit writes your finding as the call's
  final audit row. `made` writes a success row; `not-made` and `partial` write a
  failure row. For a call that completed with an unknown step, Orbit marks the
  call's existing row instead.
- `orbit audit show` prints the finding and your note, labelled as not observed
  by Orbit, so no reader mistakes it for a recorded outcome.
- A call that is already settled stays as it was. A second `resolve` reports
  the finding already recorded and changes nothing.

## Inspect and preserve the evidence

Take the numeric `id` from a list result:

```bash
EVENT_ID='replace-with-a-numeric-event-id'
mkdir -p .orbit/tmp/investigation
orbit audit show "$EVENT_ID" --json \
  > .orbit/tmp/investigation/event.json
orbit --workspace my-project run logs "$RUN_ID" --no-reconcile --json \
  > .orbit/tmp/investigation/run-logs.json
```

The event JSON holds arguments, error details and truncated output snippets
(`stdout_truncated`, `stderr_truncated`). The full output is in the run-log
JSON: each entry in `records` has a `step_id` and the `stdout` and `stderr`
text. Once Orbit reclaims a run's output, an audit snippet cannot replace it.

To save every audit event for a time window and tool:

```bash
orbit audit export --since 30m --tool orbit.task.show --format json \
  --output .orbit/tmp/investigation/audit.json
```

`export` writes JSON or CSV to `--output` and includes every match, not a
100-row sample. It filters only by `--since` and `--tool`; for a narrower
set, save an `audit list --json` result. Use a fresh output path, and check
the files for sensitive arguments and output before you share them.

## Inspect required-check failure classes

Use `orbit agent ci-failures` to review required-check failures recorded for
candidate heads. Each entry is one task, candidate head and failed check. The
class summarizes the cause the recorded evidence supports; inspect the
check and its evidence before deciding what to repair.

```bash
orbit agent ci-failures
orbit agent ci-failures --window 90d --until 7d --task ORB-12345
orbit agent ci-failures --window all --class unknown --json
```

The default window is `30d`. `--window` accepts `all` or a duration using
`m`, `h`, `d` or `w`; `--until` accepts an RFC 3339 instant or a duration ago.

With a duration window, the report selects failures recorded from
`until - window` up to, but not including, `until`. An explicit `--until`
is that exclusive upper cutoff: a failure recorded at or after it is not
selected. With `--window all` and an explicit `--until`, all records before
the cutoff are included.

When `--until` is omitted, there is no upper cutoff. The JSON report shows
`"until": null`, and the report can include a failure recorded after the
command started. The current time is used only to work out a duration
window's start (`now - window`) when `--until` is omitted. To request a
fixed cutoff, pass a nonfuture RFC 3339 instant, for example
`--until 2026-12-01T00:00:00Z`.
`--task` selects one task ID. `--class` selects the current class: `code`,
`flaky`,
`infrastructure` or `unknown`. These filters combine. The per-class counts
still cover every class in the selected window and task, even when `--class`
filters the listed records.

The text report is newest first and shows when the failure was recorded, the
task, current class, candidate head, check and error signature. If a class
changed later, the text shows the current class followed by its earlier
recorded class. Use `--json` to inspect the evidence behind a classification
and its audit trail:

- `head_sha`, `check`, `producing_run_id` and `signature` identify the
  candidate, check, Orbit run that produced the candidate and failure
  signature. `producing_run_id` can be null: a record may name no producing
  run. `pr_number` is present only when a pull request was recorded. A check
  is named as `workflow / job`, or by its check name when it is outside a
  workflow.
- `evidence` explains why the initial class was assigned. `class` is the
  current class, `recorded_class` is the initial class, and `landing_class`
  is the landing classification it came from.
- `changes` lists later class changes with their time, previous and current
  class, and the evidence for the change. Later evidence can upgrade an
  `unknown` class; an established class is not replaced.

Interpret the classes as follows:

| Class | Meaning |
|---|---|
| `code` | The failure cites a file changed by the candidate head, or that same head failed the same check again on a rerun. |
| `flaky` | The same head later passed the same check without a new commit. |
| `infrastructure` | The base fails the same check, a declared infrastructure signature or the runner or network failed the check, the provider stopped the job (`cancelled` or `timed_out`, classified from the conclusion without reading a log), or a configured dependency-handoff step failed under the log-free rule in [`workflow.ci_infrastructure_retry.handoff_steps`](/reference/config/): every failed check is answered by an unsuccessful workflow job, those jobs all belong to one run, and each unsuccessful job in that run has a failure conclusion and one failed step that matches a configured handoff step. When that rule does not apply, an ordinary workflow job failure is classified from its log, while a cancelled or timed-out job still takes the conclusion route without reading a log. For a record first written `infrastructure`, its `landing_class` is `inherited` or `transient` and its `evidence` names the cause. For a record upgraded from `unknown`, `landing_class` and `evidence` still describe the first record; the cause is in the upgrading `changes` entry's `evidence`. |
| `unknown` | The available evidence did not establish one of the other causes. |

The report is not the check log. Use the task, full head, check and, when
present, `pr_number` and `producing_run_id` to locate the corresponding
delivery and check results, then compare them with the JSON `evidence` and
`changes`. When `producing_run_id` is null, correlate the record by the
task, full head and check together, with `pr_number` where present; no
producing run is named to start from. An `unknown` class
means the cause is unresolved; it does not by itself show that the candidate
is at fault.

If the table ends with `not read: task history of ...`, those task histories
could not be read and their failures are not counted. JSON lists the same IDs
in `unreadable_tasks`. Treat the report as incomplete until you investigate
why those histories were unreadable and rerun the command; an empty result
does not establish that there were no failures.

## Check dashboard server health

If the dashboard does not respond, see its
[Troubleshooting guide](/how-to/dashboard/#troubleshooting) for the health
probes. A live server does not show that a provider or a delivery works; use
`orbit doctor providers` and the run evidence for that.

## Retention and destructive cleanup

History is finite. Save evidence before it ages out or you clean up.

- **Audit rows and output:** kept for `retention.audit_days`, 60 by default.
  Nothing is deleted until you run `orbit gc audit --confirm` or enable the
  `store-gc` [routine](/how-to/recurring-work/#2-turn-on-routines). Without `--confirm`, `orbit gc audit` only reports what
  it would delete.
- **Host log archives:** kept for seven days, or less when they exceed their
  size budget. `orbit log` reads the active log, not every archive.

```bash
orbit --workspace my-project config get retention.audit_days
orbit --workspace my-project gc audit
```

See [retention configuration](/reference/config/#settable-keys) for the
full policy.

`orbit audit prune` is a separate, manual deletion. It permanently deletes
host-wide audit rows older than the age you give. It has no preview and no
workspace filter, and it refuses without `--confirm`:

```bash
orbit audit prune --older-than 90d --confirm
```

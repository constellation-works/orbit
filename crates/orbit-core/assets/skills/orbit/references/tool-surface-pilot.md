# Tools: task-pilot dependencies and warnings

## Contents

- [Task-pilot dependencies and retries](#task-pilot-dependencies-and-retries)
- [Pilot-warning triage](#pilot-warning-triage)

## Task-pilot dependencies and retries

A task's `dependencies` may name a task in another workspace registered on
the same machine. Task-pilot apply never locks a foreign task in the local
store: it reads the dependency's status through the registered owner (the
lookup behind `resolved_dependencies`), and only a dependency that no
registered workspace holds fails as `task not found`. Use `relations`
(`related_to`) for a reference that should not gate readiness.

When a
pilot's approval fails deterministically after its assessment was applied,
the drain holds the task as `pilot_unresolved` for the operator instead of
piloting it again on every pass; edit the task or approve it to retry. In
a multi-task apply, one task's failure does not fail the other tasks'
applied results: the pipeline guard passes a partially applied apply as
held, and only the failed task is held.

Standalone scheduled discovery also
holds failed stale repilots for proposed and backlog tasks whose feasibility
rules or certified requirements changed. A selector-only repilot that fails on a
task-dependent outcome records no hold, and scheduled discovery selects the task
again while its warning or admission hold stands.

A later description or acceptance-criteria edit, a person's or agent session's
`context_files` edit, or an explicit repilot request, can retry; provider outages
and missing inspection crews do not create this task-dependent hold.

A person's or agent session's `context_files` edit on a proposed or backlog task
whose latest assessment holds a warning or an admission hold makes the task due
for a fresh pilot through an enabled task-pilot routine, subject to its eligibility
and execution holds. Zero-input preparation also selects it. A selector edit on a
clean assessment does not queue a pilot.

When automatic reassessment does not run, request one with `orbit.task.recover`
action `repilot` (from an agent session, raise it as an `orbit` act via
`orbit.decision` action `raise` instead of relaying `orbit task repilot <id>`)
or `orbit task repilot <id>` from an operator shell.

## Pilot-warning triage

`orbit_task_block_triage` (`orbit.task.block_triage`) serves pilot-warning
triage only. Over MCP it is opt-in in the operator profile (`--toolset
task-triage` or `machine.mcp.toolsets`); without MCP, call it through
`orbit tool run orbit.task.block_triage --input '<json>'`.

A blocked task is
decided by final recovery, which opens a decision request an operator answers,
so `subject: block` is refused with a message naming final recovery. The default
subject is `pilot_warning`: the actions read `proposed` tasks whose latest
task-pilot assessment holds promotion on warning findings.

`candidates` lists each held assessment that is not yet triaged and has no
operator decision, quoting its holding findings. `propose` opens a decision
card on a new `DecisionRequest` unless a plugin decision is already open: a
summary, two or three options with their consequences, and a recommendation
(an option approves the task, re-pilots it or rewrites a field).

It records one concise system comment headed `pilot_warning_triage`
(`disposition`, `outcome`, `by`, a `summary:` line, and a `decision: <id>` line,
or a notice that no pilot decision request was opened because a plugin decision
is already open on the task) plus a `pilot_warning_triaged` history marker,
which excludes that assessment afterwards.

The comment does not quote the holding findings or restate proposal options
or recommendation: findings stay on the assessment, while proposal options
and recommendation are carried by the `DecisionRequest` when one is opened.

`report` takes a required `reason` for the human action and an optional,
separate `summary`. When pilot triage opens a `DecisionRequest`, it stores the
trimmed, redacted reason in that request's `human_action` field.

The request and comment summary use the supplied, trimmed and redacted
summary; when it is omitted, they use the trimmed, redacted reason as a
fallback.

If any plugin decision is already open, triage opens no new pilot
`DecisionRequest` for either action, but still writes the comment and marker.

In that branch, the reason is not saved as a pilot request's `human_action`:
a separate summary leaves the report's action out of the pilot-triage record,
while an omitted summary makes it visible in the comment through the fallback.
Both actions refuse a task that no longer qualifies.
`requeue`, `resume_run`, `rerun_ci` and `friction_reported` are refused. A
pilot-warning triage never approves, promotes, clears the hold or edits any
other task field.

Inspection proof: a decision on a task that a live escalation triage run holds
must carry that run's proof, in three fields:

- `source_revision`: the commit the run pinned.
- `observed_revision`: `git rev-parse HEAD` in the run's inspection checkout.
- `observed_tree`: `git rev-parse 'HEAD^{tree}'` in the same checkout.

Core checks that `observed_revision` equals the pinned revision and that
`observed_tree` equals that revision's tree. In a non-Git workspace the run pins
no revision: pass `source_revision` as null and omit both observed values. A
missing or mismatched proof is refused, naming the run and the expected values,
and nothing is recorded. A proof passed on any other decision is checked the same
way.

# Lifecycle essentials

Normal delivery is `proposed → backlog → in-progress → review → done`.
Moving to `in-progress` requires a plan from every status except `backlog`;
starting `proposed`, `someday`, or `blocked` work also needs authorization.
Completion evidence applies to an ordinary move to `done`, which is reachable
only from `review`; approving a `review` task completes it without that check.

For tasks expected to land a change, moving from `review` to `done` requires
a landing record in the task's history, a linked pull request merged into its
landing branch, or a commit on that branch, as last fetched, that names the
task. Without that evidence, Orbit reports whether nothing landed or the
landing is unknown because the forge or the branch could not be read.

Land the change first. If the task lands nothing, close it with
`--lands-nothing <reason>` on `orbit task update` (`lands_nothing` on
`orbit.task.update`), including with `--approve` or `--force`. Task history
keeps the reason, and the field is refused when a landing is found. The
dashboard asks for landing confirmation only when the close preview reports
that nothing landed or the landing is unknown. Orbit records the confirmation
in task history.

Tasks tagged `no-diff-expected`, `orchestration`, `resident` or `act-request`,
a human crew's decision or act request, plugin requests, and tasks in a
workspace without a Git repository can close without landing evidence or a
reason. Orbit's own completions and answered decisions also skip this check.

The
lifecycle table does not reopen `done` or `archived`; file a regression as a
new task with a `regression_from` relation. An operator can restore them with
`orbit task update <id> --status <status> --force`, or take back their own
close from the dashboard with `POST /api/tasks/{id}/reopen` (which returns the
task to `review` and holds it for the operator until their next status change).

`orbit task archive <id>` and the UI archive action are not table moves:
they archive a task in any status, including `done` and `rejected`,
through internal authority. Both refuse to archive a task while a live local
run owns it. An operator can override the refusal with `orbit task archive
<id> --force` or the UI force action. Task history records the override as
`forced`.

The transition table governs `task update
--status` instead, which refuses an off-table move to `archived`.
`rejected` returns to `backlog` or
`in-progress`. Follow supported transitions and the assigned workflow.

A task assigned to a human crew
(`[crews.<name>] kind = "human"`) is operator work: the operator's own
`orbit task update --status` or dashboard status control sets any status from
`proposed` to `done` with no plan, review, completion evidence or `--force`,
and task history records it as a `forced` entry naming the human-crew bypass.

Agents and MCP stay on the normal lifecycle for that task. Leaving `done` or
`archived` still needs `--force`. Closing from `review` follows the shared
landing rules above, including the exceptions for work that can close without
a change.

When you need a person to choose between known options (sign-off, price, policy
fork), raise `orbit.decision` action `raise` on a human-crew task instead of a
free-text human task: a question, 2–4 options (one-line label and consequence,
one `recommended`), and an optional `topic` for an exact corpus rule.

When the operator action is an Orbit write a registered tool or script can
carry, attach concrete `acts` on the first `raise` (omit `task_id` for an
`act-request` holder) instead of asking in plain text or relaying a command;
see [Acts](tool-surface-decisions-acts.md).

An operator answers directly; precedent auto-answers only an exact current
operator-approved `auto` rule matching an offered option. Re-raising an
identical open question returns it unchanged. Answers record in history,
complete the task and unblock `blocked_by` dependents. Free text stays for
open-ended asks; raw history is not authority.

Only merged `current` rules with valid review dates and `depends_on` digests
may be cited; you cannot set `auto`. Carry lasting policy answers into the
owning doc, config or code in the unblocked PR.
Details: [Decisions](tool-surface-decisions.md#raising-a-decision).

When you work a task directly in an interactive session instead of through a
drain, set its `context_files` to the files the work will touch as you claim
it, and keep them current as the change grows. Drains schedule around a
task's `context_files`, so an interactive claim without them collides with
queued work.

Set the task's `crew` to the registered crew that actually does the work
(for example `opus`), replacing whatever filing assigned. Crew analytics
attribute outcomes by that field.
Tasks minted for delivery coverage (such as `delivery-code-review`) accept `automation-coverage.json` only from their own Orbit run; dispatch them with `orbit run ship <task-id>` instead of running them by hand.

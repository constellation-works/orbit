# Task fields: selectors, projections and listing

Contents:

- [Refused proposed pickup](#refused-proposed-pickup)
- [Context selectors](#context-selectors)
- [Task projections and delivery evidence](task-fields-delivery.md#task-projections-and-delivery-evidence)
- [Task lifecycle and listing](#task-lifecycle-and-listing)
- [Human CLI task update](#human-cli-task-update)
- [Duplicate recovery](#duplicate-recovery)

Use this when choosing task projections, editing context selectors, or setting
dependencies, relations or additional tool requirements.
The connected tool schema is authoritative for supported fields.

## Refused proposed pickup

Starting a proposed task records approval before the start. If the start fails
once approval has landed, the refusal reports the fresh task status and the
underlying reason. A backlog task can be selected by a drain: if it must not
start, promptly move it to `blocked`, then resolve the refusal before retrying.
If the status could not be read, inspect the task before taking further action.
A separate approval continues to authorize backlog admission on its own.

## Context selectors

`orbit.task.update` accepts `context_files` as an array of selectors on MCP.
The CLI also accepts a comma-separated string. A `context` input is refused;
the only field is `context_files`.

- Omitting `context_files` preserves the current list. Supplying it replaces
  the **whole list**, never appends.
- To extend the list, first read the durable `context_files` with
  `orbit.task.show`, then send the deduplicated union of **all existing
  selectors and the additions**. Re-read afterward to verify none were lost.
- `context_files: []` clears the list. A comma-only string such as `","`
  also clears it. An empty string is rejected by the tool; the human CLI's
  `--context ""` clears it. The string `"[]"` is a selector, not an empty
  list.
- Add only files, directories or symbols the task expects to modify or
  delete, or files it will create as described below. Do not add entries only
  for background reading. Prefer `symbol:path#name:kind` for existing
  symbols the change edits, else `file:path` or `dir:path` (see
  [Selector granularity](task-authoring-footprint.md#selector-granularity)); legacy
  raw paths are accepted and upgraded.
- Existence checks verify the filesystem anchor only; a `symbol:` name and
  kind are not looked up. A `symbol:` selector locks its whole file.
- Filing-time selector checks screen the registered checkout first, then a
  recognized caller worktree when needed; the caller worktree can supply an
  anchor not yet present in the registered checkout. If local checks leave an
  anchor missing or wrong-kind, the fetched `origin/<base>` tree is checked as a
  fallback and resolves it when it contains the expected file or directory kind.
  - Thus a wrong-kind result from either local checkout can resolve from the
    fetched tree; invalid selectors are rejected. This check reads the fetched
    ref's existing objects only; it never fetches, checks out or moves either
    checkout.

Without `allow_missing_context`, a newly submitted missing `file:` selector
whose parent directory exists gets an automatic creation grant for that exact
selector and a warning. A later replacement list retains an existing grant
while it keeps that selector; re-sending that selector needs no flag, and
omitting it revokes the grant.

`allow_missing_context: true` is an explicit grant for every missing selector
in the supplied list, including a file without an existing parent or a missing
directory selector. Review the full list before using it. Syntax, workspace
containment and file/directory kind checks still apply.

When a worker updates its own task from the run's linked worktree, the write
also accepts other missing selectors for that task. Selectors accepted only by
this owner-worker relaxation are returned as `context_files_unverified`; they
do not receive creation grants. A newly submitted missing file with an
existing parent still gets the automatic grant above. This fallback does not
authorize a target for another task or caller.

For the read → full-union update → verify command sequence, see
[Keep context_files current](task-execution-steps.md#step-4--implement-and-validate).

## Task lifecycle and listing

The `--status` values on `orbit task list`, `orbit task lint` and the
minted-task `--status` on `orbit auto-task add`/`update` name the same
lifecycle:

- `proposed` — awaiting human approval before entering the backlog.
- `backlog` — approved and queued for work; not yet started.
- `in-progress` — actively being worked on.
- `review` — implementation complete; awaiting review/merge.
- `done` — accepted and closed. Terminal: reopening requires a human
  operator to use `task update --force`, or `POST /api/tasks/{id}/reopen` to
  take back their own dashboard close (which returns it to `review` and holds
  it until their next status change).
- `blocked` — temporarily paused (waiting on a dependency or decision).
- `archived` — soft-deleted. Terminal: restoration requires a human
  operator to use `task update --force`.
- `rejected` — declined. Ordinary edits may return it to backlog or
  in-progress; other transitions require a human operator to use
  `task update --force`.
- `someday` — future-scoped, wanted but not yet actionable; agents skip
  someday tasks.

`orbit task list` ordering: with no `--status`, tasks of every status are
listed with non-terminal tasks first and terminal tasks after, each group
newest first; an explicit `--status` filter is newest first. `--limit`
(default 50, at least 1) caps the rows; `total` counts all matching tasks
and `truncated` reports whether the limit omitted any.

`--scheduled`
keeps only future `not_before` schedules, soonest first, including
proposed tasks. `--path` keeps tasks whose `context_files` selectors
apply to the path (`file:`, `dir:`, `symbol:` and bare paths, with
bidirectional containment: a directory matches every selector under it).
`--all` is a deprecated no-op, accepted and ignored.

`orbit.task.eligible` (`orbit task eligible`) lists `backlog` and `proposed`
tasks that can be picked up without colliding with work in flight, as
`{tasks, total, truncated[, conflicting]}`. A task is eligible when its
context-file lock surface overlaps no `in-progress` or `review` task's surface,
decided by the same lock code automatic dispatch uses; no other gate applies
(dependencies, complexity, groups, crew and overlap between candidates are not
checked). Read-only.

`orbit.task.lint` (`orbit task lint`) checks one task (or sweeps active tasks or
those in `--status` when `id` is omitted) for stale paths, vague acceptance
criteria and stale repository names; `--restore-pruned` (`restore_pruned`)
re-declares `context_files` selectors recorded in task history by an earlier
prune (without it nothing is written).

## Human CLI task update

`orbit task update -h` keeps one line per flag; these are the rules behind
them. The fields in [`task-fields-relations.md`](task-fields-relations.md),
[`task-fields-tools.md`](task-fields-tools.md) and
[`task-fields-placement.md`](task-fields-placement.md) apply to the CLI flags of the same name.

- `--approve` takes the task's next approval step: `proposed` -> `backlog`, or
  `review` -> `done`. The transition is chosen from the current status, so it
  cannot be combined with field edits or an explicit `--status`; `--note` is
  recorded on that status history entry.
- When a task is expected to land a change, moving it from `review` to `done`
  requires a landing record in its history, a linked pull request merged into
  its landing branch, or a commit on that branch, as last fetched, that names
  the task. Without that evidence, Orbit reports whether nothing landed or the
  landing is unknown because the forge or the branch could not be read.
  - Land the change first. If the task lands nothing, give the reason with
    `--lands-nothing <reason>` (`lands_nothing` on `orbit.task.update`); it also
    goes with `--approve` and `--force`, and task history keeps it.
  - See the [shared landing rules](lifecycle-essentials.md) for tasks that can
    close without a landing or reason, including `no-diff-expected` tasks, a
    human crew's decision or act request, and workspaces without a Git
    repository.
  - A guarded review with `complete` and `orbit task recover-claim --status
    done` take no reason. Record the verdict without `complete`, or recover the
    claim to `review`, then close the task with the reason.
  - The dashboard asks for landing confirmation only when its close preview
    reports that nothing landed or the landing is unknown. Orbit records the
    confirmation in task history.
- `--status` on a task assigned to a human crew takes any status directly, with
  no plan, evidence or review and no `--force`; task history records it as a
  human-crew bypass. Closing from `review` follows the shared landing rules
  above. Leaving `done` or `archived` needs `--force`. For a target other than
  `done`, a run-owned refusal can be retried with `--force`; the dashboard asks
  before retrying.
  - That retry records a normal `forced` event, without the human-crew bypass
    note. Completion to `done` has a separate guard: even with `--force`, it is
    refused while a linked run or recorded child has a verified live owner. Stop
    that owner before completing.
- `--force` applies `--status` even when the task lifecycle refuses the
  transition (for example reopening a `done` task). It is a human-operator
  override, recorded in task history as `forced`; `orbit.task.update` refuses
  `force`.
- `--discard-candidate` discards the candidate the last failed run preserved,
  so the next run implements fresh instead of resuming it. Combine it with
  `--status backlog` to requeue.
- `--force` and `--discard-candidate` are operator only: a person's own
  terminal, or `ORBIT_OPERATOR=1` outside any agent run. A command that names an
  agent or a model, or that nothing identifies, gets `capability_denied` and
  writes nothing. An agent asks the operator.
- `--delivery-pr <number>` with `--delivery-head <full commit>` links a pull
  request opened by hand as the task's delivery, alone or with
  `--status review`. `orbit.task.update` takes the same `delivery_pr` and
  `delivery_head`; `delivery_reading` records where that head's reading is.
- Only an operator may link (their own command, or a session served with
  `orbit mcp serve --operator`), or, where the owner host sets
  `machine.delivery.agent_link`, an agent session that reports its agent and
  model, which gains nothing else. Any other caller gets `capability_denied`.
- A session's link is no review and never replaces an operator's.
- Only a link the operator writes in their own name answers a matching `completion.hold`
  rule; a session link written by an agent, even from an `orbit mcp serve --operator`
  session, approves no rule and does not replace the operator's own link of the same head.
- Its merge
  closes the task only when the link was written while the pull request was
  open (else `not_approved`), and no `completion.hold` rule, task hold, open
  decision or missing required review stands (else `approval_insufficient`).
- An update that links cannot also set the description, acceptance criteria or
  `job_run_id`, or attach artifacts: Orbit refuses it and writes nothing. Make
  that change first, then link in a second update.
- An operator session must identify its agent to link: one that names none
  gets `policy_denied`, since its link could not be attributed.
- A link needs the task `blocked`, `in-progress` or `review`, no live run or
  claim, no delivery Orbit recorded, and the forge reporting that pull request
  at exactly that head, targeting the task's delivery branch. The owner sweep
  and `orbit task settle-merged` then complete the task from a merge of
  exactly that head with passing required checks. A link is not a review: a
  required Orbit review must still cover the merged head.
- `--tag` replaces the list. `os:linux`, `os:macos` or `os:windows` limits
  which host OS may run the task from its next admission; any other `os:`
  value is rejected. `--allow-drop-system-tags` permits a replacement that
  drops a system identity tag (`ci-failure:*`).
- `--granted-tools` is accepted only before the task's next attempt is
  dispatched; see [`granted_tools`](task-fields-tools.md).
- `--context` replaces the whole list and `--context ""` clears it; repeat or
  comma-separate selectors, and to extend send every existing selector plus
  the new ones. `--allow-missing-context` records creation intent per missing
  selector. Both follow [Context selectors](#context-selectors).
- `--not-before` and `--clear-not-before` follow [`not_before`](task-fields-placement.md).

## Duplicate recovery

If a creation reply was lost, inspect existing tasks before repeating the write.
For a confirmed duplicate, use the advertised terminal disposition supported by
this server and record the canonical task ID. Do not invent a `cancelled` task
status, force a transition, or assume deletion/rejection is exposed to agents.

Task projections and delivery evidence are in [task-fields-delivery.md](task-fields-delivery.md).

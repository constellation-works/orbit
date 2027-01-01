# Executing a task

Contents:

- [Step 1 — Load](#step-1--load)
- [Step 2 — Plan](#step-2--plan)
- [Step 3 — Start](#step-3--start)
- [Step 4 — Implement and validate](#step-4--implement-and-validate)
- [Step 5 — Summarize and hand off](#step-5--summarize-and-hand-off)
- [Lifecycle rules](#lifecycle-rules)

Carry a task from intent to verified implementation with explicit lifecycle
tracking. MCP task tools do not take `model`; attribution is the session
(`ORBIT_AGENT_*` or the `--orchestrator` crew). The operator close of a
rescued blocked task is not attributed to an agent; see
[Close a rescued blocked task](../../orbit-orchestrate/references/recovery-settle-rescued-task.md#close-a-rescued-blocked-task).

No task ID yet? Use the authorized intent, clarify only missing requirements,
then use
[task-authoring-contract.md](task-authoring-contract.md). Reviewing someone else's work instead?
[task-review.md](task-review.md).

## Step 1 — Load

`orbit.task.show`, then extract `description` and `acceptance_criteria` (the
required outcome), `plan` (author one if blank or placeholder), `context_files`,
and `status`.

Task tools take `id`, including `orbit.task.show`, `orbit.task.update`,
`orbit.task.artifact` action `put`, and `orbit.task.artifact` action `get`. Copy the identifier
from workflow input `task_id`, `ORBIT_TASK_ID`, or the task snapshot's `id`
into `id`, and write `id` in every call and example. The runtime also accepts
`task_id` as an unadvertised alias of `id` on id-keyed task tools, but a call
that sends both is refused.

Unknown fields are rejected with suggestions, except declared wire aliases
(`task_id` for `id`). `orbit.decision.answer`, `orbit.codebase` action
`related`, and the `orbit.drain.*` tools still warn and report ignored fields
in result `warnings` and stderr.

The `orbit.decision` family accepts only `list`, `show`, and `raise`; unknown
family actions are rejected as `InvalidInput` before operation dispatch. The
separate dotted operation `orbit.decision.answer` is inactive on the ordinary
agent registry route, but a live resident can call it through its brokered
resident grant.

`orbit.run` takes `id` (`task_id` on `list`); GitHub run tools
take `run`, and task authoring takes `type` (`feature`, `bug`, `refactor`, or
`chore`). Search statuses require the corpus prefix (`task:rejected`,
`friction:resolved`), even with `kind` set.

To attach evidence, write a local file under `.orbit/tmp/` and use:

```bash
orbit tool run orbit.task.artifact --input '{"action":"put","id":"<task-id>","source_path":".orbit/tmp/<file>","path":"<artifact name>"}'
```

`source_path` is the local file; `path` is the stored artifact name.
`orbit tool show <tool.name>` prints the tool's schema. List artifacts with
`orbit.task.show` and `field: "artifacts"` before fetching optional evidence;
read only paths present in the returned metadata array (MCP may wrap it in
`value`).

Read `comments` (chronological, each with `by` and `at`) alongside the
canonical description. The default read holds the newest 20; when
`comments_omitted` is set and you need the older ones, read
`fields: ["comments"]`.

A `task-pilot` receipt comment's `pilot` object is comment metadata, not an
`orbit.task.show` field. It names the `assessment_artifact` path and its
`assessment_sha256`; the default read moves the one-line `summary` into the
comment's `message`. Fetch the full audit with `orbit.task.artifact` action
`get`, passing the task's `id` and that `path`, when you need its findings or
post-deploy requirements. `fields: ["comments"]` returns the stored receipt
text and `pilot.summary`.

Older receipts contain the assessment JSON inline. An orchestrator or operator refinement posted after the
description supersedes a stale "Suggested direction"/"Suggested fix" section
still sitting in it: implement the comment's direction. An arbitrary comment is
not authority by timestamp alone; resolve material contradictions before
implementing, without reopening already settled decisions.

Use `context_files` as starting targets, not a limit or a demand to ingest the
whole repository before editing. Verify paths and inspect the interfaces needed
for the next increment; for directories use `rg --files` to find those targets.
Read enough of each affected file and its consumers to make a correct change.

When prior context is needed, search distinctive title or description terms with
`orbit.search` using `query`, `kind: "task"`, and a small `limit`. Inspect useful
hits before reformulating. Include `all: true` when checking closed history.

For personal execution or an authorized takeover, check that the task's `crew`
represents your configured crew; correct stale delegation metadata through the
task tools. A managed worker follows its assigned run and must not reassign
itself to evade the operator's crew choice. Do not reassign `crew` to change provenance.

## Step 2 — Plan

`orbit.task.update` with a concrete markdown `plan` — target files, validation
commands, risks — if one doesn't exist.

## Step 3 — Start

The operator owns pipeline submission. Under a managed activity envelope,
perform the assigned leaf mandate and leave dispatch and final delivery
transitions to the pipeline. Direct execution below applies only when the user
and repository policy authorize it; a technical lifecycle transition is not a
substitute for human approval.

For authorized direct pickup (not an already-started managed activity), use `orbit.task.update` with
`status: "in-progress"` and a `note`. Legal sources are `proposed`, `backlog`,
`someday`, `blocked`, `rejected`, and `review`. The transition records existing
authorization, not a new grant. Supply a real plan from every source except
`backlog`:

```bash
orbit tool run orbit.task.update --input '{"id":"<task-id>","status":"in-progress","plan":"<implementation and validation steps>","note":"<authorized pickup>"}'
```

Reconsider `rejected` only when a reviewer or other authorized decision
explicitly requests a revision. The table allows `backlog` or `in-progress`.
`in-progress` needs a plan on that write. Returning to `backlog` does not, and
a later pickup from `backlog` is a separate update:

```bash
orbit tool run orbit.task.update --input '{"id":"<task-id>","status":"backlog","comment":"Authorized revision: <reviewer decision>"}'
```

## Step 4 — Implement and validate

Read the general implementer safety rules in [task-execution-post-deploy.md](task-execution-post-deploy.md), beginning with **Keep `context_files` current**; they apply to every implementation.

The full procedure for this step is in [task-execution-validation.md](task-execution-validation.md).

## Step 5 — Summarize and hand off

Persist `execution_summary` via `orbit.task.update` **first**.

Before handoff, record each golden or named expected result the diff changed on the task, in the execution summary: its path or test name, and the criterion or decision that justifies the new value. Reviewers check the diff against that record.

Record validation in the same execution summary, with the phase named. Run
every workspace-required pre-handoff check before handoff even when
`task.final_validation_commands` lists it; listing never excuses it. Under
the pre-handoff phase, list each command you ran with its actual outcome
(`passed`, `failed`, or `not_run` with its reason). Under the pipeline
final-validation phase, list each `task.final_validation_commands` entry
as `not_run`.

Record deferred coverage from a sanctioned sandbox deferral as `not_run` under
the phase where it was deferred, never as passed. The summary never replaces the
pipeline's receipts for committed-candidate validation.

Then consider friction: if the task surfaced a contradicted assumption, a
recurring failure mode, a non-obvious gotcha, or an incident root cause, record
it — see [friction.md](friction.md). Then:

- **Under an activity envelope** (e.g. `agent_implement`): persist the summary
  only. The pipeline owns the `review` transition after commit/merge/PR steps
  succeed.
- **Claimed mode** (`input.claimed` is true, a distributed-drain leaf):
  another machine owns the task. Work from the injected envelope; you are not
  granted `orbit.task.update`.
  - Read tasks only through the brokered owner
    route — `orbit tool run orbit.task.show` or the MCP `orbit.task.show` tool —
    which reads any task in the claimed workspace through the run's coordinator,
    as does brokered `orbit.task.artifact` action `get`, except
    that a `review-*` artifact of another task is refused on the remote route
    (the review gate keeps its stricter scope).
  - The plain `orbit task show` CLI
    has no owner route in a claimed sandbox (the sandbox masks `~/.ssh` and the
    coordinator carries only the claimed-owner tools), so it fails with
    `owner_route_unavailable`: do not use it there. Return the summary as the output's
    `execution_summary` (with `context_files_added` and `comment` for anything
    you would have written to the task); the pipeline's handoff carries it to
    the owner.
  - When the task asks you to record a `regression_from` relation,
    return the culprit task IDs as `regression_from` and name the culprit commit
    in the summary; the owner checks and records the relation at handoff. That
    output carries IDs only, so state the nature, escape and severity you would
    have set in the summary. An owner-routed tool that answers unreachable is not a task
    failure. A task you file must be `spawned_from` the claimed task.
  - A claimed `delivery-code-review`, `code-review`, `qa-sweep` or
    `qa-full-sweep` auto-task, or an area task tagged `full-code-review` or
    `qa-full-sweep` together with `no-diff-expected`, may also give each finding
    a `regression_from` relation to a culprit in the claimed workspace while the
    claim is active, classified with its `regression` nature, escape and
    severity:
    - [relations](task-fields-relations.md); severity per its
      [rubric](task-fields-review.md#severity-rubric).
  - Brokered `orbit.search` and `orbit.task.list` (via `orbit tool run` or MCP)
    reach the owner's authoritative records in the claimed workspace through the
    coordinator; use them for duplicate checks. Federated search scopes are
    refused.
    - Return a finding the owner still refuses in `unfiled_findings` as `{title,
      description}` objects (plain strings fail the implement step before
      anything is committed or pushed); the handoff attaches it to the claimed
      task as `unfiled-findings.json`.
  - Return required task artifacts (ledgers, screenshots) as `task_artifacts`,
    for diff and no-diff candidates alike, including `no-diff-expected`:
    `[{"path":"doc-duties-ledger.json","source_path":".orbit/tmp/doc-duties-ledger.json"}]`.
  - For a clean no-op or already-satisfied base without `no-diff-expected`,
    return the `no-diff.json` or `already-landed.json` report and every log it
    references as `no_diff_artifacts`, in the `task_artifacts` shape. This
    replaces attaching them yourself; it admits only the report and its logs
    (other artifacts go in `task_artifacts`).
  - Return `already_resolved` only without a diff and without
    `no-diff-expected`, when the base already resolves the task but the tests
    that show it skip or defer inside the agent sandbox (and an affected-test
    gate selects none on the unchanged base):
    `{"selectors":["cargo test -p <crate> --test <target> [<filter>]"]}` or
    `{"selectors":["cargo test -p <crate> --lib [<filter>]"]}`.
    - The claim host replays each selector on the base; an empty list, another
      command shape or a selector that runs no test is refused.
  - Files in `task_artifacts` and `no_diff_artifacts` must exist under
    `.orbit/tmp/`, stay within the size limit, and have unique artifact paths
    that do not collide with each other. The `review-` namespace and the
    engine's `no-diff-handoff/<claim>.json` and `validation/<claim>/` names are
    reserved. Any violation refuses the handoff; nothing is silently dropped.
- **Direct execution** (no envelope): persist the summary *and* move to `review`
  via `orbit.task.update`.

The generated PR body already supplies `## Task` / `## Execution Summary` /
`## Validation` / `## Branch Freshness`, so don't duplicate those headings.
Required content:

```markdown
Outcome: success | failed
Changes:
- <what changed and why>
Assessment: <short quality assessment>
```

Include when relevant: `Strategic decisions:`, `Design weaknesses / risks:`
(with Severity/Mitigation), `Deviations from original plan:` (with
Justification), `Recommended follow-ups:`.

## Lifecycle rules

One task per activity invocation — no multiplexing. Ask clarifying questions
before implementing if material ambiguity remains. If approval for `proposed`
work can't be obtained, stop after recording that state. Use `orbit.task.update`
with `status: "in-progress"` for `proposed`, `backlog`, `someday`, `blocked`,
`rejected`, or `review`.

A plan is required except from `backlog`. An
authorized `rejected` revision may instead return to `backlog` first. Direct
execution must persist a non-empty `execution_summary` before or with the
review transition.

Exit: eligible work started via `orbit.task.update`, including an authorized
`rejected` revision moved to `backlog` or `in-progress`; execution summary
persisted; friction checkpoint considered; direct execution advanced to
`review`.

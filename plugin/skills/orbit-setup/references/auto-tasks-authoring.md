# Auto-tasks: authoring a definition

## Contents

- [Prerequisites](#prerequisites)
- [Creating one](#creating-one)
- [Minted tasks inherit template complexity](#minted-tasks-inherit-template-complexity)
- [Dedupe is the important field](#dedupe-is-the-important-field)
- [Skipping a tick when nothing landed](#skipping-a-tick-when-nothing-landed)
- [Proving a job step with a completion contract](#proving-a-job-step-with-a-completion-contract)
- [Skipping a tick when nothing is blocked](#skipping-a-tick-when-nothing-is-blocked)
- [Writing the body](#writing-the-body)
- [Scheduling notes](#scheduling-notes)

An auto-task is a definition that **mints a task** on its own schedule. The host
clock tick evaluates every definition in each registered owner checkout, so a
new recurring chore is a YAML file, never new code or a routine.

Use an auto-task for recurring *work someone should do* (QA sweep, dependency
audit, stale-branch review, doc validation); use a
[routine](automation-scheduler.md) for *a pipeline to run*.

## Prerequisites

Definitions fire when their `enabled` switch is on and the host clock is
enabled ([automation-scheduler.md](automation-scheduler.md)). No scheduler
routine or job is required.

## Creating one

```bash
orbit auto-task add \
  --name dependency-audit \
  --description "Weekly check for outdated or vulnerable dependencies" \
  --cron "0 9 * * 1" \
  --title "Audit dependencies" \
  --body "<the instruction the executing agent receives>" \
  --acceptance-criteria "Every outdated dependency is either upgraded or has a filed exception" \
  --acceptance-criteria "The audit command and its output are recorded in the execution summary" \
  --type chore \
  --tag dependency-audit \
  --required-tools github.run.list \
  --priority medium \
  --complexity medium
```

Definitions land in `.orbit/auto_tasks/<name>.yaml`. `.orbit/` is git-ignored
per-user checkout state, so no PR reviews it; read it back with
`orbit auto-task show <name>` before enabling.

| Flag | Notes |
|---|---|
| `--name` | Unique in the workspace; lowercase alphanumeric plus `-`/`_`. |
| `--cron` / `--every-minutes` / `--deliveries-landed` | Mutually exclusive; `add` requires exactly one. Cron is 5-field, host-local time. `--deliveries-landed` takes the delivery-trigger JSON. |
| `--title` / `--body` | The minted task's title and description. `--description` is this definition's own description, not the minted tasks'. |
| `--acceptance-criteria` | Repeatable; every minted task's acceptance criteria. Write them as observably as for a hand-authored task. `--criterion` is an accepted alias. |
| `--type` | `feature`, `bug`, `refactor`, `chore`. Defaults to `chore`. |
| `--tag` | Repeatable; set it, since tags find the minted tasks later. A provenance tag is added automatically. |
| `--required-tools` | Repeatable exact canonical tool name; alias `--required-tool`. Scheduled fires and manual `mint` copy the normalized list onto each task. |
| `--complexity` | Optional: `low`, `medium`, `hard` or `xhard`, copied to every minted task. |
| `--status` | Template status. The serialized default is `backlog`, but at mint a `backlog` template becomes `proposed` unless the normalized minted tags include `no-diff-expected`; explicit non-`backlog` statuses are preserved. So implementation mints enter `proposed` and need approval before becoming shippable. |
| `--crew` | Crew override for minted tasks. |
| `--granted-tools` | Operator only. Exact canonical tool names granted to every minted task (its `granted_tools`); see [Granting tools to every minted task](auto-tasks-managing.md#granting-tools-to-every-minted-task). Alias `--granted-tool`. |
| `--dedupe` | `skip-if-open` (default) or `always`; `skip_if_open` is also accepted. The definition file, JSON document and `show` print the canonical `skip_if_open` / `always` token. |

## Minted tasks inherit template complexity

`template.complexity` (or `--complexity`) of `low`, `medium`, `hard` or `xhard`
gives every minted task an explicit assessment. It round-trips through the
definition YAML, list/show surfaces, and scheduled and manual minting, and lets
automatic crew selection use the matching `workflow.*_complexity_crews` pool
when no template crew overrides it.

Definitions may omit `complexity`; they stay valid and mint the explicit
non-answer `unassessed` rather than silently `medium`. `unassessed`
round-trips through task persistence, but human and agent
`task.add`/`task.update` accept only assessed values (`low`, `medium`, `hard`,
`xhard`): they can assess such a task but not re-clear it. Updates that omit
complexity still succeed. An omitted template falls through to the default crew,
since there is no `unassessed` complexity pool.

## Dedupe is the important field

`skip-if-open` skips the fire while a previously minted instance is open.
Without it a stalled backlog gains an identical task every cycle (a weekly chore
nobody picks up becomes fifty copies a year). Choose `always` only when each
instance is independent of the last.

## Skipping a tick when nothing landed

`dedupe` cannot tell whether there is work. A sweep over what landed on an
integration branch has nothing to do while that branch is quiet, yet still boots
a worktree and agent. The optional `skip_if_unchanged` block (definition-file
field, edited in YAML, no CLI flag) suppresses that mint:

```yaml
skip_if_unchanged:
  ref: agent-main                      # integration branch whose tip is compared
  cursor:
    tags: [code-review, no-diff-expected, auto-task:code-review]
    legacy_tags: [code-review-sweep, no-diff-expected]
```

The scheduler resolves the ref's tip, finds the newest `done` chore carrying
every tag in `cursor.tags` (falling back to `legacy_tags` only when the current
tags select nothing), and reads that sweep's `sweep-cursor.json` artifact,
`{"schema_version":1,"ref":"<branch>","cursor":"<commit SHA>"}`, which the
sweep's template must write.

If the cursor covers the tip, the tick skips without consuming its slot, so the
first new commit fires the pending occurrence. `orbit clock tick` reports the
skip and the cursor keeps it, so `orbit auto-task show <name>` and the dashboard
show the reason and both SHAs.

It **fails open**: no completed sweep, a missing or malformed cursor, an
unresolvable ref or commit, or any probe failure mints as before and records
why.

Include the definition's `auto-task:<name>` provenance tag in `cursor.tags`:
only its minted tasks carry it, so a hand-filed chore sharing the other tags
can never become the cursor task.

The shipped `code-review`, `qa-sweep` and `qa-full-sweep` defaults carry the
block against the workspace's base branch. Delivery-triggered definitions never
fire on a quiet tree and do not need it.

## Proving a job step with a completion contract

A definition may declare `completion` (definition-file field) so a job step
requires more than a `done` task; without it nothing changes. The job checker
accepts only contracts in its result-contract registry; `release-readiness/v1`
is currently the only one.

```yaml
completion:
  contract: release-readiness/v1 # the job step's require_result
  adapter: my-adapter            # a granted script, .orbit/resources/scripts/my-adapter.yaml
  form: my-form                  # passed to the adapter
  evidence_artifact: readiness-evidence.json
  max_age_minutes: 1440
  read_task_tags: []             # tagged tasks the adapter may read
  evidence_instructions: |
    What this workspace's run must leave.
```

Orbit adds the required evidence binding to the minted task's description. When
the task finishes, Orbit compares the evidence with its own records of task,
run, definition digest, source revision and completion time; the workspace
adapter then reads the evidence on stdin and answers `passed`, `blocked` or
`unavailable`. Only `passed` is accepted; the task's final message is never
read.

Anything else, including a missing grant, a stale source or a blocked verdict,
holds the step until its expiry. Before a later step mints, each earlier
accepted result is rechecked for exact source and age, even after a checkpoint.
A probe that succeeded without doing the contract's work answers `blocked` and
adds nothing to accepted-result history.

`orbit automation explain job:<name> --json` shows each step's contract, adapter
grant and latest accepted result, and distinguishes a missing history from an
unreadable one. `orbit script grant <name>` is the owner's decision; Orbit never
grants on its own.

## Skipping a tick when nothing is blocked

`skip_unless_blocked_candidates: true` (definition-file field) mints only when
at least one blocked task's current block episode awaits triage, by the rule
final recovery's [block handling](automation-built-in.md#what-a-block-gets-mechanical-steps-a-recheck-then-a-decision-card)
uses. Otherwise the tick skips with reason `no_blocked_candidates` and a detail
naming how many blocked tasks it read.

The skip is reported and kept on the cursor like a `skip_if_unchanged` skip;
`orbit auto-task show <name>` displays the precondition and last skip. It fails
open: a probe that cannot read blocked tasks mints and records why. No shipped
default carries it; the retired `blocked-task-triage` auto-task did, and final
recovery now decides blocked tasks
([automation-built-in.md](automation-built-in.md#what-a-block-gets-mechanical-steps-a-recheck-then-a-decision-card)).

## Writing the body

The body is the executing agent's whole brief: no conversation, no clarifying
questions, no memory of why the definition exists. So:

- State what durable output counts as success. If the deliverable is filed tasks
  or resolved records, say so; narrative output is advisory.
- Name the exact commands and tool surfaces, especially where a plausible wrong
  path exists (editing a file instead of calling a tool).
- Say what a clean no-op is: a chore that finds nothing should succeed, not fail
  or invent work.
- Require a dedupe check against existing tasks before filing anything.

## Scheduling notes

The host tick runs minutely by default, so each definition's cron governs its
cadence. Catch-up collapses: a machine asleep through six firings mints once.
Per-definition cursors and their sidecar lock make evaluation idempotent and
single-flight within the workspace.

`orbit clock tick` and the dashboard auto-task panel report fires; the minted
task is the durable record. Evaluation creates no scheduler job run.

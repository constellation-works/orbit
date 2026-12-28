---
title: Auto-task YAML
description: "Fields, defaults and examples for auto-task definitions."
reader: "An operator writing a scheduling definition."
question: "What can I put in an auto-task file?"
---

An auto-task file defines a schedule and a template for the tasks it files.

## Auto-task definitions

Create one with `orbit auto-task add`, or write the file and read it back with `orbit auto-task show <name>`. This definition files one chore each Monday at 09:00 once you set `enabled: true`:

```yaml
schemaVersion: 1
name: weekly-dep-audit
description: Weekly check for outdated dependencies.
enabled: false
schedule:
  cron: "0 9 * * 1"
template:
  title: Audit outdated dependencies
  description: Audit the lockfile for known advisories.
  acceptance_criteria:
    - List outdated packages and their latest versions.
  tags:
    - maintenance
  required_tools:
    - github.run.list
  context_files:
    - file:package.json
  complexity: medium
dedupe: skip_if_open
```

| Field | Default | Meaning |
|---|---|---|
| `schemaVersion` | Required | `1`. |
| `name` | Required | The definition name. |
| `description` | Empty | Free text. |
| `enabled` | `true` | Whether the clock fires it. |
| `schedule` | Required | See [One schedule](#one-schedule). |
| `template` | Required | See [Template fields](#template-fields). |
| `dedupe` | `skip_if_open` | See [Dedupe](#dedupe). |
| `skip_if_unchanged`, `skip_unless_blocked_candidates` | None, `false` | See [Preconditions](#preconditions). |
| `completion` | None | See [Completion evidence](#completion-evidence). |
| `granted_tools` | None | Tools an operator grants every filed task. Set it with `orbit auto-task update --granted-tools`. |
| `created_by`, `created_at`, `updated_by`, `updated_at` | — | Written by Orbit. |

Every filed task also carries the tag `auto-task:<name>`.

### One schedule

`schedule` carries exactly one of these forms:

| Form | Meaning |
|---|---|
| `cron` | Five-field cron in the host's local time. |
| `every_minutes` | An integer from 1 through 525600. |
| `deliveries_landed` | Verified landings on a branch. See [Delivery triggers](/reference/scheduling-yaml/#delivery-triggers). |
| `condition` | A predicate over workspace state. See [Condition triggers](/reference/scheduling-yaml/#condition-triggers). |

```yaml
schedule:
  every_minutes: 60
```

`cron`, `every_minutes` and `deliveries_landed` take an optional `when` guard, and `cron` and `every_minutes` take `guard_miss`. See [Guard a schedule with `when`](/reference/scheduling-yaml/#guard-a-schedule-with-when).

A cron or interval definition that missed several slots files one make-up task.

### Template fields

| Field | Default | What it sets on each filed task |
|---|---|---|
| `title` | Required | Title. |
| `description` | Empty | Body. `--body` on the CLI. |
| `acceptance_criteria` | None | One string per criterion. `--acceptance-criteria`, repeatable. |
| `task_type` | `chore` | `feature`, `bug`, `refactor` or `chore`. `--type`. |
| `tags` | None | Extra tags. `--tag`, repeatable. |
| `required_tools` | None | Exact tool names copied onto the task. `--required-tools`. An unknown name, or one the implementing activity disallows beyond any grant, fails when the definition is saved. |
| `context_files` | None | Context selectors: `file:`, `dir:` or `symbol:`. No CLI flag. |
| `priority` | `medium` | `low`, `medium`, `high` or `critical`. |
| `complexity` | Omitted | `low`, `medium`, `hard` or `xhard`. Omit the key to leave the task unassessed. |
| `crew` | Omitted | Crew override. `--crew`. |
| `status` | `backlog` | Status of the filed task. `--status`. A `backlog` template files the task as `proposed` unless its tags include `no-diff-expected`. Other statuses are kept. |

### Dedupe

| Value | Meaning |
|---|---|
| `skip_if_open` | Default. A fire is skipped while a task this definition filed is still open: any status other than `done`, `archived`, `rejected` or `someday`. |
| `always` | Files a task even when an earlier one is open. |

On the CLI, `--dedupe` takes `skip-if-open` or `always`.

`orbit auto-task mint <name>` files one task now. It ignores the schedule, dedupe, `enabled` and preconditions, and does not move the next scheduled fire.

### Preconditions

A precondition skips a due fire when there is nothing to do. Both are file fields with no CLI flag. Editing either on a shipped definition makes the file your own: `orbit workspace sync` stops refreshing it.

When `orbit auto-task update` (or `orbit.auto_task` action `update`) changes a shipped definition from managed to forked, it prints the body fields that forked it, states that future Orbit releases no longer update the definition, and gives the restore command (`orbit auto-task delete <name> && orbit auto-task restore <name>`, which resets to the shipped default). JSON and tool responses include the same object under `forked` (`fields`, `effect`, `restore_command`). Settings-only edits, further edits of an existing fork, and edits of a shipped default `seeding.auto_tasks` leaves out stay silent, because `restore` would refuse the left-out default until the policy includes it again.

`skip_if_unchanged` skips while the branch tip is already covered by the last completed sweep:

```yaml
skip_if_unchanged:
  ref: main
  cursor:
    tags:
      - code-review
      - auto-task:code-review
    legacy_tags:
      - code-review-sweep
```

| Field | Meaning |
|---|---|
| `ref` | Required. The branch to compare. |
| `cursor.tags` | Required, at least one tag. The newest `done` chore that carries every tag is the last sweep. Include `auto-task:<name>` so a hand-filed chore cannot match. |
| `cursor.legacy_tags` | Consulted only when `tags` selects nothing, so a tag rename does not reset the cursor. |

That sweep must attach a `sweep-cursor.json` artifact whose `ref` equals `skip_if_unchanged.ref`:

```json
{"schema_version": 1, "ref": "main", "cursor": "<40- or 64-character commit id>"}
```

When the branch tip is that commit or an ancestor of it, the tick skips with reason `unchanged_since_last_sweep`. If the ref or cursor cannot be read, the tick files the task. The shipped `code-review`, `qa-sweep` and `qa-full-sweep` definitions use this block.

`skip_unless_blocked_candidates: true` files a task only when at least one blocked task has an unsettled block. Otherwise the tick skips with reason `no_blocked_candidates`.

### Completion evidence

`completion` declares the evidence a [job step](/reference/job-yaml/#auto-task-steps) must see before it accepts a task from this definition. The step's `require_result` must name the same contract. Without that match and a granted adapter, the step waits and files nothing.

```yaml
schemaVersion: 1
name: example-evidence-check
enabled: false
schedule:
  every_minutes: 60
template:
  title: Assemble evidence for the team check
  acceptance_criteria:
    - Attach the evidence files and the completion manifest.
completion:
  contract: release-readiness/v1
  adapter: evidence-check
  form: review-summary
  evidence_artifact: completion-evidence.json
  max_age_minutes: 1440
  read_task_tags:
    - qa-evidence
  evidence_instructions: Attach review.json.
```

| Field | Meaning |
|---|---|
| `contract` | Required. `release-readiness/v1` is the only value a job step can require. |
| `adapter` | Required. The name of the workspace script that judges the evidence. |
| `form` | Required. A label passed to the adapter and echoed back in its verdict. Orbit does not judge the label itself, but the label decides what the trusted input holds: `form: release-prep` and `form: security-review` load the pinned `trusted.release_survey` facts, and `form: security-review` also loads `trusted.security_baseline`; every other form leaves both null. |
| `evidence_artifact` | Required. Relative path of the manifest the task must attach. |
| `max_age_minutes` | Required, positive. How long a later step may rely on an accepted result. |
| `read_task_tags` | Optional. Tags whose tasks the owner reads back for the adapter. |
| `evidence_instructions` | Optional. What the evidence must hold, added to the task a job step files. |

**The adapter.** Write a [script manifest](/reference/job-scripts/#script-manifest) at `.orbit/resources/scripts/evidence-check.yaml`, then grant it on the workspace owner with `orbit script grant evidence-check`. An absent, stale or ungranted adapter holds the step. Orbit sends the adapter one JSON object on stdin:

| Key | Holds |
|---|---|
| `schema_version`, `contract`, `form` | `1` and the definition's contract and form. |
| `trusted` | Owner-recorded `workspace_id`, `definition`, `definition_digest`, `task_id`, `run_id`, `source_revision`, `completed_at`, `execution_machine`, `release_survey`, `security_baseline` and `artifact_authority`. |
| `evidence.manifest` | The task's candidate manifest, shown below. |
| `evidence.artifacts` | Per listed path: its `sha256` and `json`, the parsed value or `null` when the bytes are not JSON. |
| `tasks` | Owner-verified task facts under `bound`, `spawned`, `tagged` and `referenced`. |

`trusted.artifact_authority` holds one entry per listed evidence path that the owner stamped with a trusted writer class: `system` for Orbit's own machinery, or `operator` for a human operator surface outside any agent run. Each entry carries that `writer` class and the `sha256` digest it covers. An agent-attached artifact has no entry, whatever its content claims. Evidence content cannot authenticate itself, so validate provenance against these entries rather than against producer fields inside the evidence.

`trusted.release_survey` holds pinned survey facts when `form` is `release-prep` or `security-review`: `latest_tag`, `latest_tag_revision`, the pinned revision as `head`, the surveyed commit SHAs (`commits`), and the `breaking` classification from owner task records, all read from Git at the pinned revision and the owner's task board without consulting candidate evidence. For every other form it is null.

`trusted.security_baseline` holds the prior accepted review when `form` is `security-review` (`kind`, `revision`, `task_id`, `related` and `commits` since that revision), or null when no prior accepted result exists or for any other form.

**The task.** The job step adds a **Required evidence** block to its task with the binding values. Before finishing, the agent attaches the evidence files and then this manifest, at the `evidence_artifact` path, with `orbit.task.artifact` action `put`:

```json
{
  "schema_version": 1,
  "contract": "release-readiness/v1",
  "binding": {
    "workspace_id": "<from Required evidence>",
    "definition": "example-evidence-check",
    "definition_digest": "<from Required evidence>",
    "task_id": "<this task id>",
    "run_id": "<this run id>",
    "source_revision": "<from Required evidence>"
  },
  "artifacts": [
    {"path": "review.json", "sha256": "<sha256 of the exact file bytes>"}
  ],
  "task_refs": []
}
```

Copy the six binding values exactly. List at least one evidence file in `artifacts`, not the manifest itself. Do not add `status` or `completed_at`.

**The verdict.** The adapter prints one JSON verdict on stdout and exits 0:

```json
{
  "schema_version": 1,
  "contract": "release-readiness/v1",
  "form": "review-summary",
  "task_id": "<task id from trusted input>",
  "source_revision": "<pinned revision from trusted input>",
  "status": "passed",
  "reasons": []
}
```

`status` is `passed`, `blocked` or `unavailable`. With the last two, give `reasons` as `[{"code":"...","detail":"..."}]`. Only `passed` with matching contract, form, task ID and source revision is accepted. Anything else holds the step, and Orbit checks again until the step expires. A step is also held when the workspace base branch moves off the revision pinned for the job; start a fresh job run.

A later step reuses an accepted result only while the task is still done, the definition and pinned source still match, the result is within `max_age_minutes` and its artifacts are unchanged. Conditions read the accepted time as `self.last_succeeded_at` or `auto_tasks['<name>'].last_succeeded_at`.

To inspect a held step, run `orbit run show <run-id> -s <step-id>` or `orbit automation explain job:<name>`.


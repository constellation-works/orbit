# Task fields: projections and delivery evidence

## Contents

- [Task projections and delivery evidence](#task-projections-and-delivery-evidence)
- [Unmet criteria owed to pipeline evidence](#unmet-criteria-owed-to-pipeline-evidence)

Projections of a task and its delivery evidence. Selectors, listing and updates are in [task-fields-projections.md](task-fields-projections.md).

## Task projections and delivery evidence

`orbit.task.show` resolves `id` globally through the host task registry by
default. Cwd, MCP initialize metadata and linked-worktree runtime identities
are not filters. Optional `workspace` is an explicit fail-closed filter
argument. The `workspace` projection returns the owning registry identity
`{id, name}` (or `null` when unregistered); `workspace_path` is not a projection field.

For ordinary `orbit.task.show`, ordinary `orbit.task.add`, ordinary
`orbit.task.update`, and `orbit.task.reject`, the tool input accepts `fields` as
an array of task-record field names, or `field` as a single-field alias; `fields`
takes precedence when both are supplied. Two CLI routes reach these tools, and
they differ in what they can project:

- The direct task verbs: `orbit task show`, `orbit task add` and `orbit task update`.
  Only `orbit task show` takes `--fields`, as a repeated flag or a comma-separated
  string. `orbit task add` and `orbit task update` take no projection flag, so
  their output cannot be projected through the direct verb. `reject` is not a CLI verb.
- The CLI tool runner, `orbit tool run <tool> --input '<json>'`, passes the JSON
  to the tool as its input, so `fields` and `field` work there for the ordinary
  task tools. Its own `--fields` flag keeps only the named top-level keys of the
  output after the call; naming `comments` or `history` also asks the tool to
  include them on a task write.

The ordinary task-record projection catalogue is:

```text
id, workspace, parent_id, title, description, acceptance_criteria,
dependencies, resolved_dependencies, tags, hold, required_tools, granted_tools,
requires_labels, not_before, started_at, scheduled_hold, plan,
execution_summary, context_files,
created_by, created_by_model, actor, planned_by, implemented_by, status, terminal, priority,
complexity, type, pr_status, external_refs, relations,
source_task_id, job_run_id, job_run_machine, crew, resolved_crew,
crew_model, crew_unresolved, os_requirement, placement_wait, experiments,
readiness, pilot_warnings, pilot_notes, open_decisions, final_recovery, completion_hold,
orchestrator, orchestrator_model, orchestrator_model_source, origin,
rule_fingerprint,
created_at, updated_at, comments, history, artifacts
```

`pilot_notes` lists the notes from the task's latest applied assessment. Each
entry has the shape `{label, text, instruction_sha256, operation_id, at}`. It is
`[]` when the latest assessment has no notes, or `null` when the task has no
assessment.

`final_recovery` is the task's last final-recovery decision (`run_id`,
`decision`, `outcome`, `fault`, `fault_evidence`, `fault_judged_by`, `at`),
or `null`. `fault` says whose fault the failed run was: `implementer`,
`specification`, `review`, `infrastructure`, `orbit`, `external` or `unknown`
(also how a decision recorded before faults reads).

`fault_judged_by` is the
provider of the agent that judged it, as Orbit observed it; it is `null`
when Orbit decided without an agent or did not observe a provider. Older
decisions may retain a model name. The field does not name the implementer's crew or model.

`completion_hold` is the `completion.hold` rule that kept a `--complete`
run's task in `review` (`rule`, `field`, `pattern`, `matched`, `run_id`, and
`matched_task_id` when another task of its bundle matched), while the task is
still in that review; otherwise `null`. Approve the task to finish it.

Show without a projection returns the full task. A projection returns only
the requested fields, and its shape depends on the surface and on whether
the names came from `fields` or from the `field` alias:

- Over MCP (and `orbit tool run`), a `fields` array of any length returns an
  object keyed by field name: `fields: ["status"]` returns
  `{"status": "proposed"}` and `fields: ["artifacts"]` returns
  `{"artifacts": [...]}`. Multiple fields return that same keyed object.
- The `field` alias returns one field's bare value: `field: "status"`
  returns `"proposed"` and `field: "artifacts"` returns a bare array. On
  the MCP wire a bare non-object is carried as `{"value": ...}`, or as
  `{"items": [...]}` for an array; that envelope is the transport's, not
  the projection's.
- A single derived `terminal` selection remains keyed as
  `{"terminal": ...}` under both forms. It is read-only and reports
  whether the task refuses implementer writes.

On the CLI, `orbit task show --fields` takes the same names, repeated or
comma-separated. Without `--json`, a single field prints its bare value and
several fields print each under a `Field:` heading. With `--json`, a single
field returns its bare JSON value (`--fields status` returns `"proposed"`,
`--fields artifacts` returns a bare array; `terminal` alone stays keyed as
above) and several fields return an object keyed by field name, whether the
task was read locally or from another host.

Ordinary write responses (`orbit.task.add`, `orbit.task.update` without
`request_id`, and `orbit.task.reject`) without a projection omit the
append-heavy `comments` and `history`; request those fields explicitly when
needed. Ordinary write projections use the task-record field catalogue and the
same shapes above: a `fields` array keys even one field by name, and the `field`
alias returns its bare value.

To get a projected ordinary write result in one invocation, run the write
through `orbit tool run` and put the projection in its input. The write returns
the keyed object, with no readback:

```sh
orbit tool run orbit.task.update --input '{"id":"<task-id>","plan":"<plan>","fields":["id","plan"]}'
```

Or send the write's input unchanged and add the runner's `--fields` filter. The
filter returns the keyed object, and naming `comments` or `history` requests them
from the tool in the same call:

```sh
orbit tool run orbit.task.update --input '{"id":"<task-id>","plan":"<plan>"}' --fields id,plan,comments
```

`orbit task add` and `orbit task update` take no `--fields` flag, so a direct
write returns the unprojected record. After a direct write, read the fields back
with `orbit task show --fields`; the tool runner route above needs no readback.

Guarded writes (`request_id` on `orbit.task.add` or `orbit.task.update`) follow
mode-specific projection rules:

- Guarded creation, guarded edit, and guarded comment reject `fields` and `field`.
- Guarded review (`orbit.task.update` with `request_id`, `expected_revision`,
  `verdict`, and optional `complete`) accepts `fields` or `field` over the
  guarded review response catalogue:

```text
snapshot, replayed, conflict, mutation_applied, refusal, accepted, task_id,
refresh_error, workspace
```

- Guarded review projections use the same `fields` (keyed object) and `field`
  (bare value) shapes on applied or replayed results. A revision conflict
  (`conflict`), pre-mutation refusal (`mutation_applied: false`), or accepted
  write whose refresh failed (`accepted: true`) returns the complete outcome
  receipt regardless of `fields` or `field`.

A write response may also carry optional `warnings` metadata. It is not a task
field: `warnings` is absent when empty, is attached to every object response
(including a one-field `fields` projection), and is refused as a `fields`
selector. A bare single-field projection such as `field: "id"` returns the
bare value and cannot carry it, so use `fields` or omit the projection on
the write when warnings matter.

`crew` selects execution; work only a human can do (credentials, approvals,
physical access, operator-only decisions) sets it to the human-kind crew
(`orbit config get crews.<name>.kind` answers `human`), never an agent crew; with
no human crew, file a `setup`, `needs-operator` chore instead. A human crew
never bypasses an agent gate.

Its body is short: a 1-2 line summary, numbered
steps, fenced `sh` commands and a `Verify:` command, at most 2000 characters;
filing warns otherwise (see [task-authoring-create.md](task-authoring-create.md#work-only-a-human-can-do)).
`orchestrator` records separate orchestration
attribution.

`created_by` is the creator's agent family from the session
(`ORBIT_AGENT_*`, the `--orchestrator` crew, or CLI `--model`);
`created_by_model` is the full model id (`claude-opus-5-5`) recorded once
when that session identity is a full id.

It is never rewritten, and it is
`null` for family-only creates and tasks filed before it existed. The derived, never-persisted `os_requirement` reports the task's
OS tags intersected with the stored crew executor `host_os`, its source, and
unresolved/conflict states.

For show only, request delivery evidence with `field: "delivery"` as the only
field; do not combine it with other fields. Optional `run_id` is allowed only
with this selection and chooses the delivery run. Without it, the newest
task-delivery run submitted with this task is used on the ordinary read route.

A claimed worker reading its claimed task instead gets the delivery for its
bound leaf run (the recovering leaf during final recovery). It may omit `run_id`
or name that leaf; any other explicit run is refused. `run_id` requires the
delivery selection.

Delivery reports what the run committed and landed for the task: typed status,
base/head and landed commit SHAs, PR number, timestamps and provenance only,
from the host's own commit and merge step records.

Its `repository` field is `owner/name` for a GitHub remote or `git:<digest>`
otherwise; when reading that identity fails, `repository` is `null` and
`repository_unavailable` gives a one-line reason (omitted when `repository` is
present). Missing or inconsistent evidence is reported as unavailable, never
inferred. Full run details remain on the operator-only `orbit.run` action
`show`.

A paginated claimed read of `orbit.task.show` (any of `limit`,
`comments_offset`, `history_offset` or `artifacts_offset`) accepts only `id`,
`model`, `limit` and the three offsets, and cannot be combined with `fields`,
`field` or `run_id`. Drop the projection to page the full task, or drop
pagination for a projection.

For `orbit.task.show` with `snapshot: true`, `workspace` is required and
`run_id`, `view`, `comments_offset`, `history_offset`, and `artifacts_offset`
are rejected. `snapshot: true` accepts `fields` or `field` over the snapshot
response catalogue rather than the task-record catalogue:

```text
schema_version, observed_at, revision, task, actions, comments, history,
artifacts, comments_total, history_total, artifacts_total, reviewed_head,
reviewed_head_reason, truncated_fields, content_truncated, review,
review_reason, workspace
```

- `fields` returns an object keyed by the selected snapshot field(s), and
  `field` returns that single field's bare value (carried as `{"value": ...}`
  or `{"items": [...]}` on the MCP wire for non-objects).
- Supplying `limit` with `snapshot: true` is accepted and ignored, adding
  `"note": "limit was ignored for snapshot: true"` (wrapping a non-object
  `field` projection as `{"value": ..., "note": ...}`).

For `orbit.task.show` with `view: "bounded"`, `workspace` is required and
`limit`, `comments_offset`, `history_offset`, and `artifacts_offset` are
accepted; `fields`, `field`, `run_id`, and `snapshot` are rejected.

## Unmet criteria owed to pipeline evidence

A handoff's `unmet_criteria` entry with `status: "partial"` may add `owed_to`
when only the pipeline can prove the rest of the criterion after the handoff:

```json
{"criterion": 2, "status": "partial", "reason": "CI proves it", "owed_to": "required_checks"}
```

- `required_checks`: every required check passed for the exact PR head
  merged (at least one passed; none failed, pending or unreported). On
  `pr_complete` and claimed PR owner landing, skipped/neutral counts only
  when complete history shows no prior failure. Both read checks on the
  merged head. `orbit.workflow` action `land` and owner auto-landing check them before
  merging and record them with that merge, so retries after a failed
  settlement read count them only for that merge.
- `bubblewrap_tests`: hosted Linux CI passed the verified deferred tests
  listed as `"bubblewrap_tests": ["binary-id module::test"]`. The listed tests
  and all required checks must pass on the PR head.
- `merged`: the verified PR head merged into its target. Observed by
  `pr_complete`, confirmed batch PR merge (`git_merge` `pr_merge`), claimed
  PR owner landing (ordinary and intent reconciliation), `orbit.workflow`
  action `land`, owner auto-landing, and ordinary external-merge settlement
  (including rescued claims).
- `base_ci`: base-branch CI passed after the merge. No step observes it yet,
  so the criterion always holds.

Non-PR and unverified paths observe none of these: local fast-forward delivery
(`task_complete`), no-diff or already-landed completions, non-PR owner
landings (`LocalCandidate`, `NoDiff`, `AlreadyLanded`), and external-merge
settlement of a stopped or revoked `handed_off` claim.

Batch PR merge also reads CI for Bubblewrap partials. External-merge settlement
observes `merged` from the forge.

External settlement can also reuse required-check evidence already recorded
for a matching native `orbit.workflow` action `land` or auto-landing merge.

`owed_to` is refused on an `unmet` entry. When a completing or landing step
observes matching evidence, it records each matched partial in an
`unmet_criteria_met_by_pipeline` history entry naming the run, criterion, kind
and evidence.

Clearing every reported criterion removes only the unmet-criteria hold (no
`unmet_criteria_held` entry is written). The task still stays in `review` (or
its current status on settlement) when an independent hold applies:
outstanding post-deploy criteria (`owed_criteria`), a matching
`[[completion.hold]]` rule, or unapplied mutation proposals / non-local
resolves on settlement.

An `unmet` criterion, a `partial` without `owed_to`, a `partial` whose
evidence was not observed or could not be read (including absent or malformed
`post_handoff_evidence` on owner landing), or an unreadable newest report
(or unreadable task history on settlement) still holds the task in `review`
(or its current status on external settlement); the hold names only the
remaining criteria or the unreadability reason.

Operator approval and operator merges follow separate rules:

- Claimed handoff approval (`workflow.distributed_completion = "review"` or
  **Approve handoff**) is exempt from the unmet-criteria hold and records no
  `unmet_criteria_met_by_pipeline` entry; outstanding post-deploy criteria
  still hold completion in `review`.
- On external-merge settlement of an unclaimed `review` task with no
  `unmet_criteria_held` entry on its current report whose newest delivery run
  (single-task or multi-task) never carried completion authority, the
  operator's merge of the PR releases the unmet-criteria hold; unreadable
  history and outstanding post-deploy criteria still hold.

On ordinary external-merge settlement of a verified merge, when post-deploy
criteria are all met and the report is readable, a `merged`-owed partial is
still recorded in `unmet_criteria_met_by_pipeline` once per merge even when
another criterion keeps the task held. Stopped or revoked `handed_off` claim
settlement records no criterion met.

`orbit.workflow` action `land` and owner auto-landing anticipate `required_checks` and
`merged` at candidate selection so a task whose only partials are owed to
them is not refused pre-merge, then settle on evidence observed for that
merge. A skipped or neutral required check withholds `required_checks`, even
when the merge succeeds.

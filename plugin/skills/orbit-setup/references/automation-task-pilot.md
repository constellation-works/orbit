# Automation: tuning task-pilot

## Contents

- [Tuning which tasks task-pilot prepares](#tuning-which-tasks-task-pilot-prepares)

## Tuning which tasks task-pilot prepares

The seeded `task_pilot.yaml` has an optional `eligibility` block under
`trigger.state`. Every key is optional. The seeded example spells out the
tags the named `task_pilot` routine skips even when the block is absent.
Other preparation routines exclude only `no-pilot` by default. They can
list either no-diff tag explicitly in `exclude_tags`.

```yaml
trigger:
  state:
    kind: preparation_eligible
    owner_machine: hm_...            # resolved at seed time: this host
    branch: main                     # resolved at seed time: the registered base branch
    debounce_minutes: 2
    max_wait_minutes: 10
    max_items: 50
    batch_size: 5                    # due tasks admitted per run (1..=min(50, max_items))
    retries: 1
    deadline_minutes: 90
    eligibility:
      statuses: [proposed, backlog]  # non-empty subset of these two
      exclude_tags: [no-diff-expected, no-diff-needed, no-pilot]
      require_tags: []               # every listed tag must be present
      task_types: []                 # empty admits every type
```

`batch_size` is how many due tasks one tick admits into a single
`task_pilot_pipeline` run. Tasks with differing stored `task.crew` (including
set versus unset) share that run; prepare gives each crew its own partitions of
at most five, so one pass assesses every crew rather than refusing a mixed
bundle. `orbit run task-pilot` groups explicit tasks by stored crew and submits
one homogeneous run per crew.

A hand-assembled direct `orbit run job task_pilot_pipeline` with mixed crews is
refused at run start. A burst of same-crew filed tasks is prepared as one run,
and `orbit clock tick --dry-run` lists the batch it would admit. Narrow the
predicate (e.g. `statuses: [backlog]` or `require_tags: [pilot]`) to keep the
scheduled pilot off proposals no human has seen. Unknown keys and an empty
`statuses` fail the definition closed.

The predicate selects eligible never-assessed tasks for their first automatic
assessment. It is also part of the material fingerprint checked during
preparation and apply, but changing it queues no new assessment for a task with
an applied assessment.

The default predicate adds nothing to the fingerprint; an explicit non-default
`eligibility` block — including the seeded routine's three-tag block — is folded
into it, so it invalidates assessments accepted under a different predicate.
Excluding `no-diff-expected` (plus its alias `no-diff-needed`) is scoped
strictly to the `task_pilot` routine and its downstream preparation.

Explicit manual (`orbit task repilot <id>`, `orbit run task-pilot`),
dashboard, MCP, decision `re_pilot`, edit (`repilot: true`), creation and
drain/sweep child requests ignore that exclusion and pilot `no-diff-expected`
/ `no-diff-needed` tasks without `--force` (while `no-pilot` still refuses any
unforced request).

An active pilot holds its tasks across routines, drains, manual runs and
targeted CI-sweep pilots, from the reservation its prepare step writes until the
run ends; of two pilots started together for one task, only one does the agent
work. The state trigger withholds held tasks as
`already_preparing: <run id>`; editing a held task starts no other pilot.

An explicit run skips held tasks, records `already_preparing` exclusions with
`prepared_by_run_ids`, settles them as `piloted_elsewhere`, and prepares the
free ones. An all-held run succeeds without agent work. A claimed task edited
before its batch is prepared is claimed afresh on its own; the rest of the batch
is piloted. `orbit run show <RUN_ID> -s prepare --json` finds the holder.

`[workflow.task_pilot_freshness]` controls material drift checks, not automatic
re-piloting. `material_fields` defaults to title, description, acceptance
criteria, plan and selectors, and can add `tags`, `crew`, `tools`, `type`,
`complexity`, `relations`, `dependencies` and `instructions`.
`source_sensitivity` defaults to `ignore`; `context_files` checks branch changes
at selector paths, `any` checks every branch-head move.

These guard prepare/apply and assessment admission. A `freshness:` block under
the routine's `trigger.state` overrides either key for that routine (routine
value, then workspace config, then default). Changing material or the resolved
policy queues no new pilot for an assessed task.

For example, after choosing a policy, set and inspect the workspace values.
Replace `<workspace>` with the registered workspace name; `orbit routine list`
shows the exact seeded routine name:

```bash
orbit config set workflow.task_pilot_freshness.source_sensitivity context_files
orbit config get workflow.task_pilot_freshness.source_sensitivity
orbit config get workflow.task_pilot_freshness.material_fields
orbit config show --all                    # effective config and provenance
orbit routine show 'task-pilot-<workspace>'  # inspect routine overrides
orbit run readiness <id> --json             # inspect task holds
```

Description or criteria edits hold dispatch as `pilot_assessment_stale` until a
new assessment completes. A change to Orbit's shipped pilot feasibility rules
also holds dispatch when the latest receipt lacks the current rules digest,
except for a backlog task with a kept publication and no unresolved failed
pilot (so automatic pilots do not rewrite its selectors or crew and break PR
adoption; explicit operator re-pilots still run).

Kept means a requeue preserved a final-recovery publication or a
failure-handoff `[BLOCKED]` pull request that the next run would still adopt; a
discarded candidate, or a task change adoption refuses, ends the exception. An
unreadable record keeps the hold and withholds the automatic pilot.

Routine preparation, scheduled discovery and an `--approve-proposed` drain
queue a fresh pilot automatically for that stale receipt when no live claim
holds the task, unless an authorized operator skips pilot admission with
`no-pilot`.

A requested re-check of an outdated receipt runs a full assessment with
`mode_reason: feasibility_rules_changed`.
Other readiness, dependency, lock and delivery gates still apply.

For the operator's explicit `orbit task repilot <id>` procedure, no-pilot
authority and bounded re-check/full behavior, follow
[task-pilot orchestration](../../orbit-orchestrate/references/orchestration-pilot-admission.md).

**Upgrading from the cron form.** A workspace seeded before the state form has a
cron `task_pilot.yaml` (`*/40 * * * *`). `orbit workspace sync` moves an
unmodified one, or one whose only edit is `enabled: true`, onto the state form
owned by this host, keeping the opt-in (`orbit workspace sync --check` previews
it).

A cron file with a hand-edited cadence or policy is left in place and reported
`preserved`; restore the shipped bytes and rerun the sync, or hand-edit it to
the state form above.

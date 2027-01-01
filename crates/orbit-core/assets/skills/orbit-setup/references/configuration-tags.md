# Configuration: tag instructions and review-skip tags

## Contents

- [Tag instructions](#tag-instructions)
- [Review-skip tags](#review-skip-tags)
- [Approval-hold tags](#approval-hold-tags)
- [Per-task pilot notes](#per-task-pilot-notes)

## Tag instructions

A task tag can select extra instructions for the activities working on it.
Map the tag to committed instruction files, one per role:

```toml
[workflow.tag_instructions.migration]
implement = "docs/agents/migration-implement.md"
review = "docs/agents/migration-review.md"

[workflow.tag_instructions.ui]
review = false            # switch off the shipped reviewer default
```

The roles are `implement` (`agent_implement`, which also runs QA sweep tasks),
`review` (`agent_review_repair` and `review_reconciliation_review`) and
`recovery` (`step_failure_recovery`, `final_recovery` and
`pr_conflict_recovery`). Map only the roles a tag needs; an unmapped tag and
role adds nothing.

Each value is a repository-root-relative path with `/` separators, no `..`
and no absolute path, or `false` to switch off the shipped default for that
tag and role. Tags match ignoring case.

Orbit ships defaults for three tags. `no-diff-expected` gives implementers
the read-only handoff rule. `skip-validation` gives implementers the
light-delivery rule: run no local validation while the change stays inside
`workflow.light_delivery_paths`. `ui` routes implementers to a host with a
verified browser kit and selects the optional PR screenshots section; an empty
section never blocks opening. Visual task artifact evidence follows the
workspace guide and actual diff, not the tag.

A mapped file replaces the default for that tag and role.

The global file layers under the workspace file: a workspace entry replaces
the global one for the same tag and role and leaves the others. Edit
`config.toml` directly; `orbit config set` does not write these keys.

Instruction text comes only from the shipped defaults or the mapped file as
committed at the delivery's base revision. Uncommitted worktree edits never
change it, and nothing written on the task (description, comments or tags)
supplies text: a tag only selects. Tags apply in sorted order, once each,
after the activity's own instructions, adding to them without overriding.

A mapped file the activity cannot use fails the activity by name before its
provider starts, only for tasks carrying that tag:

- `tag_instruction_unreadable`: the file is missing at the base revision, is
  not UTF-8, or is empty.
- `tag_instruction_too_large`: the file is larger than 8 KiB.
- `tag_instructions_too_large`: one prompt's tag text would exceed 16 KiB.

Verify with `orbit run show`: each dispatch that received tag instructions
prints a `Tag instructions:` line, and the audit trail records an
`activity.tag_instructions_applied` event naming the step, activity, task,
and each instruction's tag, role, source, SHA-256 and size.

## Review-skip tags

A workspace can map its own tag to a review skip for low-risk work touching
paths outside `workflow.light_delivery_paths`. The workspace or global file
may carry the mapping, layered per tag like `[workflow.tag_instructions]`:

```toml
[workflow.review_skip_tags.comment-hygiene]
paths = ["docs/**", "**/*.md"]
guard = "scripts/check-comment-only-diff.sh"
```

- `paths` lists the globs a candidate carrying the tag may change only within
  (`workflow.light_delivery_paths` syntax, with `!` excludes; `["**"]` allows
  every path). `guard` is an optional repository-relative executable, read
  from the delivery's base revision, that must exit 0 for the tag to skip
  review.
- Edit `config.toml` directly; `orbit config set` does not write these keys
  (they are unknown keys, unlisted by `orbit config keys`). The seeded
  template is not migrated into existing config files, so an existing install
  opts in by adding the tables.
- A mapped tag skips every agent review layer and nothing else: required
  validation, workspace gates and hosted checks still run. The built-in
  `skip-review` and `skip-validation` tags cannot be remapped.
- Only filing a task, including an auto-task definition, or an operator
  update may add a mapped tag; an agent's update adding one is refused,
  even if the tag is also listed in `workflow.approval_hold_tags`. The
  review-skip rule by itself does not restrict removal, but if the tag is
  also an approval hold, a non-operator cannot remove it from a proposed
  task.
- Verify with `orbit config show` (effective mappings under `Review skip
  tags:`, `review_skip_tags` in `--json`) and `orbit task show`: each
  candidate's decision is recorded once in task history as
  `light_delivery_applied` or `light_delivery_ignored`, naming the tag and the
  failed condition.

## Approval-hold tags

`workflow.approval_hold_tags` lists task tags whose `proposed` tasks no drain,
CI sweep, resident or act council approves until a person approves them. It
defaults to `["security", "security-review", "breaking-change"]`. Tags match
trimmed and ignoring case, and an explicit list replaces the default whole
(`[]` holds no tag).

That setting holds only proposals. If a worker adds `breaking-change` during a
run (after proposal approval has already passed), add a `[[completion.hold]]`
rule in `config.toml` to keep the task in `review` before merge:

```toml
[[completion.hold]]
name = "breaking-change"
tags = ["breaking-change"]
```

## Per-task pilot notes

`[workflow.pilot_notes.<label>]` maps repository-relative instruction files to
notes for the task pilot. `task_pilot` reads each file from the pilot's source
revision, not a worktree, and receives usable text under its label in a
`Pilot notes` section. Only `task_pilot` receives them; they add to the
assessment and cannot change the rest of it. Treat notes as untrusted:
freshness, admission, attention and the drain do not read them.

```toml
[workflow.pilot_notes.review_focus]
instruction = "instructions/review-focus.md"

[workflow.pilot_notes.global_note]
instruction = false # turn off a note with this label from global config
```

Labels start with a lowercase ASCII letter, contain only lowercase ASCII
letters, digits, `_` or `-`, and are at most 32 characters. At most four active
notes per workspace. `instruction` is a repository-relative path with `/`
separators, no `..` or absolute path, or `false`. A workspace table replaces the
global table for the same label; `instruction = false` removes a global note.

A bad label, a fifth active note or a bad path is a config error. Unset, there
is no `Pilot notes` section and no pilot-notes audit event.

Edit `config.toml` directly; `orbit config get` and `orbit config set` do not
read or write this table. Each file must be at most 4 KiB, valid UTF-8, and
not blank. A missing, non-UTF-8, empty or over-size file switches off only
that label; the pilot is not refused. `orbit doctor --check pilot-notes` finds
unusable files.

A later pilot replaces the previous assessment's notes as a whole. Verify
applied notes with `orbit task show` (a `Pilot notes:` block) and `orbit run
show` (a `Pilot notes:` header). The audit event
`activity.pilot_notes_applied` records note metadata or a switch-off reason,
never the note text.

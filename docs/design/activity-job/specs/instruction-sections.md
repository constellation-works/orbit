---
type: design
summary: "Spec: an agent activity declares instruction sections, each a file of text with a condition over the run's input and tasks; a section reaches the prompt only for a run its condition matches, and the run records which were loaded. The task pilot is the first and only user designed here"
last_validated: 2026-12-07
title: Spec — Instruction sections
owner: claude
status: Accepted
feature: activity-job
tags: [activity-job, spec]
related_features: [activity-job, task-pilot]
related_artifacts: [ORB-33786]
last_updated: 2026-12-07
---

# Spec: Instruction sections

An agent activity declares **sections**: named files of instruction text, each with a condition.
The host appends a section to the prompt only for a run that matches the condition, and records
which sections it loaded. The always-loaded instruction keeps what is true for every run.

**Status.** The operator approved this design on 2026-12-07 ([ORB-33786]); nothing here is built.
Every number is measured at `48960ebe0a` (agent-main,
2026-12-07).

**Scope.** The mechanism is defined for every agent activity. This spec designs one user, the
task pilot. Other users are named under [Not in it](#5-not-in-it) and are not designed.

## Why This Exists

| Observed | Cause |
|---|---|
| The task pilot loads eight mode sections, 14,774 bytes, on every request, and most partitions use none of them ([instruction core](../../task-pilot/specs/instruction-core.md#conditional-sections)) | An instruction is one static string. Text for some runs is written as "if this is a … then …" prose, and every run reads all of it |
| No shipped activity or auto-task instruction varies its own text: none carries a template marker | The same cause, for every activity |
| `prepare_provider_envelope` appends run-dependent text in at least nine separate hand-wired blocks (steering, provider denial, inspection tools, images, two notice blocks, pull-request conventions, tag instructions, pilot notes) | Each need got its own code path, field and audit event. The one that fits the pilot's case, the `Pilot notes` append, is specific to the pilot |

## 1. The section

An `agent_loop` activity may carry `sections`:

```yaml
spec:
  instruction: |
    ...
  sections:
    - name: repair-attempt
      when: "input.repair_attempt == true"
      file: sections/task_pilot/repair-attempt.md
```

| Field | Meaning |
|---|---|
| `name` | Identity within the activity. It appears in the audit event and names the section in a fixture |
| `when` | A CEL expression over the facts in §2. It must evaluate to a boolean |
| `file` | The section's text, an asset beside the activity. At most 4,000 bytes, the bound the [instruction core](../../task-pilot/specs/instruction-core.md#size-budget-and-the-order-of-a-fix) sets |

Rules:

- **A section adds.** It never overrides or restates the always-loaded instruction. An
  instruction must be correct for a run that matches no section.
- **Whole text only.** The file is appended as written. No variables, no condition inside the
  text, no `else`. Two exclusive variants are two sections with opposite conditions.
- **Order.** Matching sections are appended in declared order, after the activity's instruction
  and the host's own blocks, and before tag instructions, pilot notes and experiment overlays.
  Workspace text stays last, after every shipped rule it may not override.

**Load-time checks.** The catalog refuses an activity whose section name repeats, whose `when`
does not parse or names a fact outside §2, or whose file is missing or over its bound. The same
CI script that bounds the always-loaded instruction bounds each section file.

## 2. Facts

Conditions read two objects. The host derives them once per dispatch.

| Fact | Content |
|---|---|
| `input` | The activity's rendered input, as its `input_schema_json` describes it |
| `task.tags`, `task.types` | The union of tags and types over the task or tasks the run works on. For the pilot, the tasks of the partition |

Both are always available at dispatch, so a condition is always decidable. No other fact is
defined. Each later fact is added when a section that needs it is proposed.

## 3. The record

Every dispatch of an activity that declares sections writes one audit event,
`activity.sections_applied`: the step, activity and task, and the name and content digest of
each section loaded. A run's prompt can then be rebuilt from the record: the instruction's
digest, the sections named, and the blocks the existing events already name.

## 4. First user: the task pilot

The eight modes of the
[instruction core](../../task-pilot/specs/instruction-core.md#conditional-sections) are
declared on `task_pilot`. Their conditions read `input` (the partition, `repair_attempt`,
`response_correction`) and `task.tags`. After step 2 moves the batch `empty` and `hold` cases
to code, split the remaining batch text at a rule boundary into two consecutive sections with
the same batch condition. Measure each file at no more than 4,000 bytes before admission; both
load together in the original order. The other seven modes each use one section. Move the
remaining rules verbatim, including the batch-lookup allowance and unverified-batch rule, without
dropping or weakening them. The pilot's origin-case fixture suite compares old and migrated
instructions on every crew; no regression may land. If the split exceeds the bound or a fixture
regresses, repair the split or move the rule to code before landing. Compression is part of
the later core rewrite.

This is step 3 of the
[instruction core's delivery order](../../task-pilot/specs/instruction-core.md#delivery-order):
the schema field, the load-time checks, the section size gate and the audit event, then the nine
declarations. The always-loaded instruction's size gate follows in step 5.

## 5. Not in it

- **Other activities.** The QA sweep and the delivery code review are the likely next users:
  each runs one body over every kind of change (the QA body spends 252 of its 8,336 bytes on how
  to validate, the review body 503 of 7,181 on what to look for). They need a fact for what a
  run examines, which this spec does not define. They are designed after the pilot's sections
  are seen stable.
- **Workspace-defined sections.** Tag instructions and pilot notes stay the workspace's way to
  add text. Folding them into sections is a later step.
- **Templating inside an instruction.** A condition inside the prose multiplies the prompts an
  activity can produce, and no fixture set can count them. Sections give one variant a section.
- **Jobs and deterministic activities.** A job is control flow and has `when`. A deterministic
  activity has no instruction.

## 6. Alternatives rejected

| Alternative | Why not |
|---|---|
| Keep the mechanism inside the pilot, as `Pilot notes` is | The tenth hand-wired block. The next activity with mode text would add an eleventh |
| A fixed list of predicates instead of an expression | Orbit already evaluates CEL for auto-task and condition triggers, and the pilot's conditions need membership over tags |
| The job `when` form | It compares rendered scalars (`"{{ steps.prepare.output.partition_count }} == 0"`). It has no list membership |

## Not checked

- Whether the `cel` crate can list the identifiers an expression reads, which the load-time
  check needs, and whether the crate that resolves sections may depend on it.
- Whether every pilot condition is visible in `input` and the partition's tasks before the
  prompt is rendered; only the `Pilot notes` and tag-instruction paths were read.
- The effect of appended sections on a provider's prompt cache.

## Task References

- [ORB-33786] — Design the task-pilot instruction reduced to its core; this spec is the
  activity-level mechanism its conditional sections use.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

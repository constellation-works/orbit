---
type: design
summary: "Spec: an agent activity declares instruction sections, each a file of text with a condition over facts the host derives; a section reaches the prompt only for a run its condition matches, and the run records which matched"
last_validated: 2026-12-07
title: Spec — Instruction sections
owner: claude
status: Draft
feature: activity-job
tags: [activity-job, spec]
related_features: [activity-job, task-pilot, auto-tasks, experiments]
related_artifacts: [ORB-33786]
last_updated: 2026-12-07
---

# Spec: Instruction sections

An agent activity declares **sections**: named files of instruction text, each with a condition.
The host appends a section to the prompt only for a run whose facts match the condition, and
records which sections matched. The always-loaded instruction keeps what is true for every run.

**Status.** Proposed on 2026-12-07 at the operator's request; nothing here is built. It waits on
the operator's approval ([ORB-33786]). Every number is measured at `48960ebe0a` (agent-main,
2026-12-07).

## Why This Exists

| Observed | Cause |
|---|---|
| No shipped activity or auto-task instruction varies its own text: none carries a template marker | An instruction is one static string. Text that applies to some runs is written as "if this is a … then …" prose, and every run reads all of it |
| `prepare_provider_envelope` appends conditional text in at least nine separate hand-wired blocks (steering, provider denial, inspection tools, images, two notice blocks, pull-request conventions, tag instructions, pilot notes) | Each need for run-dependent text got its own code path, field and audit event |
| The QA sweep runs with one body for every kind of change. Of its 8,336 bytes, 252 say how to validate, and about 2,500 are already conditional on the environment or the kind of finding (an `orbit` binary under test 725, a read-only `.git` 1,037, a UI finding 389, a claimed run 345) | The body is the only place to put a rule, so rules for one case sit in the text for all cases, and there is no room to say how to validate a UI, a CLI or a library differently |
| The delivery code review has 503 bytes on what to look for in a 7,181-byte body. The other 93% is how to file and record | Same cause. The part of the instruction that steers the judgment is one sentence for every domain |
| `[workflow.tag_instructions]` can add text to a QA sweep, but selects by the task's own tag: one file for every sweep | A tag instruction cannot see what the run examines |
| The task pilot loads eight mode sections, 14,774 bytes, on every request ([instruction core](../../task-pilot/specs/instruction-core.md#conditional-sections)) | The one working precedent, the `Pilot notes` append, is specific to the pilot |

Model capability is not Orbit's to set. The instruction is the part of an agent's result that
Orbit controls, and today it cannot say different things to different work.

## 1. The section

An `agent_loop` activity may carry `sections`:

```yaml
spec:
  instruction: |
    ...
  sections:
    - name: qa-ui
      when: "'qa-sweep' in task.tags && 'ui' in subject.tags"
      file: sections/agent_implement/qa-ui.md
```

| Field | Meaning |
|---|---|
| `name` | Identity within the activity. It appears in the audit row and is how a readout or an experiment names the section |
| `when` | A CEL expression over the facts in §2. It must evaluate to a boolean |
| `file` | The section's text, an asset beside the activity. Proposed bound: 4,000 bytes |

Rules:

- **A section adds.** It never overrides or restates the always-loaded instruction. An
  instruction must be correct for a run that matches no section.
- **Whole text only.** The file is appended as written. No variables, no condition inside the
  text, no `else`. Two exclusive variants are two sections with opposite conditions.
- **Order.** Matching sections are appended in declared order, after the activity's instruction
  and the host's own blocks, and before tag instructions and experiment overlays. Workspace text
  stays last, after every shipped rule it may not override.
- **Shipped text holds in every workspace.** A rule that is true only of one repository (the QA
  body's paragraph on an `orbit` binary under test) belongs in that workspace's tag-instruction
  file, not in a shipped section.

**Load-time checks.** The catalog refuses an activity whose section name repeats, whose `when`
does not parse or names a fact outside §2, or whose file is missing or over its bound. A CI
script bounds the sum of one activity's sections (proposed: 24,000 bytes), so no combination of
matches can exceed it at run time.

## 2. Facts

Conditions read three objects. The host derives them once per dispatch.

| Fact | Content |
|---|---|
| `input` | The activity's rendered input, as the activity's `input_schema_json` describes it |
| `task.tags`, `task.types` | The union of tags and types over the task or tasks the run works on |
| `subject.paths`, `subject.tags`, `subject.types` | What the run examines: the paths, and the tags and types of the tasks that produced them |

`task` is the run's own task. `subject` is what the run is about, and the two differ for a review
or QA chore: its own task is a `chore` tagged `qa-sweep`, and its subject is other tasks' changes.

| Run | `subject.paths` | `subject.tags` and `subject.types` |
|---|---|---|
| Implementing an ordinary task | The paths of its `context_files` selectors | The task's own |
| Reviewing one task's candidate | The candidate's changed paths | The task's own |
| A task tagged `delivery-code-review` | The changed paths over the frozen batch | Those of the batch's `task_ids` |
| A task tagged `qa-sweep` | The changed paths between the last recorded cursor and the branch tip | Empty at first; see Not checked |
| The task pilot | Empty | Empty; its conditions read `input` and `task` |

A language or a file kind is a condition over paths
(`subject.paths.exists(p, p.endsWith('.tsx'))`). No language detector is added.

**A section the host cannot decide is loaded.** When the host cannot derive `subject` (a missing
range, a Git failure), every section whose condition names `subject` is appended, and the audit
row says the facts were partial. A prompt with every section is today's behaviour. A domain rule
dropped without a trace would lower the result and nothing would report it.

## 3. The record

Every dispatch of an activity that declares sections writes one audit event,
`activity.sections_applied`: the step, activity and task, and for each declared section its name,
content digest, whether its condition `matched` and whether it was `loaded`. The two differ only
when an experiment arm suppresses a matched section. `facts: partial` marks the case in §2.

The `matched` flag is the segment key. A run that matched `qa-ui` was a UI sweep whether or not
it read the section, so outcomes can be compared by kind of work without a second classifier.

## 4. First users

**Task pilot.** The eight mode sections of the
[instruction core](../../task-pilot/specs/instruction-core.md#conditional-sections) are the
first use. Their conditions read `input` and `task` only.

**QA sweep.** A sweep is `agent_implement` on a task tagged `qa-sweep`, so its sections are
declared on `agent_implement` and begin `'qa-sweep' in task.tags`. The auto-task body keeps what
every sweep owes: validate hands-on, attribute, file, record the cursor.

| Step | Section | Condition |
|---|---|---|
| Move text that is already conditional | The screenshot rule for a UI finding (389 bytes) | `'ui' in subject.tags`, or a UI path once the sweep's subject tags exist |
| | The two claimed-run rules (345 bytes) | `input.claimed` |
| | The `orbit`-binary paragraph (725 bytes) leaves the shipped body for the Orbit workspace's own tag-instruction file | not a section |
| Add how to validate one kind of change | One section a kind, entered one at a time | a subject condition |

The read-only `.git` paragraph (1,037 bytes) stays in the body: no fact in §2 says a run is
sandboxed, and none is added for one paragraph.

**Delivery code review.** The same pattern on `'delivery-code-review' in task.tags`. Its subject
is the best supplied of the three: the frozen batch lists each delivery's commits and task ids,
so `subject.types` separates a batch of defect fixes from a batch of features, and
`subject.tags` finds a `security` or `ui` delivery.

The per-task reviewer, `agent_review_repair`, is the same case with a simpler subject and is the
next candidate. It is not in this spec's build order.

## 5. How a section earns its place

A domain section is a bet that different words produce a better result on one kind of work. The
mechanism makes the bet testable, because a section is a unit that is loaded or not:

- Experiments already switch instruction text by arm at the tag-instruction slot, and report
  `escaped_regressions`, `first_pass_acceptance` and `review_repairs` an arm with intervals
  ([experiments](../../experiments/2_design.md#overlay-surfaces)).
- Regression links already say how a defect escaped (`review_missed`, `no_test`) and how much it
  matters.

Three parts are missing, and this spec designs none of them:

1. An experiment arm that adds or suppresses one named section. Today an arm names one file a role.
2. Outcome measures for a review or QA run itself: findings filed, findings later rejected as
   duplicate or invalid, and regressions later linked to a delivery the run examined and passed.
3. A readout of those outcomes by matched section.

Until they exist, a domain section enters on a fixture that shows it changes a verdict, the rule
the instruction core sets for an example. The first step of §4 needs no such evidence: it moves
text and changes what no matching run reads.

## 6. Not in it

- **Workspace-defined sections.** Tag instructions stay the workspace's way to add text. Folding
  tag instructions, pilot notes and experiment overlays into sections is a later step, taken once
  shipped sections are seen stable.
- **Sections on an auto-task template, chosen at mint.** The subject of a sweep is known at
  dispatch, not when the task is minted, and the minted task stays one readable text.
- **Templating inside an instruction.** A condition inside the prose multiplies the prompts an
  activity can produce, and no fixture set can count them. Sections give at most one variant a
  section.
- **Jobs and deterministic activities.** A job is control flow and has `when`. A deterministic
  activity has no instruction.
- **New facts.** Complexity, crew, model, host and sandbox state are not facts. Each is added
  when a section that needs it is proposed.

## 7. Build order

Each step is filed after the one before is seen stable.

1. The schema field, load-time checks, the size gate and the audit event, with `input` and
   `task` facts. The task pilot's sections are its first use, as step 3 of the
   [instruction core's delivery order](../../task-pilot/specs/instruction-core.md#delivery-order).
2. `subject` for a delivery code review, from the frozen batch.
3. `subject.paths` for a QA sweep, and the moves in §4.
4. The first domain section, after the measurement in §5 has its own design.

## 8. Alternatives rejected

| Alternative | Why not |
|---|---|
| Conditions on tag instructions | They are workspace configuration keyed by one tag. Shipped text has no home there, and a tag is the task's own, not its subject's |
| A fixed list of predicates instead of an expression | Orbit already evaluates CEL for auto-task and condition triggers. Membership over tags and `exists` over paths are what the first users need |
| The job `when` form | It compares rendered scalars (`"{{ steps.prepare.output.partition_count }} == 0"`). It has no list membership |
| One activity a domain (`agent_qa_ui`, `agent_qa_cli`) | A run can be about two domains at once. The always-loaded text would be copied into each activity and drift |

## Not checked

- Whether the `cel` crate can list the identifiers an expression reads, which the load-time
  check needs, and whether the crate that resolves sections may depend on it.
- How the host derives a candidate's changed paths at review dispatch, and whether the last QA
  cursor is readable at dispatch. The sweep's `subject.tags` needs task ids read from commit
  subjects; it is left empty until that is designed.
- Whether a domain section improves any outcome. No run was measured for this spec; the byte
  counts describe two definitions as shipped.
- The effect of appended sections on a provider's prompt cache.
- How many section combinations a fixture suite must cover for one activity.

## Task References

- [ORB-33786] — Design the task-pilot instruction reduced to its core; this spec is the
  activity-level mechanism its conditional sections use.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

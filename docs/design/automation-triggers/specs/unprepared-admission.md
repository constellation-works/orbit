---
type: design
summary: "When no task pilot is enabled, automatic admission waives missing context files and unassessed complexity for backlog work. An unreadable or invalid preparation catalog does not."
last_validated: 2026-12-29
title: Spec — Unprepared admission when the task pilot is off
owner: claude
status: Draft
feature: automation-triggers
tags: [automation-triggers, spec, pilot, admission, readiness]
related_features: [automation-triggers, distributed-drain, user-interface]
related_artifacts: [ORB-30077, ORB-30083, ORB-15191, ORB-25084, ORB-36173]
created_date: 2026-11-28
---

# Spec: Unprepared admission when the task pilot is off

Status: [ORB-30082] implements slice 1, the waiver, task readiness messages and write
warnings, forecast behavior and admission history. [ORB-30083] implements slice 2, the drain
readiness readout and start line, the routine notices and the dashboard Readiness and Drain
cards: the surfaces are built.

When no task pilot is enabled for a workspace, automatic admission treats every backlog task
as if the operator had waived its readiness gaps. A task with no `context_files` starts
beside other work and holds no file lock, and a task with unassessed complexity starts with
its configured or default crew. Every surface that reports the task or the drain says so. In
every other pilot state, admission is unchanged.

## Why This Exists

A backlog task is *unprepared* when it has no `context_files` (and no `no-diff-expected`
tag), or its complexity is `unassessed`. The task pilot is what prepares it. Before the waiver, admission
held unprepared work whether or not a pilot existed
([design §8](../2_design.md#8-proposed-yaml-examples),
[distributed-drain §2](../../distributed-drain/2_design.md)):

| Unprepared backlog task | Admission before the waiver, with no pilot that would prepare it |
| --- | --- |
| No `context_files`, drain with more than one slot | Starts only when no other leaf is in flight (`awaiting_exclusive_slot`). The first such task reserves the whole tree, so lower-ranked editing work stops filling slots, and the task holds the tree while it runs [ORB-15191]. |
| Unassessed complexity, any slot count | Withheld until someone sets a complexity. |

With the pilot routine disabled, nothing on the host will ever supply either value. A drain
with several slots then runs unprepared work one task at a time, and never starts a task
nobody sized. The only release is the operator adding the `readiness-waived` tag to each task
([decision](../4_decisions.md#readiness-waived-is-an-operator-waiver-of-readiness-gaps))
[ORB-25084]. The rule was written for a workspace whose pilot is on and late. It was not
meant to make a workspace without a pilot serial.

No host of ours runs with the pilot off, so this cost is read from
`crates/orbit-core/src/unit/admission/unknown_footprint.rs` and
`crates/orbit-types/src/task/readiness.rs`, not measured.

## 1. When the pilot is off

The pilot is **off** for a checkout only when every routine definition was read and parsed,
and those definitions declare no enabled routine whose state trigger is
`preparation_eligible`, whatever machine owns it. `enabled` is the definition's versioned
field, which only an operator changes (`orbit routine disable`, audited). A new workspace
seeds the routine enabled, so the pilot is off only after an operator turned it off or
removed it.

Two catalogs are off:

- **Genuine absence.** The routines directory is missing, or every definition that parsed
  is something other than an enabled `preparation_eligible` routine. Removing the pilot
  file is this case.
- **Explicit disablement.** Every `preparation_eligible` routine that parsed has
  `enabled: false`.

These states are **not** off, and admission in them does not change:

| State | Admission of a backlog task with no `context_files`, more than one slot |
| --- | --- |
| A pilot this host owns would still prepare the task | Waits as `awaiting_footprint`, bounded as today. |
| The bounded wait elapsed: the routine is paused on this host, its breaker is open, its runs fail or the clock is stopped | Runs only alone (`awaiting_exclusive_slot`). |
| A pilot assessed the task and left it without selectors | Runs only alone. |
| A pilot is enabled and its eligibility excludes the task (`no-pilot`, a tag, type or status filter) | Runs only alone. |
| A pilot is enabled and another machine owns it | Runs only alone. |
| A routine definition cannot be read, or the routines directory cannot be listed | Runs only alone (`awaiting_exclusive_slot`). Unassessed complexity stays blocking. |
| A routine definition cannot be parsed | Same as an unreadable definition. |

A pause is host-local and is how an operator stops the pilot for a while. It must not remove
the collision guard, so only the versioned `enabled: false` counts.

A catalog failure is not off. An unreadable file, a file that does not parse as a routine
definition, and a routines directory that cannot be listed used to be treated as absence
([ORB-36173]).
That granted the pilot-off waiver after an accidental configuration error, so a multi-slot
drain could admit selector-free editing work beside other editing work with neither a file
lock nor an exclusive tree hold. Automatic admission now keeps both readiness guards. A
selector-free backlog task runs only alone and holds the tree while it runs. Unassessed
complexity stays blocking. The drain reports the configuration problem on the task-pilot
warning — drain start, the admission pass, run show and readiness (readiness copies the
last pass, so it carries the same names) — naming up to eight problems as
`<workspace-relative path>: <message>`, joined with `; `. Problems sort by path, then
message, so the warning names the first eight in that order and appends `and N more`
for the rest instead of growing with the catalog.

The catalog is read from the workspace's data root, the shared Orbit directory. That is
`.orbit/` in the checkout by default, or the directory a `--root` option names when the
workspace was initialized with one. Definitions are read from `<data root>/routines` and
`<data root>/routines/local`; the examples in this section use the default, `.orbit/routines`.
When the data root is inside the Git checkout, each problem path is rendered relative to the
checkout. With `--root <checkout>/scratch-root`, the warning names
`scratch-root/routines/task_pilot.yaml: parse failed: …` or
`scratch-root/routines: failed to list routines: …`. A data root outside the checkout cannot be
rendered relative, so the same paths render as absolute paths. The eight-problem limit and the
`and N more` count apply in both forms.

A file that cannot be read or parsed
is named by its definition path with `read failed: …` or `parse failed: …`; a routines
directory that cannot be listed is named by the directory path (`<data root>/routines` or
`<data root>/routines/local`, `.orbit/routines` by default) with `failed to list routines: …`. It does not report the pilot as off, it does not mark the gaps
waived, and it does not record `admitted_unprepared`. Fixing the definition applies the
ordinary rule on the next pass: a parsed `enabled: false` pilot waives, and an enabled one
waits for preparation.

The state is read once per admission pass from the checkout the drain runs in, by the same
read that loads the pilots today
(`crates/orbit-core/src/app/automation/preparation.rs`, `FootprintPilots::load`).
The task stores no waiver tag or pilot setting. Enabling a preparation routine again applies the
ordinary readiness rule from the next pass: unprepared backlog tasks wait for the pilot, and a leaf that was admitted without
a lock holds the tree until it ends.

## 2. Admission while the pilot is off

While the pilot is off, a backlog task is admitted as a task tagged `readiness-waived` is
admitted today, with no tag written:

- **No `context_files`.** The task waits for no pilot and no exclusive slot, reserves
  nothing, and does not hold the tree while it runs. It holds no file lock. In its wave it
  counts as editing work: it defers to a task that holds or reserves the tree. Other work
  may run beside it and may edit the same files. Conflicts are handled at landing by rebase
  and conflict repair, as for any undeclared edit.
- **Unassessed complexity.** The task is admitted at any slot count, and its crew resolves
  from the task's configured crew or the workspace default.
- **Declared selectors.** A task that declares `context_files` keeps its file locks. Only its
  complexity gate is lifted.

Unchanged while the pilot is off:

- The proposed stage. A drain started with `--approve-proposed` pilots the proposals it
  selects itself and approves on that assessment, with or without the routine. A proposal
  that assessment leaves without selectors or complexity stays `proposed`.
- Host OS, `requires_labels`, the browser kit, a human-crew assignment, dependencies, real
  lock holders, pilot holds on an existing receipt, schedules and `no-drain`. None is a
  readiness gap.
- `no-diff-expected` work, a single-slot drain's footprint handling, an explicit
  `orbit run ship <id>` and owner pull admission, none of which applies the footprint rule.

One rule decides it for every reader. The drain, the backlog forecast, the readiness readout
and the task write warning all ask whether a task's readiness is waived and by what: the
operator's tag, or the pilot being off. `readiness_gaps` in `orbit-types` takes the pilot
state as an input, because it holds no runtime. No caller derives the state a second way.

## 3. The warning

The warning is the readiness gap itself, so every surface that reads readiness shows the
same words. A waived gap gains `waived_by`: `operator` for the tag, `pilot_off` for this
rule.

| Gap, backlog stage, pilot off | Severity | Message |
| --- | --- | --- |
| `missing_context_files` | advisory, `waived: true`, `waived_by: pilot_off` | No context files and no task pilot enabled: it holds no file lock, so a drain runs it beside work it can conflict with. |
| `unassessed_complexity` | advisory, `waived: true`, `waived_by: pilot_off` | Complexity unassessed and no task pilot enabled: a drain admits it with its configured or default crew. |

The fix line is unchanged: add context files or set a complexity, or enable the task pilot.

Where it appears:

1. **The task.** `orbit task show`, the task write tools' readiness enrichment and the
   dashboard Readiness card show the gaps above. Readiness labels the waiver "task pilot
   off" and offers no **Waive readiness** button, because nothing is left to waive.
2. **The write.** A task write that leaves a task in `backlog` with no footprint returns the
   `missing_context_files` message and fix as its warning, as it does today with the
   run-alone wording.
3. **The drain.** The readiness payload carries
   `task_pilot: {state: "off", unprepared: {total, tasks: [{task_id, gaps}]}}` while the
   pilot is off, and `GET /api/workflows/auto/readiness` serves that block; `orbit run
   readiness --json` preserves it unchanged, with `tasks` bounded by the readiness
   limit. Plain `orbit run readiness` text instead prints a heading carrying the
   total — tasks with no context files run beside other work without file locks, and
   tasks with selectors keep their file locks — and one bounded line per unprepared
   backlog task whose readiness the waiver covers — task id and its waived gaps —
   then `and N more; use --limit N` when the limit cuts the list. The Drain card reads
   only `state` and `unprepared.total`: it shows the compact status
   `Task pilot off: N unprepared.` when the count is positive and `Task pilot off.`
   when it is zero, with the waiver sentence (`The pilot-off waiver applies to N
   unprepared backlog tasks.`) and the lock policy (`Tasks with no context files run
   beside other work without file locks; tasks with selectors keep their file locks.`) behind its
   **Details** disclosure — at zero the disclosure carries only the lock policy —
   and never lists task ids or gaps. On a
   replica checkout the readiness payload omits the `task_pilot` block — its owner
   orders and prepares its work — so neither the CLI readiness output nor the Drain
   card shows a pilot-off note there. A local drain with more than one slot prints one
   line at start while the pilot is off: "Task pilot is off: backlog tasks with no
   context files run beside other work without file locks." A pull drain never emits
   that line.
4. **The switch.** `orbit routine disable` on the last enabled preparation routine prints
   what changes for admission, and `orbit routine enable` prints that the footprint and
   complexity rules apply again. The dashboard toggle API and MCP `orbit.routine.control`
   toggle include `task_pilot: "off"` or `"on"` only when the edit switches that state.
5. **The record.** When a drain admits a task under this rule, the task history gains one
   `admitted_unprepared` entry with the drain run id and the gaps that were waived. The
   entry records which readiness gaps the local drain waived; it is admission history, not
   evidence of a lock or reservation. A complexity-only entry (`waived:
   ["unassessed_complexity"]`) therefore does not show that the task ran without a lock:
   a task that declares `context_files` keeps its effective locks while only its complexity
   gate is waived, and an overlapping task is deferred behind it. Only an entry whose
   waived gaps include `missing_context_files` concerns a task that held no file lock for
   want of selectors.

## 4. Implementation slices

Two slices. The second depends on the first.

1. **The rule.** The pilot-off read, the pilot state as an input to `readiness_gaps`, the
   footprint rule and the complexity gate reading the one waiver predicate, the backlog
   forecast, the two gap messages with `waived_by`, the task write warning and the
   `admitted_unprepared` history entry. The same change updates
   [workflow configuration](../../../config/24-workflow-budgets-and-pilot.md#backlog-work-with-no-footprint),
   [Declared footprints](../../../principles/04-declared-footprints.md),
   [Pilot before promote](../../../principles/06-pilot-before-promote.md), this feature's design
   and the distributed-drain design.
2. **The surfaces.** The drain readiness readout and its start line, the `orbit routine`
   notices, and the dashboard Readiness and Drain cards.

## 5. Concerns & Honest Limitations

- **Collisions return.** The run-alone rule followed 2026-10-10, when three backlog tasks
  with no selectors were admitted together, edited one stylesheet, and two runs were
  cancelled. With the pilot off that can happen again. A warning explains it afterwards and
  does not prevent it. The cost is a rebase and conflict repair at landing, or a wasted run.
- **Disabling the pilot now changes two things.** An operator who disables the routine to
  save provider runs also loses the run-alone guard. A workspace that wants both the pilot
  off and no unlocked parallel work runs a single-slot drain or files tasks with selectors.
  There is no setting that keeps the guard with the pilot off.
- **A narrowed pilot is not off.** A routine whose eligibility excludes some tasks leaves
  those tasks under the present rule, and the operator's `readiness-waived` tag is still
  the release for them.
- **A broken catalog is not a disabled pilot.** An unreadable or invalid definition is not
  absence and not `enabled: false`. The footprint and complexity guards stay, and the
  task-pilot warning names the file that could not be loaded, within the eight-problem bound
  section 1 defines. Correcting or removing the failing definition can restore the waiver on
  the next admission pass, once the scan succeeds and finds no enabled preparation routine.
  That includes a parsed `enabled: false` routine, and a routines directory that is missing
  or holds no preparation routine.
- **Each checkout reads its own definitions.** Routine definitions are per checkout and not
  synced, so two checkouts of one workspace can disagree about whether the pilot is off.
- **The cost is not measured.** No host here runs with the pilot off. Slice 1 lands the
  `admitted_unprepared` entry so the first workspace that does can count admissions by
  waived gap against landing conflicts.

## Task References

- [ORB-30077] — wrote this proposal.
- [ORB-30082] — implemented the pilot-off waiver, task warnings and admission history.
- [ORB-30083] — added the drain readiness readout, routine notices and dashboard cards for the pilot-off state.
- [ORB-36173] — kept readiness guards and reported catalog failures when the pilot catalog cannot load.
- [ORB-15191] — made a multi-slot drain wait for the task pilot and then run a task with no
  footprint only alone.
- [ORB-25084] — added the operator's `readiness-waived` waiver of backlog readiness gaps.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

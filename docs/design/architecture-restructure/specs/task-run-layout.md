---
type: design
summary: "The task and run apps get subject folders under a small top level, an import order between those folders, and a gate that holds the order."
tags: ["architecture-restructure", "orbit-core"]
last_validated: 2026-12-24
created_date: 2026-12-23
---

# Spec: Subject folders and an inner order for the task and run apps

> **Approved in part.** The operator approved the layout and step 1, the moves, on
> 2026-12-24. The one move that rewrites a CodeQL model row (T10) keeps its own yes, and
> steps 2 and 3 wait for the operator's word. Two of the nineteen moves landed that day as
> the trial, and what they showed is under [Slices](#slices). Nothing else here is built,
> compiled or run. Written for the operator on 2026-12-23 against Orbit at `ae9202644e`
> [ORB-41285]. It continues [2_design.md §3](../2_design.md#3-apps-one-unit-per-subject)
> and [§5, App tiers](../2_design.md#app-tiers), which order the apps and say nothing
> about the inside of one.

## In one screen

**What is wrong today.** `app/task` and `app/run` are the two largest units of the
codebase (85,173 and 65,083 lines; the next app has 19,196) and have no inner structure.
105 and 73 entries sit side by side at the top, 151 of them loose files, so a file is
found by knowing its name. 61 of the 105 task entries import each other in one cycle. One
file per app re-exports everything (708 and 571 names) and changes in every fourth or
fifth commit.

**The target.** Each app keeps a small top level and gets folders named for a subject: 13
in task, 8 in run, each with one sentence that says what it owns. The folders import in
one declared direction. A new file goes into the lowest folder whose sentence covers it.

**Three steps.**

1. Move files into the folders: 19 changes, 266 files. No behaviour changes, and other
   units keep importing the same names. The two port folders went first, as the trial. One
   of the 19 also rewrites a CodeQL model row and waits for the operator.
2. Write the order into the architecture page and add a gate that refuses a new reference
   against it. Today 98 references in task and 24 in run run against it.
3. Turn those 122 references, one folder pair per task. This step changes code.

**What is decided.** The operator approved the layout and step 1 on 2026-12-24. Steps 2
and 3 follow from it and wait for the operator's word.

**One recommendation is open.** The counts say that decisions are a subject of their own
(a noun at the command line, 11,797 lines inside the task app): open a design for that
after the moves. This spec records the evidence and proposes no split.

## Summary of the change

`crates/orbit-core/src/app/task/` and `crates/orbit-core/src/app/run/` each keep a small
top level and put everything else into folders named for a subject. The folders of one
app import in one direction, the architecture page declares that order, and a gate holds
it. The first nineteen slices only move files: no behaviour and no persisted byte changes,
and other units keep importing the same names. What a move does change outside the two
apps is listed under [Slices](#slices).

## Why This Exists

The restructure made every app one unit and ordered the apps. Two of them outgrew that
shape. All figures are production code (tests left out) unless a row says otherwise.

| | `app/task` | `app/run` | next largest app (`review`) |
|---|---|---|---|
| Lines | 85,173 | 65,083 | 19,196 |
| Files | 307 | 225 | |
| Entries at the top level | 105 | 73 | |
| of them loose files | 91 | 60 | |
| of them with no module doc | 16 | 17 | |
| Names the hub `mod.rs` re-exports | 708 | 571 | |
| of them used outside the app | 388 | 338 | |

**Files are found by knowing them.** STD-02 R18 asks for a look at any directory with
more than about 12 sibling modules and no grouping; these have 105 and 73. Ports are
sorted by kind at the top (13 `*_port` entries in task, 9 in run). Families sit beside
their folder and not in it: `pilot_note.rs` and `pilot_reservation.rs` beside `pilot/`,
`decision_dispatch.rs` and `decision_channel/` beside `decision/`, `pipeline_command.rs`
and `pipeline_action/` beside `pipeline/`. Many names say no subject: `helpers`,
`paths`, `params`, `input`, `json`, `query`, `read` and `show` in task; `job`, `workflow`,
`script`, `inspection`, `read` and `show` in run. `task/paths.rs` holds
the context-selector checks; `run/catalog_command.rs` holds the rows of the dashboard's
run lists. In both folders 432 module names exist and 57 of them are used in more than
one place (`admission` nine times, `publication` and `input` five times).

**The task app is one import cycle.** Following each re-export to the file that defines
the item, 61 of the 105 task entries form one strongly connected component, and 31 pairs
of entries name each other. One level deeper it is 126 of 223 modules. The run app is in
better shape: 11 of 73 entries form a cycle, and two more pairs.

**The hub hides the graph and is where changes meet.** 85% of the references between
siblings in task (1,601 of 1,887) and 89% in run (735 of 829) are written through a name
the hub re-exports, so a file does not show which sibling it depends on.
`app/task/mod.rs` changed in 77 of the 296 commits that touched the task app since
2026-12-01, and `app/run/mod.rs` in 44 of 218.

**Subjects mostly change alone.** Over the commits since 2026-10-24, no pair of entries
inside either app reaches a Jaccard index of 0.25. The one strong pair crosses the apps:
`task/job_port` and `run/task_port` changed together in 44 of the 61 commits that touched
either (0.72). That port has 78 methods in four traits.

So grouping by subject follows how the code already changes, and the cost of the present
shape falls on finding a file, on the hub and on that one port.

## What belongs here and what does not

| Kind | Finding | Evidence |
|---|---|---|
| Ports | Belong here (STD-02 R42), in one folder per app and not as a row of files. | 22 top-level `*_port` entries |
| Rendering | Nothing to move. Terminal text is not built in these apps. JSON read models are the owning app's by [2_design.md §2](../2_design.md#2-surfaces-hold-a-core-and-call-exec). | Two files have more than three `write!` calls (`task/pilot/request.rs`, `run/triage_submit.rs`); no `clap`, no table crate |
| Persistence | No SQL text and no `rusqlite` in either app. | grep, both folders |
| Process spawning | One place: the pipeline worker and its systemd scope. A candidate for an adapter behind a port; not judged here. | 6 call sites in `run/pipeline/worker/scope.rs`, `run/pipeline/worker/command.rs` and `run/record/worker_scope.rs` |
| Direct file access | Present in both apps; not judged file by file. | 10 task files, 18 run files |
| Stored or wire shapes | Types that derive `Deserialize` are defined in the apps. Whether each belongs in `orbit-types` was not checked. | 54 in task (20 in `pilot`, 10 in `external_merge`), 32 in run |
| A second subject | Decisions live inside the task app and partly in the run app. See [the open question](#the-open-question-of-the-approved-design). | `task/decision/`, `task/decision_channel/`, `task/decision_dispatch.rs`; decision reads in `run/dashboard.rs` |

Names that occur in two places are candidates for one rule decided twice. None was read
closely enough to say that it is: `task/post_deploy.rs` and `task/pilot/post_deploy.rs`;
`task/validation_tool.rs` and `task/pilot/validation_tool/`; `task/requeue/` and
`task/transition/requeue.rs`; `task/lifecycle.rs` and `task/transition/lifecycle.rs`;
`task/final_recovery/` and `run/final_recovery.rs`; `run/binding.rs` and
`run/resume/binding.rs`. `run/record/worker_scope.rs` and `run/pipeline/worker/scope.rs`
are a documented split of one subject.

## Target

Folders are listed lowest first: a folder may name the folders listed before it and none
listed after it. The frame is the top of the order. It may name every folder, and no
folder names the frame.

```
app/task/
  mod.rs  contract.rs  dispatch.rs  operation.rs  lifecycle.rs  surface.rs  web.rs  audit.rs
                    the frame: commands, outcomes, the entry point, the verb tables
  port/             what the task app asks of the units above it, and the values those
                    traits speak in
  record/           the task document: its coordinated writes, its reads and the values
                    both share
  footprint/        a task's declared footprint: selectors, their checks, lint and repair
  write/            changing one task: add, update and the status transitions, with what
                    each sets off
  hold/             why an eligible task is not admitted yet, and how each hold lifts
  pilot/            the assessment of a task before delivery and what it records
  triage/           batch verdicts over tasks: escalation triage and finding verification
  recovery/         a blocked task: its cause, the recovery steps, requeue and the last
                    backstop
  external_merge/   unchanged
  decision/         operator decisions: raise, list and answer, and the channels an
                    answer arrives through
  desktop/          guarded authoring from the desktop app and proposal capture
  publication/      publishing the workspace's task snapshot and restoring one
  read/             read models of a task for the command line, the dashboard and prompts

app/run/
  mod.rs            the hub, with the commands, outcomes and the entry point
  port/             what a run asks of the units above it, and the values those traits
                    speak in
  catalog/          what can run: the job catalog, workflow rules, accepted inputs and
                    which job delivers a task
  record/           run state as stored: read, write, reconcile and cancel, and a drain's
                    live controls
  pipeline/         executing an admitted job: admission, waits, the detached worker, its
                    actions and its script steps
  resume/           bringing a stopped run or delivery forward: resume planning, source
                    repair, pull-request repair and the recoveries
  task_port/        run's side of the traits the task app asks of it, and the run facts a
                    task page shows
  read/             read models of runs for the command line and the dashboard
  submit/           commands that start, stop or steer runs: ship, the auto drain, pilot
                    and triage submission, cancel
```

Where each entry goes:

| Folder | Entries that move in |
|---|---|
| `task/port` | the 13 `*_port` entries, `crew_draw`, `executor_host_os_limit`, `retry_key`, `ci_sweep_filing` |
| `task/record` | `query`, `records`, `row`, `helpers`, `params`, `mutation_audit`, `record_actor`, `os_readout`, `pull_request_links`, `job_name`, `candidate_checkpoint`, `light_delivery` |
| `task/footprint` | `paths`, `selector_match`, `lint`, `context_repair`, `context_widening`, `base_revision` |
| `task/write` | `add`, `create`, `update/`, `update_input`, `screened`, `input`, `grant`, `mutation_proposal`, `human_format`, `readiness_waiver`, `transition/`, `resolve`, `post_deploy`, `pr_closure`, `fields_result`, `artifact_put_result`, `ci_sweep_resolution` |
| `task/hold` | `baseline_hold`, `baseline_repair`, `provider_hold`, `provider_limit/`, `upgrade_readmission`, `schedule` |
| `task/pilot` | `pilot_note`, `pilot_reservation`, `validation_tool`, `warning_approval`, `legacy_decision` |
| `task/triage` | `escalation_triage_step/`, `finding_verification`, `batch_prepare` |
| `task/recovery` | `blocked_recovery/`, `final_recovery/`, `requeue/`, `block_cause`, `retained_candidate`, `transient_infra`, `conflict_repair`, `owner_source_identity`, `handoff_claim` |
| `task/decision` | `decision_channel/`, `decision_dispatch`, `corpus_path` |
| `task/desktop` | `proposed` |
| `task/publication` | `publication`, `bundle_publication` |
| `task/read` | `show`, `listing`, `list_result`, `projection`, `read`, `artifact_export`, `contention`, `record_json`, `json`, `terminal_dates`, `steering` |
| `run/port` | the 8 `*_port` files, `review_hook`, `pull_settlement`, `pull_run_detail`, `claimed_leaf`, `drain_entry`, `published_delivery`, `forecast_delivery`, `review_layer`, `fleet` |
| `run/catalog` | `workflow_rule`, `activity_tool_requirements`, `fields`, `delivery` |
| `run/record` | `claimed`, `read`, `binding`, `agent/` |
| `run/pipeline` | `pipeline_action/`, `script_step/`, `execution/`, `exec/` |
| `run/resume` | `final_recovery`, `forge_hold_resume`, `upgrade_resume`, `orphan_adoption`, `stale_base`, `pr_repair/` |
| `run/task_port` | `run_stage`, `run_worktree`, `why_stuck`, `review_hold`, `delivery_attention/` |
| `run/read` | `show`, `detail`, `failure`, `leaves`, `lock_holders`, `logs`, `history`, `lineage`, `task_labels`, `inspection`, `catalog_command`, `metrics`, `summary`, `reliability/`, `dashboard`, `dashboard_drain`, `locate` |
| `run/submit` | `job`, `workflow`, `submission`, `auto`, `pilot_submit`, `triage_submit`, `cancel_request`, `pipeline_command`, `standing_drain_keeper`, `script` |

A move keeps each file's name, except three files whose name a folder takes (see
[Slices](#slices)). Renaming the files whose names say no subject is a later, separate
step.

### Where a new file goes

1. Into the lowest folder whose sentence covers it and that needs no new reference
   against the order to hold it (STD-02 R43).
2. The top level of an app holds its frame and nothing else. A new command adds a variant
   and a flow inside a folder, not a file at the top.
3. A file that shares a prefix with a folder lives in that folder.
4. A port lives in `port/`, in one file per unit on the other side. A value that exists
   so that a port and its callers agree lives beside that port.
5. When no folder's sentence covers the file, the same change adds the folder, its
   sentence and its place in the order.

## Edges to turn

With the order above, these references run against it today. The move slices leave them
as they are; the gate records them as its baseline and the last slices turn them.

| App | References between folders | Against the order | Folder pairs |
|---|---|---|---|
| task | 1,209 | 98 | 24 |
| run | 594 | 24 | 7 |

| Pair (lower names higher) | Refs | What they are |
|---|---|---|
| `task/write` → `pilot` | 17 | update, transition and add read pilot holds, skip history and blocker warnings |
| `task/write` → `external_merge` | 12 | the manual delivery link and the close refusal |
| `task/pilot` → `triage` | 11 | 9 of them name `finding_verification` |
| `task/external_merge` → `decision` | 6 | |
| `task/write` → `recovery` | 6 | requeue and final recovery from update, transition, resolve |
| `task/port` → `pilot` | 5 | pilot request and reservation types in port signatures |
| `task/write` → frame | 5 | `contract` and `operation` |
| `task/write` → `decision` | 5 | |
| `task/write` → `read` | 4 | all four name `record_json` |
| 15 more task pairs | 27 | three or fewer each |
| `run/resume` → `task_port` | 6 | five name `TaskPort` from source repair |
| `run/read` → `submit` | 5 | |
| `run/task_port` → `submit` | 5 | pilot and triage submission |
| `run/pipeline` → `resume` | 4 | `ResumePlan` and resume ownership |
| 3 more run pairs | 4 | |

## Slices

Every module in both hubs is private except four in task (`pilot`, `ci_sweep_resolution`
and `record_actor` are `pub(crate)`, `artifact_put_result` is `pub`). Other units
therefore import the hub's names, and a move does not reach them. A move slice does five
things and nothing else:

1. It makes the folder and moves the entries. A folder moves with the `tests/` inside it.
   The app's own top-level `tests/` folder stays where it is. Most of its imports go
   through hub names; about 20 paths there spell a moved module (`records` five times,
   `params` and `script_step` three times) and are repointed in step 3. Slice L moves
   those files beside their sources (STD-02 Rust R19).
2. It declares the moved modules visible to the app in the folder's `mod.rs` and repoints
   the hub's `use` lines. The hub keeps every name it exports.
3. It repoints the written paths that spell a moved module's name or reach out of a moved
   file through `super` ("Paths" below).
4. It keeps every item visible to the app. `pub(super)` at the top level of a moved file,
   or of a moved folder's `mod.rs`, means "the app" today and would mean "the folder" one
   level down, so each is written `pub(in crate::app::<app>)` ("Vis." below, 98 lines in
   all, listed by file after the table). About 40 of those items are used from outside
   their new folder, so a slice without this step does not compile. In R1 it is one item:
   `pub(super) fn read` at `run/fleet.rs:14`, called from `run/catalog_command.rs:132` and
   `run/metrics.rs:35`, which go to `read/`. A visibility path that names a moved folder
   is repointed the same way; the only ones are 30 `pub(in crate::app::run::pr_repair…)`
   in R5.
5. It edits the files outside the app that name a moved path ("Also edits" below).

The move slices, in the order to file them. Each is one task and one pull request.

| # | Slice | Entries | Files | Lines | Paths | Vis. | Also edits | Open work on its files |
|---|---|---|---|---|---|---|---|---|
| T1 | `task/port` | 17 | 21 | 2,085 | 3 | 0 | 3 docs, 1 baseline line, guard test | [ORB-41253] (`canon.baseline`) |
| R1 | `run/port` | 17 | 17 | 948 | 3 | 1 | 1 doc, guard test | none |
| T2 | `task/footprint` | 6 | 6 | 1,678 | 7 | 5 | 4 docs, 2 baseline lines, `RELEASING.md` | none |
| R2 | into `run/catalog` | 4 | 4 | 1,068 | 10 | 5 | 3 docs | none |
| T3 | `task/record` | 12 | 12 | 3,204 | 19 | 8 | 2 docs, 4 baseline lines, fixture | none |
| R3 | into `run/record` | 4 | 5 | 1,165 | 4 | 5 | guard (the exemption of `run/read.rs`) | none |
| T4 | `task/read` | 10, without `steering` | 10 | 2,215 | 24 | 17 | 3 docs, 2 baseline lines, guard (four surface names) | [ORB-31611], [ORB-31612] name `steering.rs`, which stays |
| R4 | into `run/task_port` | 4, without `review_hold` | 9 | 1,813 | 8 | 3 | 2 docs | [ORB-41286] names `review_hold.rs`, which stays |
| T5 | `task/hold` | 6 | 12 | 3,780 | 12 | 8 | 3 docs, 1 baseline line, fixture, guard test | none |
| R5 | into `run/resume` | 6 | 17 | 6,110 | 3 | 1 | 5 docs, fixture, guard test, 30 visibility paths | none |
| T6 | `task/triage` | 3 | 7 | 1,900 | 22 | 0 | 1 doc, fixture | none |
| R6 | into `run/pipeline` | 4 folders | 24 | 7,837 | 11 | 7 | 8 docs, 1 baseline line, fixture, guard test | none |
| T7 | into `task/pilot` | 5 | 5 | 931 | 17 | 4 | 1 doc | none |
| R7 | `run/read` | 17 | 18 | 4,089 | 46 | 11 | 3 docs, 5 baseline lines, guard (four exempt files) | none |
| T8 | into `task/decision` | 3 | 16 | 2,717 | 5 | 2 | 1 baseline line, fixture, guard (one surface name) | none |
| R8 | `run/submit` | 10 | 10 | 3,416 | 46 | 5 | 4 docs, guard (one exempt file) | none |
| T9 | into `task/desktop`, `task/publication` | 3 | 3 | 773 | 2 | 1 | 1 doc, guard (one surface name) | none |
| T11 | into `task/write` | 17 | 29 | 9,002 | 44 | 8 | 14 docs, 1 baseline line, fixture, guard test | none |
| T10 | `task/recovery` | 9 | 41 | 11,466 | 42 | 7 | 11 docs, 6 baseline lines, fixture, guard (the `final_recovery` rule) and its test, 19 unit-test baseline lines, the QA sweep inventory, one CodeQL model row | Security-related: an independent reader and the operator's yes. The design sync [ORB-40832] has `docs/design/process-supervision/2_design.md` open |
| L | `task/steering.rs` into `read`, `run/review_hold.rs` into `task_port`; the top-level test files beside their sources | 2 and the test files | | | | | the unit-test baseline lines of those test files; the QA sweep inventory line that filters on `app::run::tests::scripts`; the child-runner allowlist line for `task/tests/task.rs` | after [ORB-31611], [ORB-31612] and [ORB-41286] |

Together the nineteen slices move 157 entries in 266 files (66,197 lines with their
tests): 162 files in task and 104 in run. "Open work" was read on 2026-12-24 (UTC): the
open tasks of the Orbit workspace and the five open pull requests, none of which changes a
file under either app. None of these figures was compiled.

The `pub(super)` lines of step 4, by file:

| # | Lines | Files |
|---|---|---|
| T1 | 0 | none |
| R1 | 1 | `fleet.rs` 1 |
| T2 | 5 | `paths.rs` 5 |
| R2 | 5 | `fields.rs` 5 |
| T3 | 8 | `params.rs` 5, `records.rs` 2, `query.rs` 1 |
| R3 | 5 | `read.rs` 5 |
| T4 | 17 | `projection.rs` 11, `listing.rs` 4, `read.rs` 1, `show.rs` 1 |
| R4 | 3 | `delivery_attention/mod.rs` 2, `why_stuck.rs` 1 |
| T5 | 8 | `provider_hold.rs` 4, `baseline_repair.rs` 3, `baseline_hold.rs` 1 |
| R5 | 1 | `upgrade_resume.rs` 1 |
| T6 | 0 | none |
| R6 | 7 | `exec/mod.rs` 3, `script_step/mod.rs` 3, `execution/mod.rs` 1 |
| T7 | 4 | `warning_approval.rs` 4 |
| R7 | 11 | `detail.rs` 2, `leaves.rs` 2, `show.rs` 2, `task_labels.rs` 2, `failure.rs` 1, `lineage.rs` 1, `lock_holders.rs` 1 |
| T8 | 2 | `decision_channel/mod.rs` 1, `decision_dispatch.rs` 1 |
| R8 | 5 | `submission.rs` 2, `auto.rs` 1, `cancel_request.rs` 1, `workflow.rs` 1 |
| T9 | 1 | `publication.rs` 1 |
| T11 | 8 | `transition/mod.rs` 4, `pr_closure.rs` 2, `update/mod.rs` 2 |
| T10 | 7 | `requeue/mod.rs` 3, `retained_candidate.rs` 2, `final_recovery/mod.rs` 1, `transient_infra.rs` 1 |

What "Also edits" names, with every file outside the two apps that names a moved path:

| File | Lines that name a moved path | How a slice edits it |
|---|---|---|
| docs outside `docs/standards` | 102 | the path is rewritten |
| `canon.baseline` | 24 of the 56 that name the two apps | the line moves with its file |
| `scripts/architecture/check-dependency-direction.sh` and its test | 31, and the name list `task_surface` | see below |
| `scripts/architecture/dependency_guard_fixture.py` | 15 | the path is rewritten |
| `scripts/test-guards/unit-test-baseline.json` | 19, all under `blocked_recovery/`, `final_recovery/` and `requeue/` | the test's path is rewritten and its name kept; a reviewer checks that no test is added |
| `scripts/qa/qa-full-sweep-inventory.json` | 8 | It selects tests by module path. A stale filter runs no test and still ends well, so the reader of T10 checks that each rewritten line still runs its tests |
| `.github/codeql/extensions/orbit-rust-path-validation/path-validation.yaml` | 1 | T10 rewrites the row in the same change |
| `RELEASING.md` | 1 | the path is rewritten |

A mention of `app::<app>::<name>` with no further segment is read by hand, because a hub
function can carry the name of a moved entry. `app::run::exec` is the app's entry function
(`pub fn exec` in `run/mod.rs`), not the folder `run/exec/` that R6 moves: `crates/orbit-cli/AGENTS.md:16`,
`scripts/architecture/check-architecture-map.py:68` and three doc lines stay as they are.
`app::task::add(…)` in one doc line is a function too. Two doc lines name a moved module in
that form (`docs/design/orbit-core/1_overview.md:86-87`, T9) and are among the 102.

`.config/nextest.toml`, `.github/workflows/ci-macos.yml:253-254` and
`scripts/codeql/test-codeql-extension-schema.py` name only paths that stay.
`scripts/test-guards/test-child-runner-allowlist.json` names one file of the top-level
test folder (`app/task/tests/task.rs`), which no move slice touches and slice L moves.

**The dependency guard keeps exactly what it exempts today.**
`scripts/architecture/check-dependency-direction.sh` treats every top-level entry of the
task app as a flow, except the names in `task_surface`. Six of those names move:
`listing.rs`, `projection.rs`, `read.rs` and `show.rs` (T4), `decision_dispatch.rs` (T8)
and `publication.rs` (T9). After the move a bare name matches nothing and the whole new
folder would count as a flow. The slice rewrites each exemption as the file's new path and
never as the folder, so no other file gains an exemption; where the script can exempt only
a top-level name, the slice makes it take a file path. The same holds for the run files
the script exempts by path (`read.rs` in R3; `dashboard.rs`, `dashboard_drain.rs`,
`inspection.rs` and `show.rs` in R7; `submission.rs` in R8) and for the rule that scans
`app/task/final_recovery/<unit>.rs` (T10). Whether each of the six still needs its
exemption was not established; one that no longer does is removed in its slice. The
guard's test builds trees with moved paths; a slice updates the ones it moves.

Task and run slices alternate. The cheapest come first: T1 and R1 take 34 entries off the
two top levels and change three written paths each. R3 goes before R7, because
`run/read.rs` moves into `record/` before the folder `run/read/` is made. In T4 and T9,
`task/read.rs` and `task/publication.rs` move into the new folder of the same name under a
file name that says what they hold. T7 puts `validation_tool.rs` beside the existing
`pilot/validation_tool/`, so it takes a file name inside that folder.

**T1 and R1 are the trial.** They run first and alone, and four things are measured
before the others are filed: every test target compiles on the combined tree, every guard
says the same before and after the move, no name that another unit imports changed, and
how many open branches had to be redone. R1 edits no
line of `canon.baseline`; T1 edits one, so T1 waits for [ORB-41253]. R1 carries the one
visibility change named above.

**What the trial measured.** R1 landed on 2026-12-24 as pull request 16195 (`b456e889b4`,
parent `58c8e12881`; [ORB-41341], measured against `b311673237`). T1 landed the same day as
pull request 16200 (`ae51429259`, parent `bb8f947f89`; [ORB-41388], measured against
`28fefc2b72`).

| Measure | R1 | T1 |
|---|---|---|
| The diff against its row above | equal: 17 entries, 17 files, 3 written paths, 1 visibility change, 1 doc, the guard test | equal: 17 entries, 21 files, 3 written paths, no visibility change, 3 docs, 1 baseline line, the guard test |
| A file at the head that spells an old path | none | 3 shortened `task/` and `task::` references (`crates/orbit-core/src/unit/crew_pool/host_os_wait.rs:4`, `docs/design/operator-attention/specs/attention-item.md:154`, `docs/design/orbit-core/1_overview.md:516`), repointed by pull request 16212 (`6b455434a7`, [ORB-41433]) |
| Every test target compiles | the pull request's checks passed | the pull request's checks passed |
| Every guard says the same | `make ci-guards` passes before and after. 8 of 3,882 output lines differ, all from two guards that judge the diff and not the tree | passes before and after. 13 of 3,883 lines differ: 11 from three guards that judge the diff, and the one baselined finding printed under its new path |
| No imported name changed | the task hub exports 886 names and the run hub 585; none differs, each with the same visibility | the same 886 and 585; none differs |
| Open branches redone | none: of 14 open pull requests, 0 touch a moved file | none: of 16 others, 0 touch a moved file |

The checks were read from the forge and not run for this spec. Branches that were not pushed
are not seen. T1's first head failed one guard, the third cost below.

**What a move costs beside its edits.** The trial showed three things the slice table does
not count.

- *Advice from the design-path guard.* `scripts/docs/check-design-doc-paths.py` prints one
  line for each design folder whose `paths` cover a moved file and whose `2_design.md` the
  move does not touch. R1 got 6 and T1 7. The guard passes; the lines ask the author to
  look at those pages. Every slice gets them: six design folders declare a path that covers
  all of `orbit-core` or all its apps, and one names `app/task/**`.
- *A `paths` entry that names a moved file itself* turns the same guard red until the slice
  edits the entry. No slice has one today. Of 198 entries in 61 design pages at
  `0d5b75a166`, three name a single file under the two apps, all in
  `run/pipeline/worker/`, which stays. A design page that lands later with such an entry
  adds that edit to the slice that moves its file.
- *A path written inside an item.* A moved file that writes `super::Name` in a signature or
  an expression cannot keep it, and `crate::app::task::Name` in its place is refused by the
  source-style guard (STD-12 R28): the name has to be imported. T1 had one. The "Paths"
  column counts such a path like an import line. How many each slice has was not counted.

The two later steps wait for the operator's word:

| # | Slice | Kind | What |
|---|---|---|---|
| G | the order and its gate | change | Both orders and each folder's sentence go into `docs/architecture/orbit-core.md` and the folders' module docs. A gate counts the references against the order by folder pair and refuses a count above its baseline (98 and 24). It also refuses a new file at the top level of either app. The gate is new work, not one more count in `scripts/architecture/app_order.py`: that script says of itself that it does not follow a name re-exported through a third module, and 85% of these references are such names. It needs a tested resolver that follows the hub and reads three written forms: `super::`, `crate::app::<app>::`, and `<app>::` in a file that imports the app. Without the third form the task cycle counts as 54 entries, not 61. A gate must also handle what neither count did: the app imported under another name, a local name that shadows it, a `use` inside a function body, and a name re-exported a second time below the hub. |
| E | turn the edges | change | One task per folder pair of the table above, 31 pairs and 122 references: move the shared item to the lower folder (STD-02 R39), or pass it in. |

Slices that are not a plain move:

- **G** adds a gate. It changes no code and no behaviour.
- **E** changes code. Each task says whether it changes behaviour; none should.
- **Security-held path.** `crates/orbit-core/src/app/task/external_merge/**` is the one
  path of these two apps that `scripts/ci/security-review-trial.py` lists. No move slice
  touches it. Four E pairs reach into it (`write`, `recovery` and `record` name it; it
  names `decision`): 20 references. Those tasks wait for the operator.
- **A CodeQL model: T10 is security-related.** One row of the path-validation extension
  models `orbit_core::app::task::blocked_recovery::recovery_checkout_path` as a barrier.
  T10 changes that path, and the row would then match nothing without any build error.
  T10 therefore rewrites the row and the 19 unit-test baseline lines in the same change,
  carries the Linux CodeQL run the repository asks for after an edit under
  `.github/codeql/`, and is marked like `external_merge`: an independent reader, and the
  operator's yes before it is filed. The other three rows that name these apps point into
  `run/record/` and `run/pipeline/`, which stay.
- **Public names.** The task hub exports 72 `pub use` lines and the run hub 58 to
  `orbit-cli` and `orbit-web`. No slice changes one. Of the four visible task modules,
  `pilot` stays where it is. The other three move (`record_actor` in T3,
  `ci_sweep_resolution` and `artifact_put_result` in T11), and the hub re-exports each
  module under its old name, so the 49 paths other units write through the four stay as
  they are. The hub also exports `provider_limit::attempt` as `usage_attempt`; T5 keeps
  that name.
- **Risk globs.** `crates/orbit-automation/src/delivery/risk.rs` classes a change by path
  patterns. The folder first proposed for T2, `context`, matches two of them
  (`**/context/**`, `**/*context*/**`) and would have moved four files into the
  generated-context class, so the folder is named `footprint`. With the names of this
  spec, each of the 266 moved files matches the same patterns at its new path as at its
  old one. That was checked with a translation of the patterns in the file's six lists
  (137 by this count, 141 by the reader's), not with the classifier. A later folder name
  must be checked the same way.

## Beside the running drain

A drain is working while these slices land. The rule set:

1. Each slice is one Orbit task. Its footprint names the files it moves, the new folder,
   the app's hub, and every file its "Also edits" cell names. Two tasks whose
   footprints overlap do not run together
   ([workflow concurrency](../../../config/22-workflow-concurrency.md)), so the drain keeps
   a move apart from every task that declared one of those files.
2. A file that an open task names stays where it is until that task has landed. Slice L
   collects those files.
3. One move slice per app runs at a time, because every slice of an app edits its hub.
   A task slice and a run slice run together only when their "Also edits" cells do not
   meet. The dependency guard, its test, the fixture and `canon.baseline` are shared by
   both apps, so most pairs run one after the other.
4. In the hub a slice edits only the `mod` line and the `use` lines of the entries it
   moves, so a task in flight that adds an export elsewhere in the hub rebases without a
   conflict. Git follows the rename for a task that edits a moved file it did not
   declare; that task conflicts only where it edits a visibility line or a repointed path
   of the same file.
5. After slice G, a file added at the old top level fails the gate. Until then the next
   move slice of that app picks it up.

Open tasks in the Orbit workspace when this was written, 28 in all:

| Task | What it shares with a move | How the moves avoid it |
|---|---|---|
| [ORB-41286] | `app/run/review_hold.rs` | R4 leaves the file; slice L moves it after the task lands |
| [ORB-31611], [ORB-31612] | `app/task/steering.rs` | T4 leaves the file; slice L moves it after both land |
| [ORB-41253] | `canon.baseline` | T1 is filed after it lands; R1 edits no line of the file |
| [ORB-40832] | `docs/design`, `docs/architecture`, `docs/INDEX.md` | A move names only the doc files that mention a path it moves. Its open pull request shares one file with T10 and none with the other slices; the footprint rule orders the two |
| [ORB-39943] | `docs` and the root docs | As above |
| [ORB-41256], [ORB-41257] | doc files under `docs/design`; code in `app/routine` and `adapter/` | No shared code path; the doc files are ordered by the footprint rule |
| [ORB-41260] | `crates/orbit-core/tests/runtime/task_external_merge/` | No slice touches `external_merge` or the runtime tests |
| [ORB-39477] | none; it removes inline `crate::` paths in other crates | The same rule binds a move's added lines: a repointed path goes into a `use` |
| the other 18 | no path a move edits | Nothing to do |

## What this does not do

- It does not split or merge an app, add a crate, or change the app order.
- It does not change a command, an outcome, a port method, a stored shape or an audit row.
  One thing an operator can see does change: a log line without an explicit target
  carries its module path, so the target of a moved file's log lines changes, and a filter
  set on the old path stops matching without an error. One test filters by module path
  (`crates/orbit-cli/tests/task/codebase_cli.rs:1349`); its two prefixes stay.
- It does not rename a file, break up `run/record/` (30 direct files) or `task/pilot/`
  (22), or move the 12 files over 800 lines. Each is its own later look.
- It does not move process spawning, file access or stored shapes out of the apps. The
  table above only lists them.
- It does not shrink the hubs. After slice E a hub could export only what other units
  import (388 and 338 names of 708 and 571), with siblings importing from the folder that
  owns the name. That is a choice below, not a slice.

## The open question of the approved design

The decision that ordered the apps left one point open: "The split of a core app stays
open. If the count stops falling because command files of `run` and `task` keep needing
what sits above them, that is the evidence for it"
([4_decisions.md](../4_decisions.md)). This spec proposes no split. It records what the
counts say, because they bear on that point.

- **Decisions are a subject of their own.** `orbit decision` is a noun at the command
  line with 16 verb files (`crates/orbit-cli/src/command/decision/`). Its code is 11,797
  lines in 51 files inside the task app, and its dashboard reads sit in
  `app/run/dashboard.rs`. STD-02 R45 gives each command noun one application unit, and
  `docs/architecture/orbit-core.md` already calls the present state temporary: the task
  app is the entry for the decision noun "until decisions get their own commands".
- **Most of what the task app asks of run is asked by delivery subjects, not by the task
  record.** The four job-port traits have 78 methods and 155 call sites in the task app.
  117 of those calls come from `recovery` (47), `external_merge` (17), `decision` (15),
  `hold` (13), `pilot` (13), `triage` (8) and `desktop` (4); 38 come from the record's
  own folders. The traits and their implementation changed together in 44 of 61 commits.
- **The delivery subjects do not cause the cycle.** The record's own folders still form a
  cycle of 38 entries when the delivery subjects are left out. Moving subjects out of the
  task app would not make the rest acyclic; slice E is needed either way.

Not measured: whether the count that decision names has stopped falling. It has no
recorded history.

## Checks before a slice is filed

These were assumed, not verified.

- **Nothing was compiled.** The import counts come from a hand-written path parser that
  follows re-exports inside the two apps; 12 sampled references were read against the
  source and all matched. It does not see method calls on values, macro-built names or
  trait implementations, and it counts written paths, not call sites.
- **Each move compiles alone.** Shown for the two trial moves by their pull requests'
  checks, unproven for the other seventeen. One way it fails is known and covered by step 4
  of a move slice (visibility). The visibility count is a name search:
  struct fields and uses from the test folders are not counted.
  `scripts/rust-style/check-parent-module-imports.py` rejects only `use super as x;` and
  `use super::{self as x}`, so a repointed `super::super::Name` passes it.
- **Guards were run on two moved trees only**, R1 and T1. What the dependency guard does
  after the other moves is read from the script, not from its output.
- **The top-level test folders may stay for a while.** No gate was found in
  `scripts/test-guards/` that requires a test file beside its source; other gates were not
  searched for that rule.
- **The CodeQL row.** That a row stops matching when its function path changes is taken
  from how the rows name functions; it was not tried.
- **Co-change follows renames imperfectly.** The two folders exist since 2026-11-25;
  earlier history was reached by rename following, and 281 of 599 files trace back to an
  add inside the folders. Pairs built from recently split files are undercounted.
- **The footprint rule orders the slices as described.** A workspace can list a path
  in `workflow.unlocked_context_paths`; then mixed footprints do not wait there. The
  workspace's setting was not read.
- **The security path list is the one in the script.** The completion hold rule of the
  workspace is configuration outside this repository and was not read.
- **The open-task table is a snapshot.** It was read once; file the slices against the
  list of that day.
- **Folder names.** `read` and `record` exist in both apps with the same meaning. Whether
  `submit` should be `write`, as in the task app, is a naming choice left to the first
  reader.

## Choices for the operator

Decided on 2026-12-24: the operator approved the layout and step 1 (choice 1). Writing the
order into the architecture page and its gate are step 2, which waits with step 3. Choice 5
is open, because T10 keeps its own yes. Choices 2 and 3 are open. The layout as approved
leaves `external_merge` where it is (choice 4).

1. **Approve the layout and its order.** Recommended. The move slices are mechanical; the
   two port folders ran first as the trial, and G follows when the last move has landed.
2. **Open a design for decisions as their own app.** Recommended, as a separate design
   after the moves. It reopens a point the approved design left open, so it is not part of
   this spec.
3. **Shrink the hubs after slice E.** Recommended later, by refusing a new sibling
   reference through a hub name in added lines, as the source-style gate does for inline
   paths. It costs one gate rule and no sweep.
4. **Leave `external_merge` where it is.** Recommended. Moving it under another folder
   changes a path the security rule names and buys nothing: it is already a folder with
   one subject.

5. **Say yes or no to T10.** It moves the recovery folders and rewrites one CodeQL model
   row in the same change. Recommended: yes, after an independent reading of that change.

## How the counts were made

- **Inventory:** every top-level entry of the two folders at `ae9202644e`, with lines,
  files and the first line of its module doc. Eight entries were recounted by hand.
- **Imports:** every `use` leaf and inline path in the two folders, resolved to the entry
  that defines the item. Cycles are strongly connected components of the entry graph,
  with the hub's re-export lines left out. The group figures come from the same data
  mapped to the folders of this spec.
- **Co-change:** `git log --since="2026-10-24 00:00:00" --no-merges -M`, one squash
  commit per pull request, 532 commits touching either folder; 15 commits that touch more
  than 25 entries are left out of the pairs. Six pairs were recounted with `git log`.
- **Port calls:** the method names of each port trait, matched as `.name(` in production
  files of the task app. No method name occurs in two traits.
- **Second count:** the reader of this spec recounted the imports with a parser of their
  own. It gives the same cycle of 61 entries in task, the same cycle of 11 and two pairs
  in run, and the same 24 and 7 folder pairs against the order. It finds 28 pairs of task
  entries that name each other where this spec says 31, and lower totals against the
  order (69 and 22), because it counts a name once per file and this spec counts every
  written path. The reader also compared every moved file against the risk patterns,
  which is how the first folder name for T2 was found to match two of them.

## Task References

- [ORB-41285] — the analysis this spec records
- [ORB-28440] — moved the job module into `app/run`
- [ORB-17936] — the job ports between task and run

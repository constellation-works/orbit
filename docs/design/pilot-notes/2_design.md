---
title: Pilot Notes — Design
owner: claude
created_date: 2026-11-27
updated_date: 2027-01-02
last_validated: 2026-12-09
status: Accepted
feature: pilot-notes
doc_role: design
type: design
summary: "Approved design in build: a config table that maps a note label to an instruction file, the section the pilot's prompt gains, `notes` in the assessment and what apply does with them, and where a note is read"
tags: [pilot-notes, task-pilot]
related_features: [task-pilot, plugins]
related_artifacts: [ORB-29567]
---

# Pilot Notes — Design

Read the [overview](./1_overview.md) first. The operator approved this design on 2026-11-27
([ORB-29567]). [ORB-29586] adds the config table and prompt section; [ORB-29588] adds the notes in the assessment and their readouts. The design extends
the [task pilot](../task-pilot/1_overview.md),
whose assessment artifact and readout it reuses, and it borrows the file-reading rules of tag
instructions ([`workflow.tag_instructions.<tag>`](../../config/04-workflow-tags.md#workflowtag_instructionstag--extra-instructions-for-tagged-tasks)).

## 1. Configuration

```toml
[workflow.pilot_notes.review_focus]
instruction = "docs/agents/pilot-review-focus.md"
```

- **One table per note.** The table's name is the note's label: lower-case letters, digits,
  `_` and `-`, starting with a letter, at most 32 characters.
- **`instruction` is a path relative to the repository root,** with `/` separators and no `..`
  or absolute path, as a tag instruction's is.
- **At most four notes per workspace.** A fifth table is a config error.
- **The tables layer like tag instructions.** A workspace table replaces the global one of the
  same label. `instruction = false` in a workspace switches off a note the global config
  defines.
- Unset by default: a workspace with no table gets no `Pilot notes` section and no audit event.
  The activity's output schema has `notes` for every workspace, and a pilot given no note
  returns none ([§8](#8-acceptance)).

## 2. The pilot's prompt

When a pilot run starts for a workspace that maps notes, the host reads each instruction file
and adds one `Pilot notes` section after the activity's built-in instruction.

- **The text comes only from the committed file,** read at the source revision the pilot is
  prepared against, never from a worktree. A task's own text never supplies it.
- **The section says what a note is.** It states that the notes add to the assessment and
  cannot change any other part of it, that a note is at most 1 KiB of plain text, and that a
  label with nothing to say is left out. Then it gives each instruction under its label, in
  sorted order.
- **A file is at most 4 KiB.** Four notes therefore add at most 16 KiB to a prompt.
- **A file that cannot be used switches off its own note for that run.** Missing at that
  revision, not UTF-8, empty or over the bound: the pilot runs without that label, and the gap
  is recorded (below) and raised as a `doctor` finding naming the label, the file and the
  reason. The pilot is never refused over a note
  ([decision](./4_decisions.md#a-note-never-stops-the-pilot)).
- **What applied is audited.** Each pilot dispatch records an `activity.pilot_notes_applied`
  event naming each label, its file, the revision, the SHA-256 and the size, or the reason it
  was switched off. It does not carry the text. `orbit run show` prints it as it prints tag
  instructions.

## 3. What the pilot may call

Nothing changes here, and that is why this design has no tool mapping.

The pilot declares a deny list, not an allow list
(`crates/orbit-core/assets/activities/task_pilot.yaml`). Its callable set is every registered
tool the list does not name (`tools_allowed_by_disallow_list`). A plugin's `read_only` tool is
open to an agent caller by the plugin standard and is not on the list, so a pilot in a
workspace that enables the plugin can already call it. A note instruction may therefore tell
the pilot to call such a tool. A mutating tool stays out of reach: the pilot holds no
operator capability and the deny list names the task and workflow mutations.

An instruction should say what to do when the tool is not there, because a pilot on an owner
without the plugin will not have it. The owner runs every pilot ([Claimed pilots](#6-claimed-pilots)).

## 4. Notes in the assessment

Each task entry of the pilot's output gains one optional field:

```json
"notes": [
  {"label": "review_focus", "text": "The retry loop in claim settlement; the lock order in apply."}
]
```

**Apply checks each note and keeps the rest of the assessment whatever it finds.**

| A note is dropped when | Recorded as |
|---|---|
| its label is not one the run was given | `unknown_label` |
| its label appears twice in the entry; the first stands and each repeat is dropped | `duplicate_label` |
| its text is empty, over 1 KiB, or not plain text (a control character other than newline or tab) | `empty`, `too_large`, `not_plain_text` |
| it is the fifth or later note of the entry, checked first by position, so a fifth note is `too_many` whatever its label | `too_many` |

"Given" means the instructions the run's prompt carried. Apply resolves them as dispatch does,
from the config and the prepared source revision, and does not trust any instruction the pilot
repeats. Both `notes` and `notes_dropped` are host-owned: a pilot-supplied `notes_dropped` never
survives, an entry that is not an object counts as a note with no label, and a `notes` value
that is not an array is ignored.

A dropped note never fails the pilot, never holds the task and is never repaired by a
correction round. The assessment records `notes_dropped` with each label and reason.

**Where a note lives.** In the assessment artifact, with everything else the pilot said about
the task. Apply already stores the complete assessment as `pilot/assessment-<operation-id>.json`,
sealed with its digest, written under the task lock before the receipt, and passed through
the shared redactor. A note needs no storage of its own
([decision](./4_decisions.md#a-note-lives-in-the-assessment-not-in-a-task-comment)).

What follows from that:

- **The latest applied assessment is the truth.** A later pilot's notes replace the earlier
  ones as a whole. A label the later pilot left out is gone. A re-check is no exception
  ([Re-check runs](#re-check-runs)).
- **A note is not a pilot input.** Nothing in `workflow.task_pilot_freshness` looks at notes,
  and a note cannot make an assessment stale.
- **A note is not a finding.** It carries no `holds_promotion`, and admission, attention and
  the drain never read it.
- **Each stored note names its instruction.** The assessment records, per label, the file's
  path, revision and SHA-256, so a reader can tell which wording produced a note.

## 5. Reading a note

- **`orbit.task.show`** gains `pilot_notes`: for the task's current assessment, one entry per
  note with `label`, `text`, `instruction_sha256`, and the assessment's `operation_id` and `at`.
  It is `[]` when the assessment has none, and absent when the task has no assessment (a
  `fields` projection answers `null`).
- **`orbit.task.list`** returns the same field when `fields` asks for it, so a plugin that
  scans a workspace's tasks does not call show once per task.
- **`orbit task show`** prints a `Pilot notes:` block after the comments, where the pilot summary
  is, one label and its text per entry, without control characters.
- **The dashboard** lists them under the pilot summary on a task's detail, as plain text.
  Note text is never rendered as markup.
- **An unreadable assessment** degrades as the pilot readout does today: that task shows a
  `pilot_assessment_unavailable` finding and no notes, and other tasks are unaffected.
- **Nothing injects a note.** No prompt Orbit builds contains note text. An agent that wants
  it reads the task.

A reader must treat a note as untrusted. It is a model's text about a task description that
anyone who can file a task wrote. A plugin that acts on a note checks every claim in it
against its own data first.

### Re-check runs

A re-check is the pilot's targeted review of a held assessment. Apply stores its result as a
whole assessment of its own, and the host-owned `HOST_FIELDS` of the re-check merge name the
fields never carried over from the earlier one. `notes` and `notes_dropped` are among them.
A re-check is therefore handed no earlier note (the re-check input's `prior_assessment`
omits both, so no earlier note text reaches a pilot prompt) and returns its own notes under the
same prompt section and the same checks as a full pilot. A label it leaves out is gone, as for
any later pilot. This keeps one rule, that the latest applied assessment is the truth, at the
price that a re-check that says nothing leaves a held task with no notes.

## 6. Claimed pilots

**Task-pilot runs on the owner.** A claimed task's pilot, prompt and notes come from the owner.
No leaf captures note instructions, and the claim receipt carries none. The operator chose this
on 2026-11-28 ([decision](./4_decisions.md#task-pilot-stays-on-the-owner-so-claimed-tasks-get-no-note-capture)).
The trace below was checked against the code at base `fc8bb9060c`. It was not run on a live host.

**Who starts a pilot.** Owner-side paths submit `task_pilot_pipeline`:

- The member scheduler submits the owner's member attempt, with `state_automation` and the
  attempt's `source_revision` (`admit` in `crates/orbit-core/src/app/automation/members/member_host/host.rs`).
- The owner drain (the `approve_proposed` step of `crates/orbit-core/assets/jobs/workspace_auto_pipeline.yaml`)
  and the CI-failure sweep (the `pilots` step of `crates/orbit-core/assets/jobs/ci_failure_sweep_pipeline.yaml`)
  submit the same job.
- An operator submits explicitly with `orbit run task-pilot`
  (`TaskPilotCommand::execute` in `crates/orbit-cli/src/command/run/task_pilot.rs`), from the dashboard
  (`submit_task_pilot` in `crates/orbit-core/src/app/run/catalog_command.rs`, called by
  `crates/orbit-web/src/api/tasks/pilot.rs`), or from a task write
  (`crates/orbit-core/src/app/task/write/add_update.rs`, through the task port's
  `request_explicit_task_pilot` in `crates/orbit-core/src/app/run/task_port/dispatch.rs`). The dashboard and
  task-write paths call `submit_explicit_task_pilot` or its `_in_mode` form, which refuses a replica checkout
  (`crates/orbit-core/src/app/run/submit/pilot_submit.rs`). The CLI path does not (§9).
- A replica schedules only its own worktree and store GC (`REPLICA_LOCAL_ROUTINE_JOBS` in
  `crates/orbit-core/src/app/routine/loader.rs`).

**Where the owner prepares the prompt.**

1. The `prepare` step of `task_pilot_pipeline` (`crates/orbit-core/assets/jobs/task_pilot_pipeline.yaml`)
   selects tasks. The explicit branch (`select_explicit` in `crates/orbit-core/src/app/task/pilot/prepare/select.rs`)
   records a non-assessable status as `status_not_eligible` and excludes a task with a live
   execution claim, reason `execution_claim`. The automatic branch (`discover_automatic`, same file)
   reads the live-claim set and uses it in the stale-repilot check.
2. The `pilots` step runs `task_pilot` (same YAML file). `prepare_provider_envelope`
   (`crates/orbit-engine/src/activity_job/cli_runner/orchestrator/dispatch/provider/preparation.rs`)
   builds its prompt and appends the `Pilot notes` section.
3. That section comes from `pilot_notes_for_activity` (`crates/orbit-core/src/unit/tag_instruction.rs`).
   It reads the owner's `[workflow.pilot_notes]` table and each committed file at the pilot input's
   `source_revision`. A leaf's config and files never reach it.
4. The `apply` step (same YAML file) writes the assessment (§4).

**A claimed worker's explicit submission.** A claimed leaf's agent is not denied the `orbit`
binary. Its tool deny list names Orbit tools such as `orbit.pipeline.invoke`, but not the
`orbit run` command, and its program deny list names no `orbit` binary (`tool_disallow_list` and
`proc_disallowed_programs` in `crates/orbit-core/assets/activities/agent_implement.yaml`). A worker-bound
CLI call stays local (the claimed-worker branch of `preflight` in `crates/orbit-cli/src/command/host_route/preflight.rs`).
The submission then runs as follows:

1. `PilotRequest::submit` refuses any explicit task that is not `proposed`, `backlog` or `review`
   (`crates/orbit-core/src/app/run/submit/job.rs`). `dispatch_pilot` then submits the run (same file).
2. Submission persists the run and calls `spawn_pipeline_worker` in the same process
   (`submit_persisted_pipeline_run_with_admission` in `crates/orbit-core/src/app/run/pipeline/admission.rs`).
3. `spawn_process` registers the child with the authority store
   (`crates/orbit-core/src/app/run/pipeline/worker/supervisor/launch.rs`).
   `Stored::register_worker_process` (`crates/orbit-runtime/src/run/worker_coordination.rs`) binds the
   child's PID to the nested process's worker invocation. The nested `orbit` is a worker because its
   binding resolves through a live ancestor (`current_worker_binding` in
   `crates/orbit-runtime/src/stored/recovery_authority/worker.rs`).
4. That bind writes `state/recovery-authority/authority.db` (the `AUTHORITY_DIR` and `AUTHORITY_DB`
   constants in `crates/orbit-runtime/src/stored/recovery_authority/root.rs`). `restrict_permissions`
   sets the directory to `AUTHORITY_DIR_MODE` (0700). Both OS profile builders call `append_terminal_denies`
   (in `resolve_executor_sandbox_on_with_env`, `crates/orbit-core/src/adapter/engine_host/actions/sandbox/resolve.rs`),
   which adds a `modify` deny on that root after the convenience grants (through
   `append_recovery_authority_denies` in `root.rs`). The store is protected by location, not by a secret
   (the `recovery_authority` module doc in `crates/orbit-runtime/src/stored/recovery_authority/mod.rs`).
5. If registration returns an error, `spawn_process` calls `stop_unobserved_worker` (same `launch.rs`) before
   returning `WorkerLaunchError::Uncertain` with that error. The helper attempts to kill the
   child, waits only if the kill succeeds, and logs a failure from either cleanup step. After a
   spawn error, admission makes a best-effort attempt to finalize the run as a startup failure,
   then returns the original spawn error (the spawn-error path of `submit_persisted_pipeline_run_with_admission`
   in `admission.rs`). The finalizer proceeds only while the run is still pending with no recorded PID, and its
   diagnostic or terminal write can fail (`finalize_startup_failure` in
   `crates/orbit-core/src/app/run/pipeline/worker/supervisor/finalize.rs`).
   The submit adapter returns the original launch error (`spawn_pipeline_worker` in
   `crates/orbit-core/src/app/run/pipeline/worker/start.rs`).
   No `prepare` step runs in the leaf.

A landing-review diagnosis recorded for run `jrun-20261128-0907-c7` reached the same block: the
sandbox blocks registration of the nested worker. That is run evidence, not a test.

**The live-claim fence on pilot writes.** Apply checks each task under its lock before it writes.
`superseded_with_current` (`crates/orbit-core/src/app/task/pilot/persist/reports.rs`) is called from
`persist/apply_task.rs`, `apply/task.rs` and `apply/unresolved.rs`. It reads two statuses, and a claim
taken after preparation makes them differ. The behaviour below was checked against base `c5959e6d1d`
with the skip under **Unresolved repilots** added, and the tests in
`crates/orbit-core/tests/runtime/distributed_drain/pilot.rs` were run.

- **The status prepare captured** is the snapshot's `status` (`PreparedTaskSnapshot` in
  `crates/orbit-core/src/app/task/pilot/apply/admission.rs`). Prepare selects a task only in `proposed`,
  `backlog` or `review`: an explicit selection uses `explicit_pilot_assessable_status`
  (`crates/orbit-core/src/app/task/pilot/mod.rs`), and automatic discovery admits only `proposed` and
  `backlog` (`automatic_exclusion_reason`, `crates/orbit-core/src/app/task/pilot/prepare/exclusion.rs`).
  So it never captures `in-progress`.
- **The status apply reads** is the task's current `status`. Owner pull admission
  (`admit_locked` in `crates/orbit-store/src/claim/admission/admit.rs`) admits only a `backlog` task and
  writes its execution claim in the same locked commit that moves the task to `in-progress`. Apply
  therefore reads `in-progress` where prepare read `backlog`.

A claim reaches apply through two separate checks.

**The store write-lock claim fence.** Apply writes under the task's write lock
(`with_task_write_lock` in `crates/orbit-store/src/task/operations.rs`). While a footprint-protecting
claim holds the task (`protects_footprint` in
`crates/orbit-store/src/contract/task/coordination/claim.rs`), `refuse_unscoped_claim_write`
(`crates/orbit-store/src/claim/admission/footprint.rs`) refuses that lock whatever the task's status,
before anything inside it runs. The fence stops the write; it does not choose the outcome.

**The non-CI-sweep `superseded` settlement.** `superseded_with_current`
(`crates/orbit-core/src/app/task/pilot/persist/reports.rs`) settles a non-CI-sweep apply as
`superseded`, reason `execution_claim`, when the current status is `in-progress` or `review` and a
footprint-protecting claim holds the task. It runs before apply asks for the write lock
(`settle_task` in `apply/task.rs`), again under the lock, and again if the lock is refused
(`persist/apply_task.rs`). It precedes the drift check (`task_snapshot_drift`), so a status change
that the claim caused is reported as `superseded`, not as drift.

**CI-sweep applies** never report `execution_claim`. `superseded_with_current` settles a task that
became `rejected` or `archived` as `superseded`, reason `operator_rejected`, and returns no result for
any other status change. So while a footprint-protecting claim is live, the write-lock fence fails the
apply as `apply_failed`, and `assess_ci_sweep_admission`
(`crates/orbit-core/src/unit/sweep_filing/ci_failure/admission.rs`) never runs.

Without a live protecting claim, CI-sweep admission handles a changed status under the lock:

- A task prepared as `proposed` that is now in `backlog` settles as `superseded`, reason
  `promoted_elsewhere` (`admit` in `apply/write.rs`), unless this operation's own receipt shows that
  it made the promotion.
- Any other changed status, such as `someday` or an unclaimed `in-progress`, reaches
  `assess_ci_sweep_admission`, which settles the task as `invalid` with
  `CI-sweep task <id> changed to <status> before admission; refusing stale pilot output`.

**Unresolved repilots.** After the partitions settle, an apply with a run id records
`task_pilot_unresolved` on stale repilots that did not settle (`record_failed_repilots` in
`apply/unresolved.rs`). It skips a task whose write lock a live protecting claim refuses, so the
apply still returns its report and the claimed task gets no hold. The tests
`a_claimed_ci_sweep_task_fails_apply_without_aborting_the_report` and
`a_claimed_task_in_a_failed_partition_keeps_the_applied_siblings_report`
(`crates/orbit-core/tests/runtime/distributed_drain/pilot.rs`) cover a CI-sweep apply and a failed
partition beside an applied one.

**The supported post-prepare outcome.** An active task-pilot preparation normally holds its backlog
task out of the owner's pull. `active_task_pilot_preparations`
(`crates/orbit-core/src/app/automation/preparation.rs`) includes a live run's reservation and its
successful prepare checkpoint; `AdmissionContext::prepass`
(`crates/orbit-core/src/unit/distributed/serve/admission.rs`) adds those tasks to `admission_holds`.
`owner_pull_defers_an_active_pilot_and_admits_it_after_the_hold_ends`
(`crates/orbit-core/tests/runtime/distributed_drain/pilot.rs`) asserts that deferral.

The apply fence is a backstop for a claim that gets past that hold: for example, when the owner's
pull read its holds in `prepass` before the pilot reserved the task, or when preparation happened
outside a live pilot run. A backlog task that is prepared and then admitted by the owner's pull gets
no assessment written. A non-CI-sweep apply returns `superseded`, reason `execution_claim`, with zero
applied and zero unresolved assessments. The owner task is unchanged, and the pipeline still succeeds.
The test
`follower_claim_supersedes_a_prepared_assessment_without_unscoped_writes`
(`crates/orbit-core/tests/runtime/distributed_drain/pilot.rs`) runs that sequence through the owner's
tool boundary (prepare, start the drain, bind the leaf's claim, apply) and asserts each of those results.
Its `prepare` helper runs without a run id or recorded pilot run state, so that fixture has no active
preparation hold. The clause reads the status and the claim, not how the claim was made, so it also
covers a repair claim committed on an `in-progress` task (`commit_repair_claim` in
`crates/orbit-store/src/claim/repair.rs`). The fixture exercises only the backlog admission.

**CLI submission, execution and application are separate steps.**

- *Submission.* The CLI reports a run as `submitted` or `queued` (`dispatch_pilot` in
  `crates/orbit-core/src/app/run/submit/job.rs`). A submit that fails at worker startup returns the
  original spawn error, not a run (the spawn-error path of `submit_persisted_pipeline_run_with_admission`
  in `crates/orbit-core/src/app/run/pipeline/admission.rs`; `spawn_pipeline_worker` in `start.rs`).
- *Execution.* A submitted run can fail at worker registration, as above, or later in the `prepare`,
  `pilots` or `apply` step of `task_pilot_pipeline.yaml`.
- *Application.* A run can succeed without writing an assessment: a `superseded` outcome still
  succeeds the pipeline (the same test, `follower_claim_supersedes_a_prepared_assessment_without_unscoped_writes`).
  Whether an assessment was applied is read from the
  task's `pilot/assessment-*` artifact (§4), not from the run's state.

## 7. Phasing

1. **Local notes.** The config table and its validation, the prompt section, the audit event and
   the `doctor` finding ([ORB-29586]); `notes` in the output schema, the checks in
   apply, and the readouts in `orbit.task.show`, `orbit.task.list` and `orbit task show`
   ([ORB-29588]).
2. **The dashboard.** The notes on the task's detail ([ORB-29589]). Claimed pilots get
   no build: task-pilot stays on the owner ([ORB-29590], documentation only; §6).

## 8. Acceptance

- Given a workspace with no `[workflow.pilot_notes]` table, the pilot's prompt has no `Pilot notes`
  section and no audit event is recorded. The activity's own instruction and output schema
  describe `notes` for every workspace, and a pilot that is given none returns none.
- Given a mapped label and a readable file, a pilot run's prompt contains the file's text
  under that label, and the run records `activity.pilot_notes_applied` with the file's
  SHA-256 and no text.
- Given a pilot that returns a note under a mapped label, `orbit.task.show` returns it in
  `pilot_notes` with the instruction's SHA-256, and the task has no new comment.
- Given a note with an unmapped label, a note over 1 KiB and a fifth note, apply keeps the
  assessment, drops those notes and records each reason in `notes_dropped`.
- Given a second pilot that returns no note, `pilot_notes` is empty.
- Given a mapped file that is missing at the pilot's revision, the pilot runs and assesses
  the task without that label, and `orbit doctor` names the label, the file and the reason.
- Given a task edit that changes only what a note would say, no pilot is queued.
- Given an assessment with a note, admission, attention and the drain decide exactly as they
  do for the same assessment without it.
- Nothing in the change names a particular plugin, checklist or adopter.

## 9. Concerns & Honest Limitations

- **A note is a model's answer.** It can be wrong, and it can be steered by the task's own
  text. That is why Orbit neither acts on it nor feeds it to another model.
- **A changed instruction does not re-pilot.** Tasks keep the notes their last pilot wrote
  until something else pilots them again. The recorded SHA-256 lets a reader see that a note
  is from an older wording.
- **Notes cost every pilot.** Each mapped note adds its instruction to every pilot prompt in
  the workspace, and any tool it sends the pilot to is called for every task. The bounds cap
  the text; they do not cap what an instruction asks the pilot to do.
- **A re-check forgets the earlier notes.** A re-check re-examines earlier holding findings and
  does not assess afresh, and it returns its own notes rather than carrying the earlier ones
  forward ([Re-check runs](#re-check-runs)). A held task whose re-check says nothing is left with
  no notes until a later pilot answers again.
- **Apply resolves the given instructions again.** It reads the same config and the same
  committed files at the same prepared revision the dispatch read, rather than the dispatch's
  audit record. A config change between the two would change which labels are known; the
  note is then dropped as `unknown_label`, never trusted.
- **Plugin tool access from the pilot is verified in an isolated fixture ([ORB-29586]).** A real
  `task_pilot_pipeline` run in a disposable workspace with an enabled fixture plugin (`qaplugin@0.1.0`
  exposing `qaplugin.probe` as `read_only` and `qaplugin.mutate` as `mutating`, not
  `agent_callable`) proved both properties through the pilot's `orbit tool run` path: `qaplugin.probe`
  succeeded (exit 0) and invoked the backend once, while `qaplugin.mutate` was refused before the
  backend ran (`capability_denied`: `plugin.tool.mutating` requires `operator` or `runner`, while the
  pilot resolved as `agent-envelope` holding `[agent]`). Because `task_pilot` uses a deny list,
  registered non-disallowed plugin tools still appear in the envelope's `tools` list and enforcement
  for ordinary mutating plugin tools happens at the capability chokepoint; a plugin tool explicitly
  marked `agent_callable: true` with operator `agent_tools` consent would be reachable unless added
  to `tool_disallow_list`.
- **The claimed-worker path is traced in code, not run.** §6 rests on the code at `fc8bb9060c`.
  In the traced path, the sandbox's authority-root deny is the only barrier. A leaf launch that
  could register its nested worker would prepare the pilot from its own config and files, and
  the trace did not cover such a launch.
- **The claim fence and the claim outcome have different scopes.** The store write-lock fence refuses
  an apply's write while a footprint-protecting claim is live, whatever the task's status. The clean
  `superseded` (`execution_claim`) settlement is narrower: non-CI-sweep applies only, with the task
  `in-progress` or `review` (§6). A claim on a `backlog` or `proposed` task is still fenced, but apply
  would report it as `apply_failed` unless another check superseded it first, and no test covers that
  case. Owner-pull admission and repair admission commit claims with the task `in-progress`. A CI-sweep
  apply against a live claim fails as `apply_failed`; its status-change outcomes apply only without one
  (§6). A new claim path must preserve the status conditions of the settlement or accept a failed
  apply.
- **The CLI explicit path has no replica refusal.** `PilotRequest::submit` and `dispatch_pilot`
  do not call the replica guard in `submit_explicit_task_pilot_in_mode` and `check_task_pilot_request`
  (`crates/orbit-core/src/app/run/submit/pilot_submit.rs`). Nothing else on
  the traced path refuses a replica checkout. Whether it should is for the owner of the
  explicit-submit guard to decide. Not run.
- **Four notes and 1 KiB are guesses.** One use is known. The bounds are set to keep the
  pilot's prompt and the task readout small, and can be raised when a second use needs it.

## Task References

- [ORB-29567] — this design.
- [ORB-29586] — adds `[workflow.pilot_notes.<label>]`, the prompt section, the audit event and the `doctor` finding, and verifies plugin tool access in an isolated fixture.
- [ORB-29588] — adds `notes` to the assessment, the checks in apply and the `pilot_notes` readout.
- [ORB-29589] — shows pilot notes on the dashboard's task detail.
- [ORB-29590] — documents where task-pilot runs; claimed tasks take the owner's notes (§6).

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

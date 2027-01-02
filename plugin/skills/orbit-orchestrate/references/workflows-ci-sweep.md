# Pilot and file CI sweep repairs

## Contents

- [Sweep filing and pilot admission](#sweep-filing-and-pilot-admission)
- [Withheld and settled outcomes](#withheld-and-settled-outcomes)

## Sweep filing and pilot admission

CI-sweep filing is deliberately non-executable: `file_ci_failure_tasks` always
creates `proposed` tasks. The CI job invokes `task_pilot_pipeline` for each new task
and retries matching tasks a prior pilot left proposed, carrying explicit promotion
authority into its deterministic apply boundary.

Invalid or empty selectors, pilot failure, duplicates, already-landed work, conflicts, holding warnings and a
`no-auto-approve`, `no-drain` or `workflow.approval_hold_tags` tag leave that task proposed without blocking
other pilot children.

The [withheld and settled outcomes](#withheld-and-settled-outcomes) name the
classification each one records and the operator's next step.

A `blocked_by` finding, or a holding utility or surface finding, holds unless it
names prerequisites and every one is done (in this workspace, or in another
registered workspace resolved through its registered owner) or enforced by a stored
dependency edge. Free text, missing tasks and unfinished prerequisites still hold,
wherever registered.

Admission decides from the edges in the atomic pilot write and completion statuses
read under the dependency locks; replay uses only stored edges. A drain rechecks
named prerequisites under their locks before approval. `adr_conflicts`,
`contract_conflicts` and deterministic `validation_tool_warnings` entries always
hold; `contract_conflicts` entries carry no `holds_promotion` field and have no
opt-out.

A criterion contradicting the pinned code or contract goes in `contract_conflicts`,
never a surface or utility finding. Surface and utility findings use
`{text, holds_promotion}`: true holds for wrong behavior or an unreachable validation
requirement; false keeps an advisory observation without holding promotion or
showing it as held. Legacy plain-string surface and utility warnings still hold
unless they name only recorded dependencies or done tasks.

Advisory findings stay in the assessment artifact named by the one-line receipt in
`orbit task show` and the worker's brief; fetch it with `orbit.task.artifact` action
`get`. An `orbit run auto --approve-proposed` drain instead hands the same apply
boundary a drain-scoped authority, verified against the drain that dispatched the
pilot. A standalone task-pilot run has no promotion authority.

The source run/job/SHA/step stays in the task description; parent and child run
state keep the pilot run ID, result and admission decision. Filing clusters failures
by a normalized error signature that prefers a concrete test or panic identity over
ANSI styling, generic runner/cargo/nextest trailers and assertion payload help text;
the raw excerpt stays in the description.

Runner `Run` groups keep printed-command provenance through their closing
`##[endgroup]`: command headers and bodies are reproduction context, never emitted
failure anchors. An unclosed group, or a prefix ending in an orphan closing
delimiter, cannot establish a source cause. Genuine emitted annotations, compiler
diagnostics and test/panic identities keep their precedence after the command
display closes.

Repair excerpts stay bounded around that emitted diagnostic, even when later cleanup
would fill a tail-only excerpt. Landing refuses attribution from incomplete sources
or truncated displays without a complete failing command; this grants no new repair
or merge authority.

The sweep routes each repair to a host that can reproduce it. Collection reads each
failed job's runner labels from the GitHub jobs API; when a snapshot has none,
filing falls back to the workflow's literal `runs-on` in the checkout. `macos-*`
tags the task `os:macos` and `ubuntu-*`/`linux` tags it `os:linux`. A Windows or
unrecognised runner, or a cluster mixing one in, adds no `os:` tag: no Windows host
exists, and an unclaimable task is worse than one any host may take.

The `Runner OS:` description line and the filing's `runner_os` entries record the
evidence. A Linux owner then leaves an `os:macos` repair in its backlog for a macOS
pull-drain follower instead of blocking on it. To reroute a task, retag it with
`orbit.task.update` (see
[task authoring](../../orbit/references/task-authoring-create.md#host-os-routing)).

## Withheld and settled outcomes

Admission checks run in the order of the table below. The first match sets the
classification the task records; later matches stay in the evidence. A task that
no check withholds is promoted when its pilot named selectors and the run carried
promotion authority.

| Classification | Why the task stays proposed | Operator action |
| --- | --- | --- |
| `no-auto-approve` or `no-drain` | The filer tagged the task out of automatic approval. `no-drain` implies this opt-out, so it holds the sweep as well as drain approval. The classification is the tag's own name. | Read the pilot assessment. Approve the task by moving it to `backlog` (`orbit tool run orbit.task.update --input '{"workspace":"<selector>","id":"<task-id>","status":"backlog"}'`), or remove the tag so a later sweep run can promote it. |
| `approval_hold_tag` | The task carries a tag `workflow.approval_hold_tags` keeps for a person (default `security`, `security-review` and `breaking-change`). | Read the pilot assessment and approve the task, or leave it to the operator. A person's approval releases it; do not remove the tag to get it promoted. |
| `stable_tier_breaking` | The change is a breaking change to a stable tier, and the stable-tier hold has not cleared it. | Follow the `pilot_hold` attention item, whose summary names the next step ([attention reading](../../orbit/references/attention-reading.md)). |
| `release_publication_or_operator_action_needed` | The only correct repair is a release action the pilot named, such as publishing or tagging a version the repository already records. Automation never performs it. The task stays proposed in quarantine, holding the red run, the pilot's finding and the selectors it withheld. | Perform the named release action. Once it fixes the failure, archive the task with a `covered_by` relation, as [CI findings](recovery-ci-findings.md) describes for a hand fix. |
| `release_promotion_or_hotfix_needed` | The failure is release-only (no integration-branch run shares its cluster), and the pilot found the repair already on the integration branch. Automation performs neither promotion nor hotfix. The task stays proposed in quarantine with the covering repair as evidence. | Promote the verified integration-branch repair to the release branch, or prepare an authorized hotfix. Once the release carries the fix, archive the task with a `covered_by` relation. |
| `already_landed` | The pilot cites a covering repair already on the base branch. Automation does not archive the task. | Confirm the covering evidence, then archive the task with a `covered_by` relation to the covering task or PR. |
| `duplicate` | The pilot names an existing task that covers the same failure. Automation does not archive the task. | Reject the proposal with a link to the covering task, as [CI findings](recovery-ci-findings.md) describes for proven duplicates. |
| `warnings` | At least one holding finding remains. Each entry records its `field`: `start_prerequisites`, `blocked_by`, `adr_conflicts`, `contract_conflicts`, `utility_warnings`, `surface_warnings` or `validation_tool_warnings`. Advisory findings (`holds_promotion: false`) are not listed. | Fix what each finding names in the task, then request a fresh assessment: from an agent session, raise `orbit.task.recover` action `repilot` as an `orbit` act via `orbit.decision` action `raise` instead of relaying the CLI command; from an operator shell, run `orbit task repilot <task-id>`. A comment alone does not clear a hold; see [pilot warning holds](workflows-pilot-holds.md). |
| `pilot_verified_no_diff` | The pilot verified that the finding is already fixed and cited commits as proof. Promotion never happens. After the pilot write, automation archives the task with a system comment, and this is the only withheld outcome it archives. That happens only when every cited commit exists and at least one is an ancestor of the base branch that relates to the finding. Commits the finding itself names do not count. | If the task stays proposed, check the cited commits. Archive it when the fix is on the base branch, or re-scope it when the pilot is wrong. CI-sweep tasks never receive `no-diff-expected`, so a no-diff verdict never leads to approval. |
| `no_actionable_selectors` | The pilot returned no non-empty selectors, or a disposition other than `selectors`, such as `host_operational`. | For missing selectors, name the files the fix touches in `context_files`, then request a fresh assessment: from an agent session, raise `orbit.task.recover` action `repilot` as an `orbit` act via `orbit.decision` action `raise` instead of relaying the CLI command; from an operator shell, run `orbit task repilot <task-id>`. For a host-operational disposition, follow the host-operational guidance in [pilot admission](orchestration-pilot-admission.md). |
| `promotion_not_authorized` | The pilot results were applied, but the run carried no CI-sweep promotion authority. A standalone `orbit run task-pilot <task-id>` never promotes. | Nothing in the task needs repair. The next sweep run retries a task a prior pilot left proposed, with authority. Or approve it yourself after reading the assessment, as in the first row. |

These outcomes settle the task as `superseded` without a promotion decision. Each
is reported as the task's outcome with the reason named here:

- `operator_rejected`: an operator rejected or archived the task before admission.
- `piloted_elsewhere`: another active task-pilot run was already preparing the task.
- `promoted_elsewhere`: another pilot, a drain or the operator moved the task from
  `proposed` to `backlog` before admission. A promotion that this sweep's own write
  already landed does not count.
- `pilot_verified_no_diff`, on a retry: the task's current pilot assessment already
  verified that it needs no change. Preparation excludes the task with this reason,
  and apply settles it `superseded`. The retry writes no promotion and no archive.
- `pilot_reservation_lock_busy`: the task could not be reserved before assessment.
  Only this preparation attempt is superseded, not the task, so the sweep does not
  fail and a later run can prepare it.
- Changes after preparation, rechecked under the task locks: `task_edited`,
  `material_changed` or `context_creation_changed` when the task was edited, its
  material changed or its creation grant changed. The assessment is not applied.

Unlike non-CI-sweep applies, CI-sweep applies never report `execution_claim`
supersession. If a protecting execution claim holds the task, the store write
lock refuses the write before admission runs: the task outcome is `apply_failed`
in the structured report while the claim stays live, and apply records no
`task_pilot_unresolved` hold for the refused write.

When the write lock allows it (no protecting claim holds the task), a status
change other than rejection, archive or promotion to backlog reaches CI-sweep
admission, which refuses the stale pilot output (`invalid`) instead of settling
the task as `superseded`.

None of these superseded outcomes needs an operator step: automation writes no
promotion for them, and the task keeps the state the earlier change left it in.

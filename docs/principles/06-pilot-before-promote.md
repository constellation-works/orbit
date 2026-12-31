---
type: context
summary: "Pilot before promote: a task is checked against the current code before it enters the backlog, and the pilot holds it when the brief contradicts the tree"
last_validated: 2026-11-29
tags: [principle, task-pilot, admission, promotion]
related_features: [task-pilot, automation-triggers, routines, resident-orchestrator, distributed-drain]
created_date: 2026-11-27
---

# Pilot Before Promote

A task is checked against the current code before it enters the backlog. The pilot settles its footprint, complexity and crew, and holds the task when the brief contradicts the tree. Skipping the pilot is the operator's choice.

## Why

A task is written from memory of the code, and the code moves. By the time an agent picks the task up, the work may already have landed, a named file may be gone, or the acceptance criteria may ask for something no lane can check. An implementer that starts from such a brief spends a whole session finding out, and the finding arrives as a failed run.

Orbit could have admitted every proposal as written and let the implementer discover the mismatch. It asks a cheaper reader first. The pilot reads the brief against the tree once, before any delivery slot or lock is spent, and writes down what it found. Parallel scheduling needs the same read: the lock set comes from the footprint the pilot settles ([declared footprints](./04-declared-footprints.md)), and the crew pool comes from the complexity it assesses.

## In practice

- **What the pilot settles.** It writes the task's `context_files`, assesses complexity, and leaves a sealed assessment as a task artifact with a one-line receipt comment ([assessment persistence](../design/task-pilot/2_design.md)). The implementation crew is drawn from the pool for the assessed complexity, and an explicit crew assignment is kept ([crew pools](../config/06-crews.md#automatic-crew-pools-by-complexity)).
- **It runs by itself.** The seeded `task_pilot` routine pilots eligible new tasks, and an `--approve-proposed` drain pilots a stale or unassessed proposal the same way ([routines](../design/routines/1_overview.md), [pilot eligibility](../design/automation-triggers/2_design.md#6-pilot-eligibility-and-freshness)). Preparing a task never approves it.
- **It holds what contradicts the tree.** A duplicate, an already-landed task, a footprint the pilot could not resolve, work needing an operator's validation, a host or OS the owner lacks, and a holding warning finding each withhold the task. Each hold has its own classification: `pilot_duplicate`, `pilot_already_landed`, `pilot_footprint_unresolved`, `operator_validation`, `host_operational`, `native_os` ([distributed-drain runbook](../runbooks/RB-36-distributed-drain-inspection.md)). A `proposed` task with a holding warning waits there while the warning still holds, until an operator decides it. When the warning findings no longer hold — each named prerequisite finished or already enforced by a dependency edge — the warning releases without an operator decision on the dependent, and the attention items and the dashboard's Pilot warnings callout say which edits clear a warning that still holds ([pilot warning holds](../design/automation-triggers/2_design.md#61-pilot-warning-holds-pilot_warnings_held)). The release takes one of two routes. A task on a typed `warnings` drain hold is reselected for a fresh pilot, and the drain approves it on that pilot's assessment. A task whose explicit or routine assessment is still current is promoted by reuse: the drain reruns the promotion check on that certified assessment and promotes it without a new pilot run, and an unfinished or missing prerequisite keeps it held. Once a task is in the backlog, admission no longer holds it on warnings ([decision](../design/automation-triggers/4_decisions.md#no-pilot-is-an-operator-skip-of-pilot-admission)).
- **Manual dashboard QA.** Single-host manual QA is feasible using the host
  browser kit. Before delivery, the pilot holds a criterion requiring manual
  QA with a second registered host, a real remote host selected in the picker,
  or a real accepted Fleet pull; it names the criterion and suggests harness
  evidence instead. A criterion the pilot types `post_deploy` is the exception.
  Only the deployed build on the host it names can evidence it, so the pilot
  records it without holding admission, and the implementer hands it off as
  owed after deploy ([owed criteria](../../crates/orbit-core/assets/skills/orbit/references/task-execution-post-deploy.md#criteria-owed-after-deploy)).
  The hold still applies to any multi-host manual QA criterion the pilot does
  not type `post_deploy`.
- **An edit or rule change makes the assessment stale.** Changing the description or acceptance criteria, or changing Orbit's shipped pilot feasibility rules, holds dispatch as `pilot_assessment_stale` until a new assessment completes (a backlog task with a kept publication, meaning a final-recovery or failure-handoff pull request a requeue preserved and the next run would still adopt, and no unresolved failed pilot skips automatic feasibility-only re-pilots and is not held by stale feasibility rules alone, while findings, requirement edits, native-OS holds and explicit operator re-pilots still apply). The hold names its remedies: a new pilot (`orbit task repilot <id>`, with a drain or routine queueing one automatically when no claim holds the task) or the operator's skip. A requested re-check of a receipt with outdated feasibility rules runs a full assessment with `mode_reason: feasibility_rules_changed`. If a task-pilot run already holds the task, an `orbit.task.update` with `repilot: true` defers a changed description or acceptance criteria without submitting another run; freshness discovery re-assesses the task after the current run finishes. A `context_files`-only edit with `repilot: true` keeps the `PilotRunning` refusal, because a selector edit does not reopen a clean assessment. While readiness reports a task as preparing, the dashboard labels its pilot control **pilot running…** and disables it. Other edits, such as tags, comments or priority, do not stale it ([freshness settings](../config/24-workflow-budgets-and-pilot.md#set-when-a-task-is-piloted-again)).
- **Some host holds survive plan and selector edits.** A `sandboxed_git_metadata` or `claimed_decision_route` finding in the pilot's `utility_warnings` creates `host_operational_handoff` even when the disposition is `selectors`; changing the plan or `context_files` does not release that hold while the warning remains.
- **Promotion reads the assessment.** A drain that approves proposals, the CI sweep and a resident with the `promote_held` right approve only a task whose latest assessment is current and clean, and refuse one without it ([mandate and authority](../design/resident-orchestrator/specs/mandate-and-authority.md#rights--tools), [resident re-pilot](../design/resident-orchestrator/4_decisions.md#residents-re-pilot-and-requeue-under-dispatch)).
- **Backlog work waits for preparation when a pilot is enabled.** A task with no footprint waits as `awaiting_footprint` while a local pilot can supply selectors, then as `awaiting_exclusive_slot` until it can run alone. The operator's `readiness-waived` tag or the absence of any enabled `preparation_eligible` routine waives both the empty-footprint rule and the unassessed-complexity gate. A definition that cannot be read or parsed is not that absence: both guards stay and the drain reports the configuration problem. A host-local pause keeps the pilot enabled for admission. A drain with `--approve-proposed` still prepares its own proposals ([disabled-pilot admission](../design/automation-triggers/specs/unprepared-admission.md)).
- **Skipping is the operator's.** The `no-pilot` tag admits a task past a stale assessment and the ordinary holds. Adding it to a task a pilot has assessed or is preparing is refused for any writer but an operator, and the operator's write records a `pilot_skipped` history entry with the requirements it dispatched unassessed ([decision](../design/automation-triggers/4_decisions.md#no-pilot-is-an-operator-skip-of-pilot-admission), [operator admission](./05-operator-admission.md)). The tag leaves a current host-operational hold in place, which only an operator decision, a re-scope or a newer assessment resolves ([narrowing](../design/automation-triggers/4_decisions.md#no-pilot-leaves-a-current-host-operational-hold)).

## What it costs

- **Latency.** A task waits in `proposed` for a pilot run, and an edit sends it back for another. An operator who has just settled the footprint and criteria pays for a second assessment that adds only delay, which is why the skip exists.
- **Agent sessions.** Every pilot is a provider run, and the drain and routine spend them on tasks that turn out clean.
- **A read, not a proof.** The pilot reads the tree at one revision. A task can still be wrong about a file it did not read, and a held task can be held for a finding the operator judges wrong.
- **Unassessed dispatch.** A skipped task can run on requirements no pilot has read, including ones an earlier assessment flagged. The `pilot_skipped` entry is the only record, so audits read history, not the receipt.

## Applying it

Ask of a new path into the backlog: has the brief been read against the tree it will change, and does that read decide the footprint, the complexity and whether to hold? If not, send the task through the pilot or its assessment, and do not add a second check with its own rules.

Where it does not apply: the operator's own decision on a held task. The operator can approve a proposal over a pilot warning ([tasks](https://orbit-cli.com/concepts/tasks/)) or skip the pilot with `no-pilot`, and the tag is the visible form of that choice. The principle stops an agent skipping the check, not the operator.

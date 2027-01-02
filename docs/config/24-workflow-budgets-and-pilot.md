---
type: context
summary: "How to set agent wall-clock time budgets, task-pilot freshness rules, mid-run steering comments, and how Orbit computes a task's riskiness score."
reader: "an operator tuning agent time budgets, task-pilot freshness, mid-run comment delivery, and risk scoring"
question: "how do I set agent time budgets, repilot cadence, mid-run comments, and risk scoring?"
created_date: 2026-12-10
---

# Agent budgets, task piloting, steering, and risk

Set agent wall-clock budgets under `[workflow.activity_timeouts]`, control repilot freshness under `[workflow.task_pilot_freshness]`, deliver operator comments mid-run with `[workflow.mid_run_steering]`, and read each task's size-based riskiness score on the dashboard.

The task pilot is the agent run that assesses a task before work starts, a routine is scheduled automation, and an owner holds task records while followers pull work. See [Workflow configuration](03-workflow.md#terms-on-this-page) for core workflow terms.

**On this page**

- [Set when a task is piloted again](#set-when-a-task-is-piloted-again)
- [Change an agent's time budget](#change-an-agents-time-budget)
- [Deliver operator comments mid-run](#deliver-operator-comments-mid-run)
- [Read a task's riskiness score](#read-a-tasks-riskiness-score)

<a id="workflowtask_pilot_freshness--when-a-task-is-piloted-again"></a>

## Set when a task is piloted again

The task pilot assesses a task before work starts. `[workflow.task_pilot_freshness]` decides when that assessment is stale and the task is piloted again.

```toml
[workflow.task_pilot_freshness]
material_fields = ["title", "description", "criteria", "plan", "selectors"]
source_sensitivity = "ignore"
```

| Key | Default | What it does |
|---|---|---|
| `workflow.task_pilot_freshness.material_fields` | `["title", "description", "criteria", "plan", "selectors"]` | **Advanced.** Task inputs checked for drift while a pilot is prepared and applied. |
| `workflow.task_pilot_freshness.source_sensitivity` | `ignore` | **Advanced.** Whether a move of the observed branch head makes an assessment stale. |

A task-pilot routine's `trigger.state.freshness` overrides either key. The order is routine, then this table, then defaults. The resolved value still guards prepare and apply drift. See [automation triggers](../design/automation-triggers/references/operations.md).

### Fields that count as drift

Name at least one of these in `material_fields`.

| Field | What it covers |
|---|---|
| `title`, `description`, `criteria`, `plan` | The task's own text. |
| `selectors` | `context_files`. |
| `tags`, `tools`, `type`, `complexity` | The task's labels and settings. |
| `crew` | The stored crew and its resolved model and provider. |
| `relations`, `dependencies` | Each dependency's status and meaning. |
| `instructions` | `AGENTS.md` and `CLAUDE.md` at the pinned revision. |

### Source sensitivity

- `ignore`: a branch head move never makes an assessment stale. The pinned revision is still recorded.
- `context_files`: the head changed a path a selector names. `file:` and `dir:` match by prefix, and `symbol:` through its file.
- `any`: every move makes it stale.

### What queues a fresh pilot

For an applied assessment, an edit to the description or criteria queues a fresh pilot through the task-pilot routine. A change to Orbit's shipped pilot feasibility rules also queues a fresh assessment and holds dispatch while the latest receipt lacks the current rules, except for a backlog task with a kept publication and no unresolved failed pilot. A publication is kept when a requeue preserved it and the next run would still adopt it: a final-recovery publication (`published_resume`), or a failure-handoff `[BLOCKED]` pull request. A discarded candidate, or a task change adoption refuses, ends the exception. A publication record that cannot be read keeps the dispatch hold and withholds the automatic pilot. For a task the exception covers, automatic pilots skip feasibility-only re-pilots and stale feasibility rules alone do not hold its dispatch, so its selectors and crew stay intact for PR adoption (explicit operator re-pilots still run). This includes receipts written before Orbit recorded the rules and receipts written under an older deterministic feasibility classifier version. Feasibility rules apply independently of the configured material fields and source sensitivity. The digest covers both the marked feasibility section of the pilot prompt and the version of Orbit's deterministic feasibility classifiers; changes outside both leave it unchanged.

The routine queues these assessments when it admits the task and no live execution claim or unresolved failed pilot holds it. A fresh assessment that finds an instruction to write the managed checkout's Git metadata holds for operator action. In particular, a `sandboxed_git_metadata` or `claimed_decision_route` utility warning records a `host_operational_handoff` hold even with `disposition: selectors`; while the warning remains, plan and `context_files` edits do not release it. For a rebase, remove the instruction and let the delivery pipeline synchronize the base. For a delegated owner decision raise with no claimed-owner write route, provide an authorized owner handoff or rewrite the task to split the owner decision action from portable implementation.

A requested re-check of a receipt made under older shipped feasibility rules becomes a full assessment with `mode_reason: feasibility_rules_changed`; it does not reuse that receipt's re-check findings.

Edits to the other fields never queue one on their own.

#### During a live pilot

A live pilot run withholds preparation across consumers. During that hold:

- `repilot: true` defers an update only when its description or criteria changed. It saves the requested fields without submitting duplicate work.
- Freshness discovery selects the task after the current run finishes.
- A `context_files`-only update with `repilot: true` is refused as `PilotRunning`.
- After a pilot, a selector edit by itself reselects only when the latest assessment holds a warning or an admission hold.

#### Drains and scheduled discovery

An `--approve-proposed` drain queues a fresh pilot automatically when no live execution claim holds the task, and its certified description or criteria changed, or other material did. Other material means selectors, complexity, crew or provenance, relations, or a configured material field. It pilots the task the way it pilots a new proposal.

Scheduled discovery does so when the certified description, criteria or shipped feasibility rules changed, and no live execution claim holds the task (skipping feasibility-only re-pilots for a backlog task with a kept publication).

A failed repilot holds the task until its meaning changes again or an operator acts. A standalone selector-only repilot that fails on a task-dependent outcome records no hold, so scheduled discovery selects the task again while its warning or admission hold stands.

#### Edits to `context_files`

A person's or agent session's edit to `context_files` on a proposed or backlog task queues a fresh pilot the same way. It applies only when the latest assessment holds a warning or an admission hold. History records `pilot_context_files_edited` against the assessment it follows.

These do not queue one, so a pilot cannot re-trigger itself:

- a comment;
- a plan or execution-summary update;
- the pilot's own selector writes;
- a run's `context_files_widened` records.

#### Ask for a pilot yourself

The `pilot_warning` and `pilot_hold` attention items and the dashboard's **Pilot warnings** callout say which edits clear a hold. After editing the description, acceptance criteria or `context_files`, run `task repilot`, since automatic re-pilot depends on the routine. A comment alone does not clear the hold.

An operator can request a pilot with any of these:

- `orbit task repilot <id>`;
- `orbit.task.recover` action `repilot`;
- task update `repilot: true`;
- a decision option action `re_pilot`.

A request naming a task tagged `no-pilot` is refused unless forced with `orbit task repilot <id> --force`. Tasks tagged `no-diff-expected` or its alias `no-diff-needed` are skipped only by the `task_pilot` routine; manual CLI, dashboard, MCP, decision `re_pilot`, edit `repilot: true` and drain/sweep child requests still pilot them without `--force`.

### What holds dispatch after an edit

A description or criteria edit, or an outdated shipped feasibility-rule digest, holds dispatch as `pilot_assessment_stale` until a new assessment completes. Two tags change that.

- A task tagged `no-diff-expected` or `no-diff-needed` has no pilot hold, `host_operational` included.
- An operator can skip pilot admission with `no-pilot`. It bypasses a stale assessment and ordinary findings, but not a current `host_operational` hold.

Adding either tag after a receipt, or while a pilot is pending, requires operator authority. Other readiness and delivery holds still apply.

### Approval under an `--approve-proposed` drain

The drain checks freshness under the approval lock. It compares against the exact material certified by the pilot's atomic write.

- The pilot's OS routing tag, selectors, complexity and automatic crew redraw permit approval.
- Later tag, crew, assignment provenance, relation or configured material edits withhold it.
- The `no-auto-approve` and `no-drain` opt-outs always win, and so does a tag listed in [`workflow.approval_hold_tags`](04-workflow-tags.md#hold-proposals-for-a-person).
- A proposal carrying `no-diff-expected` may omit `context_files` and assessed complexity (its alias `no-diff-needed` waives neither unless assessed), and non-routine callers (`--approve-proposed` drains and reused CI failure sweep owners) still pilot it unless `no-pilot`, `no-auto-approve` or `no-drain` holds it. An open plugin decision (`decision_pending`), assignment to a human crew (`human_crew`), `no-pilot`, the `no-auto-approve`/`no-drain` opt-outs and a listed hold tag are independent holds and still apply.
- Replayed writes use their recorded audit, not the task's current values. A pending approval from an older audit without that record needs a new assessment.
- Approval preserves routing and native-host admission holds.

A fresh assessment from an explicit or routine pilot is approved without another pilot.

A stale one is selected again for a fresh drain pilot, like a new proposal, when its
certified description or criteria, or other material, drifted and no live execution
claim holds it. A failed repilot, a warning with findings, a live claim or a running
pilot keeps it proposed until that hold is resolved. A typed `warnings` hold is
rechecked on each drain pass; when no findings remain, for example because a named
prerequisite has finished or is already enforced by a dependency, the drain selects
the proposal for a fresh pilot without a task edit or operator action. Legacy
note-derived warning holds have no typed receipt to re-evaluate, so they stay held
until the task changes or an operator acts.

### Backlog work with no footprint

A backlog task with no `context_files` and no `no-diff-expected` tag holds no file lock.

In a local drain or discovery ship with more than one slot (`max_active_leaf_runs` > 1), it waits as `awaiting_footprint`. That lasts while an enabled `preparation_eligible` routine owned by this host would still prepare it. The wait is at most the trigger's `max_wait_minutes + deadline_minutes` from the task's last change.

If the workspace has an enabled pilot and the task cannot get selectors from it, the task runs only when no other leaf is in flight. It waits as `awaiting_exclusive_slot` and holds the tree while it runs.

A single-slot drain, an explicit `orbit run ship <id>` and owner pull admission skip this footprint check. `orbit run readiness` reports both waits with the fix.

### When the pilot routine is off

A checkout with no enabled `preparation_eligible` routine waives both backlog readiness gaps, as the operator's `readiness-waived` tag does for one task. The waiver applies only when every routine definition was read and parsed. A missing routines directory, or parsed definitions with no enabled preparation routine, is the pilot off. A definition that cannot be read or parsed, or a routines directory that cannot be listed, is not: automatic admission keeps the footprint and complexity guards and reports the configuration problem on the drain's task-pilot warning. It does not report the pilot as off.

- Selector-free tasks can run beside other editing work without reserving the tree or holding file locks.
- Tasks with selectors keep their file locks.
- Unassessed tasks use their configured or default crew.
- A host-local pause, another machine's ownership and an eligibility filter leave an enabled pilot in effect.
- Proposed approval and host, dependency and lock checks still apply.

Task readiness and backlog write warnings explain the waived gaps. The readiness payload carries `task_pilot: {state: "off", unprepared: {total, tasks: [{task_id, gaps}]}}` while the pilot is off: `GET /api/workflows/auto/readiness` serves it and `orbit run readiness --json` preserves it, with `tasks` bounded by the readiness limit. Plain `orbit run readiness` text instead prints a heading carrying the total — tasks with no context files run beside other work without file locks, and tasks with selectors keep their file locks — and one bounded line per unprepared backlog task — task id and its waived gaps — ending with `and N more; use --limit N` when the limit cuts the list. The dashboard Drain card reads only the state and `unprepared.total`: it shows the compact status `Task pilot off: N unprepared.` when the count is positive and `Task pilot off.` when it is zero, with the waiver sentence (`The pilot-off waiver applies to N unprepared backlog tasks.`) and the lock policy (`Tasks with no context files run beside other work without file locks; tasks with selectors keep their file locks.`) behind its **Details** disclosure — at zero the disclosure carries only the lock policy — and it never lists task ids or gaps. A local drain with more than one slot prints one line at start while the pilot is off; a pull drain never emits that line. On a replica checkout the readiness payload omits the `task_pilot` block — its owner orders and prepares its work — so neither `orbit run readiness` nor the Drain card reports the pilot as off there.

`orbit routine disable` and `orbit routine enable` print the switch when they turn the pilot off or on. The dashboard toggle API (`POST /api/routines/toggle`) and MCP `orbit.routine.control` include `task_pilot: "off"` or `"on"` only when the edit switches that state.

A local drain records `admitted_unprepared` with its run ID and the gaps waived because the pilot is off. Only an operator adds the explicit tag. History records `readiness_waived` and `readiness_waiver_removed`.

### Which tasks get a first pilot

A routine's `eligibility` block decides which never-assessed tasks receive their first automatic pilot.

### When a pilot cannot reserve its tasks

Pilot preparation reserves its selection atomically inside the task commit boundary. If acquiring that boundary times out before the reservation starts, preparation does these things.

- It excludes the waiting tasks as `pilot_reservation_lock_busy`.
- It records the readable lock diagnostic in `reservation_deferred`.
- It returns no pilot partitions, and launches no pilot agent.

Apply supersedes that preparation attempt, so state-triggered members can be observed afresh, including CI-sweep children. Existing live pilot reservations remain in force.

Reservation I/O errors and errors after the operation starts still fail. Preparation never retries an operation that may have written state.

### Pilot warnings on the dashboard

The Auto-drain card shows a hold breakdown by reason. The pilot-warning count links to proposed tasks filtered by their holding findings.

Task rows, including the grouped status cards, carry an amber **⚠ pilot warnings · N** chip. The detail's **Pilot warnings** callout lists the full findings by kind.

These come from the task's latest durable pilot verification, so they remain visible without a live drain. Advisory findings do not count.

Approval, leaving proposed, or a clean pilot verification clears them. An ordinary comment or edit alone does not.

When a triage option says approval accepts an unresolved footprint, a human can approve the proposal and record the admission decision in one step. This applies only to the single finding shown on that assessment. Dependencies and `no-drain` remain in force. A new assessment invalidates that choice. If another admission check blocks approval, resolve it or revise the task and request a new pilot.

#### Where the warnings are exposed

Task list and detail JSON and MCP expose the same `pilot_warnings` array of `{kind, text}` entries. CLI readiness uses that source for warning holds. The dashboard drain payload omits per-finding text.

#### A missing assessment artifact

A proposed task whose referenced pilot assessment artifact is missing, unreadable or does not match its receipt reports one `pilot_assessment_unavailable` entry in its own `pilot_warnings`. The other tasks in the same list or page are unaffected. The same task's `pilot_notes` is then empty.

Automatic pilot discovery likewise excludes only that task. It counts the task under `pilot_assessment_unavailable` in its `excluded_by_reason`, and keeps preparing the rest.

#### The triaging pill

Task rows and details show a blue **triaging** pill while a triage or recovery run is bound to the task. It links to that run in the task's workspace. Its tooltip names the recorded crew, or says the crew assignment is pending.

- The dashboard computes it from active escalation preparation and recovery checkpoints, including inline final recovery and the blocked-task backstop.
- The dashboard task payload exposes `active_triage`, an array of `{run_id, crew}` entries, only while such a binding is active.
- Finishing the run clears it. An inline recovery decision also clears it while delivery continues.
- The owner view uses the same projection in local and federated lists.
- If an active run's pipeline state cannot be read, the service logs a warning and shows no triage for any task until it can be read. The task list, detail and writes still succeed.

### What the pilot checks in a task

The pilot checks concrete contracts that a task's description and criteria require, against pinned source. A contract is a tool and its output fields, a schema, a port method, a config section or an authority requirement.

It reads the workspace's repository guides for ownership rules, and the recorded dependencies' scopes.

If a required contract is absent, no dependency supplies it, and the task is not permitted and scoped to add it, a holding `utility_warnings` finding names these:

- the contract;
- the source or tool-schema evidence;
- the dependency coverage;
- a suggested prerequisite or criterion rewrite.

It follows the existing warning hold and triage path. A dependency that explicitly adds the contract gates execution through its existing edge, and needs no additional warning hold.

### Clear a pilot hold

Full task records expose `resolvable_pilot_admission_hold`. It is derived from the current admission finding and trusted resolutions, independently of `pilot_warnings`.

A held backlog task's detail offers **Clear hold** and **Approve anyway**. Each requires evidence through the operator-only typed route. Resolved holds remove these actions.

When an open pilot-admission decision exists, its **Decision needed** answers serve as the single action set instead. Promotion warnings keep their proposed-only semantics.

<a id="workflowactivity_timeouts--cli-agent-wall-clock-budgets"></a>

## Change an agent's time budget

`[workflow.activity_timeouts]` sets the wall-clock budget, in seconds, for a CLI agent activity. It applies to CLI agent-loop activities, including custom activities, whatever the provider.

```toml
[workflow.activity_timeouts]
agent_implement = 28800 # 8 hours, overriding the shipped 6-hour budget
```

### The rules for the table

- It maps exact activity names to integer seconds from `1` to `43200`, inclusive. The maximum is 12 hours.
- Zero, negative, non-integer or excessive values fail config loading with an error that identifies the key.
- Names must be non-empty and contain no whitespace.
- A workspace table replaces the global table. Omitted activities keep their declaration, with the runner fallback for a zero declaration.
- An empty table overrides nothing.
- Restart long-running processes after editing.

`orbit config get workflow.activity_timeouts` shows the effective table. `orbit config set workflow.activity_timeouts '{ agent_implement = 28800 }'` replaces it.

### How the budget is spent

The budget is resolved once per activity step. Continuations and response corrections spend what remains, rather than renewing it.

An admitted review keeps its `review.minutes` bound ahead of activity overrides. Recovery and review budgets are independent. They do not enclose implementation.

### The waits around the budget

| What | Seconds | Hours |
|---|---|---|
| Shipped `agent_implement` default | 21600 | 6 |
| Task gate's child wait and reservation TTL | 46800 | 13 |
| Auto pipeline's gate wait | 54000 | 15 |
| Most a child wait or reservation TTL accepts | 86400 | 24 |

The task gate's 13 hours cover the maximum 12-hour override plus a bounded 1-hour delivery and review tail. The auto pipeline's 15 hours include admission and tail headroom.

Custom jobs and explicitly shorter enclosing waits can still cancel a child first. Keep those waits and reservation TTLs consistent with activity budgets.

<a id="workflowmid_run_steering--operator-comments-after-dispatch"></a>

## Deliver operator comments mid-run

`[workflow.mid_run_steering]` delivers an operator's task comment to a run that is already working. The design is in [mid-run steering](../design/mid-run-steering/2_design.md#3-promotion-gate).

```toml
[workflow.mid_run_steering]
enabled = false
max_rounds = 2
```

| Key | Default | What it does |
|---|---|---|
| `workflow.mid_run_steering.enabled` | `false` | Record each run's *steering watermark*. Deliver operator comments written after it at later prompts. Hold the shipped delivery pipelines before `commit` while one is undelivered. |
| `workflow.mid_run_steering.max_rounds` | `2` | **Advanced.** Steering rounds a run may consume at the promotion gate before it holds as `steering_unconsumed` (`1`–`10`). |

A new global config seeded by `orbit init` sets `enabled` to `true`. When the key is absent it resolves to `false`. With `enabled = false`, prompts, task records and run state are exactly what they are without the feature.

`orbit doctor --check mid-run-steering` (or `--all`) shows the resolved values.

### What the watermark is

The watermark is the newest task comment that each agent prompt embedding task context included. It is stored per task under `steering_watermarks` in the run's pipeline state, for the run as a whole and for each step.

- It names a comment by its position in the task's append-only comment log plus the comment's recorded timestamp. It never uses a clock reading, so a comment written in the same instant as the prompt still orders by position.
- It only advances.
- It belongs to the run. A resumed run starts without one, and two runs of a task never share it.
- Agent output cannot write it.

### When a comment reaches the agent

The run's first task-context prompt for a task records the watermark. Each later prompt for that task is a *safe point*: a recovery attempt, a repair round, final recovery or a re-dispatch.

At a safe point with operator comments waiting after the watermark, the prompt's task context leads with a `steering` block. It names the run and its snapshot, and carries those comments oldest first.

- Comments from Orbit's own automation and agents are not steering. Task history entries never are.
- The block holds at most 32 KiB. Past that it keeps its head and tail around a marker that names the full size and `orbit task show <id>`.
- Building the prompt records a `steering_delivered` event in the task's history. It names the run, the step, and the comments carried in full and those cut down.
- The watermark advances only past what the block carried in full, so a comment is delivered once per run.
- A safe point with nothing waiting builds the prompt as before and records no event.
- A task that no longer accepts implementer writes gets no block.

A persisted run with no watermark first delivers outstanding guidance from its inherited or post-dispatch baseline, including after mid-flight enablement. An admitted steering round also supplies the candidate source the gate inherited. So comments omitted by the bounded task context stay protected.

A claimed follower leaf reads the task and its comments from its owner. The owner keeps the leaf's watermark against its claim and records its `steering_delivered` events.

### The gate before commit

With steering on, `task_pr_pipeline` and `task_local_pipeline` gate `commit`. Before committing, the run re-reads the task. While an operator comment its prompts never carried in full remains, it does not commit.

Each refusal spends one steering round, recorded under `steering_rounds` in the run's state. The implement step runs again, even for a carried candidate, with `input.steering_round` set. Its prompt delivers the comments onto the candidate still uncommitted in the worktree.

A run that carries an earlier run's candidate judges from the watermark that earlier run's prompts left. So a comment written after that prompt and before the new run is outstanding.

A resumed run starts with its full budget of rounds.

#### When the gate blocks the task

The task is blocked under a `steering_unconsumed` history event that names each outstanding comment. The run fails without committing. That happens when:

- the run has spent `max_rounds`; or
- its last round delivered none of the comments still outstanding, because one was too long for the block, for example.

Read the comments with `orbit task show <id>`. Then requeue the task, answer them differently, or accept the candidate as it is through the normal review record.

#### When the gate cannot decide

A gate that cannot read the task or the run fails the run before `commit` with `[steering_gate_unreadable]`. So does a carried candidate whose source cannot be traced.

A task that is `done` or `archived` stops the run there, naming the steering it never received.

#### Claimed pipelines

Both claimed pipelines gate `commit` too. They read the comment log and the claim's watermark from the owner.

- An owner the leaf cannot read fails the run before `commit` with `[steering_gate_unreadable]`.
- A replica never certifies delivery.
- A claim's watermark outlives its settlement, so the task's next claim or owner run never delivers the same comments again.
- While an execution claim protects a task, the owner allows human operator comment-only writes, and human operator writes that only set or release the [hold](04-workflow-tags.md#what-a-hold-does-to-a-delivery-that-already-runs). Other unscoped writes stay refused. The live leaf reads those comments and records delivery through its owner.

### Change the setting while runs are in flight

Steering settings refresh at prompt and gate checkpoints.

- Enabling with runs in flight leaves missing watermarks absent. Their gates treat post-dispatch operator comments as undelivered, or use an inherited candidate or claim baseline when present.
- Disabling stops recording and gating at the next checkpoint. Existing watermarks and steering-round state stay inert, not deleted.
- Invalid config retains the last successfully resolved settings.
- Prefer enabling between drains. Enabling does not change admission authority.

See the [migration notes](../design/mid-run-steering/specs/steering-delivery.md#migration).


<a id="task-riskiness-scores"></a>

## Read a task's riskiness score

The riskiness score is fitted on task size alone, over the done tasks of the trailing 30 days. Both numbers are fixed. Analytics uses the score.

### How the score is fitted

- Before a diff exists, size is the declared path count.
- Once a review candidate or landed diff resolves, size is the lines changed, if a lines-based fit is available. Otherwise it falls back to the declared path count.
- A fit needs at least 5 done tasks on its basis.

### Where the score shows

The Tasks row shows the score as a percentage. It is prefixed with `~` when some selectors name no path. When no estimate is available, the row shows no risk part.

Task detail shows the score with its basis, its size and how many recent done tasks of that size or larger regressed.

When there is no estimate, task detail gives the reason.

| Reason | Meaning |
|---|---|
| **no files** | The task has no context files and no diff. |
| **no paths** | Its selectors identify no file or directory. |
| **thin history** | Too few done tasks in the window to fit. |
| **unavailable** | The estimate could not be computed. |

### What the score does not drive

`@auto` effort does not read the riskiness score. It uses configured bands based on complexity and declared files, or review diff lines. It falls back to the crew's configured effort when no band matches.

Regression-risk prompt marks were removed [ORB-22806]. See [removed regression-risk keys](03-workflow.md#removed-regression-risk-keys).

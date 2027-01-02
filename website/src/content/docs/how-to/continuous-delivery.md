---
title: Run a delivery window
description: "Prepare and approve tasks, check readiness, run a time-bounded drain, retune or stop it, and clean up worktrees."
reader: "an operator running a backlog through an Orbit delivery window"
question: "how do I run a delivery window?"
---

Run a delivery window to drain your approved backlog in parallel for a set
time. Orbit starts backlog tasks until the window closes, and work already in
flight finishes.

Starting a window returns a run ID, not finished work. Check each task's status
before you treat it as delivered. For failure recovery, see
[Recover a failed delivery](/how-to/recover-delivery/). For automatic restarts,
see [Keep a drain running](/how-to/standing-drain/).

Each step gives the [dashboard](/how-to/dashboard/) or agent route, then the
CLI. To drain the same workspace from a second machine, see
[Set up a distributed drain](/how-to/distributed-drain/).

:::tip[Let your agent run it]
Ask your agent to run a delivery window. The `orbit-orchestrate` skill follows
these steps: it pilots and promotes the tasks you authorize, starts the drain,
and diagnoses any run that fails.
:::

## 1. Prepare proposed work

The task pilot fills in each task's `context_files` (the files and directories
it will work in) and assesses its complexity. It never approves or dispatches
a task. For a bug that a review filed, it can reject the task when the code
disproves the finding.

The `task-pilot` routine ships enabled and pilots eligible new tasks on the
[host scheduler clock](/how-to/recurring-work/). To pilot now:

- **Agent:** ask your agent to pilot the proposed tasks.
- **Dashboard:** in **Jobs › Catalogue**, click **Run ▸** on
  `task_pilot_pipeline`.
- **CLI:**

  ```bash
  orbit run task-pilot --wait                              # every task that needs a pilot
  orbit run task-pilot "$TASK_ID" "$OTHER_TASK_ID" --wait  # exact tasks
  ```

Without task IDs, the pilot picks up `proposed` and `backlog` tasks whose
`context_files` is empty or whose complexity is unassessed, and those whose
[assessment went stale](#if-you-edit-a-piloted-task). Name a task ID to audit it
again.

Before you approve, check the pilot run and the context files it applied. Use
**Jobs › History** and **Tasks** in the dashboard, or the CLI:

```bash
orbit run history -j task_pilot_pipeline
orbit run show "$PILOT_RUN_ID"
orbit task show "$TASK_ID" --fields status,context_files
```

### Pilot notes

A workspace can have the pilot write a short note on a task under each label the
workspace names, and leave a label out when it has nothing to say. Notes sit in
the assessment beside the context files and complexity. Read them as advice: they
cannot change the assessment's findings, approve a task or hold one.

Map each label to a committed instruction file in the workspace's
`config.toml`:

```toml
[workflow.pilot_notes.review_focus]
instruction = "instructions/review-focus.md"

[workflow.pilot_notes.global_note]
instruction = false # switch off a note with this label from global config
```

- A label starts with a lowercase ASCII letter, then uses only lowercase
  letters, digits, `_` or `-`, and is at most 32 characters.
- `instruction` is a repository-relative path with `/` separators, with no `..`
  and no absolute path. The file is at most 4 KiB, valid UTF-8 and not blank.
- The pilot reads the file from the commit it prepares against, not from your
  worktree, so commit the file before you pilot.
- A workspace table replaces the global table with the same label. A workspace
  allows at most four active notes.

A bad label, a fifth active note or a bad path is a config error. A missing,
empty, oversized or non-UTF-8 file switches off only its own label for that run,
and the pilot still runs. `orbit doctor --check pilot-notes` finds unusable
files. Edit `config.toml` directly: `orbit config get` and `orbit config set` do
not handle this table.

The pilot receives each file's text under a `Pilot notes` section of its prompt
and returns at most one note per label. Each note is plain text of up to 1 KiB.
Orbit drops a returned note, without an error, when it is a fifth or later note,
names an unknown label, repeats a label (the first stands), is empty, is too
large or is not plain text. A later pilot replaces the notes of the previous
assessment as a whole.

To read the notes:

- **CLI:** `orbit task show "$TASK_ID"` prints a `Pilot notes:` block after the
  comments, with one bullet per note as `label: text`. `--fields pilot_notes`
  returns the same notes as JSON: `[]` when the latest assessment has none, and
  `null` when the task has no assessment.
- **Run:** `orbit run show "$PILOT_RUN_ID"` lists a `Pilot notes:` line for each
  pilot dispatch, naming each label's file and the revision it was read at. It
  does not print the note text.
- **Dashboard:** the pilot's comment on a task shows its summary, with each
  note beneath it under its label.
- **Audit:** `activity.pilot_notes_applied` records each label's file, revision,
  SHA-256 and size, or why the label was switched off. It never records the
  text.

Orbit never reads what a note says. Admission, attention, the drain and
freshness ignore notes, so a note never holds a task, approves one or makes a
piloted task stale. Check the pilot run and its context files before you
approve, as above.

### If you edit a piloted task

Editing the description or acceptance criteria makes the assessment stale.
Dispatch also holds a task as `pilot_assessment_stale` when its latest pilot
receipt predates Orbit's shipped feasibility rules, unless the task is a backlog
task that keeps a publication (explained after the routine rules below). A fresh
assessment clears the stale hold; an authorized operator can also bypass it with
`no-pilot`.

Tasks tagged `no-diff-expected` or `no-diff-needed` are exempt. A no-diff
task's result lies outside the repository, so its pilot assessment no longer
applies and holds nothing, `host_operational` included.

An operator can also skip pilot admission with the `no-pilot` tag. It bypasses
a stale assessment and ordinary findings, but not a current `host_operational`
hold.

The enabled routine and zero-input preparation can queue a fresh pilot when:

- you edit the description or acceptance criteria of a task without a no-diff
  tag; or
- Orbit's shipped pilot feasibility rules change and the latest receipt lacks
  the current rules digest, unless the task keeps a publication (below); or
- a person or an agent session edits `context_files` on a `proposed` or
  `backlog` task whose latest assessment holds a warning or an admission hold
  (the usual answer to a scope or footprint finding). A clean assessment stays
  settled after a selector edit.

Routine eligibility, live execution claims and unresolved pilot failures can
still withhold automatic work. An explicit repilot remains available.

Scheduled discovery and an `--approve-proposed` drain also queue a fresh pilot
when the feasibility-rule digest is outdated and no live claim holds the task,
unless the task keeps a publication (below). If a requested re-check finds
outdated feasibility rules, it runs a full assessment with
`mode_reason: feasibility_rules_changed`.

A backlog task that keeps a publication is exempt from the feasibility rule. A
publication is kept when a requeue preserved the pipeline branch and pull
request on this machine and the task's next run would still adopt it: a
final-recovery publication, or a requeued failure-handoff `[BLOCKED]` pull
request. For such a task, automatic pilots skip feasibility-only re-pilots, and
stale feasibility rules alone neither hold its dispatch nor queue a pilot, so
its selectors and crew stay as adopted. The exemption does not cover a proposed
task or a task with an unresolved failed pilot. A discarded candidate, or a
task change the next run would refuse on adoption, ends the exemption; a
publication record that cannot be read keeps the dispatch hold and withholds
the automatic pilot. A description or criteria edit still makes the assessment
stale, and an explicit repilot still runs.

Only the `task_pilot` routine (and its downstream preparation/execution) skips `no-diff-expected` and its alias `no-diff-needed`; explicit manual, dashboard, MCP, decision, edit, and `--approve-proposed` drain requests still pilot them without `--force`. A comment, a plan or
execution-summary update, the pilot's own selector writes, the selectors a run
adds, and edits to any other field do not queue a pilot.

An operator can request one on the owner:

```bash
orbit task repilot "$TASK_ID"
orbit task repilot "$TASK_ID" --full   # reassess everything, not only the held findings
```

The request is refused while a pilot or a delivery holds the task, for a human
crew, and on a replica checkout. It is also refused for a task tagged `no-pilot`.
An operator can pilot such a task anyway with `orbit task repilot "$TASK_ID" --force`.
Tasks tagged `no-diff-expected` or its alias `no-diff-needed` are only skipped by the
`task_pilot` routine, not by `orbit task repilot`, `orbit run task-pilot`,
decision `re_pilot`, or dashboard/MCP requests.

### If the pilot holds a task

The pilot holds a task whose criteria the implementing agent cannot satisfy.
Read the finding in `orbit run show "$PILOT_RUN_ID"` or in the task details
under the dashboard's [Tasks view](/how-to/dashboard/tasks/#tasks).

| Finding | Cause | Fix |
|---|---|---|
| `utility_warnings` | A criterion needs evidence the agent cannot produce, such as an owner-only audit report. | Rewrite it to a check the agent can repeat, for example "Run `npm run check` and record the outcome". Keep owner-only evidence as a separate operator validation. |
| `start_prerequisites` | The task says not to start until something else happens. | Record a dependency on the real task, or set `not_before` for a known start time. |

After you add the evidence, rewrite the criterion, or fix `context_files`, the
next pilot pass reassesses the task on its own. A comment does not. An operator
can also run `orbit task repilot "$TASK_ID"`.

To clear the hold from the dashboard, see
[Clear a pilot admission hold](/how-to/dashboard/tasks/#clear-a-pilot-admission-hold).
An operator can skip an ordinary pilot-admission hold with the `no-pilot` tag,
though a current host-operational hold stays; see
[Skip pilot in Readiness](/how-to/dashboard/tasks/#skip-pilot-in-readiness).

## 2. Authorize the backlog

Approving a `proposed` task moves it to `backlog`, where a window can start
it. The pilot does not approve work.

- **Dashboard:** in **Tasks**, click **Approve** on the task under **Awaiting
  approval**.
- **Agent:** tell your agent which tasks to approve.
- **CLI:**

  ```bash
  orbit task update "$TASK_ID" --approve --note "Pilot context reviewed."
  ```

A task already in `backlog` needs no approval.

### Let the window approve

```bash
orbit run auto --for 4h --approve-proposed
```

While the window is open, the drain pilots and approves `proposed` tasks,
including tasks filed after it starts. A task qualifies when it has
`context_files` and an assessed complexity (or carries `no-diff-expected`), and
its pilot reports no duplicate, already-landed, conflict, or warning finding.
Tasks tagged `no-pilot`, `no-auto-approve`, or `no-drain` stay `proposed`, as do
tasks with a tag listed in
[`workflow.approval_hold_tags`](/reference/config/) (default `security`,
`security-review` and `breaking-change`).

- Tasks tagged `no-auto-approve` or `no-drain`, or with a listed tag, stay
  `proposed` until a human approves them.
- Approving a task releases it. You do not need to remove the tag: a window
  then starts it like any other `backlog` task, unless the tag is `no-drain`.
- `orbit run show` and `orbit run readiness` report approval counts and hold
  reasons, including each warning finding. The dashboard shows the same on the
  live window.
- The flag is off by default and conflicts with `--pull`: only the owner
  approves work.
- Approval does not complete delivery. Add `--complete` for that.

## 3. Check what will actually start

Readiness is a read-only snapshot of what a window would start now and why the
rest would wait. It reserves nothing, so an eligible task is not guaranteed to
start.

- **Dashboard (Drain tab):** the Tasks dock's **Drain** tab shows eligible and
  waiting counts and the slots in use.
- **Dashboard (task list):** the **Backlog** card sorts tasks into **Eligible
  now**, **Waiting on locks**, **Waiting on capacity**, and **Waiting, other**;
  each row's tooltip names what it waits on. The **In progress** card counts the
  files running tasks have locked, and a running row's tooltip lists them.
- **CLI:**

  ```bash
  orbit run readiness
  orbit run readiness --concurrency 8
  orbit run readiness "$TASK_ID" --json
  ```

Without `--concurrency`, readiness uses the live local drain's ceiling, else a
live pull drain's, else 5. `--json` names the choice in
`capacity.limit_source`.

### Why a backlog task waits

Unsatisfied dependencies and file locks are the common reasons. Two tasks
whose `context_files` overlap cannot run at once;
`orbit task locks contention` shows which files the backlog collides on.

| Reason | Meaning | What to do |
|---|---|---|
| `surface_reserved` | A critical or high-priority task ahead in the queue is waiting on file locks this task overlaps. | Nothing. It starts once that task starts. |
| `awaiting_footprint`, `awaiting_exclusive_slot` | The task has no `context_files`, so it holds no lock. With an enabled pilot, the drain waits for the pilot to fill them in, then runs the task alone. | File such tasks as `proposed` so the pilot prepares them first, have an operator [waive readiness](/how-to/dashboard/tasks/#waive-readiness), or disable the preparation routine to let the drain run it beside other work. |
| `perf_lane_busy` | The task is tagged `performance` or `perf-review`, and another such task holds this host's perf lane. The detail names that task. | Nothing. See [Perf lane holds](#perf-lane-holds). |
| `pilot_assessment_stale` | The description or criteria changed, or the latest receipt predates the shipped feasibility rules (a backlog task that keeps a publication is exempt from the second). | [Wait for the automatic pilot or repilot the task](#if-you-edit-a-piloted-task). |
| `pilot_duplicate`, `pilot_already_landed` | The latest pilot assessment found duplicate or already-landed work. | Read the finding in the task comments, then repilot or [record a decision](#override-a-pilot-admission-hold). |
| `native_os_required` | The criteria need native-host evidence this host cannot produce. | Route the task to a capable host, re-scope the criteria, or [record a decision](#override-a-pilot-admission-hold). |
| `host_operational_handoff` | The latest pilot disposition is host-operational, or its `utility_warnings` include `sandboxed_git_metadata` or `claimed_decision_route`. Either warning can accompany a `selectors` disposition and keeps the hold across plan or `context_files` edits while it remains unresolved. | Re-scope the task or [record a decision](#override-a-pilot-admission-hold). Adding `no-pilot` does not release this hold. |
| `crew_not_allowed` | A [crew restriction](#restrict-a-window-to-some-crews) excludes the task's crew. | Change the task's crew or widen the restriction. |
| `human_crew` | The task is assigned to a [human crew](/reference/config/#human-crews), so no drain admits it. | Reassign it to an agent crew. |
| `no_drain_tag` | The task carries `no-drain`: it ships only when you ship it explicitly, and a drain does not auto-approve it. | Remove the tag. |
| `delivery_job_unavailable` | The task's `delivery:<job>` tag names a plugin delivery job that is disabled, uninstalled, or lacks the drain's ship mode. | Enable the plugin the detail names, or remove the tag. |
| `provider_limit` | Every runnable crew option for the task is held by a recorded provider usage limit until its reset time. | Wait for the reset time shown in the detail, switch the task's crew, or widen the crew pool. |
| `pr_forge_remote_missing` | The workspace ships through pull requests, but the checkout has no Git remote on a network host. | Run `orbit workspace ship-mode local`, add a forge remote, or tag the task `delivery:task_local_pipeline`. |
| `local_route_before_pr`, `local_route_before_landing` | `review.timing` is `before_pr` or `before_landing`, but the task ships locally, where neither review runs. | Set `review.timing` to `off`, or ship through the PR route. |

`orbit doctor` also reports a missing forge remote, on its `forge-remote` row.

Neither approval nor the drain bypasses dependencies or locks, so a window can
end with tasks still in the backlog.

When a provider refuses a run, Orbit returns its tasks to the backlog and
temporarily holds the affected crews. Admission can choose another crew or
wait for the hold to expire.

#### Perf lane holds

A task tagged `performance` or `perf-review` measures with the host-wide perf
lane. It starts once the holding task leaves `in-progress` and no owner-local
wave still holds the lane.

A pull onto this host waits the same way, including while an owner-local wave
has admitted a perf task that is not yet in progress. A perf task on another
host does not hold this host's lane.

### Override a pilot admission hold

To approve the work anyway, or to clear a mistaken finding, append a human
decision as a task comment:

```bash
orbit task update "$TASK_ID" --comment 'task-pilot-admission: approve-anyway'
orbit task update "$TASK_ID" --comment 'task-pilot-admission: clear'
```

The first line must match exactly; put any explanation on later lines. The
decision releases the hold and keeps the finding as audit evidence. A later
pilot assessment supersedes it, except that a `native_os_required` decision
stays valid until the criteria or requirements change. Agent-authored
decisions release nothing, and all other admission checks still apply.

## 4. Start a bounded window

- **Dashboard:** on **Drain → Start**, set **Window length** (1 to 24 hours)
  and **Parallel tasks**, choose the options below, then click **Start …
  window** and confirm. See [Auto-drain](/how-to/dashboard/runs/#auto-drain).
- **Agent:** ask for a window and say how long, how many tasks at once, and
  whether to complete them.
- **CLI:**

  ```bash
  orbit run auto --for 3h
  orbit run auto --for 3h --concurrency 8
  orbit run auto --for 3h --complete
  ```

| Flag | Dashboard control | Effect |
|---|---|---|
| `--for <duration>` | **Window length** | How long new work may start. A task in flight when it expires still finishes. |
| `--concurrency <n>` | **Parallel tasks** | Tasks in flight at once (default 5). Not a batch size: the drain refills each free slot from the whole backlog. |
| `--complete` | **Mark shipped tasks done** | Grants completion authority: a shipped change may land and its task moves from `review` to `done`, unless a completion hold keeps it in `review`. Without it they stop at `review`. See [Completing work with `--complete`](/getting-started/workflows/#completing-work-with---complete). |
| `--approve-proposed` | **Approve qualifying proposals** | [Lets the window approve](#let-the-window-approve) qualifying `proposed` tasks. |
| `--auto-fix` | **Auto-fix PR blockers** | [Repairs the window's blocked pull requests](#repair-blocked-pull-requests). |
| `--review <layer>` | **Review before landing** | Adds `before-landing` review to this window only (`before-pr` is deprecated). |
| `--allow-crew <crews>` | None | [Restricts the window to some crews](#restrict-a-window-to-some-crews). |
| `--auto-concurrency <mode>` | None | Forecast-based admission: `off`, `shadow` (record what the forecast would admit), or `enforce` (fit new work within measured CPU and memory capacity, under `--concurrency`). Omitted, the host's configured mode applies. |

In the dashboard, **Mark shipped tasks done**, **Approve qualifying proposals**,
and **Auto-fix PR blockers** need an operator session.

### Follow the window

Open the run from the **Drain** card header; its detail lists the child runs.
A task in progress has **View run** on its row. From the CLI, record the
returned ID as `$AUTO_RUN_ID`:

```bash
orbit run show "$AUTO_RUN_ID"
orbit run trace "$AUTO_RUN_ID"      # run tree with child run IDs
orbit run logs "$CHILD_RUN_ID"
orbit task show "$TASK_ID" --fields status,job_run_id,comments
```

A submitted run is not a delivered task; check the task itself.

A `run ship` run (`orbit run ship`, or `orbit run job task_auto_pipeline`) that
excludes backlog tasks lists them under `Excluded backlog tasks (N)` in
`orbit run show`. The output has this shape:

```text
Excluded backlog tasks (1):
Excluded task <task-id>: <reason> crew=<crew> blocked-by=<task-id>
  detail: <remedy>
```

Each entry names:

- the reason code, then the task's crew (`crew=`) and the tasks that block it
  (`blocked-by=`), when either applies. `blocked-by` names every task the run
  recorded as holding the task back: a holder of a file lock the task needs, the
  perf-lane holder, the task itself when a live execution claim holds it, or the
  holders behind a dependency root the task belongs to.
- the remedy the run recorded, on a `detail:` line. When the run recorded none,
  the line reads `current state: orbit run readiness <task-id> --json` instead.

The list is what the run recorded when it excluded each task, and it does not
change afterwards. `orbit run readiness` reports current state instead: a
read-only snapshot of what a window would start now and why the rest would wait.
Read the recorded remedy for why this run skipped the task, and check readiness
before you act on it.

A bounded window (`orbit run auto`, which returns `$AUTO_RUN_ID`) does not print
that block. Its workflow, `workspace_auto_pipeline`, has no backlog listing step.
Instead, `orbit run show "$AUTO_RUN_ID"` reports the tasks the window's last
admission pass never started:

```text
Still waiting: <A> admissible, <D> deferred and <E> excluded backlog task(s) were never started at the last pass
  Task <task-id>: <reason> blocked-by=<task-id>
```

Each `Task` line gives the reason, then the same blockers as the `Excluded task`
entries (`waits-on <ids>` instead of `blocked-by=<ids>` for an
`unmet_dependency` wait). These lines carry no `crew=` field and no `detail:`
line, and no `current state:` fallback follows them. Some reasons add their
remedy in parentheses. Before you act on a waiting task, check its current state
with `orbit run readiness <task-id> --json`.

### Repair blocked pull requests

`--auto-fix` lets the window repair the pull requests it opened when a required
check fails or the branch conflicts with its base. It is off by default and
never merges; add `--complete` to also merge and finish tasks.

A later `--auto-fix` window can also repair a pull request from an earlier
delivery that ended in `review`, once no run is watching that task. It does so
when a required check fails or the branch conflicts, and only while the pull
request still carries the commit that delivery published, or an Orbit-audited
clean refresh of that commit. A commit moved some other way is left alone.

```bash
orbit run auto --for 4h --auto-fix
orbit run auto --for 4h --auto-fix --complete
```

In the dashboard, **Auto-fix PR blockers** needs an operator session on the
owner machine and is disabled on pull replicas.

The drain watches each pull request it opened:

- Pending checks wait.
- Infrastructure and transient failures are rerun, up to
  3 times per PR head.
- A failed required check or a conflict goes to a repair agent, drawn from
  `workflow.purpose_crews.auto_fix`, else `workflow.low_complexity_crews`, and
  narrowed by `--allow-crew`. The repair must pass your required validation
  before it is pushed, and the drain then checks the new head.
- Missing approvals, permissions, admin rules, unknown status, and failed
  optional checks start no agent.

If GitHub's local quota runs out while completing a pull request, Orbit holds
the delivery instead of merging it only in the cases completion classifies as
held: a local merge or auto-merge request refused before dispatch, and a quota
refusal while reading the pull request before any merge mutation is recorded.
If an earlier merge request is still unresolved, that same reading refusal is
reported as a read failure, not a hold. If a task in the delivery is held
before the merge, Orbit holds the delivery instead of merging it; see
[Recover a failed delivery](/how-to/recover-delivery/).

Only one attempt for a head and blocker may be live at a time. If its run is
still live or its end cannot be confirmed, that pair remains reserved. Once the
run ends without publishing a new head, its attempt still counts toward the
PR's three-attempt budget, though another run may try the same head and blocker
while budget remains.

An out-of-run hand-back whose resumed run never admits an attempt is not
repeated for that head and blocker; blocker hand-backs are also capped at three
per PR. The exception is a hand-back whose resumed run only waited for another
pull request's repair of the same failure: it neither blocks a repeat for that
head and blocker nor counts toward the three-hand-back cap. Attempts are
recorded in the task's history. For the crew settings, see
[System work](/reference/config/#system-work).

### Restrict a window to some crews

`--allow-crew` limits one drain to the crews you name, for example when a
provider is down, rate-limited, or out of budget. The dashboard's start card
has no crew restriction.

```bash
orbit run auto --for 4h --allow-crew opus,sonnet
orbit run readiness --allow-crew opus,sonnet   # preview what would be skipped
```

- The restriction applies to this run only and changes no configuration. An
  unknown or empty crew name fails before anything is dispatched.
- Every activity in the run is checked, including recovery steps. Aliases
  with the same provider, model, and account pass; a crew with its own `env`
  is a separate account and must be named.
- An excluded task stays in `backlog` as `crew_not_allowed`. Orbit never
  falls back to another provider. To move the task, change its crew in
  **Tasks** or with `orbit task update "$TASK_ID" --crew <name>`.

## 5. Retune a running drain

Change a live drain in place instead of cancelling it. Cancelling mints a new
run ID, restarts the window, and makes you restate `--complete` and
`--allow-crew`. Ask your agent or use the CLI; the dashboard has no retune
control.

```bash
orbit run show "$AUTO_RUN_ID"                       # current ceiling and who set it
orbit run concurrency "$AUTO_RUN_ID" --set 7
orbit run concurrency "$AUTO_RUN_ID" --set 3 --reason 'provider rate limited'
orbit run extend "$AUTO_RUN_ID" --for 2h            # keep admitting for 2h from now
```

- Raising the ceiling fills the extra slots on the next admission pass.
- Lowering it pauses admissions until enough children finish. Tasks in flight
  are never cancelled or cut short.
- `--if-revision N` applies the change only while the ceiling is still at the
  revision `orbit run show` reported, so two operators cannot overwrite each
  other.
- `orbit run extend` never shortens a drain or reopens a finished one.

## 6. Stop admissions, or cancel work

These are different actions.

**Stop new admissions.** Click **Stop** on the **Drain** card (it needs an
operator session), or run:

```bash
orbit run auto --stop
```

Tasks already started keep running with the completion authority they were
admitted under. Other workspaces and jobs are untouched, and stopping twice
does nothing. `--stop` cannot be combined with the flags that start a drain.

**Cancel work in flight.** Cancel each child you want to abandon: open it in
**Jobs** and click **Cancel**, or:

```bash
orbit run trace "$AUTO_RUN_ID"                  # find the child run IDs
orbit run cancel "$CHILD_RUN_ID" --confirm
```

A cancelled task returns to `backlog` with the reason, and its candidate stays
available to resume. If its delivery already landed (a local fast-forward, or a
merged pull request on the task's delivery branch), the task moves to `review`
instead. Add `--block` to keep the task `blocked` for manual recovery in either
case.

Cancelling a local drain's own run leaves its children running. To stop the
drain and every task run it started:

```bash
orbit run cancel "$AUTO_RUN_ID" --confirm --force
```

Each stopped child's task takes the same outcome as above. The command exits 1
when a child's stop cannot be confirmed.

Cancelling a [pull drain](/how-to/distributed-drain/#stop-cancel-and-settle) is
graceful: unlaunched claims return to the owner's backlog and launched tasks
finish. `--force` stops those too. Claims a pull drain releases return to the
owner's backlog; the review outcome applies only to owner-local tasks.

<a id="8-clean-up-and-keep-the-record"></a>

## 7. Clean up and keep the record

Check the workspace, then reclaim the worktrees that settled tasks left:

```bash
orbit doctor
orbit gc worktrees                       # report what it would remove
orbit gc worktrees --confirm             # remove settled worktrees
orbit gc worktrees --reclaim --confirm   # free build output, keep checkouts
```

`orbit gc worktrees` collects worktrees whose task is `done`, `rejected`, or
`archived`, or has been parked in `someday` for 14 days (336 hours). With
`--reclaim`, each eligible checkout is kept while paths configured in
`worktree.reclaim` are removed from inside it.

Eligible host validation output stored outside the checkout can also be
reclaimed when it belongs to a terminal, inactive run. Without `--confirm`,
reclaim mode previews the output it would remove; add `--confirm` to remove it.
Output that is still in use or cannot be attributed safely is retained.

A failed run's checkout stays available for rescue. The
[`worktree-gc` routine](/how-to/recurring-work/#2-turn-on-routines) does the
same on a schedule, and also prunes entries in the checkout's `.orbit/tmp`
that have not changed for 24 hours.

A delivery window changes a lot of task state. To snapshot it somewhere you
can restore from, see [Publish and restore tasks](/how-to/task-publication/).
To operate across hosts, see
[federated MCP setup](/how-to/mcp-integration/#register-the-federated-mux).

## Related guides

<a id="7-recover-from-a-failed-delivery"></a>
<a id="if-the-block-was-infrastructure"></a>
<a id="if-the-blocked-task-offers-approve-and-land"></a>
<a id="if-the-blocked-task-has-an-open-review-finding"></a>
<a id="if-a-run-is-stuck-pending"></a>
<a id="repair-a-cancelled-owner-local-published-pr"></a>

- [Recover a failed delivery](/how-to/recover-delivery/): inspect failed runs,
  retry or requeue blocked tasks, handle review and merge decisions, and repair
  cancelled pull requests.

<a id="standing-drain"></a>
<a id="start-and-pause-drain-intent"></a>
<a id="what-the-keeper-submits"></a>
<a id="recover-an-open-crash-breaker"></a>

- [Keep a drain running](/how-to/standing-drain/): enable the standing-drain
  keeper, pause or resume drain intent, and recover an open crash breaker.

---
title: Dashboard tasks
description: "Search, filter, inspect, edit, approve, ship, and recover tasks from the Orbit dashboard."
reader: Orbit dashboard users
question: "How do I find, review, update, and recover tasks in the dashboard?"
---

Use the **Tasks** view and its detail pane to find work across workspaces, filter the loaded list, approve or ship tasks, edit metadata, answer decisions, and recover blocked runs.

## Tasks

**Tasks** groups open work in action order: **Awaiting approval** (`proposed`), **Ready for review** (`review`), **Blocked**, **In progress**, then **Backlog**. Each row shows the action its group waits on: **Approve** on a proposal, **Ship** on an eligible backlog task, and **View run** on an in-progress task with a recorded run.

Human-crew tasks have no **Ship** action in the list or detail; other eligible backlog tasks can ship from either place. On a proposed or review row, an open revision-bound decision replaces the row action with **Decision**. Otherwise, a review row links to its pull request or falls back to **Approve**.

A **Waiting for you** pill appears on a task row and in the task's head when only your approval keeps its pull request from landing: a person is asked for (either a completion hold rule holds the PR or the workspace asks for approval of every landing), someone other than the author recorded an accepted review of that exact head (Orbit's review certificate or an accepted review verdict), and the required checks are green with no conflict. Both ways use the same pill words; the task's head adds a second line saying where to give your yes (**Merge #N on GitHub** or **Approve below to land**). The pill shows whether or not `pr.awaiting_approval_label` is configured, and reading a task list sends no request to GitHub. It disappears after approval, a new head, landing, or closing. A held task whose review or required checks are still open shows no pill. The pill cannot see a review that exists only as a comment or a mail.

A task with a recorded hold shows its reason, release condition, and setter in its detail. Long text wraps onto more lines, in full, with no control to expand it. On a screen 760px or narrower, the hold stands directly under the status steps.

To find work, search from the top bar on any page across every active owned workspace, or press `/` to jump to the box. Press Enter on an exact task ID or `jrun-…` run ID to jump straight to it, switching workspace if needed.

Task ID-prefix matches rank ahead of title or text matches, preferring the selected workspace within each group. For example, searching `ABC-1` puts `ABC-123` from another workspace ahead of a selected-workspace task `XYZ-5` titled “Investigate ABC-1”.

Above 760px, status chips pick which tasks load from the server; changing them can fetch tasks not yet listed. Uncommon filters—such as **Done**, **Not ready**, **Pilot warnings**, **Waiting for you**, and **My work**—sit under **More**. At 760px and below there are no chips and no **More**: one filter button, labelled **Open** by default, opens a menu whose status rows pick which tasks load (**Done** included) and whose extra-filters group holds **My work**, **Waiting for you**, and the other extra filters. Double-Shift filters only loaded rows. **New task** proposes a task.

A backlog row names what it waits on, such as `Waits on ABC-2` or `Throttled`. Percentages estimate regression risk from change size and completed-task history; `~` marks partial support. If no percentage appears, open the **Risk** chip in detail for the reason; a screen 760px or narrower draws that chip only where there is an estimate.

Open a task to inspect its detail and status actions:

| Action | Shown for | Effect |
|---|---|---|
| **ship** | `backlog` | Runs workspace ship mode (`pr` or `local`). Disabled during an active ship run. |
| **approve** | `proposed` or `review` | Moves a proposal to `backlog`, or completes a reviewed task as `done`. |
| **reject** | `proposed`, `review`, `backlog`, or `in-progress` | Marks the task `rejected`. |
| **archive** | Any status except `archived` | Moves the task to `archived`. |
| **comment** | Any status | Posts a comment. Each comment's **#** button copies its link. |

Approval and decision rules on **approve**:

- **Active local run:** approving a `proposed` task is refused while an unfinished local run lists it, naming the run; stop that run first. Closing a task via `review` approval (`done`), **archive**, or **reject** checks its active runs first and, if any exist, opens a confirmation dialog to cancel them (**Keep working** dismisses it). Shared runs, unverified ownership, unresolved merges, and claims held on another host must still be resolved before closing.
- **Pending decision:** while an open revision-bound decision exists, detail hides **approve** and displays `Answer decision <id> above before approving.`; direct calls refuse with ``Answer decision request `<id>` before approving this task``.
- **Approval decision answers:** choosing **Approve** moves a proposal to `backlog` or closes a reviewed task as `done`; **Reject** rejects it. Use **approve** afterward only if the task stays `proposed` or `review`.

You can also change the crew from any row and change the status from task detail. Standard moves in the [lifecycle table](/concepts/tasks/#transition-rules) still require their evidence, such as a plan or completion summary (**Approve** on a `review` task is the exception in the completion guard below):

- **Off-table moves:** non-standard targets sit under **force (off-table)**, ask for confirmation, and apply an operator override like `orbit task update <id> --status <status> --force`.
- **Human-crew bypass:** tasks assigned to a [human crew](/reference/config/#human-crews) list every status directly without **force (off-table)** or override confirmation, logging a human-crew bypass.
- **Hold confirmations:** moving to `blocked`, `archived`, or `rejected` asks for confirmation first, even on a human-crew task.
- **Running owner override:** for non-terminal targets (such as `backlog` or `blocked`) while a non-terminal local run owns the task, the dashboard can offer force confirmation and log a normal `forced` event without the human-crew bypass note. Closing targets (`archived`, `rejected`, and `done`) use the cancel-active-runs confirmation instead.
- **Completion guard:** `done` is never offered under **force (off-table)**. Closing to `done` always runs the completion gates: an open approval decision, owed post-deploy criteria, unapplied mutation proposals, and a `resolves` target in another workspace refuse it. **Approve** on a `review` task completes it as `done` without requiring completion evidence: an empty execution summary and no successful job run do not refuse it. That evidence requirement applies to an ordinary move to `done`, such as choosing **Done** outside **Approve**; other tasks then need `review` status and completion evidence (a non-empty execution summary or a successful job run). On that ordinary **Done** route, a [human-crew](/reference/config/#human-crews) task with no active run of its own skips that status rule and evidence check, so **Done** can close it from `proposed` with an empty summary; see [Human-crew tasks](/concepts/tasks/#human-crew-tasks). Closing to `done` offers to cancel the task's own active runs, but refuses while a shared run, unverified task ownership, unresolved merge, or remote claim remains.
- **Already closed tasks:** tasks already `done` or `archived` keep the lifecycle table and **force (off-table)** group, human crew or not.

The detail's [**Artifacts**](/concepts/tasks/#task-artifacts) tab lists and previews files already stored on the task; it does not attach files.

In the right dock, **Drain** holds the [auto-drain](/how-to/dashboard/runs/#auto-drain) card, **Log** tails `orbit.log` filtered to **all**, **err**, **deny**, or **warn**, **Notices** lists open and recently closed fleet notices, and **[Residents](/how-to/dashboard/runs/#residents)** configures and steers mandates. Opening a task replaces the dock with its detail.

With one workspace selected, **Tasks** updates live; other views refresh every 30 seconds. A hidden tab pauses refreshes, adding `(N failed)` to the page title on new failed runs. Click **Notify** for browser notifications when a drain ends or a task is newly held on a red base.

### Filter the loaded board

Press Shift twice to open a floating filter bar over the task list. It narrows only rows already loaded on the board and never queries the server. Top-bar search does the opposite: it queries the server and jumps to matching tasks or runs in any workspace.

Type to filter. Every word you type must match something on the row:

- A task ID, run ID, or pull-request number matches from its start.
- The title, branch, host, or tags match anywhere inside the value.
- Matching ignores case. A leading `#` before a pull-request number is optional.

The bar counts kept rows, such as `3 of 40 shown`. Delete the text to restore the full loaded list without closing the bar.

Press Esc, or press Shift twice again, to close and clear the filter. Switching workspace or leaving Tasks closes it too. The bar opens only while the task board is visible and you are not typing in a field or dialog.

### Collapse the dock and rail

On macOS press `⌘B`, and on other systems press `Ctrl+B`, to slide the Tasks dock out of view so the list takes the full width; press again to restore it. The dock tab bar's hide button and the filter bar's show button do the same. This browser remembers your choice while the list sits beside the dock; opening a task replaces the dock with its detail.

In windows 1315px wide or narrower the dock is its own route instead of a side panel, so `⌘B` / `Ctrl+B` does nothing there.

The navigation rail adapts to the window width:

- At 1316px and wider, it starts as a 200px labelled rail and toggles to a 56px icon rail.
- From 761px to 1315px, it starts as a 56px icon rail with host and workspace pickers in the header; toggling opens an unsaved labelled overlay.
- At 760px and narrower, a bottom navigation bar with a **More** button replaces the rail.

The wide rail choice is saved per browser, separately from the dock, and restored when you return to a wide window. The rail has no keyboard shortcut.

### Edit task metadata

In a task's detail you can edit the description, acceptance criteria, complexity, tags, context files, and, until the task starts, the scheduled time. Edits change the task record without dispatching work. A failed save keeps your draft open with the error.

Context files take one selector per line: `file:…`, `dir:…`, or `symbol:…`. When `file:` names a missing file whose parent directory exists, saving records a creation grant automatically, so **allow missing context** can stay unchecked.

A selector with a retained grant also needs no checkbox. Check **allow missing context** for other missing selectors, such as a file whose parent directory is missing or a missing `dir:` selector. Because the checkbox grants every missing selector listed, review the full list before checking it.

### Distributed tasks

On the owner of a [distributed drain](/how-to/distributed-drain/), a task with an execution claim has a **Delivery** tab. It opens with what is happening now, and a box means that you must act. Below are the review, the validation commands, the held files, **Technical detail** and any earlier attempts.

- **Approve for landing** lets Orbit land the submitted version. **approve** on a `review` task with submitted work does the same.
- **Try landing again** repeats a landing that stopped. While Orbit waits by itself, for example for checks, the button reads **Try landing now**.
- **Withdraw approval** keeps the submitted version from landing. It cannot be approved again.
- **End this attempt** gives up the attempt's work and moves the task to the status you pick. After a failed attempt it reads **Move the task**.

All but the first ask for a reason. A replica refuses these actions.

### Diagnose and recover blocked work

A blocked task, or a delivery held by the pipeline, opens with a **Why stuck** card. It shows the recorded **Escalation** note, **Root cause**, **Landing review** verdict, PR **Mergeable** state (`mergeable` or `conflicting`), and **Required checks** (`passed`, `failed`, or `pending`). When a blocked task's delivery history cannot be read, the card shows one **Run evidence** row, `unavailable` with the reason, and the page still opens.

A task that a run blocked also lists **Next steps**: `requeue`, and `resume` when that run can be resumed, each with its command. A step whose call is an Orbit write has a **Run** button. Steps that only read, or that name no Orbit call, stay as text.

**Run** is operator-only. Pressing it opens the call's card: the tool, its input, and a field for each input the step still needs, such as the `reason` a discard-and-requeue asks for. **Run** in that dialog stays disabled until those fields are filled, and makes the call once, as the operator. Orbit derives the step again when you confirm, so a call that changed since its card was read runs nothing and refuses. The step then shows `Applied: <tool>` on success, or the refusal's code and message. That feedback expires after 20 seconds while the step stays visible, or sooner when you dismiss it. A successful transition can remove the Why stuck card on refresh instead, because the steps are only projected while the task stays blocked.

`unavailable` means the dashboard could not read that fact; `none` means the run recorded it as absent. Open the detail's **Runs** tab to inspect the failed step behind a block.

Choose a recovery action from the evidence:

| Action | Use when | Effect |
|---|---|---|
| **Resume candidate** | Cause is fixed and the candidate is sound. | Requeues the task and keeps its published candidate and PR. The next delivery validates under active review policy. |
| **Discard and re-implement** | Candidate is wrong or stale. | Discards the candidate, closes undelivered PRs, and requeues the task to build from scratch. Cannot be undone from the dashboard. |
| **Settle merged PR** | You merged the delivery PR yourself. | Moves the task to `done` with a landing note naming the PR and merge commit. Does nothing if unmerged. |

Recovery conditions and holds:

- **Blocked reasons:** **Resume candidate** and **Discard and re-implement** appear on `blocked` tasks and require a reason saved in history; an empty reason shows `[requeue_reason_required]`. **Settle merged PR** also appears on `in-progress` and `review` tasks.
- **Unmet-criteria hold:** a merged PR stays unsettled while the newest unmet-criteria report cannot be read or still has an unmet or partial criterion that observed evidence did not clear. Ordinary external settlement observes `merged` and records `merged`-owed partials met. It never observes `base_ci`, and it observes `required_checks` and Bubblewrap evidence only from proof Orbit recorded when its own landing merged the PR, bound to that exact PR, head and merge commit, so a retry after a failed post-merge read can settle without your approval. A stopped `handed_off` claim whose completion authority is intact, after checking that the merge delivered the accepted candidate, observes `merged` on the verified merged head, plus `required_checks` or `bubblewrap_tests` read fresh from that head when its report owes one. An operator's approval of that handoff accepts a readable shortfall once the merge and every other hold pass. A revoked `handed_off` claim observes no post-handoff evidence and records no criterion met, so any reported criterion or an unreadable report keeps the task in `review`. For an unclaimed `review` task with no `unmet_criteria_held` on that report whose newest delivery run never carried `--complete`, your merge releases the unmet-criteria hold; independent holds such as outstanding post-deploy criteria still keep the task open. Otherwise settlement refuses with the remaining criteria until you approve an eligible `review` task, recover a `handed_off` claim, or a later handoff reports every criterion met.
- **Review approval and claims:** approving an unclaimed `review` task completes it directly without settling. Approval is refused while an execution claim protects the task; recover a `handed_off` claim instead.

The same three actions from the command line:

```bash
orbit task requeue "$TASK_ID" --reason "flaky test fixed; rerun the candidate"
orbit task requeue "$TASK_ID" --reason "candidate is stale" --discard-candidate
orbit task settle-merged "$TASK_ID"
```

### Waive readiness

A backlog task with readiness gaps (no context files, or unassessed complexity) shows **Waive readiness** in **Readiness**. Confirming adds `readiness-waived` so the drain admits it, and logs `readiness_waived` with who waived it and which gaps. Tasks without context files hold no file lock and may run alongside other work; tasks with context files keep their file locks.

Only an operator can add `readiness-waived`, and a new task cannot be filed with it. **Readiness** then shows who waived it and **Remove waiver**, which removes the tag and logs `readiness_waiver_removed` so the gaps hold again.

The waiver does not lift non-readiness waits: host OS, required labels, the browser kit for `ui` work, human-crew assignment, dependencies, or another task's file lock. Tasks waiting only on empty context show **Waiting, other · awaiting footprint** while a pilot may prepare them, or **awaiting exclusive slot** while waiting to run alone.

### Skip pilot in Readiness

A backlog task held by a stale pilot assessment or an ordinary pilot finding—such as operator validation, a native-host requirement, duplicate work, or already-landed work—shows **Skip pilot** in **Readiness**. Confirming adds `no-pilot` to proceed without re-assessment. Adding it after a pilot receipt or while pending needs an operator; removing `no-pilot` restores the gate.

A host-operational hold is not one of those findings: **Skip pilot** is not offered, and adding `no-pilot` will not release it. **Readiness** instead offers **Re-scope criteria** (criteria editor) and, when a decision can lift the hold, **Clear hold** and **Approve anyway**. See [Clear a pilot admission hold](#clear-a-pilot-admission-hold).

From the CLI, `--tag` replaces the whole tag list, so read existing tags first and include every tag you want to keep. If `docs` is the only existing tag:

```bash
orbit task show "$TASK_ID" --fields tags
orbit task update "$TASK_ID" --tag docs,no-pilot
# Restore the pilot gate, keeping the other tag:
orbit task update "$TASK_ID" --tag docs
```

Skipping the pilot does not clear other holds, such as dependencies, locks, or unverified review findings. To refresh an assessment instead, see [Prepare proposed work](/how-to/continuous-delivery/#1-prepare-proposed-work).

### Clear a pilot admission hold

A backlog task that a pilot assessment held from admission shows a **Pilot admission hold** callout in its detail, with two actions. A host-operational hold shows the same actions on the **Readiness** card instead:

- **Clear hold** records that the held requirement is satisfied, and asks for evidence.
- **Approve anyway** records a deliberate override, and asks for a reason. The task is admitted despite the finding.

Blank evidence sends nothing and shows `[pilot_admission_evidence_required]`. While an open **Decision needed** request exists for the pilot-admission gate, the callout is hidden: answer that request's options instead.

From the command line, the decision is a comment whose first line is exact, with the evidence on the following lines:

```bash
orbit task update "$TASK_ID" \
  --comment $'task-pilot-admission: clear\nThe duplicate finding is wrong: the migration is new.'
```

[Continuous delivery](/how-to/continuous-delivery/) explains each hold.

### Human tasks and decisions

Above 760px, the **My work** filter sits under **More**. At 760px and below there are no chips and no **More**: it is a row in the Tasks filter menu's extra-filters group. Either way, it shows only your human crew's open tasks.

A decision whose options carry commands for Orbit to run shows each one whole before you press. A command line appears in a fixed-width face, followed by its host, user, directory with workspace, branch and head commit, environment names, timeout and what it runs with, then the raiser's reason. After the press, the row shows the exit code and links the run.

An open decision comes first in the task's detail, right under its title: the question, one option per choice with what it does, a note field, then who asked and when it expires. The recommended option is listed first. Clicking an option shows its consequence, asks you to confirm, and records the answer with your note, like `orbit decision answer`. A refused answer changes nothing and shows the code and message across refreshes until dismissed or expired.

Several open decisions stand in the order they expire, and the first one says how many follow. A blocked task's [final-recovery decision](/how-to/continuous-delivery/#7-recover-from-a-failed-delivery) carries the links to its escalation and run, and a pilot-warning decision carries the pilot's findings.

At 760px and below, the bar of such a task shows **Answer**, which returns to the first decision, and **More**, which opens the task's other actions.

For decisions that agents raise, see [Decision channels](/how-to/decision-channels/#decisions-and-acts-an-agent-raises).

### If a task action is refused

- Recovery, next-step **Run**, and pilot-admission actions need operator capability. Without it, the server refuses with `403` and `code: authorization_denied`. See [Authorization](/how-to/dashboard/access/#authorization).
- The same actions are disabled, with the reason on hover, in **All workspaces** unless the row names its owner, and on a host showing `Read-only on <host>:`. Select the task's workspace or host, then try again.
- A refused action changes nothing. Its code and message show on the task, with a [trace ID](/how-to/dashboard/access/#find-what-happened-to-a-request).

---
title: Dashboard runs
description: "Start and stop delivery windows, steer residents, and inspect, cancel or resume job runs in the Orbit dashboard."
reader: "an operator who runs deliveries from the Orbit dashboard"
question: "how do I start a delivery window, steer a resident, or deal with a failed run?"
---

Start and stop delivery windows, steer resident mandates, and find, cancel or
resume a job run from the dashboard. It is for an operator who has the
dashboard open and needs to ship work or find out why a run failed.

## Auto-drain

The **Drain** tab in the Tasks dock starts and watches a
[delivery window](/how-to/continuous-delivery/): a time-bounded run that
ships approved backlog tasks in parallel.

![The Tasks dock's Drain pane with Drain, Notices, Residents and Log tabs, a load throttle hold, and Start a window length and parallel-task steppers.](../../../../assets/dashboard/dashboard-drain-card.png)

To start a window:

1. Open **Tasks**, then the dock's **Drain** tab. In a narrow window, use the
   rail's **Drain** item.
2. Under **Start a window**, check how many tasks are eligible now, then set
   the controls below.
3. Click **Start … window** and confirm. Nothing starts before that.

| Control | Effect |
|---|---|
| **Window length** | Whole hours from 1 to 24 (`--for`). The default is `1h`. |
| **Parallel tasks** | The maximum number of tasks at once. Blank uses the drain job's default (5 in the shipped job); the forecast may admit fewer. |
| **Mark shipped tasks done** | Off (default) leaves shipped tasks in `review`. On grants completion authority (`--complete`): each change the window ships may land, and its task moves to `done` unless a completion hold keeps it in `review`. |
| **Approve qualifying proposals** | Off (default) leaves `proposed` tasks for you. On (`--approve-proposed`) lets each pass approve proposed tasks that have context files and an assessed complexity (or `no-diff-expected`), and a clean task-pilot verification. Tasks tagged `no-pilot`, `no-drain`, or `no-auto-approve`, or with a tag listed in [`workflow.approval_hold_tags`](/reference/config/) (default `security`, `security-review` and `breaking-change`), are skipped. Approving a listed-tag task yourself releases it; the tag can stay. |
| **Auto-fix PR blockers** | Off by default. On (`--auto-fix`) repairs failed required checks and merge conflicts on the window's own pull requests and on eligible earlier Orbit delivery pull requests no run is watching. It authorizes repair only: it does not merge (merging still needs **Mark shipped tasks done**) or approve anything. |
| **Review before landing** | On adds before-landing review to this window only (`--review before-landing`). A window can add review, never remove it. See [Review layers](/concepts/tasks/#adding-review-to-one-run). |
| **Stop** | Stops new admissions (`orbit run auto --stop`). Admitted workers keep running; this is not cancellation. |

When workspace policy already sets `review.timing`, the **Review before
landing** switch is on and locked. It is refused when no reviewer crew is
configured and for local-only delivery.

**Mark shipped tasks done** grants completion authority; it does not make every
shipped task `done`. An authorized run can still leave the task in `review`
when completion is held. Two sources keep a shipped task in `review`: a
matching [`completion.hold`](/reference/config/) rule holds it before anything
lands, or the implementer reported an acceptance criterion unmet or partly met
and the pipeline did not confirm it, which keeps it in `review` after its
change has landed, with the reason recorded.

A matching hold leaves each delivery route as a run without `--complete`
leaves it: on a pull-request delivery the pull request stays open and ready;
on a local delivery the candidate stays on its branch, unmerged and unpushed;
on a no-diff delivery there is nothing to merge and the task simply stays in
`review`. Decide a held task from **Tasks**, as for any task in `review`.

**Mark shipped tasks done**, **Approve qualifying proposals**, **Auto-fix PR
blockers**, and **Stop** need an [operator session](/how-to/dashboard/access/#authorization). Without
one you can still start a window that stops at review. If the response to
**Start** is lost, check the card and **Jobs › History** before you start
again; the browser does not retry.

The card shows the live window, including windows started from the CLI:

| On the card | Meaning |
|---|---|
| **Draining** | A window is admitting work. The card shows time left and the live pilots, recovery, and reviewers figures. |
| **Winding down** | Admissions have stopped; admitted workers are finishing. After the first paint, entering this phase (or a change in the remaining count) announces `Auto-drain Winding down · this window: N still running` in the card's operation feedback, unless an action result is showing or the Start/Stop refresh is holding announcements. Opening the view while it is already winding down shows the phase without that count. |
| A queued window | A window started while another runs waits under the live one, showing its wait state, parallel ceiling, completion mode, crews, and window length. **Cancel** removes it only before it starts. |
| A line under the capacity bar | Why nothing more can start. |
| Admission forecast | The last pass's forecast CPU and memory peaks against the admit thresholds, such as `85.6% / 98%`, and the tasks it admitted or held. Shadow decisions are marked hypothetical and hold nothing. |

In the task list, the **Backlog** card splits the backlog into **Eligible
now**, **Waiting on locks**, **Waiting on capacity**, and **Waiting, other**.
Click one to filter the list.

### On a replica or follower

- On a replica checkout, **Start** pulls work from the owner. The header of a
  live pull reads **Pull drain**.
- **Mark shipped tasks done**, **Approve qualifying proposals**, **Auto-fix PR
  blockers**, and **Review before landing** are disabled on a replica: the
  owner decides those.
- When no window is admitting, a replica shows **Send pending results** in
  place of **Stop**. It delivers pull settlements this replica has recorded
  but not yet delivered to its owner.
- When the fleet lists followers, the **Drain target** select lists the workspace
  on its owner (`(owner)`, the default) and on each follower that holds a replica
  (`(pull)`), so you choose the host that runs the pull.
- Stopping a pull drain leaves admitted tasks claimed by their owner. See
  [Stop, cancel, and settle](/how-to/distributed-drain/#stop-cancel-and-settle).

## Residents

**Residents** is a tab on the Tasks dock (**Tasks dock > Residents**). It sets
up and steers [resident mandates](/how-to/run-a-resident/) and standing
seats in the selected workspace. `#tasks/residents` (or `#operations/residents`)
opens Tasks with this tab selected.

Configured [standing seats](/reference/resident-mandates/#standing-seats)
appear first, showing each seat's status (`filled`, `between shifts`, `paused`,
`stopped`, or `fill failed`), crew, and live shift (its goal, state, and next
wake, or why the seat is empty). **Details** opens that shift's dialog, or an
empty seat's status and **Shift handoffs** list (`#tasks/residents/seat:<name>`).
A saved empty-seat link opens the live shift once the seat is filled, and the
address becomes that shift's `#tasks/residents/<task-id>` link in the same
history entry.

Mandates with no configured seat appear below under **No seat**, followed by
**Ended**.

To start an unseated mandate, click **Start** to open the dialog and fill in
three steps: what it should do, what it may do (rights need **Your words**;
with no rights the resident only observes), and when it runs. The flow creates
the mandate, grants the rights, then turns the cycle routine on. If a later step
is refused, the message names the step and says what already exists.

The **Cycle routine** row has a **Turn on** / **Turn off** control and must be
on: without it, no cycle wakes a mandate. Mandates that need you (an open
request, an invalid mandate, or a stall) sort first. Select a mandate to answer
its requests and steer it:

- **Pause**, **Takeover**, and **Stop** ask for a reason, as
  `orbit resident control` does. **Relay** asks for the direction to send, as
  `orbit resident relay` does. **Wake for status**, **Resume**, and
  **Release** run at once.
- **Change authority** adds or removes rights and workspaces, and can shorten
  the deadline. A widening needs your words in **Quote**.

## Health incidents and Doctor

Open **Health** from the rail, then choose **Incidents** to investigate
failures or **Doctor** to work through checks for the selected workspace.

### Triage incidents

In **Incidents**, choose a time window in the header. It offers `1h`, `6h`,
`24h`, and `7d`, plus the currently selected shared window when that is
`30d` or **all**. The `6h` option applies only to Incidents; the other
windows also set the dashboard's shared time scope. Each class tile shows the
incident, event, and affected-run counts for that class in the window. Select a
tile to filter the list to **Unexpected failures**, **Expected refusals**,
**Policy denials**, **Lifecycle diagnostics**, or **Deferred, not failed**. The
tile counts cover every class; a selection changes only the list and its
heading.

The counts come from a scan of the failed and denied audit events in the
window, read newest first. The scan reads at most a fixed number of rows, and
the counts cover only the rows it read. Events beyond that limit are not read,
so a class can show no incidents while its older events lie past the scan.
When the scan reaches the limit, a **Scan limit reached** note appears under
the class tiles: older events in the window may be missing from the counts. To
check them, narrow the window. A narrower window has fewer rows, and when its
scan does not reach the limit, its counts cover every failed or denied event in
it. A wider window has more rows for the same limit, so it is more likely to
reach it.

**Load older**, in the list footer, adds grouped incident rows, up to a page
limit, when more match than the list shows. It does not read more events: the
scan limit and the note stay the same.

On a screen 760px or narrower, the window and the grouping choice sit behind
one **Filters** button in the header, which names what is set, such as
`Filters: 24h, by cause`; open it to change either. A tile shows only its
short name (**failures**, **refusals**, **denials**, **diagnostics**, or
**deferred**) and its loaded incident count, the count from the rows the scan
read. A class with no incident in those rows has no tile, and the tiles section
hides when no class has one and the scan note is not showing. So on a phone, a
missing tile does not prove the class is clear while the note shows: narrow the
window to check. The event and run counts of the selected class move to the
list heading, after the signature count.

The default **By cause** view groups signatures that share a structured cause;
choose **By signature** to see a flat list. Use the search box to filter by
message, surface, actor, or run. Select a signature to see its full message,
first and last sightings, surface, actor, step, counts, and cause code. Expand
**Runs** for links to its runs and tasks, or **Audit evidence** to inspect the
event samples. The event links open **Health → Incidents → Events** with the
selected incident's events in scope. On a narrow window, the selected detail
appears below its row. **Events** is the audited-call feed; **Errors** lists
step and event failures in the selected time window.

### Work through Doctor

**Doctor** is a work queue for the selected workspace. Opening it requests a
recent report; the host runs `orbit doctor` only when it has no report to
reuse. The dashboard's background poll reads the cached report, so it does
not run doctor repeatedly. The report shows when it ran and how long it took.
Checks with errors and warnings appear first, grouped by status; select a
check to read its full message and any suggested fix. Passing, informational,
and skipped checks are folded under the passing-checks disclosure.

For a command remedy, use **copy** beside the command and run it in the
appropriate terminal. When Doctor offers **run** for an eligible one-call
Orbit remedy, review and confirm the call in the prompt; the dashboard makes
that call as the operator. The row shows whether it applied or was refused,
and an applied remedy triggers a fresh report. Use **Refresh** to run doctor
again at any time.

## Runs and errors

**Jobs › History** lists job runs for the selected workspace. It opens on
**Running**, the runs pending or running now. Switch to **All** or **Failed**,
narrow the list with a task ID or job ID, and pick a time window (**Running**
ignores the window).

Under **Running**, the panel header counts the tasks and runs in flight as
`N tasks, M runs in flight` (`nothing in flight` when none is). When the result
is truncated, the header omits the task count so it does not imply the listed
runs cover every task in flight. It shows `M runs in flight` from the run total
the server reports for the query, and `in-flight runs truncated` when no total
is reported. **All** and **Failed** show the number of runs listed instead.

Above 600px, click a run for its steps, events, and child runs. At 600px and
below, each task (or standalone run) starts as a closed entry; tap it to open
it in place for its task link (when present) and each run's job link, state,
copyable run ID, age, duration, and **Cancel** button (for `pending` or
`running` runs), then follow a run's job link for its steps, events, and child
runs. On a phone, closed entries withhold **Cancel**, and failed entries keep **Resume** visible without opening; in a multi-run
group, each failed run inside the opened entry also has its own **Resume**
button.

A run opens on its outcome: whether it succeeded, failed, is held or still
runs, the step it stopped at or is at now, how long it ran, and the error it
recorded. Click the step to open its error and logs. The steps come next, then
the facts and the child runs. Long messages and lists show their beginning;
**Full message** or **N more** opens the rest.

| Action | Available for | Effect |
|---|---|---|
| **cancel** | `pending` or `running` | Cancels the run. |
| **Resume** | `failed`, `interrupted`, or `timeout` | Restarts from the first step that did not succeed. Resuming a run started with authority to mark tasks done, approve proposed tasks or fix pull requests, or with its own concurrency mode, requires an operator session. |
| **Replay run** | Any run | Submits a new run of the same job. Requires an operator session. |

A `409` from ship or another start means a conflicting run or workspace
claim is held: refresh and open the named run instead of retrying. On a
distributed-drain follower, cancelling a run that works a claimed task fails
the claim on the owner and blocks the owner's task.

These counts answer different questions:

| Where | Counts |
|---|---|
| **Jobs** rail count | Job runs pending or running now, not tasks. It ignores the History window and filters. |
| **Jobs › History**, **Running** | Runs pending or running now, whatever the window. |
| **Jobs › History**, **Failed** | Failed, timed-out, and interrupted runs in the selected window. |
| **Health → Incidents → Events** | Audited calls. It opens on **failure + denied**; choose **all** to list every status. |
| **Health → Incidents → Errors** | Step and event failures in the selected window. |

From a terminal, the same facts come from `orbit task show <task-id>`,
`orbit run show <run-id>`, and `orbit audit list`.

### How History groups runs by task

Tasks with multiple in-flight runs are grouped.

- A shared run appears in every group for a task that has multiple runs, and
  appears once as a plain row when none of its tasks has a group.
- A task group's header names its task and shows the most severe state among
  its runs (failed, timeout, interrupted, running, then pending).
- Above 600px, an expanded group's child rows always show the job, run ID, age,
  and duration, and omit cells that repeat the header:
  - A child shows its state only when that differs from the header's, so a
    child whose state matches the header's (such as a running child of a
    running group) has a blank State cell.
  - A child lists only the tasks the header does not name, leaving its Task
    cell blank only when the run names no task besides the group's task: two
    running children that name only that task show neither cell, while a
    running child that also names task B keeps a link to B.
- At 600px and below, every run inside an opened entry always shows its state
  alongside its job link, copyable run ID, age, and duration, and lists only
  the tasks the entry header does not name (omitting the line when none
  remain).
- A child of a group of repeated failures of one job keeps its task links,
  because that header names no task.


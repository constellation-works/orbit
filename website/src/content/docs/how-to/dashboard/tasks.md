---
title: Dashboard tasks
description: "Use the tasks areas of the Orbit dashboard."
reader: Orbit dashboard users
question: "How do I use dashboard tasks?"
---

## Tasks

**Tasks** groups tasks in the order you act on them: **Awaiting approval**
(`proposed`), review, blocked, in progress, then backlog. Each row carries the
action its group waits on: **Approve** on a proposed task, **Ship** on an
eligible backlog task, and **View run** on an in-progress task with a recorded
run the dashboard can show or identify. Tasks assigned to a human crew have no
**Ship** action in the list or task detail; other eligible backlog tasks can
be shipped from either place. On a proposed or review row, an open
revision-bound decision takes the action cell; **Decision** opens the task
detail. Otherwise, a review row links to its pull request when available and
falls back to **Approve** when it has neither a decision nor a PR link.

A task with a recorded hold shows its reason, release condition,
and setter in its detail. Long text expands with **Show full hold**.

To find work, search the top bar from any dashboard page. It covers every
active workspace you own. Task ID-prefix matches rank before title or text
matches, and the selected workspace is preferred within each group. For
example, a search for `ABC-1` can put a task with ID `ABC-123` from another
workspace ahead of a selected-workspace task with ID `XYZ-5` titled
“Investigate ABC-1”. Type to find tasks by text, or press Enter on an exact
task ID to open that task and on an exact run ID (`jrun-…`) to open that run,
switching workspace when needed. Press `/` to jump to the search box. Use the
status chips to choose which tasks the board loads; changing them can load
tasks that were not already in the list. Double Shift filters only rows
already loaded on the board. Less common filters, such as Done, Not ready, and
Pilot warnings, are under **More**. **New task** proposes a task.

A backlog row says what the task waits on, such as `Waits on ABC-2` or
`Throttled`. A percentage on a row is the task's estimated regression risk,
from its size and the history of completed tasks; `~` marks an estimate with
partial support. A task without an estimate shows no percentage, and the
**Risk** chip in its detail gives the reason.

Open a task to see its detail and every action its status allows:

| Action | Shown for |
|---|---|
| **ship** | `backlog`. Runs the workspace's ship mode (`pr` or `local`). Disabled while a ship run for the task is in flight. |
| **approve** | `proposed` or `review`. Refused while an unfinished local run lists the task; the error names the run. Stop the run, then approve. Also refused while an open revision-bound decision is pending, with ``Answer decision request `<id>` before approving this task``. The detail hides **approve** and says `Answer decision <id> above before approving.` A successful **Approve** answer to an approval request moves a proposal to `backlog` or closes a reviewed task as `done`; **Reject** can reject the task. Use **approve** after answering only if the task remains `proposed` or `review`. |
| **reject** | `proposed`, `review`, or `backlog`. |
| **archive** | Any status except `archived`. |
| **comment** | Any status. A comment's **#** button copies a link to that comment. |

You can also change the crew from the row and the status from the detail.
Moves the [lifecycle table](/concepts/tasks/#transition-rules) allows still
ask for the evidence they need, such as a plan or completion summary. Every
other status sits under **force (off-table)**, except on a task assigned to a
[human crew](/reference/config/#human-crews). There the status control lists
every other status directly, with no off-table group and no forced
confirmation, and the server records the operator's move as a human-crew
bypass. Moving to `blocked`, `archived`, or `rejected` still asks for
confirmation first, on a human-crew task as on any other task. For a target
other than `done`, when a non-terminal local run owns the task, the dashboard
can offer a force confirmation; accepting it retries the move with force and
records a normal `forced` event without the human-crew bypass note. Completion
to `done` has a separate guard: even with force, it is refused while a linked
run or recorded child has a verified live owner. Stop that owner before
completing. Picking an off-table status on any other task asks for
confirmation, then applies an operator override, as
`orbit task update <id> --status <status> --force` does.
A task that is already **done** or **archived** keeps the table and the
**force (off-table)** group, human crew or not.

The detail's [**Artifacts**](/concepts/tasks/#task-artifacts) tab lists and
previews files already stored on the task; it does not attach files.

In the right dock, **Drain** holds the [auto-drain](/how-to/dashboard/runs/#auto-drain) card,
**Log** is a live `orbit.log` tail you can filter to **all**, **err**,
**deny**, or **warn**, **Notices** lists open and recently closed fleet
notices, and **[Residents](/how-to/dashboard/runs/#residents)** sets up and steers resident
mandates. Opening a task replaces the dock with its detail.

With one workspace selected, Tasks updates live; other views refresh every
30 seconds. A hidden tab stops refreshing, but new failed runs add a
`(N failed)` prefix to the page title. Click **Notify** to get a browser
notification when a drain ends or a task is newly held on a red base.

### Filter the loaded board

Press Shift twice to open a floating filter bar over the task list. It
narrows only the rows the board already loaded: it never asks the server,
so it cannot find tasks outside the loaded list. The top-bar search is the
opposite: it queries the server and jumps to the task or run, in whatever
workspace holds it.

Type to filter. Every word you type must match something on the row:

- A task ID, run ID, or pull-request number matches from its start.
- The title, branch, host, or tags match anywhere inside the value.
- Matching ignores case. A leading `#` before a pull-request number is
  optional.

The bar counts what it keeps, for example `3 of 40 shown`. Delete the text
to see the full list again without closing the bar.

Press Esc, or press Shift twice again, to close the bar. Closing clears the
filter and returns the board to its normal list. Switching workspace or
leaving Tasks closes it too. The bar opens only while the task board is
showing and you are not typing in a field or a dialog.

### Collapse the dock and rail

On macOS press `⌘B`, on other systems press `Ctrl+B`, to slide the Tasks
dock out of view so the list takes the full width; press it again to bring
the dock back. The hide button in the dock's tab bar and the show button at
the end of the filter bar do the same. This browser remembers your choice.
The shortcut works while the task list sits beside the dock; with a task
open, the dock already shows the task.

In windows 1315px wide or narrower the dock is its own route instead of a
side panel, so the shortcut does nothing there.

The navigation rail changes with the window width:

- At 1316px and wider, it starts as a 200px labelled rail. Its toggle switches
  to a 56px icon rail.
- From 761px to 1315px, it starts as a 56px icon rail, with the host and
  workspace pickers in the header. The toggle temporarily opens a labelled
  rail over the content; that choice is not saved.
- At 760px and narrower, the rail and its toggle are hidden. A bottom
  navigation bar replaces them, with a **More** button for the remaining
  sections.

The wide rail choice is saved per browser, separately from the dock, and
restored when you return to a wide window. The rail has no keyboard shortcut.

### Edit task metadata

In a task's detail you can edit the description, acceptance criteria,
complexity, tags, context files, and, until the task starts, the scheduled
time. Edits change the task record; they do not dispatch work. A failed save
keeps your draft open with the error.

Context files take one selector per line: `file:…`, `dir:…`, or `symbol:…`.
When a `file:` selector names a missing file whose parent directory exists,
saving records a creation grant for that exact path automatically. You can
leave **allow missing context** unchecked in that case. A selector with a
retained grant also needs no checkbox. Check it for another missing selector
you want to explicitly authorize, such as a file whose parent directory is
missing or a missing directory selector. The checkbox grants every missing
selector in the list, so review the full list before enabling it.

### Distributed tasks

On the owner of a [distributed drain](/how-to/distributed-drain/), a task
with an execution claim has a **Delivery** tab in its detail, with the claim's
attempt and its **Owner actions** (**Recovery** when there is nothing to
approve). **approve** on a `review` task with a handed-off claim sends
**Approve handoff** for the candidate shown. **Revoke authority** and
**Recover claim** require a reason;
**Recover claim** moves the task to the status you pick. A replica refuses
all three actions.

### Diagnose and recover blocked work

A blocked task, or a delivery the pipeline is holding, opens with a read-only
**Why stuck** card. Read it before you choose an action. It shows the
**Escalation** note and **Root cause** the run recorded, the **Landing
review** verdict, whether the pull request is **Mergeable** (`mergeable` or
`conflicting`), and each of its **Required checks** (`passed`, `failed`, or
`pending`). `unavailable` means the dashboard could not read the fact; `none`
means the run recorded it as absent. To open the failed step behind a block,
use the detail's **Runs** tab.

Then choose by what the evidence shows:

| Action | Use when | Effect |
|---|---|---|
| **Resume candidate** | The cause is fixed and the candidate is sound. | Returns the task to backlog and keeps the candidate and pull request its stopped run published. The next delivery validates it and follows the review policy selected for that delivery; when review is off, no fresh independent review runs. |
| **Discard and re-implement** | The candidate is wrong or stale. | Discards the candidate, closes the task's undelivered pull requests, and returns the task to backlog. The next run implements from scratch. The dashboard cannot undo this. |
| **Settle merged PR** | You merged the delivery pull request yourself. | Moves the task to `done` with a landing note naming the pull request and merge commit. If the pull request has not merged, nothing changes. A merged pull request still stays unsettled while an unmet-criteria hold applies: the newest unmet-criteria report names an unmet or partly met criterion, or cannot be read. The action then reports a settlement refusal naming the hold. Approving an unclaimed `review` task after reading the reasons completes it directly, with no further settlement step; approval is refused while an execution claim still protects the task, so follow the refusal and recover a `handed_off` claim instead. A later handoff that reports every criterion met also releases the hold; settle again only after the report clears or the named blocking state is resolved. |

**Resume candidate** and **Discard and re-implement** appear on `blocked`
tasks and ask for a reason, which is recorded in task history. An empty
reason sends nothing and shows `[requeue_reason_required]`. **Settle merged
PR** also appears on `in-progress` and `review` tasks.

The same three actions from the command line:

```bash
orbit task requeue "$TASK_ID" --reason "flaky test fixed; rerun the candidate"
orbit task requeue "$TASK_ID" --reason "candidate is stale" --discard-candidate
orbit task settle-merged "$TASK_ID"
```

### Waive readiness

A backlog task with readiness gaps (no context files, or unassessed
complexity) shows **Waive readiness** in Readiness. Confirm it to add the
`readiness-waived` tag: the drain then admits the task like ready work. A task
with no context files holds no file lock, so it no longer waits for the pilot
or for an exclusive slot and may run beside other work; a task with declared
context files keeps its file lock protection while waiving only the complexity
gate. Only an operator can add the tag, and a new task cannot be filed with it.
Task history records `readiness_waived` with who waived it and which gaps.

Readiness then shows who waived it and **Remove waiver**, which removes the tag
and records `readiness_waiver_removed`; the gaps hold the task again. The
waiver does not lift waits that are not readiness gaps: host OS, required
labels, the browser kit for `ui` work, a human-crew assignment, dependencies or
another task's file lock.

A task waiting only on the empty-context rule reads **Waiting, other ·
awaiting footprint** while the pilot may still prepare it, or **awaiting
exclusive slot** while it waits to run alone.

### Skip pilot in Readiness

A backlog task held by a stale pilot assessment, or by an ordinary pilot
finding such as operator validation, a native-host requirement, a duplicate
or already-landed work, shows **Skip pilot** in Readiness. Confirm it to add
the `no-pilot` tag and proceed without a new assessment. Adding the tag after a
pilot receipt, or while a pilot is pending, requires an operator. Remove
`no-pilot` to restore the pilot gate for those holds.

A host-operational hold is not one of those findings. **Skip pilot** is not
offered for it, and adding `no-pilot` does not release it or let dispatch
proceed. Readiness offers **Re-scope criteria** (the acceptance-criteria
editor) and, when an operator decision can clear the hold, **Clear hold** and
**Approve anyway**. See [Clear a pilot admission hold](#clear-a-pilot-admission-hold).

From the CLI, `--tag` replaces the whole tag list, so read the tags first and
include every tag you want to keep. If `docs` is the only existing tag:

```bash
orbit task show "$TASK_ID" --fields tags
orbit task update "$TASK_ID" --tag docs,no-pilot
# Restore the pilot gate, keeping the other tag:
orbit task update "$TASK_ID" --tag docs
```

Skipping the pilot does not clear other holds, such as dependencies, locks,
and unverified review findings. To refresh an assessment instead, see
[Prepare proposed work](/how-to/continuous-delivery/#1-prepare-proposed-work).

### Clear a pilot admission hold

A backlog task that a pilot assessment held from admission shows a **Pilot
admission hold** callout in its detail, with two actions. A host-operational
hold shows the same actions on the Readiness card instead of this callout:

- **Clear hold** records that the held requirement is satisfied, and asks for
  evidence.
- **Approve anyway** records a deliberate override, and asks for a reason.
  The task is admitted despite the finding.

Blank evidence sends nothing and shows
`[pilot_admission_evidence_required]`. While an open **Decision needed**
request exists for the pilot-admission gate, the callout is hidden: answer
that request's options instead.

From the command line, the decision is a comment whose first line is exact,
with the evidence on the following lines:

```bash
orbit task update "$TASK_ID" \
  --comment $'task-pilot-admission: clear\nThe duplicate finding is wrong: the migration is new.'
```

[Continuous delivery](/how-to/continuous-delivery/) explains each hold.

### Human tasks and decisions

A task assigned to a [human crew](/reference/config/#human-crews) opens with
a panel badged `For you · <crew>`: its summary, numbered steps, and a
**Copy** button beside each command. Nothing runs from the panel. The **My
work** filter, under **More**, shows only your human crew's open tasks.

An open decision on a task is a card with a note field and one button per
option, the recommended one first. Clicking an option shows its consequence,
asks you to confirm, and records the answer with your note, as
`orbit decision answer` does. A refused answer changes nothing and leaves
the decision open. The card shows the refusal's code and message until you
dismiss it or it expires, including after the task detail refreshes. An open
revision-bound decision on a proposed or review task appears as its own card
in the task detail. A blocked task's
[final-recovery decision](/how-to/continuous-delivery/#7-recover-from-a-failed-delivery)
sits in its block callout, and a pilot-warning decision sits in the pilot-hold
callout when no revision-bound decision card is present. Every other open
decision lists under **Decision needed**; see
[Decision channels](/how-to/decision-channels/#decisions-an-agent-raises-on-a-human-task).

### If a task action is refused

- Recovery and pilot-admission actions need operator capability. Without it,
  the server refuses with `403` and `code: authorization_denied`. See
  [Authorization](/how-to/dashboard/access/#authorization).
- The same actions are disabled, with the reason on hover, in **All
  workspaces** unless the row names its owner, and on a host that shows
  `Read-only on <host>:`. Select the task's workspace or host, then try again.
- A refused action changes nothing. Its code and message show on the task.


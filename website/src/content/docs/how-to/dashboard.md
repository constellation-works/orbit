---
title: Use the dashboard
description: "Open the Orbit dashboard locally or over SSH, pick a workspace, act on tasks and runs, read delivery analytics, run a delivery window, and edit settings."
---

Use the Orbit dashboard to approve and ship tasks, run a delivery window,
read a failed run, and change settings from a browser. It serves one host,
has no login, and binds to loopback only. To use another machine's dashboard,
tunnel to it over SSH or switch to a registered host with the host picker.

![The Tasks view: status filters and task cards with Approve, View run and Ship, the Tasks dock beside them, and host load, memory and disk readings in the rail foot.](../../../assets/dashboard/dashboard-tasks.png)

## Open it locally

```bash
orbit web serve
```

This serves every workspace in the Orbit registry at `http://127.0.0.1:7878`
and tries to open a browser.

| Option | Effect |
|---|---|
| `--no-open` | Do not open a browser. |
| `--port <N>` | Serve on another port. |
| `--workspace <SELECTOR>` | Set the server's workspace hint by registered name, `ws_*` ID, or checkout path. An unmatched selector clears the hint. See [Workspace scope](#workspace-scope) for what the browser opens. |
| `--operator` | Grant operator capability, which most write controls need. Nothing else grants it. See [Authorization](#authorization). |
| `orbit --root <DIR> web serve` | Serve the workspaces in `<DIR>/workspaces.json` instead of `~/.orbit/workspaces.json`. |

The server refuses non-loopback addresses such as `--host 0.0.0.0`. To reach
another machine, use `orbit web connect` or
[Tailscale Serve](#open-it-over-tailscale-serve).

## Change the theme

Choose **Dark**, **Light**, or **System** from the **Theme** picker. Where the
picker sits depends on the window width:

- **Wider than 760px:** the **Theme** picker is in the dashboard header.
- **760px or narrower**, such as a phone: the **Theme** picker is in the footer
  of the **More** dialog. Choose **More** in the bottom navigation bar.

The dashboard starts in Dark and remembers your choice in this browser. System
follows your device's appearance setting as it changes.

## Open it over SSH

```bash
orbit web connect my-server
```

`my-server` is anything `ssh` accepts. The command forwards a local port to
the remote dashboard, attaches to an `orbit web serve` already running there
or starts one with `--operator`, then prints `http://localhost:<port>` and
opens it. Ctrl-C closes the tunnel, and stops the remote server only if
`connect` started it.

| Option | Effect |
|---|---|
| `--port <N>` | Local port. Default `7878`, or a free port if `7878` is busy. An explicit port that is busy fails. |
| `--remote-port <N>` | Remote dashboard port. Default `7878`. |
| `--workspace <SELECTOR>` | Set the workspace hint when `connect` starts a remote dashboard. An existing server keeps its hint. See [Workspace scope](#workspace-scope). `connect` refuses `--root`. |
| `--no-operator` | Start the remote server without operator capability. |
| `--no-open` | Do not open a browser. |

`connect` cannot add operator capability to a server it did not start. If it
attaches to one running without it, it prints a notice. Restart that server
with `orbit web serve --operator`, or stop it and reconnect.

`connect` gives each machine its own tab and port. For machines registered
with `orbit host add`, you can stay in one dashboard and
[switch hosts](#switch-hosts) instead.

## Set the public dashboard address

`machine.web.public_url` is the HTTP or HTTPS origin that readers of this
machine's task and run links can open. Set it in the global config on the
machine that produces those links, and choose an address reachable from the
reader's device:

```bash
orbit config set --global \
  machine.web.public_url \
  'https://<node>.<tailnet>.ts.net'
```

For a dashboard exposed with Tailscale Serve, use its HTTPS name. When the
reader is on the same machine, or using `orbit web connect`, use the loopback
address and port that the reader's browser opens, such as
`http://localhost:7878`. A tunnel's local port can change; update the setting
when it does. Leave the setting unset when no stable reachable address is
available.

## Link to a task or run

Two short paths open a record on the right host, whichever host the browser
last picked. They sit behind the same access checks as the dashboard itself
and redirect within whatever address you opened, so they work at the
[public address](#set-the-public-dashboard-address) too.

| Path | Opens |
|---|---|
| `/t/<task id>` | The task, found by its prefix. This machine's prefix opens it here; a registered host's prefix opens it on that host, in **All workspaces**. |
| `/r/<run id>?machine=<machine id>&workspace=<workspace>` | That exact run. `machine` is the host's `[machine] id` (`orbit host list`), `workspace` is a workspace that host serves. That machine's dashboard opens, and without `workspace` it shows **All workspaces**. |
| `/r/<run id>` | A lookup on this machine only. |

Two hosts can hold a run with the same ID, so use the exact form when you
know where the run executed. A prefix no host here claims and an id that is
not a task or run id each show a not-found page that names it. The serving
machine's own `[machine] id` resolves to a run here, and a registered remote
machine ID opens that host's dashboard. An unregistered `machine` ID shows
not found and never falls back to a local lookup, which could open an
unrelated run with the same ID.

## Open it over Tailscale Serve

To open the dashboard from another tailnet device, such as a phone, front it
with Tailscale Serve on the machine that runs it and name the host and the
logins Orbit should admit:

```bash
tailscale serve --bg 7878
orbit config set --global machine.web.trusted_hosts '["<node>.<tailnet>.ts.net"]'
orbit config set --global machine.web.trusted_logins '["you@example.com"]'
```

Restart `orbit web serve`, then open `https://<node>.<tailnet>.ts.net`.
A request through that name needs a `Tailscale-User-Login` you listed, which
Serve sets for tailnet users only. Funnel and tagged devices send none, so
they are refused. Operator capability still comes only from
`orbit web serve --operator`. `orbit web serve` refuses to start when hosts
are set without logins.

**Observe › Fleet** has a **Remote access** panel. It shows whether remote
access is on and whether Serve points at this dashboard, and it lists the
devices that connected through it and the requests it refused in the last
24 hours. It warns when Serve routes an untrusted name here, when a trusted
name is not served, or when Funnel is on. Change the keys in
**Settings › Machine**, under **Remote access**, then restart.

## Switch hosts

When the serving machine has registered other hosts (see
[Run Orbit across hosts](/how-to/multi-host/)), the left rail shows a **Host**
picker above the workspace picker. Choose a host and every panel, action, log
tail, and workspace list shows that host.

The serving dashboard reaches the host over SSH as the machine that serves
the dashboard, not your browser's machine. SSH runs without a prompt, so a
host that needs a passphrase or password reports as unreachable. The remote
dashboard is expected on port `7878`, and the remote host enforces its own
gates.

| You see | Meaning |
|---|---|
| `?host=<name>` in the URL | Selects that host and takes precedence over the browser's remembered choice. An empty `?host=` selects the serving host. With no `host` parameter, the browser restores a remembered remote only after host discovery succeeds and confirms that host is still registered. If discovery fails, the dashboard opens on the serving host and keeps the remembered choice for a later visit. |
| A version note above the panels | The host runs a different Orbit version or protocol than the serving host. This is a warning: views and actions follow what that host supports. |
| One error state in place of every panel | The host cannot be shown. The state names an error code: `unknown_host` (the `?host=` value is not registered), `unreachable_destination`, `process_timeout`, `host_identity_mismatch`, or `host_too_old`. **Retry** tries again. |
| `Read-only on <host>: <reason>` | Writes to another host need an [operator session](#authorization) on the serving dashboard. |

To add, rename, or remove hosts, and to compare their load, use
[Observe › Fleet](#fleet).

## Workspace scope

When the selected host owns more than one workspace, the left rail has a
workspace picker. The browser tries these in order:

1. A valid `?workspace=` link, including `?workspace=all`.
2. The choice you last made in this browser for the host, including **All workspaces**.
3. An active owned workspace with a live drain on that host.
4. The server's workspace hint, if it names an active owned workspace.
5. The first active owned workspace in registry order. If every owned workspace
   is unavailable, the picker selects the first owned entry in registry order
   and its board is unavailable.

An unmatched `--workspace` selector clears the hint. The server uses the
current directory to find a hint only when you omit `--workspace`. The browser
still honors valid links and remembered choices when the hint is absent.

When the host owns exactly one workspace, it opens automatically if active.
A sole unavailable workspace leaves no board selected, as does a host with
no owned workspaces. The URL holds the host, workspace, and time window, so a
copied link can restore that scope.

**All workspaces** is mostly a read view:

- Tasks lists tasks from every active workspace, each row with a workspace
  pill. Opening a task's full page from **All workspaces** adds a **Workspace**
  row first in its metadata card; the side pane omits it. The **Workspaces** chip narrows the list.
- Task actions go to the owner the row names. A row without an owner is
  read-only. Review approval requires selecting the owning workspace.
- The Drain tab stays usable: pick the workspace and drain host on its card.
- Automation and settings are read-only. Most Analytics views, Knowledge, and
  Plugins show "Select a workspace to view this panel".
  **Analytics → Reliability → Pipeline** always covers every workspace.

Confirm the selected workspace before you act.

## Find your way around

| Rail | Shows |
|---|---|
| **[Tasks](#tasks)** | Tasks, with the ones waiting on you first. The right dock holds **Drain**, **[Notices](#notices)**, **[Residents](#residents)**, and a live **Log**. |
| **Drain** | Only in windows 1315px wide or narrower, where it opens the dock's Drain tab in place of the task list. |
| **[Jobs](#runs-and-errors)** | **History** (runs, opening on the ones pending or running now, with run detail) and **Catalogue** (jobs you can run by hand). |
| **Leases** | Active and queued path leases by path: who holds each one, who waits, and recent landings that changed a leased path. Read-only. The rail hides it for a workspace where path leases are off. |
| **Health** | What is broken now: **Incidents** (grouped failures, with **Events** and **Errors** tabs) and **Doctor**. |
| **[Analytics](#analytics)** | How delivery is trending: **Metrics**, **Reliability**, **Codebase**, **Resources**, **Forecast**, **Cost**, **[Agents](#agents)**, and **Experiments**. |
| **[Automation](#automation)** | **Routines** (with the host scheduler clock), **Auto-tasks**, and **Scripts**. |
| **Knowledge** | **Frictions** (friction records) and **Decisions** (closed decision requests; read-only). Open requests are answered on their task. |
| **[Plugins](#plugins)** | Installed plugins, their panels, and declared local pages. |
| **[Fleet](#fleet)** | Registered hosts with their health and drains. |
| **[Settings](#settings)** | Workflow, Execution, Review, Crews, Machine, and Other. |

The rail also carries counts. **Jobs** counts the job runs pending or running
now, plus an **N failing** pill for jobs whose recent runs failed in a row.
**Health** counts doctor errors, warnings, and failing routines.

The rail foot shows live load, memory, and disk readings for the host. The
top bar has one chip per provider with its usage, such as `claude 13% ×1.09`.
Hover or click a chip for each usage window, when it resets, and the gate
that holds crews back.

## Notices

**Notices** is the second tab on the Tasks dock, after **Drain**. It lists the open
fleet notices in the selected workspaces, then those closed or expired in
the last 24 hours. The tab shows how many are open when that number is above
zero. `#notices` opens Tasks with this tab selected. A banner shows open
incident and maintenance notices, and its link lands on the same tab. When a
workspace could not be read, the dock, the tab count and the banner say the
coverage is incomplete and keep the notices that were read. They do not
present that partial read as an empty fleet. With
an [operator session](#authorization) and one workspace selected, **Post**
opens a form for a new notice and **Close** on a row asks for a reason. For
the rules, see [Post and retire fleet notices](/how-to/fleet-notices/).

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

In the right dock, **Drain** holds the [auto-drain](#auto-drain) card,
**Log** is a live `orbit.log` tail you can filter to **all**, **err**,
**deny**, or **warn**, **Notices** lists open and recently closed fleet
notices, and **[Residents](#residents)** sets up and steers resident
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
  [Authorization](#authorization).
- The same actions are disabled, with the reason on hover, in **All
  workspaces** unless the row names its owner, and on a host that shows
  `Read-only on <host>:`. Select the task's workspace or host, then try again.
- A refused action changes nothing. Its code and message show on the task.

## Auto-drain

The **Drain** tab in the Tasks dock starts and watches a
[delivery window](/how-to/continuous-delivery/): a time-bounded run that
ships approved backlog tasks in parallel.

![The Tasks dock's Drain pane with Drain, Notices, Residents and Log tabs, a load throttle hold, and Start a window length and parallel-task steppers.](../../../assets/dashboard/dashboard-drain-card.png)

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
| **Mark shipped tasks done** | Off (default) leaves shipped tasks in `review`. On moves every task the window ships to `done` (`--complete`). |
| **Approve qualifying proposals** | Off (default) leaves `proposed` tasks for you. On (`--approve-proposed`) lets each pass approve proposed tasks that have context files and an assessed complexity, or the `no-diff-expected` tag, and a clean task-pilot verification. Tasks tagged `no-drain` or `no-auto-approve` are skipped. |
| **Auto-fix PR blockers** | Off by default. On (`--auto-fix`) repairs failed required checks and merge conflicts on the window's own pull requests. It does not merge or approve anything. |
| **Review before landing** | On adds before-landing review to this window only (`--review before-landing`). When workspace policy already sets `review.timing`, the switch is on and locked: a window can add review, never remove it. It is refused when no reviewer crew is configured and for local-only delivery. See [Review layers](/concepts/tasks/#adding-review-to-one-run). |
| **Stop** | Stops new admissions (`orbit run auto --stop`). Admitted workers keep running; this is not cancellation. |

**Mark shipped tasks done**, **Approve qualifying proposals**, **Auto-fix PR
blockers**, and **Stop** need an [operator session](#authorization). Without
one you can still start a window that stops at review. If the response to
**Start** is lost, check the card and **Jobs › History** before you start
again; the browser does not retry.

The card shows the live window, including windows started from the CLI:

| On the card | Meaning |
|---|---|
| **Draining** | A window is admitting work. The card shows time left and the live pilots, recovery, and reviewers figures. |
| **Winding down · N workers still running** | Admissions have stopped; admitted workers are finishing. |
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
up and steers [resident mandates](/reference/resident-mandates/) and standing
seats in the selected workspace. `#tasks/residents` (or `#operations/residents`)
opens Tasks with this tab selected.

Configured [standing seats](/reference/resident-mandates/#standing-seats)
appear first, showing each seat's status (`filled`, `between shifts`, `paused`,
`stopped`, or `fill failed`), crew, and live shift (its goal, state, and next
wake, or why the seat is empty). **Details** opens that shift's dialog, or an
empty seat's status and **Shift handoffs** list (`#tasks/residents/seat:<name>`).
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

## Runs and errors

**Jobs › History** lists job runs for the selected workspace. It opens on
**Running**, the runs pending or running now. Tasks with multiple in-flight runs are
grouped; a shared run appears in every group for a task that has multiple runs, and
appears once as a plain row when none of its tasks has a group. A task group's header names
its task and shows the most severe state among its runs (failed, timeout, interrupted, running,
then pending). Its expanded child rows always show the job, run ID, age, and duration. A
child shows its state only when that differs from the header's, and lists only the tasks the
header does not name, leaving the cell blank when none remain. So a child whose state matches
the header's, such as a running child of a running group, has a blank State cell. Its Task
cell is blank only when the run names no task besides the group's task: two running children
that name only that task show neither cell, while a running child that also names task B keeps
a link to B. A child of a group of repeated failures of one job keeps its task links, because
that header names no task. Under **Running**, the panel header counts
the tasks and runs in flight as `N tasks, M runs in flight` (`nothing in flight` when none is);
**All** and **Failed** show the number of runs listed instead. Switch to **All**
or **Failed**, narrow the list with a task ID or job ID, and pick a time window (**Running**
ignores the window).

Click a run for its steps, events, and child runs. A failed, timed-out, or
interrupted run opens on the step it stopped at and the error it recorded.

| Action | Available for | Effect |
|---|---|---|
| **cancel** | `pending` or `running` | Cancels the run. |
| **Resume** | `failed`, `interrupted`, or `timeout` | Restarts from the first step that did not succeed. Resuming a run authorized to mark tasks done requires an operator session. |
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

## Analytics

**Analytics** shows how delivery is trending on the host you are viewing.
**Reliability → Pipeline** covers every workspace on the host; the other
views below show the selected workspace. The dashboard time window (`1h`,
`24h`, `7d`, `30d`, or **all**) drives Metrics and Cost; the other views have
their own windows.

Across the charts, a hollow point rests on too few samples to trust, usually
fewer than three. Work that cannot be measured, such as a task with an
unpriced model, is left out and counted, never drawn as zero.

### Metrics

**Metrics** answers whether implementation is getting slower, how many
tasks are finishing, and what each task costs in tokens and rework.

| Trend | Counts |
|---|---|
| **Implementation time** | Wall-clock time of implementation runs, by complexity. **Succeeded** (default) counts runs that committed a candidate; **All** adds failed, cancelled, and no-diff runs. |
| **Tasks completed** | Tasks that reached done, grouped by complexity, plus rejected and archived counts. |
| **Tokens per task**, **Tokens** | Mean and total normalized tokens of the tasks that closed in each bucket. |
| **Turns to first edit** | Tool calls before the first file edit in a task's first implement invocation. |
| **Lines changed** | Lines added and deleted by landed deliveries. `workflow.test_paths` and `workflow.non_code_paths` set which paths count as tests or non-code. |
| **Delivery friction** | Recoveries, PR auto-fixes, merge conflicts, failed CI, cost, and tokens. **Per done task** divides by the tasks done in the same bucket. |
| **Defects** | Bug tasks filed, grouped by **Lineage** (what `regression_from` names as the cause) or **Origin** (the review or sweep that filed them). |

On the **Implementation time** tab, **Actors within a complexity** always
covers the last 30 days. On **Tasks completed**, **Outcome by complexity**
shows the all-time distribution.

### Codebase

Open **Codebase** when a path keeps showing up in regressions, blocked runs,
or rejections, or when tasks keep reserving the same files. Its window
defaults to `90d`. Group by **File**, **Directory**, or **Crate**. **Min.
tasks** (default 15) is the smallest sample a ranked row needs.

| Signal | Rate |
|---|---|
| **Regressed** | Done tasks that later regressed at a recorded defect site under the path. |
| **Footprint miss** | Tasks widened onto the path mid-run, over tasks that declared it. |
| **Blocked** | Tasks blocked by a run failure, over tasks that declared it. |
| **Rejected** | Tasks rejected after a run, over tasks that had a run. |

A task declares a path by listing it in its context, which is not always the
diff that landed. Select a path to see the tasks that
regressed and the files that land with it. **Coupling & locks** lists paths
that tasks reserve together and the time tasks waited on each file's lock.

From a terminal, for the active workspace:

```bash
orbit codebase analytics --window 30d --rollup file
orbit codebase show path/to/file.rs
orbit codebase related path/to/file.rs
```

Flags are in the [CLI reference](/reference/cli/#analytics).

### Resources

**Resources** shows the profiles that forecast admission uses: what one
delivery of each kind costs this host in CPU and memory, minute by minute
since admission. A profile appears once a delivery the drain admitted here
finishes. Forecast admission for a window is `off`, `shadow`, or `enforce`
(`orbit run auto --auto-concurrency`); the host default is
`machine.auto_concurrency.mode`.

- A dimmed series is **sparse**: it has fewer deliveries than
  `machine.auto_concurrency.min_profile_deliveries` (default 10), and
  admission uses a wider profile instead.
- In **% of host** units, the dashed line is the admit threshold: 90% of
  cores by default (`machine.auto_concurrency.admit_cpu_percent`) and 75% of
  memory. It bounds the whole host's forecast, not the one delivery drawn.

From a terminal, `orbit run profiles` prints the profiles, and
`orbit run profiles --accuracy` compares recorded forecasts with what the
host measured. See the [CLI reference](/reference/cli/#run-inspection).

### Forecast

**Forecast** estimates how long the backlog takes to drain and what it
costs, by replaying recent delivery history. It covers backlog, in-progress,
and blocked tasks; review and someday tasks are left out. Every figure is a
range: **p50** (as likely over as under) and **p90** (nine times in ten it
finishes under).

- **Scenario** chooses the tasks forecast: **Current backlog** (default,
  assumes no new tasks arrive), **With N proposed** (as if they were
  approved), or **With new arrivals** (at the recent filing rate).
- **unknown** in a tile means the figure cannot be computed. It is never
  zero, and the tile's info icon gives the reason.
- A task that depends on work the drain cannot start, or is blocked with no
  return history or an unsupported return tail, is excluded from the full
  totals, and any exclusion withholds them. The note under the totals gives
  how many tasks the schedulable subset covers and any drain, cost and token
  figures the forecast has for them, labelled as a subset estimate, not a
  full total. When the subset has no figures, the note says why instead.

The **Data gaps** tab lists what reduces confidence in the forecast. The
**Accuracy** tab checks earlier forecasts against what happened: a
well-calibrated forecast has about half of actuals under p50 and nine in ten
under p90, and a share more than five points off its target is amber.

### Cost

**Cost** shows managed-execution spend and token use, grouped by task
ownership. Interactive session overhead is excluded.

**Provider-reported** dollars come first. **Derived estimate** is an estimate
with its own coverage. Do not add the two: compare them under
**Same-invocation comparison**. `<$0.01` is a non-zero amount under one cent,
and **unknown** means the figure was not reported.

### Reliability

**Pipeline** covers every workspace on this host. A rate whose sample is too
small shows raw counts and **n too small**. Its window is `1h`, `24h`, `7d`,
or `30d`; with the dashboard on **all** it uses `7d`.

**Tools** summarizes tool failures over `24h`, `7d`, or `30d`; a dashboard
window of `1h` or **all** uses `24h`. Cards marked **capped** cover only the
newest failures in the window, so per-tool failure rates may be understated.

## Agents

**Agents** is an Analytics view that ranks the models behind each agent role
in the selected workspace. Each row is one model at one recorded reasoning
effort (`model @ effort`).

| Tab | Ranks |
|---|---|
| **Rank** | Implementer models by score and cost per task. Agents opens here. **Not ranked** lists models still short of eligibility. |
| **Implementers** | Implementing models. Credits landed work and first-pass accepts; counts review rejects, reviewer repairs, crew-caused rework, and escaped regressions. |
| **Reviewers** | Reviewers, by how their verdicts turned out. Findings and fixes that held earn; false rejects, failed fixes, and missed regressions lose. How often a reviewer accepts is never scored. |
| **Pilots** | Task-pilot models, by how well their context selectors predicted the files each task landed and whether they assessed the right complexity tier. |

Implementers, Reviewers, and Pilots default to the **Last 500** delivery
attempts. Select a row for its breakdown. **How the score works** lists every
term with its weight.

| You see | Meaning |
|---|---|
| A greyed, unranked row | Fewer than 10 units of work. |
| **p10–p90** | How much the score moves when the row's own work is resampled. A narrow band means a stable score. |
| A dash for cost | Missing or unpriced telemetry, not free work. Cost never changes the score. |
| **Provisional** (Reviewers) | Reviews younger than 30 days can still be charged a regression filed later, so those scores can fall. |
| **accepts often** (Reviewers) | The reviewer's accept rate is 10 or more points above other reviewers' on the same task tiers. Shown, never scored. |
| **unjudged** (Reviewers or Pilots) | No score or rank; the row is left out of the fleet average. For Pilots, this means zero assessed tasks and no supported term. Settled warning evidence stays visible; warning terms need 10 settled assessments to score. With that support, warning terms can score without assessed tasks, but the row stays unranked until it meets assessed-task support. |

On Implementers, the **execution** control picks which tasks count:
**Managed** (default, implemented by a delivery run), **Interactive** (worked
in an interactive session, with no cost or run-time record), or **All**.

From a terminal, `orbit agents scorecard --role <role>` ranks one role over
its own `--window` (`30d` by default), and
`orbit agents show --role <role> --crew <crew> --model <model> --effort <effort> --window <window>`
lists that row's tasks, using its model and effort and the scorecard's window.

### Experiments

**Experiments** shows the experiments in the selected workspace: how close
each arm is to its minimum sample and what the readout says so far. With an
[operator session](#authorization) you can create, edit, start, and conclude
an experiment here. Pause, resume, reweight, clone, and abandon stay in the
terminal. See [Run an experiment](/how-to/experiments/).

Open an experiment for its detail:

| You see | Meaning |
|---|---|
| Verdict badge | `collecting`, `no verdict`, `winner <arm>`, `no difference`, or `inconclusive`, with the reasons behind it. |
| `shadow` badge | The experiment assigns tasks and applies nothing. |
| **Health** | The readout's warnings: arm counts that do not match the weights, an arm whose overlay changed (`drifted`), outcomes still open, or a primary metric with no data yet. |
| **Difference from control** | The dot is the difference and the bar its 95% interval. A bar that crosses zero is a difference the sample cannot tell from none. |

To conclude a running or paused experiment, use its **Conclude** card: pick
the winning arm or **No winner**, give a reason, and submit. Choosing an arm
files one proposed task to make that arm's overlay the default. Concluding
changes no configuration or repository file.

### Create, edit, and start an experiment

With an operator session, **New experiment** opens a form:

- **Mode**: `shadow` (the default) or `live`, which applies each arm's
  supported overlays.
- **Population**: an empty filter enrolls every task.
- **Arms**: one control and one or more treatments, each with a weight and
  overlays for the crew pool, instructions, tools, and skills. The config
  section accepts only keys allowed by `experiments.config_keys`; values are
  retained for compatibility and have no per-run effect.
- **Guardrails**: a metric and a threshold such as `-5pt` or `+0.5`.

**Save draft** creates a draft, which has **Edit** and **Start**. **Save and
start** shows the arms, weights, population, and mode, then saves and starts
on confirmation. If Orbit refuses the start, the draft stays saved and open
in the form. Once an experiment has started, its definition can no longer be
edited.

Orbit checks the definition as `orbit experiment create`, `update`, and
`start` do, and shows each message next to the field it names. Starting is
refused while `experiments.enabled` is false or three experiments are already
running.

## Automation

**Automation** holds the workspace's recurring work: **Routines** (with the
host scheduler clock), **Auto-tasks**, and **Scripts**. Its controls need one
active workspace and an [operator session](#authorization). For what routines
and auto-tasks are, see [Schedule recurring work](/how-to/recurring-work/).

### Routines

![Automation → Routines with the sweep clock, routine filter, Next hour timeline, two enabled routines, and the Paused group collapsed.](../../../assets/dashboard/dashboard-automation.png)

Each routine's switch writes its `enabled` field; it does not start or stop
the scheduler clock. Paused routines sit in the collapsed **Paused** group.

Use **edit** on a row to change only when the routine fires. **Save** stays
off until the draft differs, and a refused value keeps the draft open with
the error.

The **Next hour** strip shows each routine due in the next hour, in three
kinds. A solid mark is an enabled routine's slot that will fire. A dashed mark
is the slot of an enabled routine with a `when` guard: it fires only if the
guard is open at that time, and otherwise the scheduler holds or skips it, so
the strip does not count it as a fire. A paused routine's slot is drawn apart
and is skipped, not queued. An enabled routine that cannot take effect shows a
**blocked** pill.

A routine with an open circuit breaker contributes at most its next eligible
trial to the strip: one amber **breaker trial** mark at the next trial time.
The strip summary counts trials separately from scheduled fires (for example,
`2 fires from 1 active routine · 1 breaker trial`). While the breaker is open
the strip hides that routine's repeated cron projection and plots only the
single trial; an enabled tripped routine's card reports **Next trial**
instead of **Next fire**. A trial that succeeds closes the breaker and the
routine fires as scheduled again; see
[Recover a tripped routine](/how-to/recurring-work/#recover-a-tripped-routine).

### Scheduler clock

The bar above the routines shows this host's scheduler clock. **Pause
clock** or **Enable clock** asks for confirmation and changes no routine
definition. The cadence picker and **Apply cadence** change the interval. The
CLI equivalents are `orbit clock status`, `orbit clock pause`,
`orbit clock enable`, and `orbit clock set --cadence-seconds <N>`.

### Auto-tasks

Auto-task definitions are checked on every scheduler clock tick, so pausing
the clock pauses scheduled mints. A row whose previous task is still open
says whether the next due slot is skipped or mints again.

Click **Create** to define a new auto-task in the selected workspace: a name
and description, a trigger (cron schedule, fixed interval, or deliveries
landed), the title and body of the task it mints, whether it starts enabled,
and advanced options for acceptance criteria, tags, tools, crew, type,
priority, complexity, initial status, and whether a due slot mints again
while its previous task is still open.

- The switch writes the definition's `enabled` field after a confirmation. A
  disabled definition is skipped, not deleted.
- **edit** on a row changes only the definition's schedule. **Save** stays
  off until the draft differs, and a refused value keeps the draft open with
  the error.
- **Mint now** creates one task immediately, as `orbit auto-task mint <name>`
  does. It ignores the schedule, the enabled flag, and dedupe, so it creates
  another task even when one is open.
- **Delete** removes the definition after a confirmation. Tasks it already
  minted stay open.

### Jobs

**Jobs › Catalogue** lists the jobs you can run by hand. **Run ▸** starts the
job in this workspace with no input and reports the new run ID. **Details**
shows the equivalent command, such as
`orbit run job worktree_gc_pipeline --workspace orbit`. Delivery jobs are not
listed: use **ship** or the [auto-drain](#auto-drain).

### Scripts

**Scripts** lists workspace scripts with their state (`granted`, `stale`,
`ungranted`, `revoked`, `orphaned`, or `witness refused`) and requested
capabilities. Review the diff shown, then grant it with
**Grant `<digest>`**. The grant is bound to the digest you reviewed. See
[Script steps](/reference/activity-job-yaml/#script-steps).

## Knowledge › Frictions

**Knowledge** lists the shared friction view: every report your session may
read on this machine, each shown once. With an Operator grant on the dashboard
server that is every registered workspace; without one it is the selected
workspace. Each row shows the report's canonical ID (`FR-0001`) and the
workspace it was filed in. The list opens on **Active** records (`open` and
`triaged`); **Show** changes the status filter. Two further filters narrow
the view and the three counts above it, independently of each other:

- **Filed in** keeps reports whose origin is the chosen workspace.
- **Applies to** keeps reports tagged `workspace:<name>` for the chosen
  workspace, wherever they were filed.

Select a row to open the full record and triage it. The detail shows its
origin and the workspaces it applies to. When a record has both a canonical ID
and a distinct monthly ID, the detail shows the monthly ID as **Legacy ID**:

- **status** sets `open`, `triaged`, or `resolved`, and **tags** replaces
  the record's tags, as `orbit friction update` does. Add or remove a
  `workspace:<name>` tag to change where the report applies; its origin does
  not change.
- **Resolve** marks the record resolved, as `orbit friction resolve` does.

An update changes the same record whether it is addressed by its canonical or
its legacy ID. A selected record is `#knowledge/frictions/FR-0001` in the
address bar. A bookmark made before canonical IDs, such as
`?workspace=<name>#knowledge/frictions/F2026-12-001`, still opens the report it
named in that workspace, even if another workspace has its own
`F2026-12-001`. A bare legacy ID opens the report in the selected workspace; when that
workspace has none, the detail lists the qualified addresses to use. Your access is the same as in the CLI: a report you cannot
read behaves as if it did not exist.

Nothing here files a task or moves a record to another workspace. For both,
see [Report and triage friction](/how-to/friction/).

## Knowledge › Decisions

**Decisions** lists closed decision requests for the selected workspace as
read-only evidence. Open requests are answered on their task and do not appear
here. Search the list and filter by state (**Answered**, **Superseded or
expired**, or **All closed**) and kind (**Questions and grants**, **Task
handling**, or **All**).

A direct link to a decision request, `#knowledge/decisions/<request id>`, opens
its detail even when the list does not show it. For an open request, the detail
reads **Open: answer it on its task** and links to that task. Answer it there:
this view has no answer buttons.

## Plugins

**Plugins** lists the plugins installed on the selected host and how the
selected workspace uses them. Open **Installed** when a tool or panel is
missing, or to switch a plugin on or off. For an active plugin, each declared
local page appears in a tab beside **Installed**; select the tab, or its page
tile on the Installed card, to open it. The page runs its plugin-authored
JavaScript in a sandboxed frame when the page is active. Panels remain generic
views of tool data.
Installing, upgrading, removing, and editing grants stay on the command line; see
[Install and grant plugins](/how-to/plugins/).

| Status | Meaning |
|---|---|
| `active` | Installed, enabled, and serving its tools. |
| `disabled` | Switched off on this host, or in this workspace only. |
| `missing` | This checkout pins it, and this machine has not installed it. |
| `inactive` | Enabled, but refused when it loads. The card shows the diagnostic. |

| Chip | Meaning |
|---|---|
| **pinned** | `.orbit/plugins.yaml` in this checkout names the plugin. A pin grants no permission. |
| **unsandboxed** | A warning: the backend runs with no confinement, and this host granted that. |
| **certified for** `<version>` | `orbit plugin test` passed for that Orbit version on this host. **· behind host** means the certificate is older than this host's Orbit. |
| A dimmed tool chip | The tool is not active: the plugin is not serving tools, or a grant it needs is missing. See [Diagnose inactive tools](/how-to/plugins/#diagnose-inactive-tools). |

Panels and link tiles appear only while the status is `active`. A declared
page with an inactive page state still appears in the tab bar and has an
inactive badge on its Installed card. Opening it shows a diagnostic card
instead of loading the page. If the plugin is disabled, its Installed card
shows that status; opening one of its page tiles shows that the page is not
served and gives the host or workspace step to enable it. An inactive plugin
or page shows its diagnostic and, when the diagnostic has no command, a
suggested inspection or reinstall step.

### Enable or disable a plugin

Each card has a **Host** row and a **Workspace** row. The host row is the
ceiling: disabling it takes the plugin off every workspace on this host. A
workspace can only narrow it. **Effective: disabled by host** or **disabled by
workspace** names the layer that switched the plugin off.

With an [operator session](#authorization), the card has four buttons:

| Button | Effect | CLI |
|---|---|---|
| **Disable host** | After a confirmation, tools stop registering and the plugin's skills are unlinked. The scheduler skips routines and auto-tasks it seeded. | `orbit plugin disable notes` |
| **Enable host** | Turns the host row back on with the grants already recorded. | `orbit plugin enable notes` |
| **Disable workspace** | Writes this workspace's toggle only, without asking. | `orbit plugin disable notes --scope workspace` |
| **Enable workspace** | Turns this workspace's toggle back on. | `orbit plugin enable notes --scope workspace` |

`notes` stands in for a plugin name. A failed toggle leaves the previous
state and prints the error on the card:

- **Enable workspace** while the host has the plugin disabled writes nothing.
  Enable it on the host first.
- **Enable host** fails when the manifest asks for a grant you have not
  given. The error names the `orbit plugin enable notes --grant …` command to
  review.
- **Enable host** on a `missing` card does not install the plugin. Run
  `orbit plugin sync` when the checkout pins it, or
  `orbit plugin add <source>` when it does not.

## Fleet

**Observe › Fleet** (`#fleet`) shows the serving machine's registry from
[`hosts.toml`](/reference/config/#host-registry), with each host's health and
drains. Through `orbit web connect`, that is the remote machine's registry.
The workspace selection does not filter Fleet.

Fleet has four tabs: **Hosts**, **Workspaces** (the default), **Drains** and
**Remote access**. The address keeps the selected tab (`#fleet/hosts`,
`#fleet/workspaces`, `#fleet/drains` or `#fleet/remote-access`), so a reload
or a shared link opens the same tab. Banners about the whole page, and a notice
naming each host that is down, sit above the tabs. A down host has a failed
workspace reading. For the serving host, that can be a local read failure: if
its workspace catalog cannot be read, the down notice can name it as
unavailable before remote probes finish. The catalog error appears in that
host's drawer. The notice says **unreachable** when every named
host is recorded as unreachable, and **unavailable** when at least one named
host is recorded as reachable with a failed reading. Select a name in the
notice to open that host's drawer. A host that is pending (being checked, never
probed, or with a discarded reading) or marked offline is not named, even when
its membership is unknown. On the **Workspaces** tab, its cells show the
unknown symbol unless it reported membership.

### Workspaces

**Workspace membership** compares each workspace's owner and replica
checkouts across hosts.

- **One host.** A plain list of this host's workspaces, with role, base branch,
  ship mode and checkout. If the serving host's workspace list cannot be read,
  the list shows `Workspace catalog unavailable.` in place of its rows.
- **Several hosts.** A grid with one row per workspace and one column per host.
  Each cell holds one symbol, explained by the legend: owner, replica,
  suggested, conflict, unknown or not here. Search by workspace or host name,
  narrow the rows with **All**, **Has suggestions** or **Conflicts**, and
  switch between **Grid** and **List**. On a narrow screen, Fleet shows only the
  list.
- **More than 6 hosts.** The grid groups hosts by name family, so `ci-runner-1`
  to `ci-runner-5` sit under one `ci-runner` heading and show only their
  numbers. Hover a column to see its full name. The header, the workspace
  column and the counts stay in place while you scroll. A count of `?` means
  Fleet cannot read that host's membership: the host is down, or it is pending
  or offline and reported no workspaces.
- **A host marked offline** shows `offline` under its name. Its cells show the
  unknown symbol unless it reported membership, as the cells of a host not yet
  probed do.
- **An unreachable host** shows a marked heading and a hatched column. Its
  probe error is only in its host drawer, under **Probe output**.
- **A serving host whose workspace list cannot be read** is marked like an
  unreachable host: its column is hatched with no per-cell symbol, its count is
  `?`, and the notice above the tabs names it as unavailable. Its host drawer
  shows the cause under **Probe failure**, and the membership of its cells is
  unknown, not absent.

Select a cell to open its drawer at the side of the page. For a host that does
not have the workspace, the drawer shows the `orbit workspace init --role
replica …` command to run in that host's checkout, with **Copy**, and the
**Register here** form only when exactly one owner reports its base branch and
ship mode and the row has no ownership conflict. A **Not here** cell alone
does not guarantee that either is available. If the drawer says
**Conflict**, resolve the owner claim first. If it says **Owner details
unavailable**, make sure exactly one owner reports its base branch and ship
mode, then reopen the cell. That command-plus-form pair is the pre-submission
state. Reopening the same still-unreported cell after submitting shows the
in-flight or completed receipt under **Register here** without the terminal
command and without a new registration: the receipt is retained even when the
row is now conflicting or owner details are unavailable.

**Suggested registrations.** Fleet suggests registering a workspace on a host
when the host is reachable, the workspace has exactly one owner, and either the
fleet has at most 3 hosts or at least 75% of its answering peers in the
same name family already carry the workspace. A name family removes a trailing
`-<number>` from a host name. The target itself and peers that
are down, offline, pending or unprobed are excluded from that fraction. With
no answering peers in the family, Fleet makes no suggestion for a larger
fleet. The owner must also report a base branch and ship mode, and the row
must have no ownership conflict. A bar above the grid collects every
suggestion. **Copy commands** copies them as one script with a block per host.
**Review** lists them by host with checkboxes. **Copy N selected** copies
the ones you keep, and **Open** goes to a suggestion's drawer. Copying never
registers anything. Run the same script on each host with `FLEET_HOST` set to
that host's name as Fleet shows it, for example `FLEET_HOST=mac-mini-2 sh
script.sh`. A host's block runs only when `FLEET_HOST` names it, so with the
variable unset or naming another host the script registers nothing. Each line
changes to the owner's checkout path and registers there, and does nothing if
that directory is missing on the host. When Fleet could not read the owner's
checkout path, the registration is a comment: change to the checkout on that
host and run the command yourself. You can also register one workspace at a
time from its drawer.

After registering a replica from its drawer, the readiness report shows
**Start pulling (1h)**, unless the target refuses the workspace with a typed
code (see below). Registration does not start a drain. To start one on an
existing replica, open its **replica** cell and use the same button below its
readiness report; **Check again** rereads the report. If Fleet detects an
ownership conflict after registration succeeds, the receipt and readiness
result remain visible while Fleet withholds the pull command and **Start
pulling (1h)**. Once the owner claim is resolved and Fleet no longer marks the
row as conflicting, the controls return unless readiness has a typed refusal
(see below). On a row that is already conflicting, the drawer offers no new
registration and no suggestions. The replica cell still shows its readiness
report, but Fleet withholds the pull command and **Start pulling (1h)** while
the conflict remains.

A registration can also be retired after it succeeds. Once Fleet has seen the
target carry the workspace as a replica, a later probe that answers without the
workspace marks the registration as lost while Fleet is reading the readiness
report. A later probe that sees the target as a replica clears that mark, and
an inconclusive probe leaves it unchanged. When the read settles, Fleet retires
the registration while the mark is still set: replica → answering absence →
unknown retires even when the pending read returns a report, while replica →
answering absence → replica keeps the completed receipt and readiness report.
After retirement, the cell returns to fresh registration: the command and
**Register here** form again, where the row allows them. An offline or
unreachable probe alone does not mark the registration as lost.

If the report cannot be read, Fleet shows the reason. On a non-conflicting row,
it also keeps the pull command and **Start pulling (1h)** only when that says
nothing about the workspace: a host that does not serve the report, or a read
that failed or timed out. On a Conflict row, an uncoded error appears with the
owner-claim note above, and Fleet offers neither pull control. When the target
refuses the workspace with a typed code (`not_replica_checkout`,
`unknown_workspace` or `workspace_unavailable`, such as a checkout that was
removed or went inactive since the grid loaded), Fleet shows the refusal
reason and withholds both controls; a Conflict drawer also retains the
owner-claim note. A target on an older build answers an
unknown workspace with its message but no code. On a non-conflicting row, Fleet
cannot tell that refusal from a failed read, so it keeps the pull command and
**Start pulling (1h)** until that target is updated.
Starting a pull requires an [operator session](#authorization). On success, the
report shows the run state and selector, with the run ID linked to that run as
the receipt. An info icon at the end of the receipt line holds the start's
`Warning:` and `Note:` lines, one per line. Open it on hover, focus or tap to
read them in full. After the run ends, the receipt reads as the last run and
keeps the icon. A start that returned neither has no icon, and its receipt shows
only the run and its link. A replica whose `workflow.required_validation_commands`
or `review.baseline_commands` differ from the owner's gets a validation-gate
`Warning:` that names each list that differs. Its remedy is in that same icon:
copy the owner's values into this replica's `.orbit/config.toml`, then start a
new pull; `orbit config get` on the owner prints them. `orbit doctor` on the
replica reports the same comparison for the latest drain. An owner on an older
build reports no gates, and its warning says to upgrade the owner or make the
same copy. The
[distributed drain guide](/how-to/distributed-drain/#how-it-fits-together) describes
why a replica runs the owner's checks.

### Hosts, Drains and Remote access

![Fleet's Hosts tab with Fleet tabs above compact host rows, unreachable hosts first and the local host last.](../../../assets/dashboard/dashboard-hosts.png)

The screenshot shows a demo registry. Its `.invalid` SSH targets are
intentionally unreachable examples; the six remote hosts appear before
`local-demo`.

**Hosts** shows each host as a card with its machine ID, SSH target, task
prefix, and Orbit version, and with CPU, memory, disk, and I/O readings. With
more than six hosts, the cards become compact rows showing the host name and
state with health readings or their status. Rows also show Orbit version and
task prefix only when the Fleet pane is wider than 1,000 px; those fields are
hidden at 1,000 px or less. At 640 px or less, only the CPU meter or telemetry
status remains alongside the host name and state. Unreachable hosts appear
first. Select a row to open its drawer for Orbit version, task prefix, machine
ID, and SSH target. A host shows `Reading telemetry…` until its first readings
arrive, and an unreachable host shows its state instead of readings. A host
that has not been probed is never read, so it shows `Telemetry unavailable`
without waiting.
**Drains** lists the live owner and pull drains across the hosts. It omits
queued windows and any host whose drain reading is unavailable.
`Checking drains…` is the tab's empty loading copy while any host reading is
still pending. Once reads settle, `No live drains.` appears if no live drain
was reported; unavailable readings are omitted, so this empty state can appear
even when some drain reads failed or a host was unreachable. **Remote access**
holds the remote connections and refusals of this dashboard.
The drawer shows facts (identity, reachability, protocol fingerprint,
compatibility, workspaces), plain-language probe failure details with cause,
the raw error under **Probe output**, and drain diagnostics. Health readings
(CPU, memory, disk, and I/O) stay in the list; the drawer does not repeat them.
Opening the page and **Reload** probe every host. **Reload** also rereads the
registry.

- **Add host** takes an SSH target and an optional name. Saving probes the
  host and registers its identity, as `orbit host add` does. It writes
  nothing on the remote.
- **Rename** and **Remove** appear in the drawer of each remote host. Rename
  changes only the name in the registry entry. **Remove** asks for
  confirmation. A `host_in_use` refusal lists the replica checkouts and pull
  drains that depend on the host and offers a separate force confirmation,
  which removes their route.

Use the host picker to switch the dashboard to a registered host.

Add host, Rename and Remove need an [operator session](#authorization).
Without one, the page is read-only.

The local host cannot be removed or renamed here. If `hosts.toml` fails
validation, a banner shows the error and the last valid list stays visible
until you repair the file. For host setup and error codes, see
[Run Orbit across hosts](/how-to/multi-host/).

## Settings

**Settings** groups configuration by topic:

| View | Shows |
|---|---|
| **Workflow** | Shipping, crew routing, task pilot, recovery, and steering settings. |
| **Execution** | `execution.*` settings and resolved paths. When this workspace sets execution policy, a warning explains that `execution.*` keys in the global file are not inherited. |
| **Review** | Review layers, `review.timing`, reviewer pools, and before-landing settings. |
| **[Crews](#crews)** | The crew table. |
| **Machine** | Machine identity, auto-concurrency, resource throttle, and `tasks.id_start`. Edits write `~/.orbit/config.toml` only. |
| **Other** | Keys no other Settings page shows, workspace cleanup, and the raw TOML files. |

Every page starts with one bar that holds its controls and **Reload**. On
**Workflow** the bar jumps to a section, searches the settings, and expands
or collapses every section. Each row shows the key and its description, the
effective value with what the key accepts and the value underneath it, the
source of the value (**Default**, **Unset**, **Workspace**, **Global**, or
**Environment**), and **Edit**. A key you cannot change here shows
**Read-only** with the reason.

Routines, auto-task definitions, and the workspace registry (`base_branch`,
`ship_mode`) are not editable here; **Workflow** shows the registry values
read-only. Writes need an
[operator session](#authorization).

### Edit a value

1. Click **Edit** on a row. The drawer shows what the key accepts, the value
   at each layer, and **if removed**, the value you fall back to.
2. Choose where to save: **This workspace (.orbit/config.toml)** or **Every
   workspace on this machine (~/.orbit/config.toml)**. Machine rows and
   global-only keys save to the global file.
3. Enter the value. Lists take one item per line, and tables take a JSON
   object. The drawer previews the matching `orbit config set` command.
4. Click **Save**. A refused value leaves the drawer open with the error.

If the workspace has no config policy layer yet (a file containing only
`[plugin_enablement]` toggles does not count), a workspace write offers
**Seed from global** (`--seed-from-global`) and **Start empty** (`--fresh`)
in place of **Save**. Creating the file changes execution inheritance: **Seed
from global** copies the global policy, and **Start empty** uses built-in
security defaults.

**Remove workspace value** deletes the workspace entry without the guarded
check below, so check **if removed** first. To tidy the whole workspace file,
open **Other**. **Keys that only repeat the global or built-in value** lists
the workspace values that match their removal fallback. Treat each one as a
candidate, not a promise. **Remove all N workspace values** sends a guarded
removal for each candidate, and the server re-checks each key under the config
write lock. It refuses a key, and keeps that key's entry, when the value or
fallback changed after load. It also refuses when the removal would drop the
workspace policy layer or change the effective value, even though the value
matches its fallback. For example, a workspace file whose only other content
is `[plugin_enablement]` no longer counts as a policy layer once its last
dotted key is removed. The refusal is reported with the server's message, and
the other keys are still removed.

### Crews

**Crews** lists each crew and marks the one named by
`workflow.default_crew`. You can add, edit, and delete crews inline, with two
refusals:

- You cannot delete a crew that a key still names.
- A file that defines any `[crews.*]` table must resolve
  `workflow.default_crew` within itself. Adding the first crew to a file with
  no default crew is refused.

## Authorization

The dashboard has no login. Anyone who can reach its port, including a
forwarded port, can call the same write endpoints the browser uses, with the
server process's authority. Keep that port inside your operator boundary.

Two gates apply to writes:

1. **Workspace scope.** **All workspaces** and inactive workspaces are
   read-only, even for an operator. The exceptions are task actions on rows
   that name their owner, the Drain tab, and the registry actions on
   [Observe › Fleet](#fleet).
2. **Operator capability.** The server has it only when started with
   `orbit web serve --operator`. `orbit web connect` passes `--operator` when
   it starts a remote server, unless you pass `--no-operator`. A local
   terminal and `ORBIT_OPERATOR=1` do not grant it.

These need operator capability:

- Automation switches, auto-task **Create**, routine and auto-task trigger
  edits, **Mint now**, **Run ▸**, and clock controls.
- Settings, crew, host, and plugin changes.
- A window's **Mark shipped tasks done**, **Approve qualifying proposals**,
  and **Auto-fix PR blockers**, plus **Stop** and **Send pending results**.
- **Replay run**, and **Resume** of a run that marks tasks done.
- Recovery, pilot-admission, and distributed-claim actions on a task.
- Notices, experiments, residents, and script grants.

Task **ship**, **approve**, **reject**, and **archive**, run **cancel**,
**Resume** of a run that stops at review, and starting a window that stops at
review do not.

A control you cannot use is disabled and shows the reason. A request that
reaches the API anyway gets `403` with `code: authorization_denied`.

When you [switch to another host](#switch-hosts), a write is forwarded only
if the serving dashboard has operator capability. The remote host's own
authorization still applies to each request.

MCP is separate: `orbit mcp serve --operator` is its only operator path.

## Troubleshooting

| Symptom | What to check |
|---|---|
| No browser, or `connection refused` | Is `orbit web serve` still running? `curl -s http://127.0.0.1:7878/healthz` returns `ok` from a live server. |
| `refusing to bind dashboard to non-loopback address` | Bind `127.0.0.1` or `::1`. Reach another machine with `orbit web connect`. |
| `orbit web connect does not accept --root` | Pass `--workspace <SELECTOR>`. |
| Connect waits, then fails readiness | SSH must work without prompts, and `orbit` must be on the remote `PATH`. The remote server has about 30 seconds to answer `/healthz`. |
| Automation buttons disabled | Select one active workspace. If the reason mentions operator authority, see [Authorization](#authorization). |
| Ship returns `409` `ship_run_in_flight` | The task already has an unfinished ship run. Open the named `run_id`. |
| `409` `workspace_claim_held` | Another operator holds the workspace claim. Wait for it to expire or inspect the holder; do not retry in a loop. |
| Settings save says the workspace config is not a policy layer yet | Expected on the first policy write, including when the file contains only `[plugin_enablement]` toggles. Choose to copy the global policy or start empty. See [Edit a value](#edit-a-value). |
| New workspace missing after `orbit workspace init` | Reload the page. The server reloads `workspaces.json` when it changes, and keeps the last good list if the file is malformed. |
| **connecting…** stays in the status line after startup | The first API request probably failed. Reload the page, or probe `/healthz` to tell a dead process from a slow workspace. |

For uptime monitoring, use the detailed probe. It also checks each
workspace's store and log sink, and returns `200` when every check passes and
`503` when any fails:

```bash
curl -s 'http://127.0.0.1:7878/healthz?detailed=true'
```

## Next

- [First task](/getting-started/first-task/): one task from request to
  reviewed pull request.
- [Run a delivery window](/how-to/continuous-delivery/): prepare, start,
  stop, and recover a drain.
- [Schedule recurring work](/how-to/recurring-work/): routines, the scheduler
  clock, and auto-tasks.
- [Connect your agent](/how-to/mcp-integration/): the tool surface agents
  use.

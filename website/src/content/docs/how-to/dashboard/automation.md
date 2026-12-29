---
title: Dashboard automation
description: "Manage routines, the scheduler clock, auto-tasks, scripts and plugins, and triage friction reports, in the Orbit dashboard."
reader: "an operator who runs recurring work and plugins from the Orbit dashboard"
question: "how do I manage routines, auto-tasks, scripts, friction reports and plugins from the dashboard?"
---

Manage routines, the scheduler clock, auto-tasks, jobs and scripts from the
dashboard's Automation area, then triage friction reports, read closed
decision requests and enable or disable plugins. It is for an operator who
has an [operator session](/how-to/dashboard/access/#authorization).

## Automation

**Automation** holds the workspace's recurring work: **Routines** (with the
host scheduler clock), **Auto-tasks**, and **Scripts**. Its controls need one
active workspace and an [operator session](/how-to/dashboard/access/#authorization). For what routines
and auto-tasks are, see [Schedule recurring work](/how-to/recurring-work/).

### Routines

![Automation → Routines, with For you in the navigation rail, the sweep clock, routine filter, Next hour timeline, two enabled routines, and the Paused group collapsed.](../../../../assets/dashboard/dashboard-automation.png)

Each routine's switch writes its `enabled` field; it does not start or stop
the scheduler clock. Paused routines sit in the collapsed **Paused** group.

Use **edit** on a row to change only when the routine fires. **Save** stays
off until the draft differs, and a refused value keeps the draft open with
the error.

The **Next hour** strip shows each routine due in the next hour. On a phone it
follows the routine list and draws no names, and the sweep clock follows it
unless the clock is not healthy. The strip draws three kinds:

- A solid mark is an enabled routine's slot that will fire.
- A dashed mark is the slot of an enabled routine with a `when` guard. It
  fires only if the guard is open at that time, and otherwise the scheduler
  holds or skips it, so the strip does not count it as a fire.
- A paused routine's slot is drawn apart and is skipped, not queued.

An enabled routine that cannot take effect shows a **blocked** pill.

A routine with an open circuit breaker contributes at most its next eligible
trial to the strip: one amber **breaker trial** mark at the next trial time.
The strip summary counts trials separately from scheduled fires (for example,
`2 fires from 1 active routine · 1 breaker trial`).

While the breaker is open the strip hides that routine's repeated cron
projection and plots only the single trial. An active tripped routine's card
reports **Next trial** instead of **Next fire**: a timed trial shows its
countdown, and an event trial waits for its next event. If the routine is
paused or otherwise inactive, its card shows the next fire only as a
hypothetical slot, without a live countdown. A trial already in flight stays
visible while the routine is paused. After it resumes, an active routine again
shows its timed or event trial. A trial that succeeds closes the breaker and
the routine fires as scheduled again; see
[Recover a tripped routine](/how-to/recurring-work/#recover-a-tripped-routine).

### Scheduler clock

The bar above the routines shows this host's scheduler clock. **Pause
clock** or **Enable clock** asks for confirmation and changes no routine
definition. The cadence picker and **Apply cadence** change the interval. The
CLI equivalents are `orbit clock status`, `orbit clock disable`,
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
listed: use **ship** or the [auto-drain](/how-to/dashboard/runs/#auto-drain).

### Scripts

**Scripts** lists workspace scripts with their state (`granted`, `stale`,
`ungranted`, `revoked`, `orphaned`, or `witness refused`) and requested
capabilities. Review the diff shown, then grant it with
**Grant `<digest>`**. The grant is bound to the digest you reviewed. See
[Job scripts](/reference/job-scripts/).

## Knowledge › Frictions

**Knowledge** lists the shared friction view: every report your session may
read on this machine, each shown once. With an Operator grant on the dashboard
server that is every registered workspace; without one it is the selected
workspace. Each row shows the report's canonical ID (`FR-0001`) and the
workspace it was filed in.

The list opens on **Active** records (`open` and `triaged`); **Show** changes
the status filter. Two further filters narrow the view and the three counts
above it, independently of each other:

- **Filed in** keeps reports whose origin is the chosen workspace.
- **Applies to** keeps reports tagged `workspace:<name>` for the chosen
  workspace, wherever they were filed.

Select a row to open the full record and triage it. The detail shows its
origin and the workspaces it applies to. When a record has both a canonical ID
and a distinct monthly ID, the detail shows the monthly ID as **Legacy ID**.
In the detail:

- **status** sets `open`, `triaged`, or `resolved`, and **tags** replaces
  the record's tags, as `orbit friction update` does. Add or remove a
  `workspace:<name>` tag to change where the report applies; its origin does
  not change.
- **Resolve** marks the record resolved, as `orbit friction resolve` does.

Nothing here files a task or moves a record to another workspace. For both,
see [Report and triage friction](/how-to/friction/).

### Legacy IDs and bookmarks

An update changes the same record whether it is addressed by its canonical or
its legacy ID. A selected record is `#knowledge/frictions/FR-0001` in the
address bar.

- A bookmark made before canonical IDs, such as
  `?workspace=<name>#knowledge/frictions/F2026-12-001`, still opens the report
  it named in that workspace, even if another workspace has its own
  `F2026-12-001`.
- A bare legacy ID opens the report in the selected workspace; when that
  workspace has none, the detail lists the qualified addresses to use.
- Your access is the same as in the CLI: a report you cannot read behaves as
  if it did not exist.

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
missing, or to switch a plugin on or off. Installing, upgrading, removing, and
editing grants stay on the command line; see
[Install and grant plugins](/how-to/plugins/).

For an active plugin, each declared local page appears in a tab beside
**Installed**; select the tab, or its page tile on the Installed card, to open
it. The page runs its plugin-authored JavaScript in a sandboxed frame when the
page is active. Panels remain generic views of tool data.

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

Panels and link tiles appear only while the status is `active`.

- A declared page with an inactive page state still appears in the tab bar and
  has an inactive badge on its Installed card. Opening it shows a diagnostic
  card instead of loading the page.
- If the plugin is disabled, its Installed card shows that status; opening one
  of its page tiles shows that the page is not served and gives the host or
  workspace step to enable it.
- An inactive plugin or page shows its diagnostic and, when the diagnostic has
  no command, a suggested inspection or reinstall step.

### Enable or disable a plugin

Each card has a **Host** row and a **Workspace** row. The host row is the
ceiling: disabling it takes the plugin off every workspace on this host. A
workspace can only narrow it. **Effective: disabled by host** or **disabled by
workspace** names the layer that switched the plugin off.

With an [operator session](/how-to/dashboard/access/#authorization), the card has four buttons:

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


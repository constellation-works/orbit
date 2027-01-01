---
title: Use the dashboard
description: "Open the Orbit dashboard locally or over SSH, pick a workspace, act on tasks and runs, read delivery analytics, run a delivery window, and edit settings."
reader: Orbit operators and workspace users
question: "How do I open and get around the Orbit dashboard?"
---

Run `orbit web serve --operator` to open the Orbit dashboard in your browser and inspect tasks, drains, runs, analytics, automation, fleet hosts, and settings. It serves one host at a time on loopback with no login screen. To reach another machine, connect over SSH or switch to a registered host with the host picker.

![The Tasks view: status filters and task cards with Approve, View run and Ship, the Tasks dock beside them, and host load, memory and disk readings in the rail foot.](../../../assets/dashboard/dashboard-tasks.png)

| Dashboard area | Guide |
|---|---|
| Access | [Access](/how-to/dashboard/access/) |
| Tasks | [Tasks](/how-to/dashboard/tasks/) |
| Runs | [Runs](/how-to/dashboard/runs/) |
| Analytics | [Analytics](/how-to/dashboard/analytics/) |
| Automation | [Automation](/how-to/dashboard/automation/) |
| Fleet | [Fleet](/how-to/dashboard/fleet/) |

## Open it locally

```bash
orbit web serve --operator
```

1. Your browser opens `http://127.0.0.1:7878` with every workspace in the Orbit registry. Orbit enrols that browser, so it can make changes for eight hours.
2. Keep the terminal open while you use the dashboard. Ctrl-C stops it.
3. After eight hours, run `orbit web open` to enrol it again. For a different browser on this machine, run `orbit web open --no-open` and paste the link there. See [Enrol a browser](#enrol-a-browser).

| Start it with | What you can do |
|---|---|
| `orbit web serve --operator` | Everything in the workspace you select, including settings, automations and task recovery. |
| `orbit web serve` | Read everything; approve, reject, archive and ship tasks; cancel runs. A control that needs `--operator` is disabled and says why. |

[Authorization](/how-to/dashboard/access/#authorization) lists every action that needs `--operator`.

| Option | Effect |
|---|---|
| `--no-open` | Do not open a browser. |
| `--port <N>` | Serve on another port. |
| `--workspace <SELECTOR>` | Set the server's workspace hint by registered name, `ws_*` ID, or checkout path. An unmatched selector clears the hint. See [Workspace scope](#workspace-scope). |
| `orbit --root <DIR> web serve` | Serve the workspaces in `<DIR>/workspaces.json` instead of `~/.orbit/workspaces.json`. |

The server refuses non-loopback addresses such as `--host 0.0.0.0`. To reach another machine, use `orbit web connect` or [Tailscale Serve](/how-to/dashboard/access/#open-it-over-tailscale-serve).

## Change the theme

Switch between Dark and Light with the theme button. It is one icon button: a sun shows in Dark and a moon shows in Light. Its name says what a press does, such as **Switch to light theme**. The dashboard has no System choice. Where the button sits depends on the window width:

- **Wider than 760px:** the theme button is in the dashboard header, beside **Notify**.
- **760px or narrower:** choose **More** in the bottom navigation bar; the theme button is in the dialog footer, under **Theme**.

The dashboard starts in Dark and remembers your choice in this browser.

<a id="open-it-over-ssh"></a> [Open it over SSH](/how-to/dashboard/access/#open-it-over-ssh)

<a id="set-the-public-dashboard-address"></a> [Set the public dashboard address](/how-to/dashboard/access/#set-the-public-dashboard-address)

<a id="link-to-a-task-or-run"></a> [Link to a task or run](/how-to/dashboard/access/#link-to-a-task-or-run)

<a id="open-it-over-tailscale-serve"></a> [Open it over Tailscale Serve](/how-to/dashboard/access/#open-it-over-tailscale-serve)

<a id="switch-hosts"></a> [Switch hosts](/how-to/dashboard/fleet/#switch-hosts)

## Workspace scope

When the selected host owns more than one workspace, a workspace picker sits in the left rail. The browser opens a workspace in this order:

1. A valid `?workspace=` link, including `?workspace=all`.
2. The choice you last made in this browser for the host, including **All workspaces**.
3. An active owned workspace with a live drain on that host.
4. The server's workspace hint, if it names an active owned workspace.
5. The first active owned workspace in registry order. If every owned workspace is unavailable, the picker selects the first owned entry in registry order and its board is unavailable.

An unmatched `--workspace` selector clears the hint. The server uses the current directory for a hint only when you omit `--workspace`. Valid links and remembered choices still apply when the hint is absent.

When the host owns one active workspace, it opens automatically. If a sole owned workspace is unavailable, or the host owns none, no board is selected. The URL stores the host, workspace, and time window so a copied link restores that scope.

**All workspaces** is mostly a read view. Confirm the selected workspace before you act:

- **Tasks** lists tasks from every active workspace, each row with a workspace pill. Use the **Workspaces** chip to narrow the list.
- Opening a task's full page from **All workspaces** adds a **Workspace** row first in its metadata card; the side pane omits it.
- Task actions go to the owner the row names, and rows without an owner are read-only. Review approval requires selecting the owning workspace.
- The **Drain** tab stays usable: pick the workspace and drain host on its card.
- Automation and settings are read-only. Most Analytics views, Knowledge, and Plugins show "Select a workspace to view this panel". **Analytics › Reliability › Pipeline** always covers every workspace.

## Find your way around

| Rail | Shows |
|---|---|
| **[For you](#for-you)** | What only you, the operator, can settle, across the selected host and its registered remote hosts. |
| **[Tasks](/how-to/dashboard/tasks/#tasks)** | Tasks, with the ones waiting on you first. The right dock holds **Drain**, **[Notices](#notices)**, **[Residents](/how-to/dashboard/runs/#residents)**, and a live **Log**. |
| **Attention** | What [needs attention](/how-to/attention/) in the selected scope, including other registered hosts: the `orbit attention` items. |
| **Drain** | Only in windows 1315px wide or narrower, where it opens the dock's Drain tab in place of the task list. |
| **[Jobs](/how-to/dashboard/runs/#runs-and-errors)** | **History** (runs, opening on the ones pending or running now, with run detail) and **Catalogue** (jobs you can run by hand). |
| **[Fleet](/how-to/dashboard/fleet/#fleet)** | Registered hosts with their health and drains. |
| **Health** | What is broken now: **Incidents** (grouped failures, with **Events** and **Errors** tabs) and **Doctor**. |
| **[Analytics](/how-to/dashboard/analytics/#analytics)** | How delivery is trending: **Metrics**, **Reliability**, **Codebase**, **Resources**, **Forecast**, **Cost**, **[Agents](/how-to/dashboard/analytics/#agents)**, and **Experiments**. |
| **[Automation](/how-to/dashboard/automation/#automation)** | **Routines** (with the host scheduler clock), **Auto-tasks**, and **Scripts**. |
| **Knowledge** | **Frictions** (friction records) and **Decisions** (closed decision requests; read-only). Open requests are answered on their task. |
| **[Plugins](/how-to/dashboard/automation/#plugins)** | Installed plugins, their panels, and declared local pages. |
| **[Settings](/how-to/dashboard/fleet/#settings)** | Workflow, Execution, Review, Crews, Machine, and Other. |

**Jobs** counts pending and running job runs, plus an **N failing** pill when recent runs failed in a row. **Health** counts doctor errors, warnings, and failing routines.

The rail foot shows live load, memory, and disk readings for the host. The top bar shows one chip per provider with its usage, such as `claude 13% ×1.09`. Hover or click a chip for usage windows, reset times, and crew gates.

## For you

**For you** is the first item in the **Work** group of the rail, at `#for-you`. At 760px or narrower it is the first slot in the bottom bar and the start page when the address names no view; wider screens still start on **Tasks**. Its rail and bar counts appear once the first read lands.

It lists only what waits for the operator (`awaits: operator`) — the same choice as `orbit attention --awaits operator` — across the selected host and its registered remote hosts. The page sends `GET /api/attention?workspace=<scope>&awaits=operator`; the endpoint fans the read out to registered remote hosts when configured, with the workspace scope deciding which workspaces each host contributes. In aggregate view, or when it needs the other workspaces on a multi-workspace host, **For you** requests `workspace=all`. With one workspace selected on a multi-workspace host, it reads that workspace first and then reads `all`; on a single-workspace host, it requests the selected workspace ID. Selecting one workspace on a multi-workspace host therefore does not narrow the list to that workspace alone. Items that wait for an agent or are held on purpose stay off the list; the closing line at the foot says how many there are and links to **Attention**. An item from an older Orbit with no `awaits` value counts as waiting for the operator. See [Choose scope and filter](/how-to/attention/#choose-scope-and-filter) for the terminal filter and [what kinds `orbit attention` reports](/how-to/attention/#what-kinds-it-reports).

Work through the list from the top. Each row gives the task title, project, and
wait. A request without a task shows its question. The labeled pill identifies
what kind of answer is needed. On a wide screen, the selected request opens
beside the list. On a narrow screen it opens beneath its row. Choose the row
again, fold its group, or press Escape to close it. A refresh preserves your
selection. After an answer removes an entry, the next available one opens.

The open card explains why the entry is here, what each answer does, and
whether you can undo it. An answer that's final or whose undo is unknown asks
once more. **Recommended** marks an answer that Orbit has checked. An agent's
suggestion is labeled separately. If another answer already settled the
request, or the request was withdrawn, expired, or finished, a neutral line
reports its state. A failure or an unknown outcome appears as a red alert.

| Entry | What you can do |
| --- | --- |
| A task whose run stopped | **Try again** goes on with the saved work. **Start over** begins from nothing and closes its pull request. |
| A pull request a rule leaves to you | Open it and merge it yourself, or **Send it back…** with your words. The card says whether the review and the checks passed, and when Orbit looked. |
| A change that needs your approval | **Approve for landing**, or **Approve and merge** when that pull request is held, and **Send it back…** when the task can return to the backlog. |
| A merged task that is still open | **Close it as it is**, or **Send it back…**. After closing it, **Reopen it** takes the close back. |
| Several proposals whose checks passed | Untick those you do not want and start the rest with one press. |
| An agent that asks to act in your name | Read **What happens** and **Recorded as** (the asker’s question and option words that get recorded for each button), then use the button named for the act. **Exact call and instructions** shows the complete call when it folds. Commands and calls Orbit cannot summarize stay visible. |
| A host that must sign in | Run the command the card shows on that host, then **Check again**. |

Other entries link to where they are settled. “Nothing needs you” appears only over a complete read. If a host or workspace could not be read whole, the gaps are named above the list with **Read it again**. After a failed read the page keeps the last entries, with nothing to press.

Those presses and answers are **Attention**'s own. Decision answers without [operator capability](/how-to/dashboard/access/#authorization) are disabled with a reason. Presses forwarded to a remote host are disabled with a reason when that remote host is selected in the host switcher (`/api/on/<host>`) and the serving host lacks `--operator`. Remote-host presses forwarded by machine ID (`/api/on-id/<machine_id>`), such as from the serving host or another selected host, remain clickable; when the serving host lacks `--operator`, submitting one is refused with `authorization_denied` (HTTP 403 from the serving host when on the serving host, or client-side when another read-only remote host is selected). Decision cards for the selected remote host use `/api/on/<host>` and are disabled when the target host lacks operator capability or the serving host lacks `--operator`. Decision cards for a non-selected remote host use `/api/on-id/<machine_id>` and are disabled only when the target host's session lacks operator capability; if the target has operator capability while the serving host lacks `--operator`, they remain clickable and submitting one is refused with `authorization_denied` (HTTP 403 from the serving host when on the serving host, or client-side when another read-only remote host is selected). A local next-step press remains clickable without `--operator`; submitting it is refused with HTTP 403 (`authorization_denied`). Browser enrollment is checked at submission, so an otherwise enabled write control stays clickable in an unenrolled browser and its submission is refused with HTTP 403 (`press_token_required`). See [enrol a browser](#enrol-a-browser) before submitting writes.

## Notices

**Notices** is the second tab on the Tasks dock, after **Drain**. It lists open fleet notices in the selected workspaces, then those closed or expired in the last 24 hours. The tab shows the open count above zero, and `#notices` opens Tasks on this tab.

A banner shows open warn, incident, and maintenance notices and links to the same tab. When a workspace cannot be read, the dock, tab count, and banner keep the notices that were read and note incomplete coverage instead of showing an empty fleet.

In a narrow dock the tab badges shorten in stages. First a count keeps only its number (`24` on **Log**, `3` on **Notices**), and **Notices** reads `partial` when coverage is incomplete and no open notices were read. Narrower still, each badge becomes a dot: a filled dot means there is something to count, and a hollow ring on **Notices** means `partial`, not a confirmed open notice. Hover, keyboard focus or tap a shortened tab to read it in full, such as **Log: 24 errors** or **Notices: partial coverage**.

With an [operator session](/how-to/dashboard/access/#authorization) and one workspace selected, **Post** opens a form for a new notice and **Close** on a row asks for a reason. See [Post and retire fleet notices](/how-to/fleet-notices/).

<a id="tasks"></a> [Tasks](/how-to/dashboard/tasks/#tasks)
<a id="filter-the-loaded-board"></a> [Filter the loaded board](/how-to/dashboard/tasks/#filter-the-loaded-board)
<a id="collapse-the-dock-and-rail"></a> [Collapse the dock and rail](/how-to/dashboard/tasks/#collapse-the-dock-and-rail)
<a id="edit-task-metadata"></a> [Edit task metadata](/how-to/dashboard/tasks/#edit-task-metadata)
<a id="distributed-tasks"></a> [Distributed tasks](/how-to/dashboard/tasks/#distributed-tasks)
<a id="diagnose-and-recover-blocked-work"></a> [Diagnose and recover blocked work](/how-to/dashboard/tasks/#diagnose-and-recover-blocked-work)
<a id="waive-readiness"></a> [Waive readiness](/how-to/dashboard/tasks/#waive-readiness)
<a id="skip-pilot-in-readiness"></a> [Skip pilot in Readiness](/how-to/dashboard/tasks/#skip-pilot-in-readiness)
<a id="clear-a-pilot-admission-hold"></a> [Clear a pilot admission hold](/how-to/dashboard/tasks/#clear-a-pilot-admission-hold)
<a id="human-tasks-and-decisions"></a> [Human tasks and decisions](/how-to/dashboard/tasks/#human-tasks-and-decisions)
<a id="if-a-task-action-is-refused"></a> [If a task action is refused](/how-to/dashboard/tasks/#if-a-task-action-is-refused)

<a id="auto-drain"></a> [Auto-drain](/how-to/dashboard/runs/#auto-drain)
<a id="on-a-replica-or-follower"></a> [On a replica or follower](/how-to/dashboard/runs/#on-a-replica-or-follower)

<a id="residents"></a> [Residents](/how-to/dashboard/runs/#residents)

<a id="runs-and-errors"></a> [Runs and errors](/how-to/dashboard/runs/#runs-and-errors)

<a id="analytics"></a> [Analytics](/how-to/dashboard/analytics/#analytics)
<a id="metrics"></a> [Metrics](/how-to/dashboard/analytics/#metrics)
<a id="codebase"></a> [Codebase](/how-to/dashboard/analytics/#codebase)
<a id="resources"></a> [Resources](/how-to/dashboard/analytics/#resources)
<a id="forecast"></a> [Forecast](/how-to/dashboard/analytics/#forecast)
<a id="cost"></a> [Cost](/how-to/dashboard/analytics/#cost)
<a id="reliability"></a> [Reliability](/how-to/dashboard/analytics/#reliability)

<a id="agents"></a> [Agents](/how-to/dashboard/analytics/#agents)
<a id="experiments"></a> [Experiments](/how-to/dashboard/analytics/#experiments)
<a id="create-edit-and-start-an-experiment"></a> [Create, edit, and start an experiment](/how-to/dashboard/analytics/#create-edit-and-start-an-experiment)

<a id="automation"></a> [Automation](/how-to/dashboard/automation/#automation)
<a id="routines"></a> [Routines](/how-to/dashboard/automation/#routines)
<a id="scheduler-clock"></a> [Scheduler clock](/how-to/dashboard/automation/#scheduler-clock)
<a id="auto-tasks"></a> [Auto-tasks](/how-to/dashboard/automation/#auto-tasks)
<a id="jobs"></a> [Jobs](/how-to/dashboard/automation/#jobs)
<a id="scripts"></a> [Scripts](/how-to/dashboard/automation/#scripts)

<a id="knowledge--frictions"></a> [Knowledge › Frictions](/how-to/dashboard/automation/#knowledge--frictions)

<a id="knowledge--decisions"></a> [Knowledge › Decisions](/how-to/dashboard/automation/#knowledge--decisions)

<a id="plugins"></a> [Plugins](/how-to/dashboard/automation/#plugins)
<a id="enable-or-disable-a-plugin"></a> [Enable or disable a plugin](/how-to/dashboard/automation/#enable-or-disable-a-plugin)

<a id="fleet"></a> [Fleet](/how-to/dashboard/fleet/#fleet)
<a id="workspaces"></a> [Workspaces](/how-to/dashboard/fleet/#workspaces)
<a id="hosts-drains-and-remote-access"></a> [Hosts, Drains and Remote access](/how-to/dashboard/fleet/#hosts-drains-and-remote-access)

<a id="settings"></a> [Settings](/how-to/dashboard/fleet/#settings)
<a id="edit-a-value"></a> [Edit a value](/how-to/dashboard/fleet/#edit-a-value)
<a id="crews"></a> [Crews](/how-to/dashboard/fleet/#crews)

<a id="authorization"></a> [Authorization](/how-to/dashboard/access/#authorization)

### Enrol a browser

Every dashboard server keeps a press key for its host. A browser enrols by opening a ticket URL: it trades the single-use ticket for a token, stores it, and sends it with every write. `orbit web serve` enrols its opened browser automatically, and the desktop app enrols its window the same way. `orbit web connect` does the same only when its separate ticket request succeeds.

A browser stays enrolled for eight hours, including across page reloads. After expiry, use `orbit web open` or a fresh **Add a browser** ticket to enrol again. You can still read the dashboard while unenrolled. Use a standard browser profile because the sandbox may allow reads of custom profile directories.

After the tunnel is up, `connect` asks the remote dashboard for a ticket over a second SSH session that runs with `BatchMode=yes`, so that session cannot answer a passphrase, password, or second-factor prompt. A remote that needs interactive authentication on every SSH session still connects — the tunnel's own session can prompt — but sends no ticket, and the browser opens the plain dashboard without enrolment.

When the browser opens without enrolment, enrol it from an interactive SSH session that can answer those prompts:

```bash
ssh <ssh-host> "orbit web open --no-open --port <remote-port>"
```

Combine the local URL printed by `connect` with the ticket fragment printed by
`orbit web open`: `http://localhost:<local-port>/#press-ticket=<ticket>`. `connect`
prints the local URL after `Dashboard tunnel ready:` when it starts the remote
server, or after `Attached to already-running remote dashboard:` when it joins
an existing one. Keep the `#press-ticket=` delimiter when copying the ticket;
it works once, within five minutes. `<remote-port>` is `connect`'s
`--remote-port` (default `7878`), and `<local-port>` is the port in either
printed URL.

Enrol any other browser from the machine that runs the server:

```bash
orbit web open
```

| Option | Effect |
|---|---|
| `--no-open` | Print the ticket URL instead of opening a browser. Works once within five minutes. |
| `--host <NAME>` | Use a name in `machine.web.trusted_hosts`, for a browser arriving [over Tailscale Serve](#open-it-over-tailscale-serve). |
| `--port <N>` | The dashboard's port. Default `7878`. |
| `--bind <IP>` | The loopback address the dashboard listens on. Default `127.0.0.1`; pass `::1` if you served with `--host ::1`. |
| `--reset` | Replace the press key first. Every enrolled browser must enrol again. |

To enrol a phone or another device, open **Observe › Fleet › Remote access** in an enrolled browser and choose **Add a browser**. It shows a ticket URL as text and as a code to scan, good once within five minutes. The URL uses the host's [trusted Tailscale Serve name](/how-to/dashboard/access/#open-it-over-tailscale-serve); with none set, it opens only on that host. With another host selected, the ticket comes from that host.

A write from a browser that is not enrolled is refused, with or without `--operator`, with `press_token_required`, naming these remedies. Reads need no enrolment. A script enrols the same way: it trades the ticket from `orbit web open --no-open` at `POST /api/session` for a token, and sends that token as `X-Orbit-Press-Token` with each write. If the server cannot read its press key, it refuses writes with `press_verification_unavailable` (HTTP 503) and the browser keeps its enrolment. A running server admits the same token again once its key is readable. A server that started without a readable key never re-reads it, so repair the key and restart the server: the same token works after the restart if the key is unchanged. A write forwarded from another host's dashboard arrives on that host's private forward socket and needs no token.

## Troubleshooting

| Symptom | What to check |
|---|---|
| No browser, or `connection refused` | Is `orbit web serve` still running? `curl -s http://127.0.0.1:7878/healthz` returns `ok` from a live server. |
| `Address already in use` | Something already uses that port. If it is your own dashboard, open it with `orbit web open`. Otherwise start this one with `--port <N>`, and pass the same `--port <N>` to `orbit web open`. |
| `refusing to bind dashboard to unsupported address` | Bind `127.0.0.1` or `::1`. Reach another machine with `orbit web connect`. |
| `orbit web connect does not accept --root` | Pass `--workspace <SELECTOR>`. |
| Connect waits, then fails readiness | Finish any SSH passphrase, password, or second-factor prompt first: interactive `orbit web connect` waits for authentication before its readiness check starts. Then check `orbit` is on the remote `PATH`. The server has 30 seconds to answer `/healthz`. Registered Fleet host forwarding is unattended and needs prompt-free SSH (a passphrase key goes through ssh-agent). |
| Automation buttons disabled | Select one active workspace. If the reason mentions operator authority, see [Authorization](/how-to/dashboard/access/#authorization). |
| Ship returns `409` `ship_run_in_flight` | The task already has an unfinished ship run. Open the named `run_id`. |
| `409` `workspace_claim_held` | Another operator holds the workspace claim. Wait for expiry or inspect the holder; do not retry in a loop. |
| Settings save says the workspace has no config policy file yet | Expected on the first policy write, even when the file has only `[plugin_enablement]` toggles. Choose **Seed from global** or **Start empty**. See [Edit a value](/how-to/dashboard/fleet/#edit-a-value). |
| New workspace missing after `orbit workspace init` | Reload the page. The server reloads `workspaces.json` when it changes and keeps the last good list on errors. |
| **connecting…** stays in the status line after startup | The first API request probably failed. Reload the page, or probe `/healthz` to tell a dead process from a slow workspace. |

For uptime monitoring, use the detailed probe. It checks each open workspace's store and the host's log sink once, returning `200` when every check passes and `503` when any fails:

```bash
curl -s 'http://127.0.0.1:7878/healthz?detailed=true'
```

## Next

- [First task](/getting-started/first-task/): one task from request to reviewed pull request.
- [Run a delivery window](/how-to/continuous-delivery/): prepare, start, stop, and recover a drain.
- [Schedule recurring work](/how-to/recurring-work/): routines, the scheduler clock, and auto-tasks.
- [Connect your agent](/how-to/mcp-integration/): the tool surface agents use.

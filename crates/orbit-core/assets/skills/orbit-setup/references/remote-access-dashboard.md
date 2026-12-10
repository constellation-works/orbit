# Remote access: the dashboard

## Contents

- [Dashboard](#dashboard)
  - [Switching hosts in the dashboard](#switching-hosts-in-the-dashboard)
- [Dashboard over Tailscale Serve](#dashboard-over-tailscale-serve)
  - [Set it up](#set-it-up)
  - [Identity and origin boundary](#identity-and-origin-boundary)
  - [Restart and verify](#restart-and-verify)

## Dashboard

```bash
orbit web serve --no-open
orbit web serve --port 8080 --no-open
orbit web connect <ssh-host>
orbit web connect <ssh-host> --remote-port 7878 --port 9000
orbit web connect <ssh-host> --workspace <remote-workspace-selector>
orbit web open --no-open
orbit web open --host <trusted-host> --no-open
orbit web open --bind ::1 --port 8080 --no-open
```

`orbit --root <ROOT> web serve` serves `<ROOT>/workspaces.json` and nothing
from the machine-global registry, isolating the dashboard as an explicit root
isolates any command. `--workspace` sets a server hint; an unmatched selector
clears it. Only without `--workspace` does the server look for a workspace
containing its current directory. `connect` forwards the selector when it
starts a remote server and rejects `--root`.

`orbit web open` enrols a browser to write on this host's `--operator`
dashboard: it opens, or with `--no-open` prints, a URL whose ticket works once
within five minutes. `serve` already opens its own browser this way.

`connect` does the same only when its separate ticket request succeeds. After
the tunnel is up, `connect` asks the remote for a ticket over a second SSH
session that runs with `BatchMode=yes`, so that session cannot answer a
passphrase, password, or second-factor prompt.

A remote that needs interactive authentication on every SSH session still
connects, but sends no ticket, and the browser opens the plain dashboard
without enrolment. Enrol that browser from an interactive SSH session with
`ssh <ssh-host> "orbit web open --no-open --port <remote-port>"`, then open
`http://localhost:<local-port>` with the ticket fragment from that output
appended (everything after the `#`).

`--host` writes the URL for a name in `machine.web.trusted_hosts`, and
`--reset` replaces the host's press key, so every browser must enrol again.

An `--operator` server refuses a write from a browser that is not enrolled
(`403 press_token_required`). Reads, and writes forwarded from another host's
dashboard, need no enrolment. To enrol a phone, choose **Add a browser** under
**Fleet › Remote access** in an enrolled browser: a one-use URL for the host's
trusted name, as text and a code to scan. The desktop app enrols its window.

`--bind ::1` writes the URL for a dashboard started with `orbit web serve
--host ::1`; the default is `127.0.0.1`.

On a host with several owned workspaces the browser picks, in order: a valid
`?workspace=` link (including `?workspace=all`), the choice remembered for that
host (including **All workspaces**), a live drain on an active owned workspace,
the server hint if it names an active owned workspace, then the first active
owned workspace in registry order.

If none is available, the picker selects the first owned entry in registry order
and its board is unavailable. With exactly one owned workspace the browser opens
it only if active; with none there is no board.

The default port is 7878. `connect` reuses an existing remote loopback server,
or starts one and owns its lifetime. The browser offers workspace selection,
task detail and lifecycle controls, run/step inspection, routines,
knowledge/frictions, audit and metrics. Verify the selected workspace before any
mutation; an aggregate or metric does not prove a particular task or run
succeeded.

Global search sits in the top bar of the `orbit web serve` dashboard on every
destination; press `/` or choose the field. It finds tasks across all statuses.
Substring search always spans every active workspace the selected host owns,
whatever the Workspace picker says; within each match group the selected
workspace ranks first.

Rows from other workspaces carry a workspace label, as every row does under
**All workspaces**. Unreadable workspaces appear on a separate `N workspaces
unavailable` line. Typing part of a task ID or title lists compact matches.

An exact task ID or run ID with Enter opens the full task or run page,
resolving across the other active workspaces and selecting the owning one.
Nothing to configure. To verify, type a known title fragment, choose the
suggestion and confirm the task page opens; then enter a known run ID with
Enter and confirm the run page opens.

The left rail's **Workspace** picker is single-select. It lists the workspaces
the selected host owns (replica checkouts are not listed), marks unavailable
ones *(unavailable)* and leaves them unchosen, and offers **All workspaces**
first. Its button shows the chosen workspace's name, and **All workspaces** only
once that entry is chosen (via the picker, a shared link or a remembered
choice). Choose a workspace for its board, or **All workspaces** for the
aggregate view.

In the Tasks list, the multi-select **Workspaces** chip sits beside **More**,
only under **All workspaces** when the host has more than one active workspace.
The board shows only the checked workspaces' tasks; each task's badge shows its
workspace. The chip reads **Workspaces** with every active workspace checked and
**N workspaces** while narrowed, its tooltip listing the chosen names. Narrowing
to one workspace opens its board.

A Tasks row can show a riskiness percentage: an estimate, from task size alone
fitted on done tasks of the trailing 30 days, that a task of that size, once
done, will later be named by a regression. Before a diff exists, size is the
declared path count; once a review candidate or landed diff resolves, it is the
lines changed if a lines-based fit is available, else the declared path count.

The 30-day window and five-done-task minimum are fixed. A `~` before the
percentage means some selectors name no path; with no estimate the row has no
risk part. Task detail shows the basis and size, and how many recent done tasks
of that size or larger regressed; with no estimate it gives one of four
reasons: **no files**, **no paths**, **thin history** or **unavailable**.
Analytics uses this score.

`@auto` effort instead uses configured bands from complexity and declared files
(or review diff lines), falling back to the crew's configured effort; it does
not read the riskiness score. To verify, open one task with an estimate and one
without and check each Tasks row and detail for the percentage or the matching
no-estimate state and reason. Nothing to configure.

Under **All workspaces**, each status section lists tasks workspace by workspace
in Workspace-picker order, each pill in that workspace's colour, and paging
continues in that order; the **Workspaces** chip can narrow which appear, the
rest staying in picker order. Nothing to configure.

To verify order, check each status section keeps one workspace's rows together
in picker order and the next page continues it. To verify colours, open the
**Workspaces** chip: each pill matches its entry's colour there, which is the
key. The rail picker has no colours; use it for order only.

**Observe › Fleet › Drains** lists live drain rows across registered
hosts and their workspaces when their drain readings are available. The workspace picker does not filter Fleet.

The Tasks dock's **Drain** pane holds the **Auto-drain** card and, beside it,
the quick-start card **Start a window**. For a replica checkout target, the
heading and toggle read **Start pulling on** plus the host name. On layouts
1315px wide or less, a live window folds the quick-start card behind **Start
another window**, which expands the form.

Under **All workspaces**, pick the target in the Auto-drain panel's **Drain
target** select (workspace-host pairs such as `site · owner-host (owner)` and
`site · follower-host (pull)`) before starting a window.

A visible dashboard with a workspace selected opens a change stream for it;
**All workspaces** has none and refreshes every 30 seconds. In the Tasks tab
the connected stream sends change notices to subscribing panels, and a full
refresh runs on a three-minute safety interval while refreshes succeed; other
tabs keep the regular 30-second refresh even with a stream open.

With the stream unavailable, Tasks also polls at the regular cadence; a fully
closed stream is retried after 60 seconds. A failed full refresh doubles the
normal 30-second interval up to five minutes; a success resets it to 30
seconds. With the Tasks stream connected, the safety poll keeps a three-minute
floor between periodic full refreshes.

In a background tab the dashboard closes the stream and refreshes no panels. It
checks failed runs once a minute, and for a selected workspace drain state and
red-base holds. The page title gains a `(N failed)` prefix for runs that failed
while hidden, cleared when the tab is shown.

**Notify** in the top bar opts in to a browser notification when a drain ends
or a task is newly held on a red base while the tab is hidden; the browser asks
permission only on that click. Showing the tab refreshes the dashboard and
reopens the stream when a concrete workspace is selected.

### Switching hosts in the dashboard

Hosts registered with `orbit host add` appear in the **Host** picker above the
workspace picker, so one dashboard shows each registered machine without an
`orbit web connect` tab per machine. Prefer `connect` for an unregistered
machine, for `--no-operator` or a non-default `--remote-port`, or when the
dashboard must not depend on the serving machine.

- The serving dashboard reaches the host over its own SSH identity, not the
  browser's. It attaches to a dashboard on the remote's default port 7878 or
  starts one, runs SSH with `BatchMode=yes`, and closes an idle tunnel after
  five minutes. A host needing a passphrase or password therefore reports
  `unreachable_destination`.
- `?host=<name|machine_id>` selects the host and wins over the browser's
  remembered choice, which only fills a URL without `?host=`. The serving
  host's own name selects the serving host. Back and Forward restore each
  history entry's host; an entry without `?host=` is the serving host.
- Every panel, action, log tail and resource chip follows the selected host, and
  the workspace picker lists its workspaces. **Observe › Fleet** keeps editing
  the serving host's `hosts.toml`. The **Hosts** tab shows host cards, or a
  table when there are more than six hosts, with load, memory, disk and I/O
  readings. **Drains** lists live drains and pull drains whose readings are
  available.
  - Select a host to open its diagnostic drawer; use the host picker to switch
    the dashboard to it. An unreachable host shows its state instead of
    readings.
- Version or protocol skew shows a persistent banner and is never refused. An
  unreachable host replaces the panels with one state carrying a code
  (`unknown_host`, `unreachable_destination`, `process_timeout`,
  `host_identity_mismatch` or `host_too_old`), with Retry and a way back to the
  serving host.
- Where a task's execution line names a machine registered on the serving host,
  the name links to the run on that host.

Remote writes need an operator session on the serving dashboard
(`orbit web serve --operator`, or `connect` without `--no-operator`). Without
one the dashboard shows `Read-only on <host>` and disables write controls; a
direct request gets `403 authorization_denied` for `host.forward` before any SSH
starts. A remote dashboard Orbit starts gets `--operator` exactly when the
serving session has it; one already running keeps its own capability.

The dashboard refuses non-loopback binds and has no application login. Origin
and `Sec-Fetch-Site` checks mitigate browser CSRF, not unauthorized port
access. When present, `Sec-Fetch-Site` must be `same-origin` or `none`; CLI/curl
requests without the header still work. Older browsers omitting both Fetch
Metadata and `Origin` on GETs miss the extra Fetch Metadata protection.

Anyone reaching the forwarded port can read the dashboard; on an `--operator`
server a write also needs an enrolled browser. Keep access within the intended
operator boundary.

## Dashboard over Tailscale Serve

Use this to open the dashboard from another tailnet device, such as a phone
with a browser and no SSH client. For a machine you reach over SSH, use
`orbit web connect`.

The dashboard has no login and binds only to loopback. Tailscale Serve is the
front door: it publishes a tailnet HTTPS name, forwards it to the local port and
sets the signed-in tailnet login on each request; Orbit admits that name only
for the logins you list.

### Set it up

On the machine running `orbit web serve`:

```bash
tailscale serve --bg 7878
orbit config set --global machine.web.trusted_hosts '["<node>.<tailnet>.ts.net"]'
orbit config set --global machine.web.trusted_logins '["<tailnet-login>"]'
orbit config set --global machine.web.public_url 'https://<node>.<tailnet>.ts.net'
```

Use the HTTPS name `tailscale serve status` prints and the tailnet user's login
as `tailscale whois` shows it. The same keys are under **Settings › Machine**,
**Remote access** group.

- `machine.web.trusted_hosts` lists DNS names only: lowercase, no scheme, no
  port; not an IP address or `localhost`.
- `machine.web.trusted_logins` lists the tailnet logins admitted through those
  hosts, matched exactly. Required whenever trusted hosts is set;
  `orbit web serve` refuses to start with hosts and no logins.
- `machine.web.public_url` is the HTTP or HTTPS origin readers use for this
  machine's dashboard links, with no path, query or fragment: the Serve origin,
  or `http://localhost:<port>` for a local server or `orbit web connect`
  tunnel. It admits no request; only the two lists do.

### Identity and origin boundary

A request through a trusted name is admitted only when all hold:

- Its `Host` is that name, on port 443 or with no port.
- It carries exactly one `Tailscale-User-Login` header, with a login in
  `trusted_logins`.
- When it carries an `Origin` header, or its method is `POST`, `PUT`, `PATCH` or
  `DELETE`, the `Origin` is exactly `https://<that name>`.
- When the browser sends `Sec-Fetch-Site`, it is `same-origin` or `none`; this
  covers the shell and assets as well as the API.

Any other request gets `403` with `cross-origin requests not allowed`.

The login check is only as strong as the listener's reach:

- Tailscale Serve strips any client-sent `Tailscale-User-*` header and sets it
  for tailnet users only; Funnel and tagged-device requests carry no login
  header and are refused. Keep Funnel off for this port anyway; the Remote
  access panel warns when it is on.
- The header is trusted because the listener stays on loopback: any local
  process can send it, the trust loopback requests already get. The dashboard
  refuses non-loopback binds, so put no proxy in front that forwards outside
  traffic.
- A trusted login gets no operator capability of its own, only what
  `orbit web serve` grants, and a write needs an enrolled browser. Start with
  `--operator` only when these logins should change state, and list only
  logins meant to operate it.

### Restart and verify

The trusted host and login keys are read once at startup; restart
`orbit web serve` after changing them. A saved host list with no login keeps
the server from starting: add a login, then restart.

1. In **Observe › Fleet › Remote access**, the policy matches the names
   and logins you set, with no warning. If it says saved keys differ from the
   running policy, restart.
2. The **Serve** fact routes this name to this dashboard's port. A warning means
   Serve sends an untrusted name here (every request refused), a trusted name
   is not served, or Funnel is on.
3. Open the HTTPS name from the other device and confirm the dashboard loads;
   **Remote connections** then lists that device with recent requests.
   **Remote refusals** groups the last 24 hours by reason, such as no Tailscale
   login or an unlisted login.
4. On an `--operator` server, enrol the device with **Add a browser** and open
   its URL there within five minutes.

The same status is available from a local shell; loopback requests are not
counted and need no headers. Use the dashboard's port, 7878 by default:

```bash
curl -s http://127.0.0.1:7878/api/remote-access
```

Check `restart_required` is `false` and `tailscale.handlers` lists the name and
port you set.

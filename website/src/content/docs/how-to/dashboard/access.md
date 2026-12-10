---
title: Dashboard access
description: "Use the access areas of the Orbit dashboard."
reader: Orbit dashboard users
question: "How do I use dashboard access?"
---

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
| `--workspace <SELECTOR>` | Set the workspace hint when `connect` starts a remote dashboard. An existing server keeps its hint. See [Workspace scope](/how-to/dashboard/#workspace-scope). `connect` refuses `--root`. |
| `--no-operator` | Start the remote server without operator capability. |
| `--no-open` | Do not open a browser. |

`connect` cannot add operator capability to a server it did not start. If it
attaches to one running without it, it prints a notice. Restart that server
with `orbit web serve --operator`, or stop it and reconnect.

`connect` gives each machine its own tab and port. For machines registered
with `orbit host add`, you can stay in one dashboard and
[switch hosts](/how-to/dashboard/fleet/#switch-hosts) instead.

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

## Authorization

The dashboard has no login. Anyone who can reach its port, including a
forwarded port, can call the same write endpoints the browser uses, with the
server process's authority. Keep that port inside your operator boundary.

Two gates apply to writes:

1. **Workspace scope.** **All workspaces** and inactive workspaces are
   read-only, even for an operator. The exceptions are task actions on rows
   that name their owner, the Drain tab, and the registry actions on
   [Observe › Fleet](/how-to/dashboard/fleet/#fleet).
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

When you [switch to another host](/how-to/dashboard/fleet/#switch-hosts), a write is forwarded only
if the serving dashboard has operator capability. The remote host's own
authorization still applies to each request.

MCP is separate: `orbit mcp serve --operator` is its only operator path.


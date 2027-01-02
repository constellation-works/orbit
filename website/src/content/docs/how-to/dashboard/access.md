---
title: Dashboard access
description: "Connect to a remote dashboard over SSH or Tailscale Serve, set public link addresses, share task or run permalinks, and understand write authorization."
reader: Orbit dashboard users and operators
question: "How do I connect to the dashboard remotely, link to tasks or runs, and control write access?"
---

Connect to a remote Orbit dashboard over SSH with `orbit web connect` or through Tailscale Serve, set `machine.web.public_url` for shareable links, and pass `--operator` on the server to allow write actions.

## Open it over SSH

```bash
orbit web connect my-server
```

`my-server` is anything `ssh` accepts. The command forwards a local port to the remote dashboard, attaches to an `orbit web serve` already running there or starts one with `--operator`, then prints `http://localhost:<port>` and opens it. Ctrl-C closes the tunnel and stops the remote server only if `connect` started it.

| Option | Effect |
|---|---|
| `--port <N>` | Local port. Default `7878`, or a free port if busy. Fails if an explicit port is busy. |
| `--remote-port <N>` | Remote dashboard port. Default `7878`. |
| `--workspace <SELECTOR>` | Workspace hint when `connect` starts a remote server; an existing server keeps its hint. See [Workspace scope](/how-to/dashboard/#workspace-scope). Refuses `--root`. |
| `--no-operator` | Start the remote server without operator capability. |
| `--no-open` | Do not open a browser. |

`connect` cannot add operator capability to a server it did not start. If it attaches to one running without it, it prints a notice. Restart that server with `orbit web serve --operator`, or stop it and reconnect.

`connect` gives each machine its own tab and port. For machines registered with `orbit host add`, you can stay in one dashboard and [switch hosts](/how-to/dashboard/fleet/#switch-hosts) instead.

## Set the public dashboard address

`machine.web.public_url` is the HTTP or HTTPS origin that readers of this machine's task and run links can open. Set it in global config on the machine producing those links, using an address reachable from the reader's device:

```bash
orbit config set --global \
  machine.web.public_url \
  'https://<node>.<tailnet>.ts.net'
```

For a dashboard exposed with Tailscale Serve, use its HTTPS name. When the reader is on the same machine or using `orbit web connect`, use the reader's loopback URL such as `http://localhost:7878`, updating it if the tunnel port changes. Leave the setting unset when no stable reachable address is available.

## Link to a task or run

Two short paths open a record on the right host, whichever host the browser last picked. They sit behind dashboard access checks and redirect within whichever address you opened, so they work at the [public address](#set-the-public-dashboard-address) too.

| Path | Opens |
|---|---|
| `/t/<task id>` | The task, found by prefix. This machine's prefix opens here; a registered host's prefix opens on that host in **All workspaces**. |
| `/r/<run id>?machine=<machine id>&workspace=<workspace>` | That exact run on that host's dashboard. Without `workspace`, it opens **All workspaces**. |
| `/r/<run id>` | A lookup on this machine only. |

`machine` is the host's `[machine] id` from `orbit host list`, and `workspace` is a workspace that host serves. Two hosts can hold a run with the same ID, so use the exact form when you know where the run executed.

Unclaimed prefixes and unknown IDs show a not-found page naming the ID. The serving host's `[machine] id` resolves locally, while a registered remote ID opens that host's dashboard. An unregistered `machine` ID shows not found and never falls back to a local lookup, which could open an unrelated run.

## Open it over Tailscale Serve

To reach the dashboard from another tailnet device such as a phone, front it with Tailscale Serve on the machine running it and list the hostnames and logins Orbit should admit:

```bash
tailscale serve --bg 7878
orbit config set --global machine.web.trusted_hosts '["<node>.<tailnet>.ts.net"]'
orbit config set --global machine.web.trusted_logins '["you@example.com"]'
```

Restart `orbit web serve`, then open `https://<node>.<tailnet>.ts.net`. Requests through that name need a listed `Tailscale-User-Login`, which Serve sets for tailnet users only. Funnel and tagged devices send none and are refused. Operator capability still requires `--operator`, and `orbit web serve` refuses to start when hosts are set without logins.

**Observe › Fleet** has a **Remote access** panel showing whether remote access is on, whether Serve points here, recent connected devices, and 24-hour refusals. It warns when Serve routes an untrusted name, a trusted name is not served, or Funnel is on. Edit these keys in **Settings › Machine**, under **Remote access**, then restart.

## Authorization

The dashboard has no login. Anyone who can reach its port, including a forwarded port, can read it. Keep that port inside your operator boundary.

Three gates apply to writes:

1. **Enrolled browser.** A write needs the token of a [browser you enrolled](/how-to/dashboard/#enrol-a-browser), or must arrive from another host's dashboard over the private forward socket. This stops a local process, such as an agent run, from pressing as you; it does not stop a process running unconfined as your OS user.

2. **Workspace scope.** **All workspaces** and inactive workspaces are read-only, even for an operator. Exceptions are task actions on rows naming their owner, the **Drain** tab, and registry actions on [Observe › Fleet](/how-to/dashboard/fleet/#fleet).
3. **Operator capability.** Only `orbit web serve --operator` grants it. `orbit web connect` passes `--operator` when starting a remote server unless you pass `--no-operator`. A local terminal or `ORBIT_OPERATOR=1` does not grant it.

These actions need operator capability:

- Automation switches, auto-task **Create**, routine and auto-task trigger edits, **Mint now**, **Run ▸**, and clock controls.
- Settings, crew, host, and plugin changes.
- A window's **Mark shipped tasks done**, **Approve qualifying proposals**, and **Auto-fix PR blockers**, plus **Stop** and **Send pending results**.
- **Replay run**, and **Resume** of a run that marks tasks done.
- Task recovery actions, **Run pilot**, **Triage**, **Fix PR**, **Waive readiness**, **Skip pilot**, pilot-admission holds, post-deploy **Mark met**, and distributed-claim actions.
- Notices, experiments, and residents.
- Every decision answer. Approving an option that carries calls runs them with operator authority.
- A forced status, closing or approving a human crew's task, and the light-delivery tags.
- **Doctor** remediations, **Attention** next-step write actions, and blocked-task next-step write
  actions.

Task **ship**, **approve**, **reject**, and **archive**, run **cancel**, **Resume** of a run that stops at review, and starting a window that stops at review do not.

A control you cannot use is disabled and shows the reason. A request reaching the API anyway receives `403` with `code: authorization_denied`.

When you [switch to another host](/how-to/dashboard/fleet/#switch-hosts), a write forwards only if the serving dashboard has operator capability. The remote host's own authorization still applies to each request.

MCP is separate: `orbit mcp serve --operator` is its only operator path.

## Find what happened to a request

A refused action shows a trace ID, such as `tr_0123456789abcdef01234567`, with **Copy**. When no answer arrives, the page says that the outcome is unknown and shows the ID as well: the action may have taken effect, so check before you press again.

The ID is in the log of every host the request reached and in the audit record of what it did. On that host, with [jq](https://jqlang.org) installed:

```sh
jq -c 'select(.trace_id=="tr_0123456789abcdef01234567")' ~/.orbit/state/logs/orbit.jsonl
orbit audit list --since 1h --limit 1000 --json | jq '.[] | select(.trace_id=="tr_0123456789abcdef01234567")'
```

A log line's `host` names the machine that wrote it. A forwarded request has a line on the host you opened and one on the host it went to. `orbit log --target orbit.http` lists requests that changed something, were refused, or failed, and reads that took over 5 seconds. Lines hold no address, token, or text you typed.

The ID grants no access, so you can share it in a report.

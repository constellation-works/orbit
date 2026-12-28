---
title: "Remote Access — Overview"
id: DS-11
owner: codex
created_date: 2026-07-02
updated_date: 2026-12-23
last_validated: 2026-12-17
status: Accepted
stage: shipped
next: "—"
feature: remote-access
doc_role: overview
type: design
summary: "Multi-workspace Orbit Web serving and loopback-safe remote access over an SSH local forward."
tags: [remote-access, orbit-web, ssh]
paths: ["crates/orbit-web/**", "crates/orbit-registry/src/workspace_registry/**", "crates/orbit-cmd/src/registry/runtime/mod.rs", "crates/orbit-cli/src/command/web.rs", "crates/orbit-cli/src/command/operation/spec.rs"]
related_features: [remote-access, user-interface, host-registry]
related_artifacts: []
---

# Remote Access — Overview

Remote access has three Web-owned surfaces:

- orbit web serve exposes one loopback dashboard over the machine's registered local workspaces.
- orbit web connect <ssh-host> opens a local SSH forward to a remote machine's loopback dashboard.
- `/api/on/<host>/<path>` on a serving dashboard forwards a request to a registered host's own dashboard, over an SSH forward that dashboard opens on demand.

Both commands are runtime-free CLI entry points, so they can start outside a workspace. The remote machine remains authoritative for every workspace and mutation it serves.

`orbit web serve` can also admit an opt-in Tailscale Serve name. That is an HTTPS path to the same loopback listener, authenticated by a listed Tailscale login rather than SSH; see [Security boundary](#security-boundary).

The committed scope is shipped. [ORB-10708] delivered attach-first connection;
[ORB-14679] delivered the on-demand host forward. [ORB-16130] repaired its
initial port-bind collision handling, [ORB-25377] extended that repair to the
spawn child that reuses the attach port, and [ORB-18488] added optional browser
session tickets, which [ORB-22808] later removed with `orbit web open` and
[ORB-34960] restored as press enrollment. [ORB-28627] added the opt-in
trusted Tailscale Serve host check. Background reconnect and
replication remain vision, not pending implementation slices.

## Multi-workspace Web state

Orbit Web loads workspace and checkout state from orbit-registry. Each request selects a workspace with ?workspace=<id>, or uses the configured default. Aggregate endpoints expose the registered workspace list and a bounded task view across active local workspaces.

Workspace runtimes are opened lazily through orbit-cmd's RegisteredRuntimeFactory and executed by Core. Orbit Web caches runtimes only as a performance aid; a pinned registry snapshot and exact runtime binding remain authoritative.

The registry is refreshed at request boundaries. A successful refresh atomically publishes a new generation and evicts stale bindings. A malformed refresh retains the last valid snapshot; a malformed initial load fails startup.

## Remote Web connection

Web's SSH transport is a local port forward. It first probes for an existing remote dashboard through a commandless forward. If /healthz answers, connect attaches to that process without stopping or replacing it. Otherwise it starts `orbit web serve --no-open` through a second SSH process, waits for health, and owns that process's lifetime. Either way, connect then fetches a press ticket from the remote host over SSH and opens the ticket URL — printing it when `--no-open` is set — falling back to the plain local URL for an older remote or a host with no press key. `--no-operator` does not skip the ticket fetch.

This tunnel belongs to orbit-web. It is separate from MCP remote mode: MCP uses direct non-PTY SSH stdio and no local-forward listener.

## Host forward

A serving dashboard reaches the hosts in its host file through `/api/on/<host>/<path>`. It keeps one loopback TCP tunnel per host, opened on the first request with the same attach-first establish, checked against the host's own `machine_id`, and closed when idle or at shutdown. Reads are forwarded for any session over that tunnel; writes need the operator session. A write from an operator session uses a second, per-write transport when the remote advertises a private Unix socket: a separate `ssh` process opens a stream-local forward to that socket for that one write, after the TCP tunnel has confirmed the host's identity. A failing write can therefore sit on that path while the TCP tunnel is healthy. A remote that advertises no current private socket receives no write: the serving dashboard refuses the write with `forward_socket_unavailable` (HTTP 403). A failure on the private path is reported, never retried over TCP. See [specs/host-forward.md](./specs/host-forward.md) for when each transport is used.

## Security boundary

Orbit Web has no login of its own and refuses non-loopback binds, so the loopback listener is the boundary — but reaching it is not enough to write. On every dashboard, with or without `--operator`, every unsafe `/api` request needs a press token from an enrolled browser or must arrive on the owner-only forward socket; the ticket exchange (`POST /api/session`) is the only unsafe route outside the gate. `--operator` decides what an enrolled browser may do, including governed writes, never whether it must enrol. Its Origin and Fetch Metadata checks, and the loopback branch of the Host check, are browser-CSRF and DNS-rebinding mitigation, not access control; the trusted-host login check performed inside the same request gate authenticates Serve traffic. Two paths reach that listener, and they authenticate differently:

- **SSH forward** (`orbit web connect`): SSH supplies remote authentication, encryption, and host verification.
- **Trusted Tailscale Serve host** (opt-in, `machine.web.trusted_hosts`): a request to a listed name must carry exactly one `Tailscale-User-Login` that is listed in `machine.web.trusted_logins`. That identity check authenticates HTTPS requests on this path. It is separate from SSH and leaves the loopback bind unchanged. See [2_design.md §4](./2_design.md#4-security) and [4_decisions.md](./4_decisions.md#admit-trusted-tailscale-serve-hosts).

The Web API includes mutations. SSH decides who can reach the forwarded port — authentication, encryption, and host verification — but reaching it does not by itself grant a write: an unsafe request through the tunnel still needs a press token from an enrolled browser, or must arrive on the remote's owner-only forward socket, on every remote dashboard whether or not it was started with `--operator`; `--operator` decides what that enrolled browser may do, including governed writes, never whether enrolment is required. A listed Tailscale login likewise decides whose trusted Serve request is admitted — it authenticates that path — but it does not replace the press token: a listed login's unsafe request still needs a press token from an enrolled browser (or forward-socket arrival), and `--operator` on the served dashboard decides what it may then do. `orbit web connect` passes `--operator` by default unless `--no-operator` is set. Through the host forward, the serving dashboard passes its operator capability only when it starts a remote dashboard; an already-running dashboard keeps its own setting. The serving host's SSH identity limits which registered hosts it can reach. Remote access is live access to one machine's state, not cross-machine synchronization, replication, or an offline shared store.

See [2_design.md](./2_design.md) for mechanics, [3_vision.md](./3_vision.md) for evolution gates, [4_decisions.md](./4_decisions.md) for current choices, [specs/ssh-tunnel.md](./specs/ssh-tunnel.md) for the tunnel contract, and [specs/host-forward.md](./specs/host-forward.md) for the host forward.

## At a Glance

| Concern | Current source | Delivery |
|---------|----------------|----------|
| Attach-first foreground connection | [connect.rs](../../../crates/orbit-web/src/connect.rs), [ssh_tunnel.rs](../../../crates/orbit-web/src/ssh_tunnel.rs) | [ORB-10708] delivered attach before spawn |
| Registered-host forwarding and identity checks | [api/forward.rs](../../../crates/orbit-web/src/api/forward.rs), [host_tunnels.rs](../../../crates/orbit-web/src/host_tunnels.rs) | [ORB-14679] delivered the host forward; [ORB-16130] repaired initial bind collisions; [ORB-25377] extended that to the spawn child |
| Press ticket acquisition over SSH (`orbit web open`) | [press_open.rs](../../../crates/orbit-web/src/press_open.rs), [connect.rs](../../../crates/orbit-web/src/connect.rs) | [ORB-18488] delivered browser credentials; [ORB-22808] removed them with `orbit web open`; [ORB-34960] restored `orbit web open` as press enrollment |
| Opt-in trusted Tailscale Serve Host and login check | [api/origin.rs](../../../crates/orbit-web/src/api/origin.rs), [state/trusted_hosts.rs](../../../crates/orbit-web/src/state/trusted_hosts.rs) | [ORB-28627] delivered the Host and login check |

## Task References

- [ORB-10708] — made remote connection attach before starting a dashboard.
- [ORB-14679] — delivered on-demand forwarding to registered hosts with identity and authority checks.
- [ORB-16130] — repaired initial host-forward port-bind races while preserving child ownership.
- [ORB-18488] — added optional browser-session credentials and ticket acquisition through SSH.
- [ORB-22808] — removed browser sessions and `orbit web open`.
- [ORB-34960] — restored `orbit web open` as press enrollment and made `orbit web connect` fetch the remote ticket over SSH.
- [ORB-25377] — extended the proven bind-collision reallocation to the spawn child that reuses the attach port.
- [ORB-28627] — admitted configured trusted Tailscale Serve hosts with a listed login, behind the Host and Origin gate.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
title: "Remote Access — Design"
owner: codex
created_date: 2026-07-02
updated_date: 2026-12-06
last_validated: 2026-12-06
status: Accepted
feature: remote-access
doc_role: design
type: design
summary: "Current Orbit Web state, registered runtime composition, and SSH local-forward lifecycle."
tags: [remote-access, orbit-web, ssh]
paths: ["crates/orbit-web/**", "crates/orbit-registry/src/workspace_registry/**", "crates/orbit-cmd/src/registry/runtime/mod.rs", "crates/orbit-cli/src/command/web.rs", "crates/orbit-cli/src/command/operation/spec.rs"]
related_features: [remote-access, user-interface, host-registry]
related_artifacts: []
---

# Remote Access — Design

## 1. Ownership

| Concern | Owner |
|---|---|
| HTTP listener, UI, API, workspace selection, Web runtime cache | orbit-web |
| Trusted Tailscale Serve Host and login check (`machine.web.trusted_hosts`, `trusted_logins`) | orbit-web api/origin, state/trusted_hosts |
| Workspace and checkout registry state | orbit-registry |
| Registered checkout resolution and runtime construction | orbit-cmd RegisteredRuntimeFactory |
| Domain runtime and stores | orbit-core |
| serve/connect CLI parsing and runtime-free dispatch | orbit-cli |
| Web SSH local-forward lifecycle | orbit-web ssh_tunnel |
| Per-host forward TCP tunnels and `/api/on/<host>` | orbit-web host_tunnels, api/forward |
| Private socket transport for operator-session writes | orbit-web forward_socket |
| Which hosts exist and their `machine_id` | orbit-registry host file |

The Web tunnel is not shared with MCP. MCP remote mode is direct ssh -T stdio owned by orbit-mcp; it has no Web port, health probe, attach mode, or TCP listener.

## 2. orbit web serve

orbit web serve always builds registry-backed multi-workspace state and may run from any directory. The accepted --global flag is a compatibility no-op. A top-level --root selects which registry is served, exactly as it does for every other root-aware command: the server enumerates <root>/workspaces.json and never reads the machine-global registry. It does not register a workspace. Which workspace the browser opens on is a separate option, --workspace, which supplies only a registry default hint (see Browser selection below).

Startup:

1. `orbit-cmd global_root_for` resolves the selected global root: the top-level `--root` when given, or the machine-global `~/.orbit` otherwise.
2. Before loading registry state, Orbit Web reads and validates the global-only `machine.web.trusted_hosts` and `machine.web.trusted_logins` policy from `<resolved-root>/config.toml`. Hosts without logins refuse startup here. Neither key changes the bind: a trusted name is admitted by the Host gate, never by a non-loopback listener ([§4 Security](#4-security)).
3. orbit-registry loads the registry from `<resolved-root>/workspaces.json`. The server does not read the machine-global registry when `--root` selects another root.
4. Local workspace checkouts become dashboard entries. Invalid paths remain visible as inactive entries and are not opened.
5. With `--workspace`, the workspace it names becomes the registry default hint once the selector resolves: an active registered name or `ws_*` ID first, else a checkout path when the value is path-shaped, matched by longest lexical prefix over eligible roots. An unmatched value sets no hint and does not fall back to cwd. Without `--workspace`, the eligible workspace whose repo root or path override contains cwd becomes the hint when one matches. `Invalid` checkouts are never eligible, and the hint is dropped when its workspace's runtime binding fails at load. The hint is only a preference; the browser's choice is described below.
6. Orbit Web accepts only `127.0.0.1` and `::1` binds before opening the listener, matching the IP addresses approved by the request Host gate. Other addresses in `127.0.0.0/8` are refused so the announced dashboard URL can pass that gate.

### Browser selection

The server publishes the hint as `is_default` on one row of `GET /api/workspaces`. An unmatched selector leaves every row unmarked and bypasses the cwd default.

With multiple owned rows, `initWorkspaceSelector` in `crates/orbit-web/assets/dashboard/app.js` tries a valid `?workspace=` link, then the browser's remembered choice for the selected host. Either can select All workspaces. Next it tries a live drain on an active owned workspace, the hint if it names an active owned workspace, and the first active owned row in `/api/workspaces` order. If none are active, it selects the first owned row in that order, even though the board is unavailable. With exactly one owned row, the browser selects it only if active. With zero owned rows, it clears the board selection. See [user-interface design §6](../user-interface/2_design.md#6-top-level-navigation) for host switching and workspace filters.

### Request state

DashboardState stores an immutable workspace snapshot with a monotonically increasing generation and a lazy runtime cache.

At each relevant request boundary, Web pins one complete snapshot. It `stat`s `workspaces.json` and the registered checkout paths (`repo_root`, `.orbit`, and `.orbit/config.yaml`). It reloads and validates the registry when the registry mtime or length changes, or when any checkout fingerprint changes; otherwise the pin is an `Arc` clone and does not take the refresh lock. This keeps the steady-state registry file untouched while making a vanished checkout inactive and allowing a repaired checkout to become active on the next request. Workspace metadata, default selection, runtime resolution, and aggregate results for that request all use the same generation.

A successful refresh atomically swaps the snapshot and evicts cached runtimes whose workspace was removed, became inactive, or changed binding. A malformed refresh logs a content-safe error and retains the last valid snapshot. Initial-load failure remains fatal.

Runtime construction happens outside state locks. Web calls orbit-cmd's RegisteredRuntimeFactory with the exact logical workspace and checkout binding, then caches the resulting Core runtime only while that binding still matches the pinned snapshot.

### Routing and aggregate views

Workspace-scoped API handlers use ?workspace=<id>, falling back to the pinned default. Unknown workspaces return not found; inactive workspaces return a client error. Omitting the selector with no default is also an error.

GET /api/workspaces lists current entries. `GET /api/tasks` and `GET /api/tasks/all` share the same task-page query contract. Both accept `status`, `tag` (also `tags`), `type` (also `task_type`), `q` (also `search`), `limit`, and `cursor`; `GET /api/tasks/all` also accepts repeated `workspaces` parameters to narrow its sources and bind the cursor to that subset. Status and tag values may be repeated or comma-separated; `q` is a case-insensitive task ID/title substring; and `limit` is a positive integer capped at 200, defaulting to the server default only when omitted. Every predicate is applied before the page bound, so the page holds the newest matching tasks rather than the newest tasks filtered afterward. On `GET /api/tasks` that is the newest matches in the selected workspace; on `GET /api/tasks/all` it is the newest matches of the first workspace or workspaces in workspace order, not the newest across all workspaces.

Both endpoints return `{ items, total, limit, truncated, offset, next_cursor }`, and `GET /api/tasks/all` also returns `unavailable`. `total` is the count of all matches before the page bound and remains the pre-cursor total on later pages. `truncated` means `total > items.length` against that pre-cursor total; it can therefore remain `true` on a final cursor page. `next_cursor`, not `truncated`, tells a client whether to request another page. `offset` is zero for the first page and records the cursor's position thereafter.

`GET /api/tasks` is scoped to the selected workspace. `GET /api/tasks/all` reads every registered workspace, tags rows with workspace metadata, and applies the same predicates independently in each workspace that answers. It orders rows workspace by workspace, in `/api/workspaces` registry order (the dashboard's pickers show the same workspaces alphabetically, but this server order is not changed), with `created_at DESC, id ASC` inside each workspace, and cuts the page in that order; it does not merge the workspaces under one global order. A workspace that is inactive, cannot be opened, or whose task read fails is omitted from `items` and named in `unavailable` as `{ workspace_id, workspace_name, error }`, the same object `/api/job-runs/all` uses. One unreadable task row marks that workspace unavailable for the response while the rows that did read stay in `items`. `total` still sums only the workspaces that answered, independent of `limit`. The caller-supplied `limit` bounds the page. When the task index answers every predicate (status and tag only; no `type` or `q`), each available workspace contributes only index keys — id and `created_at` — and only the tasks on the page are read from their bundles; a `type` or `q` filter, or a workspace whose index cannot be trusted, falls back to reading that workspace's candidate tasks. A response with no unavailable workspaces still includes `unavailable` as an empty array. The other envelope fields stay `items`, `total`, `limit`, `truncated`, `offset`, and `next_cursor`.

The cursor is opaque and bound to its endpoint scope and the active workspace set: a workspace cursor cannot be used for another workspace, and an aggregate cursor becomes invalid if its active workspace scope changes. It is also bound to the active status, tag, type, search, and limit values, so changing any of them requires a fresh request. On `GET /api/tasks` the cursor continues the stable `created_at DESC, id ASC` order. On `GET /api/tasks/all` the cursor names the workspace its last row belongs to: that workspace resumes after the row, workspaces listed before it contribute no rows (they still count toward `total`), and later workspaces start from their newest task. A cursor issued before workspace-ordered pages names no workspace and is refused. Inserts newer than the first page do not disturb an existing continuation, but changes to a task's ordering or filter membership can move it across the boundary; clients that need a new live snapshot must restart without a cursor.

## 3. orbit web connect

connect reads no local workspace state. It selects a local loopback port: an explicit --port must be free; otherwise 7878 is preferred and an ephemeral port is used when needed. The SSH forward explicitly binds that port to 127.0.0.1.

The Web-owned tunnel then follows an attach-first lifecycle:

[ORB-10708] delivered this lifecycle. [ORB-14057] moved the readiness budget
after authentication, preserving interactive SSH prompts.

1. Start ssh -N with ExitOnForwardFailure=yes and -L 127.0.0.1:<local>:localhost:<remote>, plus a LocalCommand that writes a private marker file once ssh has bound the forward ([bind report](./specs/ssh-tunnel.md#bind-report)).
2. Wait until that marker exists, or until ssh exits. OpenSSH binds -L only after authentication, so passphrase, password, and 2FA time is outside the attach budget. An exit before the marker is a connection failure. A listener on the port alone proves nothing: another process may have taken the port before ssh, and ssh then exits. Ctrl-C cancels a stuck prompt; there is no separate authentication deadline.
3. Poll GET /healthz through the forward for up to five seconds, measured from that bind report. The five seconds bound the polls together. A socket timeout limits one idle read, and a peer that trickles status bytes cannot extend the wait. A status line longer than 8 KiB is not healthy.
4. If health answers 200, keep that commandless forward and mark the session attached.
5. If nothing answers, tear down the probe and start ssh -tt with the same forward plus orbit web serve --no-open --operator --port <remote-port>. `--operator` is omitted under `--no-operator`; the [ssh-tunnel spec](./specs/ssh-tunnel.md#establishment) lists the full remote command.
6. Poll health for up to 30 seconds, once that child has reported its own bind, under the same total deadline and status-line bound, then open the local browser unless --no-open was requested.
7. Block until Ctrl-C, SIGTERM, or SSH exit; dropping the tunnel terminates and reaps the local SSH child.

In spawn mode, the forced PTY makes connection teardown deliver SIGHUP to the remote serve process started by this session. In attach mode there is no remote command, so teardown closes only the forward and leaves the pre-existing dashboard running.

connect's --workspace is POSIX-quoted and forwarded to the remote serve as --workspace, only in spawn mode. It is not forwarded as --root: on the remote that would choose a registry rather than preselect a workspace. connect rejects a top-level --root outright, since it reads no local Orbit data directory. --global is a deprecated no-op for current remote dashboards; when supplied, it is forwarded only in spawn mode for compatibility with older remote binaries. Attach mode sends no remote command, so no option can change an existing server.

[ORB-18488] added optional browser-session tickets, which connect fetched over
a separate `ssh <host> orbit web open --no-open`. [ORB-22808] removed browser
sessions and `orbit web open`; connect then always opened the plain local URL.
[ORB-34960] restored `orbit web open` as press enrollment: it mints a
single-use ticket for this host's dashboard, and connect fetches
that ticket from the remote host over SSH — opening the ticket URL, or printing
it with `--no-open` — falling back to the plain local URL for an older remote
or a host with no press key.

## 3a. Host forward

`/api/on/<host>/<path>` forwards one request to `/api/<path>` on a registered host's own dashboard ([specs/host-forward.md](./specs/host-forward.md)). The host is resolved from the serving host's host file; the serving host's own name is answered locally.

[ORB-14679] delivered this surface. [ORB-16130] subsequently allowed at most
three ephemeral allocations for a proven initial attach bind collision, under
the original deadline; authentication, readiness and remote-command failures
remain failures. [ORB-25377] extended that proof to the spawn child that
reuses the attach port, whose proven bind exit likewise precedes any remote
command. The [host-forward spec](./specs/host-forward.md#tunnels) records
the diagnostic and child-reaping conditions.

host_tunnels keeps one TCP tunnel per host, keyed by `machine_id`, using ssh_tunnel's establish in unattended mode: `BatchMode=yes`, a bounded `ConnectTimeout` and a bounded wait for the forward listener, since a server has no terminal to prompt on. Establish is single-flight per host and runs on the blocking pool. Each new tunnel reads the remote's `GET /api/hosts?probe=false` and compares its local row's `machine_id` with the host file's; when the SSH child has exited by the end of that read, the exit is reported instead, since its port may have passed to another listener. A dead child is re-established by the next request, an idle tunnel closes after five minutes, and serve stops every child after its graceful-shutdown future completes, the one path that both a signal and the update handover take before exit or exec.

The forwarding client speaks HTTP/1.1, one connection per request, and streams both bodies, over the transport the list below selects. Unsafe methods need the operator session through the governed dashboard operation `host.forward`, and a spawned remote gets `--operator` only when that session has it. The router's origin guard, the authorization check, path refusals and host resolution all run before any SSH process starts.

Each forwarded request uses one of two transports:

- **TCP tunnel.** Reads. The tunnel also carries the identity re-read that precedes a private-socket write.
- **Private socket.** A write from the serving dashboard's operator session, when the remote advertises one. The sender first re-reads the remote identity over the TCP tunnel, to refresh the advertisement and check `machine_id`. It then starts a new `ssh` child with the unattended options and `-L <local socket>:<remote socket>`, for that write alone. The request carries the caller's session in `x-orbit-forwarded-session`, and the child lives only as long as that HTTP exchange. The receiving dashboard honors the header only on its owner-only listener, where the peer's Unix user must match its own.

A write with no current private socket — no operator session on the serving dashboard, no advertised socket, a legacy or invalid socket, or a non-Unix host — is refused with `forward_socket_unavailable` (HTTP 403) before anything is sent over TCP. A failure on the private path is reported and never retried over TCP, so a healthy TCP tunnel does not rule that path out. The socket transport's contract is in [host-forward spec, Authority](./specs/host-forward.md#authority).

`GET /api/hosts/<host>/connection` reports the tunnel's state from that identity read, plus whether this session may forward writes. The dashboard's host picker reads it to show a host-level failure, version skew or a read-only host ([user-interface 2_design.md §6](../user-interface/2_design.md#6-top-level-navigation)).

## 4. Security

The dashboard is a loopback HTTP application whose reads need no login: on every dashboard, with or without `--operator`, every unsafe `/api` request needs a press token from an enrolled browser or must arrive on the owner-only forward socket, except the ticket exchange itself (`POST /api/session`). `--operator` decides what an enrolled browser may do, never whether it must enrol. `check_bindable_host` permits only `127.0.0.1` and `::1`, so only local processes and Tailscale Serve reach it. Every API request passes the request gate. The Origin and Fetch Metadata checks inside that gate mitigate browser CSRF and DNS rebinding and are not authentication; the press gate beside the origin guard refuses an unsafe request without a valid press token (or forward-socket arrival); the trusted-host login check performed inside the same gate is the authentication for the Serve path, and it does not replace the press token:

- **Host.** A loopback authority (`127.0.0.1`, `::1` or `localhost`) is admitted on its own; that branch is DNS-rebinding mitigation, not authentication. A name in `machine.web.trusted_hosts`, with no port or port 443, is admitted only when the request carries exactly one `Tailscale-User-Login` and that login is listed in `machine.web.trusted_logins`. Anything else is refused.
- **Origin.** When Origin is present or the method is unsafe, it must match the admitted Host: a loopback `http` origin for a loopback Host, or exactly `https://<name>` for a trusted one. `Sec-Fetch-Site`, when a browser sends it, must be `same-origin` or `none`.

The shell and assets take the Host check and any supplied Origin, and trusted hosts also enforce Fetch Metadata there. The Origin check is forgeable by non-browser clients and is not authentication.

The two remote paths authenticate differently:

- **SSH local forward.** Remote confidentiality, server identity, and user authentication are delegated to SSH, which decides who can reach the forwarded local port. The local forward is explicitly loopback-bound, but access to that port does not by itself grant a write: every unsafe request through it still needs a press token from an enrolled browser or must arrive on the remote's owner-only forward socket, on every dashboard with or without `--operator` (the ticket exchange excepted); the remote's `--operator` decides what that enrolled browser may do, never whether enrolment is required.
- **Trusted Tailscale Serve host.** Serve terminates HTTPS for the tailnet name and forwards to the loopback listener. It strips any client-supplied `Tailscale-User-Login` and sets one identifying the Serve user: a tailnet user, or an external user who has accepted a device share for the serving device. It sets none for Funnel or tagged-device requests, which the Host gate refuses. Orbit compares the supplied login against `machine.web.trusted_logins`, with no separate tailnet-membership lookup, and refuses a trusted-host request without a listed identity. The listed-login check is the authentication for this path, and it holds because the bind keeps other network clients out. A local process can forge the header, the same trust the loopback path already extends. A listed login authenticates the Serve path and so decides whose HTTPS request is admitted, but it does not replace press enrolment: an unsafe request from a listed login still needs a press token from an enrolled browser (or forward-socket arrival) on every dashboard, with or without `--operator`, and `--operator` on the served dashboard decides what that enrolled browser may then do, including the host forward and governed writes. The decision is recorded in [4_decisions.md](./4_decisions.md#admit-trusted-tailscale-serve-hosts).

The host forward extends the serving dashboard's reach to every registered host its SSH identity can reach. An operator session there can act as operator on each of them; without it, only reads are forwarded. Each remote dashboard still applies its own gates.

Operational limitations:

- The remote host must be reachable by SSH and orbit must be on its non-interactive PATH.
- Exit 127 is reported as a remote PATH problem; exit 255 as an SSH connection problem.
- Local port selection and attach-versus-spawn contain accepted time-of-check/time-of-use races. SSH or the second Web bind fails loudly if a race is lost.
- A target must remain online. Nothing is synchronized or available offline.

## Task References

- [ORB-10708] — delivered attach-first SSH connection and ownership-aware teardown.
- [ORB-14057] — started readiness timing after SSH reports its authenticated bind.
- [ORB-14679] — delivered identity-checked, operator-gated host forwarding.
- [ORB-16130] — bounded initial bind-collision reallocation without replaying remote commands.
- [ORB-18488] — added optional browser-session tickets while preserving existing API authority.
- [ORB-22808] — removed browser sessions and `orbit web open`.
- [ORB-34960] — restored `orbit web open` as press enrollment and made `orbit web connect` fetch the remote ticket over SSH.
- [ORB-25377] — extended the proven bind-collision reallocation to the spawn child that reuses the attach port.
- [ORB-28627] — admitted configured trusted Tailscale Serve hosts with a listed login, behind the Host and Origin gate.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

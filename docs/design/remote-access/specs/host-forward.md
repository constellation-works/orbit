---
type: design
summary: "Spec: Orbit Web host forward — another registered host's dashboard API through this one"
last_validated: 2026-11-30
tags: [remote-access, host-registry]
created_date: 2026-10-08
---

# Spec: Orbit Web Host Forward

`/api/on/<host>/<path>` lets one dashboard read and, with the operator session, act on another registered host's dashboard. The request goes to `/api/<path>` on that host's own `orbit web serve`, through an SSH local forward the serving dashboard opens on demand. The remote host stays authoritative: it answers from its own stores and enforces its own gates. Nothing is cached, merged or synchronized.

`api/forward.rs` owns the routes. `host_tunnels.rs` owns one tunnel per host, built on the same `ssh_tunnel` establish as `orbit web connect` ([ssh-tunnel.md](./ssh-tunnel.md)), in its unattended mode.

## Routes

| Route | Meaning |
|---|---|
| `GET HEAD POST PUT PATCH DELETE /api/on/:host/*rest` | Forward to `/api/<rest>` on `:host` |
| `GET HEAD POST PUT PATCH DELETE /api/on-id/:host/*rest` | Forward by exact machine ID only |
| `GET /api/hosts/:host/connection` | The host's connection state, opening its tunnel if needed |

Axum's `GET` route also serves `HEAD`; only the methods above are routed, so
`OPTIONS` stays a local 405.

`:host` resolves like CLI `<host>` against the serving host's last valid host file: a registered name (case-insensitive) or an exact `machine_id`. The serving host's own name or `machine_id` is answered by the local router with no tunnel when the selector uniquely identifies it.

The `on-id` route matches only an exact `machine_id`, including for the local host; a removed ID returns `unknown_host` even if another host has that name. Fleet uses it for pull starts and their run polling. Both routes apply the same authorization, path and tunnel checks.

## Order of checks

Each step runs before the next, and every refusal happens before any SSH process starts:

1. The router's origin guard (Host and Origin, as for every `/api` route).
2. The press gate: an unsafe method (`POST`, `PUT`, `PATCH`, `DELETE`) without a valid press token from an enrolled browser, and not arriving on the owner-only forward socket (`AuthenticatedForward`), is refused — 403 `press_token_required` when it carries no (single) token the host's press key admits, or 503 `press_verification_unavailable` when this dashboard cannot check the token because its press key is unreadable. This runs on every dashboard, with or without `--operator`, after the origin guard and before the operator check below; `--operator` decides what an enrolled browser may do, never whether it must enrol. Nothing is sent.
3. An unsafe method without the operator session: 403 `authorization_denied` naming the governed dashboard operation `host.forward`. Nothing is sent.
4. Paths that are never forwarded: 400 `invalid_input`. These are an empty path, a `.` or `..` segment, a further `on/<host>/…` or `on-id/<host>/…` hop, and `hosts…` (host-file management stays on the serving host). The check reads the percent-decoded path, so an encoded spelling is refused too. One exception changes what a forward can write, not this check: a forwarded `POST workspaces`, the replica registration ([host onboarding](../../host-onboarding/2_design.md#5-the-owners-host-entry)), may add one host entry on the target for the workspace's owner, kept only when its probe answers as that owner. It never renames or removes an entry.
5. Host resolution: an unregistered host is 404 `unknown_host`. A selector matching different hosts by name and ID is 409 `ambiguous_destination`. A host file that fails to load is reported with its own code.

## Forwarding

- For ordinary API requests, the method, still-encoded path, query string (verbatim) and body are passed through.
- Request headers sent for ordinary requests: `Accept`, `Accept-Encoding`, `Content-Type` and `Last-Event-ID`. `Host` and `Origin` are set to the remote's own loopback authority (`localhost:<remote-port>`), so the remote's origin guard admits the request as same-origin. Cookies and other client headers are not sent.
- Response headers returned for ordinary requests: `Content-Encoding`, `Vary`, `Cache-Control` and `x-audit-next-before`, the continuation cursor of the audit listing (present only when the remote sends it, including on a short page from a capped scan). Hop-by-hop headers are dropped.
- Local response policy for ordinary responses. The remote's identity check authenticates the destination, not its bytes, so the serving dashboard decides on its own what a forwarded response may do in a browser, whatever the remote sent or omitted:
  - `Content-Security-Policy: sandbox; default-src 'none'` and `X-Content-Type-Options: nosniff` are always set. The remote's CSP is never forwarded.
  - A response whose `Content-Type` is inline-safe keeps the remote's `Content-Type` and `Content-Disposition`. Inline-safe is `text/event-stream` and the shared artifact allowlist the local artifact route uses (JSON, TOML, YAML, CSV, plain text, and PNG, JPEG, GIF and WebP images), compared case-insensitively without parameters.
  - Any other response, including HTML, SVG, XML, an unknown type and a missing `Content-Type`, is delivered as `Content-Type: application/octet-stream` with `Content-Disposition: attachment`. The bytes pass unchanged; the browser downloads them instead of rendering them on the dashboard's origin.
  - An artifact from a remote therefore downloads under the same sandbox policy as a local one, and JSON, event streams and safe artifacts work as before.
- The remote status and decoded payload are preserved. Already-encoded bodies pass through unchanged; identity JSON may be gzip-encoded on the browser leg. Bodies are streamed, never buffered.
- One loopback HTTP/1.1 connection per request, to the tunnel's local port.

A framed `GET plugins/<namespace>/pages/<page>/` with valid IDs is handled
specially: this dashboard requests the remote page's `/parts`, validates them,
and writes the HTML with its own plugin-page kit and content security policy.
It does not pass through the remote HTML or headers; refused parts return a
`page_refused` diagnostic. The `/parts` endpoint itself remains an ordinary
relayed API request.

Dashboard JSON responses (`application/json`, including media-type parameters)
use streaming gzip when the client accepts it, with `Vary: Accept-Encoding`.
Negotiation reaches the remote, so JSON can be compressed before crossing the
SSH tunnel. An already-encoded remote response passes through without a second
encoding. An older remote returning identity JSON can still be compressed by
the serving dashboard. Clients that do not accept gzip receive identity JSON.
Event streams (`text/event-stream`) bypass compression and deliver frames while
the stream remains open. Static assets retain their existing encoding and ETag
behavior.

## Tunnels

One tunnel per host, keyed by `machine_id`.

- **Establish.** Attach first, then spawn, exactly as `web connect` does. The spawned remote command is `orbit web serve --no-open --port <remote>`, plus `--operator` exactly when the serving session has the operator capability. The local listener is `127.0.0.1` on an ephemeral port; the remote port is the default dashboard port, 7878.
- **Unattended SSH.** A server has no terminal, so every SSH child gets `-o BatchMode=yes -o ConnectTimeout=10`, and the wait for the forward listener is bounded. A host that needs a passphrase or password fails as `unreachable_destination` rather than waiting.
- **Port collisions.** If an attach child — or the spawn child, which reuses the attach child's port — exits 255 before its bind marker and its complete diagnostic reports `Address already in use` for the selected loopback port followed by `Could not request local forwarding.`, the dashboard may choose another ephemeral port. With `ExitOnForwardFailure=yes` that bind exit precedes the remote session, so the remote command never ran and reallocation does not replay it; a child that bound, or that failed after binding, is never reallocated on this proof. There are at most three allocations, all under the original connect/authentication deadline and the same single-flight lock. The failed child is reaped before another starts. Cancellation refuses the next allocation. A foreign listener is never probed, even if it advertises the registered machine identity. Authentication, network, readiness and remote-command failures are surfaced without another allocation. Unattended diagnostics use the C locale, are stored in the child's private marker directory, and are logged on teardown (at most 8 KiB); missing, incomplete or oversized diagnostics cannot authorize reallocation.
- **Single flight.** Concurrent first requests for one host share one establish. Requests waiting behind a failed attempt get that failure rather than starting another. Establish runs on the blocking pool, so a slow host never stalls other requests.
- **Identity.** On each new tunnel the dashboard reads `GET /api/hosts?probe=false` through it and takes the row marked `local`. The read's ten seconds are a total deadline, not a per-read socket timeout. The status line and the header block are each at most 8 KiB, and the body is at most 1 MiB. A reply that exceeds a cap, or that is still unfinished at the deadline, refuses the tunnel and tears the SSH child down. Shutdown during the read stops it the same way. A `machine_id` other than the host file's is 409 `host_identity_mismatch`, and the tunnel is torn down. The read starts only after the SSH child reported binding the forward ([bind report](./ssh-tunnel.md#bind-report)), and if that child has exited by the end of the read the result is `unreachable_destination` with its exit classification: a listener that took the port from a failed SSH is never reported as a mismatched host. A 404 is 409 `host_too_old`: that dashboard predates the host registry and cannot prove its identity.
- **Reuse and re-establish.** A live tunnel is reused. When its SSH child has exited, or the host's SSH target changed, the next request tears it down and establishes again. There is no reconnect loop and no heartbeat.
- **Idle.** A tunnel with no request or open stream for five minutes is torn down.
- **Shutdown.** Graceful shutdown and the binary-update handover both stop every SSH child this process started, and refuse new tunnels, before the process exits or execs. Open event streams end when shutdown begins. An attached tunnel stops only its forward; a spawned remote dashboard exits with its PTY session, as in `web connect`.

## Bounds and failures

Error bodies are `{error, code, host}`.

| Condition | Status | `code` |
|---|---|---|
| Unknown host | 404 | `unknown_host` |
| Selector matches different hosts by name and ID | 409 | `ambiguous_destination` |
| SSH could not connect, exited early, or the forward closed | 502 | `unreachable_destination`, carrying the SSH exit classification |
| Establish or request bound exceeded | 502 | `process_timeout` |
| Remote `machine_id` differs from the host file | 409 | `host_identity_mismatch` |
| Remote has no `/api/hosts` | 409 | `host_too_old` |
| Unsafe method without a valid press token (and not on the forward socket) | 403 | `press_token_required` |
| Unsafe method when this dashboard cannot check the press token (its press key is unreadable) | 503 | `press_verification_unavailable` |
| Unsafe method without the operator session | 403 | `authorization_denied` |
| Unsafe method when the remote offers no `~/.orbit/run` forward socket | 403 | `forward_socket_unavailable` |
| Refused path | 400 | `invalid_input` |

The two press-gate refusals happen in the router, before the forward handler runs; neither carries a host field, and each body is the gate's `{error, code, remedy}`.

A forwarded request is bounded at 60 seconds, covering the response head and, except for an event stream, the whole body. An event stream (`text/event-stream`) has no deadline. It closes when the client goes away, when the remote ends it, or when the serving dashboard begins shutdown. An open stream holds its tunnel open against the idle timer.

## Connection state

`GET /api/hosts/:host/connection` returns:

| Field | Meaning |
|---|---|
| `host`, `machine_id`, `local` | The resolved host |
| `reachable` | A tunnel is up and passed the identity check |
| `origin` | `local`, `attached` (a dashboard was already running) or `spawned` (started by this dashboard) |
| `binary_version`, `protocol_fingerprint` | As the identity read reported them |
| `skew`, `skew_fields` | Version or protocol differs from the serving dashboard. Reported, never refused |
| `error` | `{code, message}` when the host is unreachable |
| `forward_writes` | `{authorized, reason}`: whether this session may forward unsafe methods (`host.forward`), with the refusal's reason when it may not |

Every host field comes from the identity read that opened the tunnel; this route never runs a second probe. `forward_writes` is the serving dashboard's own session capability, so the dashboard can disable write controls instead of sending requests the forward refuses. An unreachable host is a 200 with `reachable: false` and the typed error.

## Authority

The forward carries the serving dashboard's authority to every registered host its SSH identity can reach. An operator session on the serving dashboard can act as operator on each of those hosts, because a host spawned for it is started with `--operator`. A dashboard already running on the remote keeps its own capability. Without the operator session, only safe methods are forwarded. The remote's own authorization still applies to every request ([4_decisions.md](../4_decisions.md#forward-dashboard-requests-to-registered-hosts)).

Forwarded task mutations, distributed actions and replica registrations record the originating operator session, and pass the remote's press gate without any press token crossing hosts. On Unix, an operator dashboard advertises a private Unix socket under `~/.orbit/run`. The sending dashboard checks its own press token and `host.forward`, refreshes the remote machine identity, and sends each write through SSH stream-local forwarding between owner-only sockets under `~/.orbit/run`. The receiving dashboard checks the connecting Unix user, marks the request `AuthenticatedForward` so it passes the press gate with no token, and takes the session identifier from that same request. Direct HTTP requests, including paths routed back to the serving host, use the receiving session. Writes never fall back to the TCP forward: when the remote offers no `~/.orbit/run` forward socket (for example a remote started without `--operator`, or running an older build), the serving dashboard refuses the write before sending (`403 forward_socket_unavailable`) and names the cause, while forwarded reads keep working.

A forwarded replica registration passes two gates: `host.forward` here before any SSH process starts, and `workspace.register` on the target's own session. The target writes the registration's `dashboard.operations` row. When the target advertises a private socket, SSH must allow stream-local forwarding. A transport failure is reported without retrying the write.

`hosts.toml` is unchanged: schema version 1, no new fields.

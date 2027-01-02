---
type: context
summary: "Architecture map for orbit-web: what it owns, main modules, dependencies and entry points."
last_validated: 2026-12-20
tags: [architecture, orbit-web]
created_date: 2026-11-08
---

# orbit-web

## What it owns

HTTP API + embedded dashboard (axum), `web connect` SSH tunnel, `/api/on/<host>` forwarding, the press key with its tickets and tokens (`web open`).

## Main modules and types

`api`, `serve` (`serve`, `serve_from_env` in `crates/orbit-web/src/serve.rs`), `state`, `connect`, `host_tunnels`, `health`, `permalink`, `projections`. See ``crates/orbit-web/src/lib.rs``.

## Dependencies

- Depends on (internal, production): `orbit-cmd`, `orbit-common`, `orbit-config`, `orbit-core`, `orbit-registry`, `orbit-types`.
- Depended on by: `orbit-cli`.

Enforced by `scripts/architecture/check-dependency-direction.sh`; table in `ARCHITECTURE.md`.

## Entry points

Start reading at `crates/orbit-web/src/lib.rs`.

Design intent: [docs/design/user-interface/](../../docs/design/user-interface/) — this page describes the code as it is; the design folder holds intent.

## Ownership by module

- `api`: JSON HTTP handlers for the dashboard delegating to shared projections, and the press gate with its ticket exchange and the Add a browser ticket and scan code (`api::press_gate`, using `qrcodegen`); imports `browser_launch`, `doctor_report`, `file_limit`, `host_tunnels`, `log_format`, `parse`, `plugin_page`, `press_binding`, `projections`, `request_load`, `runtime_memo`, `ssh_tunnel`, `state` (including `retain_response_allowance`) and workspace domain/composition crates (never `serve`). Inside `api`, the shared `helpers` never name `routines` (the handlers import from `helpers`), and `workspaces` never names `api::tasks` (task handlers read workspace identity and ownership from `workspaces`).
- `assets`: Embedded dashboard HTML, CSS, JS, and font asset routes with gzip compression; imports `state` and `orbit-common` (never `api` or `serve`).
- `browser_launch`: Opens a dashboard URL in a browser, a ticket URL through a private launch file so the ticket is in no process's arguments; imports `press_binding` and `orbit-common` (never `api` or `serve`).
- `connect`: Client-side SSH tunnel convenience behind `orbit web connect`, including the ticket it fetches from the remote host; imports `browser_launch`, `press_binding`, `ssh_tunnel` and `orbit-common` (never `api` or `serve`).
- `doctor_report`: Bounded, cached on-demand `orbit doctor` probe report for the dashboard; imports `file_limit`, `orbit-cmd` and `orbit-core` (never `api` or `serve`).
- `file_limit`: The plain 503 a request answers when the server has run out of file descriptors, with the raw error chain kept in the log; imports `axum`, `orbit-common` (`fs::descriptor`, which decides what counts as a shortage), `serde_json` and `tracing` only (never `api` or `serve`).
- `forward_socket`: Owner-only Unix endpoints and SSH stream-local transport for attributed dashboard writes. Imports `axum`, `libc`, `orbit-common`, `press_binding`, `std`, and `tokio`.
- `health`: `/healthz` liveness and opt-in readiness diagnostics; imports `log_format`, `state`, `orbit-common`, and `orbit-core` (never `api` or `serve`).
- `heap`: Heap allocation policy for the long-running dashboard server; imports `axum`, `tokio`, and platform/libc bindings only (never `api` or `serve`).
- `host_api_error`: Shared `HostApiErrorCode` mapping, wire spelling, and HTTP status for host and forward failures; imports `axum`, `orbit-common`, and `serde` only (never `api`, `serve`, `state`, or `host_tunnels`).
- `host_tunnels`: Per-host SSH tunnels backing `/api/on/<host>/...` dashboard forwarding; imports `connect`, `forward_socket`, `host_api_error`, `ssh_tunnel`, and `orbit-common` (never `api`, `serve`, or `state`).
- `log_format`: Web log scanning and HTML rendering for `/api/log` and `/api/diagnostics`; imports `parse`, `orbit-cmd`, and `orbit-common` (never `api` or `serve`).
- `parse`: Dashboard query duration and timestamp parsers; imports `chrono` and `orbit-common` only (never `api` or `serve`).
- `permalink`: Dashboard task and run permalinks, resolved through the host registry; imports `assets`, `state`, `orbit-registry`, and `orbit-types` (never `api` or `serve`).
- `plugin_page`: Plugin page documents written under their frame policy (the embedded page kit included), and the in-flight sharing and per-page bound of page tool calls; imports `axum`, `base64`, `orbit-common`, `orbit-core`, `orbit-types`, `serde`, `serde_json`, `sha2`, `std`, `tokio` and `tracing` only (never `api` or `serve`).
- `press_binding`: This host's press key, the press token an enrolled browser holds and the single-use ticket that enrols one ([spec](../design/operator-act/specs/press-binding.md)); imports `blake3`, `libc` and `orbit-common` only (never `api` or `serve`).
- `press_open`: `orbit web open`: mints a ticket and opens or returns its URL; imports `browser_launch`, `connect`, `press_binding`, `orbit-cmd`, `orbit-config` and `orbit-common` (never `api` or `serve`).
- `projections`: The audit event JSON the API serves and the cached task riskiness model lent to the task app; imports `runtime_memo`, `state`, `orbit-core`, and `orbit-types` (never `api` or `serve`).
- `request_load`: How many API reads run at once (16 per server; a further one waits two seconds, then gets a 503 with code `server_busy` and `Retry-After`), and the blocking-task helper that keeps a read's place until its work ends and stops that work once its client leaves. Writes, the event and log streams and requests forwarded to another host are not limited here; imports `file_limit`, `state`, `axum`, `orbit-common`, `serde_json`, `tokio` and `tracing` (never `api` or `serve`).
- `request_trace`: The outermost layer: one trace ID for each request, in its log lines, audit rows, forwarded request and answer, and the one `orbit.http` line a request leaves. `request_trace::write_route` is the table of write routes and their fixed button names; a new write route needs an entry there. Imports `axum`, `orbit-common`, `orbit-types`, `serde_json`, `std` and `tracing` only (never `api` or `serve`).
- `runtime_memo`: Process-local single-flight TTL cache keyed by runtime identity or host inputs; imports `request_load`, `axum`, `orbit-core`, and `serde_json` only (never `api` or `serve`).
- `serve`: Axum HTTP server bootstrap, loopback bind enforcement, middleware, and graceful shutdown; imports `api`, `assets`, `browser_launch`, `connect`, `forward_socket`, `health`, `heap`, `permalink`, `press_binding`, `request_trace`, `shutdown`, `state`, and composition/core crates.
- `shutdown`: SIGINT and SIGTERM future the dashboard server awaits to begin graceful shutdown; imports `tokio` and `orbit-common` only (never `api` or `serve`).
- `ssh_tunnel`: Client-side SSH local-forward tunnel implementation for `orbit web connect`; imports `orbit-common` only (never `api` or `serve`).
- `state`: Multi-workspace dashboard state and registry reconciliation; imports `doctor_report`, `file_limit`, `host_api_error`, `host_tunnels`, `plugin_page`, `request_load`, `runtime_memo`, and lower workspace crates (never `api` or `serve`). `state::remote_access` also holds `AllowanceBody` and `retain_response_allowance`, the response-lifetime guard wrapper used by `api::origin` (depends only on `axum`/`hyper`, never `api`).

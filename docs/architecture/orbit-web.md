---
type: context
summary: "Architecture map for orbit-web: what it owns, main modules, dependencies and entry points."
last_validated: 2026-11-29
tags: [architecture, orbit-web]
---

# orbit-web

## What it owns

HTTP API + embedded dashboard (axum), `web connect` SSH tunnel, `/api/on/<host>` forwarding, lease intake socket/listener (inactive while path leases not configurable).

## Main modules and types

`api`, `serve` (`serve`, `serve_from_env` in `crates/orbit-web/src/serve.rs`), `state`, `lease`, `connect`, `host_tunnels`, `health`, `permalink`, `projections`. See ``crates/orbit-web/src/lib.rs``.

## Dependencies

- Depends on (internal, production): `orbit-auth`, `orbit-cmd`, `orbit-common`, `orbit-config`, `orbit-core`, `orbit-registry`, `orbit-types`.
- Depended on by: `orbit-cli`.

Enforced by `scripts/check-dependency-direction.sh`; table in `ARCHITECTURE.md`.

## Entry points

Start reading at `crates/orbit-web/src/lib.rs`.

Design intent: [docs/design/user-interface/](../../docs/design/user-interface/) — this page describes the code as it is; the design folder holds intent.

## Ownership by module

- `api`: JSON HTTP handlers for the dashboard delegating to shared projections; imports `doctor_report`, `host_tunnels`, `log_format`, `parse`, `plugin_page`, `projections`, `runtime_memo`, `ssh_tunnel`, `state` (including `retain_response_allowance`) and workspace domain/composition crates (never `lease` or `serve`).
- `assets`: Embedded dashboard HTML, CSS, JS, and font asset routes with gzip compression; imports `state` and `orbit-common` (never `api` or `serve`).
- `connect`: Client-side SSH tunnel convenience behind `orbit web connect`; imports `ssh_tunnel`, `orbit-common`, and `orbit-core` (never `api` or `serve`).
- `doctor_report`: Bounded, cached on-demand `orbit doctor` probe report for the dashboard; imports `orbit-cmd` and `orbit-core` (never `api` or `serve`).
- `forward_socket`: Owner-only Unix endpoints and SSH stream-local transport for attributed dashboard writes. Imports `axum`, `libc`, `orbit-common`, `std`, and `tokio`.
- `health`: `/healthz` liveness and opt-in readiness diagnostics; imports `log_format`, `state`, `orbit-common`, and `orbit-core` (never `api` or `serve`).
- `heap`: Heap allocation policy for the long-running dashboard server; imports `axum`, `tokio`, and platform/libc bindings only (never `api` or `serve`).
- `host_tunnels`: Per-host SSH tunnels backing `/api/on/<host>/...` dashboard forwarding; imports `connect`, `forward_socket`, `ssh_tunnel`, and `orbit-common` (never `api` or `serve`).
- `lease`: Lease listener and operator-owned Unix-socket intake transport; imports `api::leases`, `api::lease_notices`, `state` (including `retain_response_allowance`), `orbit-auth`, `orbit-common`, `orbit-core`, and `orbit-types` (never `serve`).
- `log_format`: Web log scanning and HTML rendering for `/api/log` and `/api/diagnostics`; imports `parse`, `orbit-cmd`, `orbit-common`, and `orbit-core` (never `api` or `serve`).
- `parse`: Dashboard query duration and timestamp parsers; imports `chrono` and `orbit-common` only (never `api` or `serve`).
- `permalink`: Dashboard task and run permalinks, resolved through the host registry; imports `assets`, `state`, `orbit-registry`, and `orbit-types` (never `api` or `serve`).
- `plugin_page`: Plugin page documents written under their frame policy (the embedded page kit included), and the in-flight sharing and per-page bound of page tool calls; imports `axum`, `base64`, `orbit-common`, `orbit-core`, `orbit-types`, `serde`, `serde_json`, `sha2`, `std`, `tokio` and `tracing` only (never `api` or `serve`).
- `projections`: The audit event JSON the API serves and the cached task riskiness model lent to the task app; imports `runtime_memo`, `state`, `orbit-core`, and `orbit-types` (never `api` or `serve`).
- `runtime_memo`: Process-local single-flight TTL cache keyed by runtime identity or host inputs; imports `axum`, `orbit-core`, and `serde_json` only (never `api` or `serve`).
- `serve`: Axum HTTP server bootstrap, loopback bind enforcement, middleware, and graceful shutdown; imports `api`, `assets`, `connect`, `forward_socket`, `health`, `heap`, `lease` (through the `lease_intake` re-export), `permalink`, `shutdown`, `state`, and composition/core crates.
- `shutdown`: SIGINT and SIGTERM future the dashboard server awaits to begin graceful shutdown; imports `tokio` and `orbit-common` only (never `api` or `serve`).
- `ssh_tunnel`: Client-side SSH local-forward tunnel implementation for `orbit web connect`; imports `orbit-common` and `orbit-core` (never `api` or `serve`).
- `state`: Multi-workspace dashboard state and registry reconciliation; imports `doctor_report`, `host_tunnels`, `plugin_page`, `runtime_memo`, and lower workspace crates (never `api` or `serve`). `state::remote_access` also holds `AllowanceBody` and `retain_response_allowance`, the response-lifetime guard wrapper used by `api::origin` and `lease::listener` (depends only on `axum`/`hyper`, never `api` or `lease`).

---
title: "Remote Access — Decisions"
owner: codex
created_date: 2026-07-02
updated_date: 2026-12-10
last_validated: 2026-10-13
status: Accepted
feature: remote-access
doc_role: decisions
type: design
summary: "Current choices for Orbit Web workspace state, loopback security, and SSH local-forward lifecycle."
tags: [remote-access, orbit-web, ssh]
paths: ["crates/orbit-web/**", "crates/orbit-registry/src/workspace_registry/**", "crates/orbit-cmd/src/registry/runtime/mod.rs"]
related_features: [remote-access, user-interface, host-registry]
related_artifacts: []
---

# Remote Access — Decisions

These choices describe the current implementation.

## Serve all registered local workspaces

**Context.** Web must work outside any one checkout and represent the machine's current workspace catalog.

**Decision.** orbit web serve loads local workspace entries from orbit-registry and exposes them through one workspace-keyed DashboardState. --root scopes the server by choosing which registry is loaded, through the same orbit-cmd resolution every other command uses; --workspace chooses the default selection. --global remains a compatibility no-op.

**Consequences.** One process serves current local workspaces from any launch directory, and an explicit root is a real isolation boundary for the dashboard as it is for the CLI. Cost: each request must select a workspace or use a default, aggregate work is bounded rather than exhaustive, and preselection needed its own option once --root stopped doubling as one.

## Registry snapshots are authoritative; runtimes are cached

**Context.** Workspace add, remove, status, and binding changes must become visible without returning a runtime for an old checkout. A checkout can also disappear or be repaired without rewriting `workspaces.json`.

**Decision.** At each request boundary, retain the `workspaces.json` mtime/length fast path but also fingerprint each registered checkout's `repo_root`, `.orbit`, and `.orbit/config.yaml`. A changed registry or checkout fingerprint reloads and validates the registry, atomically publishes a generation, pins the request to one snapshot, and validates cached runtimes by exact binding. Construct runtimes through orbit-cmd RegisteredRuntimeFactory outside state locks.

**Consequences.** Requests observe a coherent old or new registry view, binding changes evict stale runtimes, vanished checkouts are routed as inactive client errors, and repaired checkouts recover on the next request. Cost: each request stats the registry and registered checkout paths; registry parsing occurs only after a fingerprint change, and in-flight requests finish against their pinned generation.

## Web remains loopback-only

**Context.** The dashboard exposes an unauthenticated API with mutating operations. The Origin check is only browser-CSRF mitigation.

**Decision.** Refuse every non-loopback Web bind and explicitly bind the SSH local-forward listener to 127.0.0.1. Reach a remote dashboard through SSH rather than adding Orbit Web credentials or a routable listener.

**Consequences.** Network authentication, encryption, and host verification use the operator's SSH configuration. Cost: remote use requires SSH access and grants the forwarded client the remote dashboard's full authority.

**Authority rule.** A dashboard's operator authority comes only from `orbit web serve --operator`, never from the server's terminal or `ORBIT_OPERATOR`; `orbit web connect` passes the flag by default and `--no-operator` leaves governed controls refused even though the remote `serve` runs on the `ssh -tt` pty. Host and Origin checks do not authenticate a request: any local process reaching an `--operator` dashboard's loopback port can drive its governed writes, which are audited with provenance `session`, not `interactive-terminal` ([ORB-23047], [The dashboard takes operator authority from its session only](../operations-as-data/4_decisions.md#the-dashboard-takes-operator-authority-from-its-session-only)).

**Press binding.** The [press binding spec](../operator-act/specs/press-binding.md), approved on 2026-12-10 ([ORB-34922]), replaces the last sentence of the authority rule and adds the one Orbit Web credential this entry declined. A write to an `--operator` dashboard is accepted only with a press token, which a browser gets by trading a single-use ticket at `POST /api/session`. The bind stays loopback and SSH stays the way in from another machine.

Built in stages 1 ([ORB-34960]), 2 ([ORB-34962]) and 3 ([ORB-34964]):

- **Press key.** 32 random bytes for each host in `~/.orbit/run/press.key`, mode 0600 in a 0700 directory that every worker sandbox hides. A server writes it once. `orbit web open --reset` replaces it, which ends every token on the host.
- **Enrolling.** The server opens its browser on a ticket URL, through a private launch file so the ticket is in no process's arguments. `orbit web connect` fetches a ticket from the remote host over SSH. `orbit web open` mints one for any other browser, and `--host <name>` writes its URL for a trusted host. An enrolled dashboard's **Add a browser** mints one at `POST /api/session/ticket`, inside the gate, for the trusted host name or through the forward for another host, and shows it as text and a code to scan. The desktop app runs `orbit web open --no-open` for its own server and loads the URL it reads from the child's stdout.
- **Gate.** One check beside the origin guard, on every route with an unsafe method except the exchange. A write arriving on the owner-only forward socket passes with no token; any other unsafe request without a valid token gets `403 press_token_required`.
- **Forward socket.** The private forward socket lives under `~/.orbit/run` (with outbound Unix-socket connections denied in the macOS worker sandbox alongside the Linux tmpfs mask). No press token crosses hosts, and a forwarded write never falls back to the TCP tunnel: when the remote has no `~/.orbit/run` forward socket, the serving dashboard refuses the write before sending (`403 forward_socket_unavailable`) while reads keep working.

The gate started refusing in stage 3, after the phone and desktop paths could enrol, so a local process reaching the loopback port no longer drives an `--operator` dashboard's writes without the press key. The gate later came to cover every dashboard, because one without `--operator` still approves, answers and ships. Cost: a press key to guard on each host, one command for each browser the server did not open, forwarded writes require a current remote started with `--operator`, and a browser that reads no file under a hidden home directory, such as a snap or flatpak build, cannot follow the launch file and is enrolled with `orbit web open --no-open` instead.

## Admit trusted Tailscale Serve hosts

**Context.** An operator wants the dashboard from a phone on the tailnet, which has no SSH client for `web connect`. Tailscale Serve can front the loopback port, but the Host gate refuses its `<node>.<tailnet>.ts.net` Host.

**Decision.** `orbit web serve` reads two global keys at startup, `machine.web.trusted_hosts` and `machine.web.trusted_logins`. A request whose Host is a trusted name (no port or 443) is admitted only with exactly one listed `Tailscale-User-Login`, and its Origin, when present or for an unsafe method, must be exactly `https://<host>`. The `Sec-Fetch-Site` rule and the loopback path are unchanged; hosts without logins refuse startup. The check lives in the Host gate both the API and the shell use (`crates/orbit-web/src/api/origin.rs`), and the policy is held on `DashboardState` so the host-forward router applies it too. The keys are read alone, so an unrelated problem elsewhere in the global config does not stop the dashboard.

**Deviation.** `STD-05@1 §R16` and `§R17` approve only loopback Hosts and loopback `http` Origins. A trusted host is neither. The bind stays loopback (`§R19` holds), so the network reaches the server only through Serve, which strips client copies of the identity header and sets it for tailnet users. That header is the authentication `STD-05@1` asks of a network-reachable service, and R16/R17's intent, a validated Host and a matching Origin on every browser route, applies with the HTTPS origin.

**Consequences.** A listed tailnet login gets whatever the served dashboard grants, including operator capability when it runs with `--operator`. A local process can forge the header, the same trust the loopback path already extends. Funnel and tagged-device requests carry no identity and are refused. With the press gate refusing ([Press binding](#web-remains-loopback-only)), a forged header alone no longer writes: the request also needs a press token, and a trusted-host browser enrols with **Add a browser** or the URL from `orbit web open --host <name>`.

## Connect attaches before spawning

**Context.** A remote dashboard may already be listening; starting another would fail its bind and disconnecting must not stop someone else's process.

**Decision.** Probe /healthz through a commandless SSH forward first. Keep that forward when healthy. Spawn orbit web serve through a PTY-backed forward only when the probe times out.

**Consequences.** Existing dashboards can be shared safely, while a spawned dashboard is tied to its SSH session and reaped on teardown. Cost: an empty remote port adds a short probe delay and the attach/spawn check remains racy.

## Web and MCP use different SSH transports

**Context.** Web needs HTTP reachability and health probing; MCP needs a byte-faithful stdio protocol stream.

**Decision.** orbit-web owns its -L local-forward implementation. orbit-mcp independently uses direct non-PTY SSH stdio. No common tunnel abstraction or TCP MCP listener connects them.

**Consequences.** Each protocol has the smallest appropriate lifecycle and PTY posture. Cost: shared SSH process details are intentionally limited to generic shell helpers rather than one transport framework.

## Remote access is live access, not synchronization

**Context.** Tunnelling a machine's dashboard does not create shared durable state.

**Decision.** Treat the remote machine and its registered workspaces as authoritative for everything shown or mutated through that connection.

**Consequences.** No merge, replication, or offline model is implied. Cost: state disappears from view when the target or tunnel is unavailable.

## Forward dashboard requests to registered hosts

**Context.** An operator with several registered hosts had to open one `web connect` session per host to see or act on each. The [Long-lived connectivity](./3_vision.md#long-lived-connectivity) gate required explicit lifecycle, port ownership, failure reporting and authority boundaries before one dashboard could hold tunnels to several machines.

**Decision.** Cross that gate with `/api/on/<host>/<path>` ([specs/host-forward.md](./specs/host-forward.md)). The serving dashboard forwards the request to the named host's own dashboard through an SSH local forward it opens on demand, under these rules:

- **Lifecycle.** One tunnel per host. Attach first, spawn otherwise. A dead child is replaced by the next request; there is no reconnect loop or heartbeat. Idle tunnels close after five minutes, and shutdown and the update handover stop every child this process started.
- **Port ownership.** The local listener is `127.0.0.1` on an ephemeral port owned by that tunnel. The remote port is the default dashboard port.
- **Failure reporting.** Typed `{error, code, host}` bodies; a bounded establish and request time; SSH runs with `BatchMode` so it never waits on a prompt; a slow host holds only its own requests.
- **Identity.** Each new tunnel reads the remote's own `machine_id` and refuses a mismatch or a dashboard too old to report one.
- **Authority.** Unsafe methods need the serving dashboard's operator session, through the governed dashboard operation `host.forward`. A spawned remote gets `--operator` only when that session has it. Refusals happen before any SSH process starts.

**Consequences.** One dashboard reaches every registered host live, and each host stays authoritative for what it serves. Cost:

- **An operator session on the serving dashboard can act as operator on every registered host the serving host's SSH identity can reach.** Whoever holds that session holds the operator capability fleet-wide, limited only by SSH access and each remote dashboard's own gates.
- An attached remote dashboard keeps whatever capability it was started with; the forward cannot raise or lower it.
- Each host adds an SSH child and a remote dashboard process while its tunnel is open.
- A host that needs an interactive SSH prompt cannot be reached this way.

## Task References

- [ORB-23047] — recorded that dashboard operator authority comes from the serve session, not the server terminal or `ORBIT_OPERATOR`.
- [ORB-34922] — the press binding spec.
- [ORB-34960] — built stage 1 of the press binding: key, ticket, token, `orbit web open` and a gate that refuses nothing yet.
- [ORB-34962] — built stage 2 of the press binding: forward socket in `~/.orbit/run`, gate pass on `AuthenticatedForward`, and refusal before send instead of TCP write fallback.
- [ORB-34964] — built stage 3 of the press binding: Add a browser, the desktop app's ticket, and the gate refusing.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

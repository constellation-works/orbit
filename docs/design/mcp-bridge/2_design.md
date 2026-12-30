---
title: Orbit MCP — Design
owner: codex
created_date: 2026-07-16
updated_date: 2026-12-30
last_validated: 2026-12-30
status: Accepted
feature: mcp-bridge
doc_role: design
type: design
summary: Implemented v1 request flow for local MCP stdio, direct SSH stdio, and the TCP listener, with server-side resolution and one Core audit boundary.
tags: [mcp, ssh, remote-access, registry, audit]
paths: ["crates/orbit-mcp/**", "crates/orbit-registry/**", "crates/orbit-core/**", "crates/orbit-cli/src/command/mcp/**", "crates/orbit-tools/**"]
related_features: [host-registry, mcp-session-context]
---

# Orbit MCP — Design

## 1. Invariants

The v1 design rests on six invariants:

1. The accepting machine is authoritative for registry and runtime state.
2. A remote session is one direct SSH hop; no Orbit process relays it onward.
3. The client-side proxy is byte-transparent and does not inspect or filter
   MCP calls; its startup argv selects destination authority, as described in §4.
4. Each host-dispatched direct tool call enters Core's dispatch and audit
   boundary exactly once, including global discovery, unknown raw names, and
   server-resolution failures. Adapter-owned UI presentation calls may return
   open/empty-state or input-validation results locally; selected task and run
   reads delegate to the backing read tool through Core.
5. The destination serves the authority its argv requests. A forwarded caller
   label is self-asserted audit metadata and does not grant or restrict authority.
6. Direct local, remote, and socket calls use the same server implementation;
   federated mode is a separate mux that delivers to those destination servers.

## 2. Components

### `orbit-mcp`

The framing kernel owns MCP framing, advertised-name translation, structured
responses, canonical surface composition, per-call trace creation, server
identity context, and the TCP listener. The crate also owns the direct SSH
stdio proxy and the explicit federated mux.
Its `McpHost` boundary accepts canonical tool calls with a trusted session
context; runtime opening remains in `orbit-cli`, while Core enforces effective
capabilities and governed operations.

### `orbit-registry`

Owns persisted host identity and workspace-registry state. The accepting process
uses it to derive its own identity and resolve server-local workspaces.

### `orbit-cli`

Composes the concrete MCP host once and serves it over whichever transport was
asked for. It loads the accepting machine's registry, selects a workspace when
required, opens the corresponding runtime, and hands the operation to Core.

### `orbit-core`

Owns domain execution, sandbox validation, capability enforcement, governed
operation authorization, and invocation audit persistence. It is the single
execution boundary reached by direct local and remote calls after server-side
resolution.

### `orbit-tools`

Owns canonical builtin tool definitions. `orbit-mcp` composes those definitions
with its small machine-local discovery surface rather than redeclaring schemas.

## 3. Local request flow

The client starts `orbit mcp serve` and speaks MCP over the process's stdio.

1. The server resolves the global Orbit root, its own process identity, and the
   session authority its argv asked for. An SSH-originated session is resolved
   the same way as a local one [ORB-12564]; the forwarded caller label only
   marks the transport and names the calling machine.
2. MCP initialization may establish a workspace selector for the session.
3. Tool discovery returns the canonical composed surface.
4. For each `tools/call`, the adapter creates a fresh `trace_id` and combines it
   with server-established session context. Audit fields in tool input are not
   trusted context.
5. An unknown or unadvertised raw name enters Core's global audit seam and is
   recorded as denied without opening a workspace runtime.
6. A workspace-scoped call selects `workspace` from tool input first, then from
   MCP initialization metadata. Missing selection fails clearly.
7. The server resolves that selector against its own registry and opens that
   checkout's runtime.
8. The operation and its context enter Core once; Core enforces effective
   capabilities and returns or records the outcome at the same audit boundary.

Global tools do not require a workspace selector, but they still enter Core once.
Their server-local registry projection is supplied through Core's in-process
dispatch seam so discovery is audited like every other MCP call.

## 4. Remote and socket request flows

### Direct SSH stdio

A client may register the local command:

```text
orbit mcp serve --mode remote <ssh-host>
```

That process resolves its persisted machine ID when possible, falls back to
`host/local`, and starts the equivalent of:

```text
ssh -T <ssh-host> orbit mcp serve --remote-caller-machine-id <audit-label>
```

`-T` prevents PTY allocation. The SSH child inherits all three standard streams,
so the local proxy never sees or rewrites an MCP message. SSH handles transport,
host verification, encryption, and access to the remote shell.

The direct proxy and federated destination sessions share OpenSSH connections,
implemented by [ORB-15800].
Orbit supplies a generated `-F` config under `~/.orbit/ssh/` that includes
`~/.ssh/config` and `/etc/ssh/ssh_config` before setting `ControlMaster auto`,
`ControlPersist 60`, and a `ControlPath` based on OpenSSH's `%C` connection hash.
Explicit SSH settings take precedence. Set `ControlMaster no` and
`ControlPath none` to opt out of both creating and attaching to a master.
The user file is included by that tilde path rather than by its absolute path
with percent signs doubled. `ControlPath` has always expanded `%` tokens, so a
home directory containing `%` must be escaped there, but OpenSSH did not expand
those tokens in `Include` until 9.9. On Ubuntu 24.04's OpenSSH 9.6 an escaped
absolute include names a different path; the missing file is skipped and these
defaults, including the relative `%C` fallback, override an explicit opt-out.
`~` has expanded from `HOME` for as long as `Include` has existed.
The socket directory is owner-only (`0700`), and an idle master expires after
60 seconds. Each call still starts its own remote MCP process and handshakes;
only the authenticated SSH connection is shared.

Orbit's default socket pathname is at most 86 bytes, leaving room for OpenSSH's
[17-byte temporary socket suffix](https://github.com/openssh/openssh-portable/blob/master/mux.c)
and terminating NUL within the portable 104-byte limit. For longer home
paths, SSH starts in the socket directory and uses a relative `%C` pathname.
In that case, relative paths in user SSH settings or local `Match exec` commands
resolve from that directory. Use absolute paths or `~` in those settings.
SSH config evaluation remains OpenSSH's, including `Host`, `Match`, and
`Include`; Orbit does not parse or cache the user's config. The web UI's
forwarding tunnels keep their own connection lifecycle.
Use absolute `Include` paths in the system config: the generated wrapper is
read as a user config, so relative includes are rooted in `~/.ssh`.

The remote `orbit mcp serve` process then follows the local request flow. It also
marks the session as `ssh-mcp` and reads the first field of `SSH_CONNECTION` as a
best-effort caller IP. The supplied machine label and the observed IP are audit
data; the session's authority comes from the argv the proxy composed, which
carries `--operator` when the proxy itself was started with it [ORB-12564].

If SSH cannot start or exits unsuccessfully, the proxy reports that transport
failure. It does not retry or replay tool calls because it cannot know whether a
request crossed the process boundary.

### TCP listener

```text
orbit mcp listen [ADDR] [--allow-non-loopback] [--role <ROLE>] [--toolset <TOOLSETS>]
```

The listener binds before it accepts, so the bind policy is applied and the
assigned address is known before any client can arrive. A non-loopback address is
refused unless the operator asked for it explicitly. After accept, only a peer
whose user id is the server's is admitted, and a different user is refused
before any message is read. A remote TCP peer has no local user id and is
refused. A browser page can send HTTP requests to loopback, so
the listener closes a connection unless its first byte is `{`. This check runs
before rmcp can skip HTTP headers and dispatch JSON-RPC lines in the body
([ORB-12929] closed that browser-originated request path).
rmcp's stream transport caps one incoming line at 16 MiB (`DEFAULT_MAX_LINE_LENGTH`
in rmcp 3.9) [ORB-21031]. A longer line is discarded and logged while the connection stays
open. The listener adds a stricter guard beneath rmcp: it fails the read and
closes the session once a single message exceeds 8 MiB
(`DEFAULT_MAX_MCP_MESSAGE_BYTES`), so a peer cannot grow a message
past that bound, and rmcp's discard path is never reached on this listener. The
pollable Unix stdio handover pump enforces the same 16 MiB line limit before
buffering or tracking a complete line; an oversized line closes that stdio
session, even if its newline has not arrived [ORB-21044]. The non-pollable stdio pump
(`pump_plain_lines`) enforces the same 16 MiB line limit and likewise closes
the session on overflow, even if its newline has not arrived, rather than
discarding the line so reading can continue [ORB-21371].

Each accepted connection is served on its own task with its own server instance.
That isolation is load-bearing rather than defensive. The adapter's session state
is written during `initialize`, so two clients sharing one instance would race on
the announced workspace selector, and the loser would receive a *successful*
response computed against the other client's workspace. Every session also mints
its own origin session id, since a listener-wide id would collapse concurrent
clients into one audit identity.

Past that framing check the session follows the direct local request flow: the
same host, the same workspace resolution, and the same single Core dispatch and
audit boundary. The listener adds no broker, checkout preflight, or placement
decision and makes no separate client-side capability or authorization check; it
serves agent authority only: a matching user id admits the session and does not
promote it to operator.

## 5. Direct v1 workspace authority

The direct v1 client selects only an SSH destination. It does not inspect a
checkout or a registry to decide where an operation belongs.

On the accepting server:

- `orbit.workspace.list` reads the machine-local registry and returns active
  logical workspaces with a checkout registered on that machine, including
  locally registered replicas. Discovery validates checkout roots against the
  filesystem in memory: a removed checkout is excluded immediately, without
  persisting its status to the registry ([ORB-17223] fixed stale discovery);
- workspace-scoped tools accept a stable workspace selector from the call or
  initialization metadata;
- the selector is resolved to a server-local checkout;
- the resolved runtime performs the same Core validation used by non-MCP entry
  points.

No client-side ownership, placement, capability, or authorization check is part
of correctness. UI checks may improve ergonomics, but they cannot establish
server authority.

## 6. Tool discovery and dispatch

`ServerMcpHost` combines the canonical definitions from `orbit-mcp`—builtin
definitions from `orbit-tools` and MCP-owned discovery definitions—with the
resolved plugin definitions. The combined list is sorted and validated before
advertisement. The same definitions drive advertised schemas and dispatch
lookup.

Each definition contains a schema and an `McpToolScope`, plus internal transport
`rules` (`McpToolRules`) and optional `input_schema` and `annotations`. Scope
controls only whether the server injects and resolves a workspace selector. It
does not encode caller capability, placement, or authorization.

Role and toolset selection filters the surface before listing and dispatch.
`--role` or `machine.mcp.role` selects the base toolsets; `--toolset` or
`machine.mcp.toolsets` adds to that selection, and an explicit `--toolset`
replaces `machine.mcp.toolsets` for that server. A managed run uses its
dispatch selection instead and consults neither host key [ORB-26959]. A local
server with neither a role nor extra toolsets serves the core profile.
`orbit mcp serve --mode remote` always resolves the client's selection
(defaulting to the default tier, or `operator` when `--operator` is set) and
forwards it with `--remote-surface` plus `--role`/`--toolset`, so the destination
ignores its host defaults and serves that exact selection [ORB-36174]. Only internal Orbit
SSH routes (the federated mux, a worker, or a drain route) invoking
`orbit mcp serve --remote-caller-machine-id ...` without `--remote-surface`,
`--role`, or `--toolset` serve every toolset for caller-side filtering
[ORB-20234] [ORB-21263]. Direct `tools/list` also hides governed tools
the session's caller authority cannot use, while Core continues to authorize
each call [ORB-19444]. Roles limit the MCP surface and never grant authority;
a call outside the selected toolsets returns `toolset_not_enabled`. The role
contract is in [federated-mcp's MCP roles spec](../federated-mcp/specs/mcp-roles.md).

The concrete server classifies known tools before opening a runtime. Known global
tools use Core's global in-process seam; known workspace tools use the resolved
runtime seam. Unknown and unadvertised raw names use the global seam and return
`tool_not_found`. Known tools and the unknown-name path cross Core exactly once,
so audit coverage does not depend on recognition or outcome. Unknown builtin
read names can carry a conservative recovery hint shared with CLI tool dispatch:
`get` or `list` may suggest `show` in the same namespace, and artifact listing
suggests task show's `field: "artifacts"` projection. Candidates must be active,
advertised builtins allowed on the agent surface and by the activity's tool
policy; runtime dispatch also filters disabled tools. Operator-only, inactive,
hidden and ungranted candidates never supply replacement hints. Ambiguous or
unmatched names point to `orbit tool list` or MCP `tools/list` instead. These
hints register no aliases and preserve the not-found code, original requested
name and audit failure classification.
[ORB-18559] implemented these recovery hints.
MCP not-found refusals for missing tasks and job runs include a next-step tool
or field without changing their stable error code [ORB-21937].

The adapter-owned UI
presentation entrypoints are a separate wrapper: opening the control center or
returning its no-selection state is handled locally, while a selected task or run
is read through the same Core-backed tool path.

## 7. Audit envelope

| Field | Source | V1 meaning |
|---|---|---|
| `trace_id` | MCP adapter, fresh per call | Correlates one invocation |
| `caller_machine_id` | Local server identity, or the SSH proxy's forwarded label | Audit correlation only |
| `caller_ip` | First field of `SSH_CONNECTION`, or the accepted peer address | Best-effort network observation |
| `process_machine_id` | Accepting machine registry | Machine executing the call |
| `process_machine_name` | Accepting machine registry | Executing host name; `process_host_id` is a legacy input alias |
| `transport` | Accepting server mode | `local` or `ssh-mcp`; a listener session is `local` |
| `effective_capabilities` | The accepting server's `--operator` argv, resolved once at start | Capabilities Core may enforce for this call |

The adapter prevents caller-supplied tool input from replacing trusted session
context. A forwarded caller label and caller IP are not credentials and are not
read as any part of an authorization decision.

## 8. Authorization boundary

For direct SSH sessions, the destination serves the authority the argv asks for,
exactly as it does locally [ORB-12564]. Orbit is a single-user tool and an SSH
login to a destination is ownership of it: anyone who can start
`orbit mcp serve --operator` there can equally set `ORBIT_OPERATOR=1` on any
other command, so a destination-side ceiling would only be a file the caller can
rewrite. The client decides — a proxy or mux started with `--operator`
propagates it, and one running as an agent never does.

Core enforces the resulting capabilities and governed operations after the
accepting server has resolved the session. A proxy or UI may not grant authority,
because either can be bypassed by reaching the server directly. The TCP listener
is the one place that ignores its process's authority and serves `agent` only:
a matching local user id is not the SSH login the argv rule rests on, so a
socket peer is not promoted to operator. Federated destinations additionally enforce the mux's
destination and checkout-class checks.

## 9. Separate web transport

`orbit-web` serves the HTTP UI and owns the local-forward SSH mechanism used by
that UI. MCP does not use that listener or tunnel. Sharing application state does
not require sharing transport code.

## 10. Verification

[`references/conformance-v1.yaml`](./references/conformance-v1.yaml) maps the
contract to source and focused tests. The important behavioral gates are:

- exact tool-surface snapshot;
- protocol and production MCP round trips;
- direct SSH command construction and inherited stdio;
- the listener bind policy, a loopback MCP round trip that shows the accepted
  peer's IP reaching the audit context, and an HTTP POST that is closed before
  any JSON-RPC body line is dispatched;
- server identity and SSH caller-IP parsing;
- discovery and unknown-name denial through one Core audit boundary; and
- crate dependency-direction checks.

## Task References

- [ORB-12564] made SSH destinations serve argv authority and removed caller authorization files.
- [ORB-12929] refused HTTP-framed requests before the listener can dispatch JSON-RPC bodies.
- [ORB-15800] added SSH connection reuse for direct and federated sessions.
- [ORB-17223] excluded removed checkouts from workspace discovery.
- [ORB-18559] added policy-filtered recovery hints for unknown builtin tool names.
- [ORB-19444] corrected the conformance contract for caller-filtered `tools/list`.
- [ORB-20234] added opt-in MCP toolsets and the structured refusal for disabled sets.
- [ORB-21031] aligned the MCP design with rmcp's 16 MiB incoming-line limit.
- [ORB-21044] closed pollable stdio sessions on oversized input lines.
- [ORB-21263] added named MCP roles over toolset selections.
- [ORB-21371] closed non-pollable stdio sessions on oversized input lines.
- [ORB-21937] added next-step guidance to MCP task and run not-found refusals.
- [ORB-26959] clarified that an explicit `--toolset` replaces the host toolset default and a managed run uses its dispatch selection.
- [ORB-36174] preserved remote MCP selections across host defaults via `--remote-surface`.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

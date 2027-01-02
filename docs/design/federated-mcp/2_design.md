---
title: Federated MCP — Design
owner: grok
created_date: 2026-08-23
updated_date: 2026-12-30
last_validated: 2026-12-30
status: Draft
feature: federated-mcp
doc_role: design
type: design
summary: "Federated MCP mux, selector, capability split, list schema and fail-closed routing, with V1 behavior left in mcp-bridge."
tags: [federated-mcp, mcp, host-registry, multi-host]
paths: ["crates/orbit-mcp/**", "crates/orbit-registry/**", "crates/orbit-core/**"]
related_features: [federated-mcp, host-registry, mcp-bridge, remote-access, mcp-session-context]
related_artifacts: [ORB-21171, ORB-14449, ORB-14448, ORB-11184, ORB-11044, ORB-11023, ORB-11016, ORB-11017, ORB-11015, ORB-11014, ORB-11013, ORB-11012, ORB-11011, ORB-11010, ORB-11009, ORB-11008]
---

# Federated MCP — Design

This document describes the federated MCP surface. Current v1 behavior — one chosen destination, byte-transparent direct SSH stdio, no Orbit process relaying onward — remains [mcp-bridge 2_design.md](../mcp-bridge/2_design.md) and is unchanged by `--mode remote`. The federated mux is a separate `--mode federated` server [ORB-11016]: list in [ORB-11014], routing in [ORB-11015]. The workspace policy came from [ORB-11008], was made implementable in [ORB-11009], reviewed in [ORB-11010], and sequenced for delivery by [ORB-11011].

The prescriptive invariants live in [specs/federated-workspace-mcp.md](./specs/federated-workspace-mcp.md). This file explains how those pieces fit.

## 1. Operator-configured remotes, implicit local destination

The shipped gateway is a mux in front of the accepting machine plus the SSH stdio remotes the operator registered with `orbit host add` in `~/.orbit/hosts.toml` ([host-registry host-commands](../host-registry/specs/host-commands.md), [ORB-14448]). The retired `~/.orbit/mcp-destinations.toml` fails host-registry loads with `host_file_conflict` whenever present; move it aside, re-register each `ssh` row with `orbit host add <ssh-target>`, then delete it. Local workspaces need no entry [ORB-11044]; a missing file or an empty `hosts` list is a useful local-only federated server. The host file refuses an entry naming this machine's `machine_id` [ORB-11013]. The mux does not:

- grow host-registry into a fleet inventory;
- auto-discover the owner checkout of a repository;
- place work, elect a leader, or pick a healthy substitute;
- detect or reject competing control-plane authorities (see §7).

Direct SSH stdio to one chosen host remains the v1 remote path and is unchanged by the mux. A caller that does not use the federated namespace never hits it.

## 2. Host-qualified selector

Every workspace-scoped federated call that supplies a workspace selector carries a **structured, caller-uninterpreted** host-qualified selector [ORB-11017]. Encoding `hm_<id>/ws_*` is normative. The token is addressing data. Callers copy the `selector` field from federated `orbit_workspace_list`; they must not parse it, construct it from `host_id`, or concatenate remembered identifiers. The gateway must not reinterpret it against its own local catalog. An id-only call to an id-routed task tool is the exception: it routes by task-id prefix to the host that holds the task.

The stable key is `machine_id` (`hm_…`), not renameable `host_id`. Example form: `hm_<id>/ws_orbit`. A display host name such as `orbit-linux/ws_orbit` is not a valid selector.

A token that is not uniquely host-qualified (a bare `ws_*`, including a v1 session-defaulted form) is `unknown_selector` before the mux opens a destination session. The shipped config, selector and routing-error contract is tracked by [ORB-11013]. The exceptions are a named **fan-out read** (§6.1), which without a host-qualified selector reads every in-scope destination instead, and `orbit.decision.raise` (§6.2), which routes by its task IDs or its `host`. Duplicate `machine_id` across configured destinations is config-load `ambiguous_destination`; a workspace selector itself never produces that error per call.

Federated `tools/list` advertises that callers copy `selector` from federated `orbit.workspace.list`. It does not present cwd, a registered name, or a bare `ws_*` as valid. The v1 id-only default for `orbit.task.show` does not apply in this namespace. Instead, an id-only call to an id-routed task tool routes by task-id prefix to the host that holds it ([host-registry host-routing](../host-registry/specs/host-routing.md), [ORB-14449]). A call that carries a selector is routed by that selector. `orbit mcp serve --mode federated` does not take `--workspace ws_*`. V1 bound sessions (`orbit mcp serve --workspace ws_orbit`) and the default v1 `tools/list` snapshot stay unchanged.

## 3. Capabilities mapped onto owner and replica

This feature does not invent a second ownership model. Host-registry already distinguishes:

- **owner checkout** — local checkout whose logical `owner_machine_id` equals this machine;
- **replica checkout** — local checkout that names another machine as the logical owner.

**The destination's local catalog role determines capability class** [ORB-11012]. List advertisement is a hint and may lag destination Core. Destination Core refusal is the correctness boundary; the gateway is not a second authorization layer.

| Catalog role | Classes held | Meaning |
|---|---|---|
| Owner checkout | `control_plane`. May also hold `execute` when that checkout runs locally; that second class is independent of the owner role and is not a refusal input. | Control-plane authority for that workspace's coordination |
| Replica checkout | `execute` | Execution binding only |

A workspace with absent `owner_machine_id` cannot advertise `control_plane`.

A destination Core that does not hold a class **refuses** tools of that class with a named error (`capability_refused`). The gateway may advertise the destination's capabilities; it does not enforce by rewriting the destination or failing over to the owner.

Tool class is assigned by what the tool does, not by a per-tool registry field; one name match, `mcp_tool_class` in `orbit-mcp` `federated/capability.rs`, holds the assignment:

- task issuance, coordination-store writes, and task reads (`orbit_task_add`, `orbit.task.update`, `orbit.task.list`, `orbit.task.show`, …) → `control_plane`; so are the other owner-store answers: `orbit.search`, friction filing, auto-task tools, the internal drain and claim tools, and `orbit.workflow` actions `land`, `refresh` and `ship`
- fleet notices (`orbit.notice.post`, `orbit.notice.close`, and the workspace-scoped `orbit.notice.list` / `orbit.notice.show` reads) → `control_plane`: a notice lives in its home workspace's owner store, so a replica refuses with `capability_refused` and the gateway never redirects to the owner. The workspace-less `orbit.notice.list` is aggregated by the caller instead — one owner-local aggregate read (`all: true`) per owner machine, merged, deduplicated by id, ordered, then limited once, with each unreachable owner reported as `degraded` ([fleet-notices notice-federation](../fleet-notices/specs/notice-federation.md) [ORB-21214]).
- anything touching runs, logs, or scheduler state → `execute`
- discovery / list tools (`orbit_workspace_list`, …) → unclassified, not subject to `capability_refused`
- the operator attention feed (`orbit.attention`) → unclassified: each destination derives only the kinds its checkout role is authoritative for (an owner its task-level kinds, every host its own runs and health), so it is answerable everywhere and never refused with `capability_refused` ([operator-attention attention-federation](../operator-attention/specs/attention-federation.md#authority-per-host))

If a caller routes a `control_plane` tool to an execution-binding host, that destination refuses. The gateway must not silently send the call to the owner.

## 4. Split authority — "mutations" is not one blob

Routing changes where a call is delivered; it does not move authority.

- **Destination host** is authoritative for **runs, logs, and scheduler state** on that host.
- **Declared control-plane authority** is authoritative for **task issuance and the coordination store**. That store may later be cloud-offloaded; that is an open question, not a hidden replica protocol.

Do not lump those as one "mutations" blob. A replica can accept execute-class work against its own run/log/scheduler state and must still refuse control-plane task issuance.

`orbit_workspace_list` (federated) is an aggregate of live descriptors, not an aggregate task or store query.

## 5. Federated workspace list

Federated `orbit_workspace_list` is **session-unbound**: it must not require a workspace selector. It is a **new response shape**, not a compatible extension of v1 `orbit.workspace.list`.

v1 puts `machine_id` on the envelope (`{"machine_id", "workspaces":[…]}`) and filters to Active workspaces that are locally checked out. Federated list puts `machine_id` on **each descriptor** and does **not** inherit that filter. Configured workspaces on unreachable or inactive destinations are included, not omitted.

Each descriptor keeps today's v1 workspace fields (`id`, `name`, `ship_mode`, `owner_machine_id`, `git_remote`, `base_branch`, `status`, timestamps) plus:

- `selector` — structured, caller-uninterpreted host-qualified route token (`hm_<id>/ws_*`);
- `machine_name` — destination display identity (the local machine name, or the remote's configured SSH target);
- `machine_id` — destination stable identity;
- `reachability` — SSH/MCP reachability of the configured destination;
- `checkout_health` — repo-root presence at that destination, or `unknown` when it could not be probed;
- `capabilities` — classes the destination currently advertises for that workspace (a hint).
- `crews` or `crews_error` — the destination's crew projection, present only when the caller
  requests `include: ["crews"]`.

Do not overload one `health` field with both SSH reachability and repo-root presence. A down or unreachable host is **included** with an explicit unreachable/unhealthy projection, not omitted. Omission makes every later call a stale-route surprise.

## 6. Fail-closed routing

The gateway delivers a workspace-scoped call to the destination encoded in the selector. Routing decides on **live delivery**, not cached list health.

Caller-facing precedence when more than one class could apply:

`unknown_selector` → `ambiguous_destination` (config load) → `unreachable_destination` → `stale_route` → `unhealthy_checkout` → `tool_not_on_this_host` → `capability_refused`

- `unknown_selector` — token never valid, including a bare `ws_*`.
- `ambiguous_destination` — duplicate configured `machine_id` at config load, or a per-call `orbit.decision.raise` `host` value matching multiple destinations before delivery. A workspace selector itself cannot produce this error per call.
- `unreachable_destination` — configured destination does not answer. Unreachable wins over capability and stale because those are undecidable without the host.
- `stale_route` — destination configured; a live probe shows the workspace is absent.
- `unhealthy_checkout` — destination answers but the checkout is not usable.
- `tool_not_on_this_host` — destination identified; the tool is absent from its public surface
  for a reason other than the caller's session authorization. A governed tool omitted from
  `tools/list` only because this session cannot authorize it still reaches the destination's
  call-time guard, which returns its audited `capability_denied` refusal.
- `capability_refused` — destination holds the workspace but refuses the tool's class. Unclassified discovery/list tools are not subject to this error.

It must not fall back to a local workspace, another host with a matching `ws_*`, a default workspace, or a cached host-local runtime.

### 6.1 The named fan-out read

Two calls are named exceptions to "a workspace-scoped call needs a host-qualified selector". The first is `orbit.attention` [ORB-21171], described here; the second is `orbit.decision.raise` (§6.2). Called without one (no `workspace`, or registered names and `ws_*` ids rather than a copied selector), the mux does not answer `unknown_selector`. It sends **candidate reads** to every in-scope destination in parallel — the implicit local one plus every host in the host file, narrowed by the call's `host` — under one fixed 20-second outer deadline, and merges the answers itself. Each destination may receive multiple reads, one for each batch of up to 16 workspace IDs, within that same deadline. When no workspace is named and a destination lists none, it receives one `all: true` read:

- The hop carries `all: true`, or the workspaces that destination itself lists for the named ones, the item filters and `candidate_read: true`. It never carries `since` or `limit`; the mux sets `candidate_read` itself and refuses a caller-supplied one (`candidate_read_not_permitted`). A destination honours it only on a session whose `clientInfo.name` is `orbit-federated-mux`.
- Every merged item names its host, and the mux attaches the `selector` the destination lists for its workspace. Ordering, the delta cursor and the public limit are applied once, by the mux, after the merge.
- Every failure is visible. A destination that does not answer, answers late, answers under another `machine_id` than its pin, or lacks the tool becomes a `host_unhealthy` item and a `degraded` entry carrying its routing identity (`unreachable_destination` or `tool_not_on_this_host`). A reachable destination that refuses the input, including a workspace selector refusal, carries `attention_read_refused` instead. An unbound attention reader may open an active replica checkout; control-plane ownership is checked by each source, not required to open the reader. A body whose counts show a truncated page is `degraded` `response_truncated`.

This is a read, not a merge of state: nothing is written, nothing is cached between calls, no destination answers for another, and no item is presented without its host. On this tool, `host`, `all`, and `workspace` — including a host-qualified selector — are fleet scope: the mux fans out to the destinations `host` keeps, and an owner of a named workspace who was not one of them is `degraded` (`source_unavailable`) rather than an empty undegraded page. A session bound to one host-qualified workspace, with none of those arguments, still routes to that one destination. The fan-out exception covers exactly this tool; adding another such exception is a change to this section. See [operator-attention attention-federation](../operator-attention/specs/attention-federation.md) for per-destination batching and the empty-scope fallback.

### 6.2 Decision raise without a workspace selector

`orbit.decision.raise` is the second named exception [ORB-34927]. Without a `workspace` selector the mux routes it by what the call names, first match wins:

- **Task IDs.** The raise's `task_id`, and the task IDs its acts name, route by task-ID prefix to the host that holds them ([host-routing](../host-registry/specs/host-routing.md)). They must all sit on one host, and a `host` that names a different host is refused as `invalid_input`.
- **`host`.** Otherwise a `host` routes the call to that one destination. It takes a case-insensitive host or display name, or an exact `machine_id`, resolved against the configured destinations. A value matching multiple destinations is refused as `ambiguous_destination` before delivery; a value matching none is refused as `unknown_host`. The mux rewrites the resolved `host` to that destination's `machine_id` before delivery.
- **Neither.** A session bound to a workspace routes by that workspace. Otherwise a raise with `acts` runs on the accepting machine, and a raise without `acts` must carry a task ID. A taskless act raise from a session bound to a replica workspace still routes to that host, but the mux omits the ambient workspace argument so the destination resolves `decision.host_workspace` instead of the replica checkout [ORB-35761].

A `workspace` selector routes the call by its `machine_id`; a `host` that names another machine is refused as `invalid_input`. The workspace selector itself cannot produce per-call `ambiguous_destination`, but an accompanying `host` is resolved separately and can produce that error.

### Delivery budget and post-dispatch ambiguity

The precedence above covers everything decidable **before** the destination sees the call. Two rules cover what happens after [ORB-11023].

**Two budgets, not one.** SSH setup, the MCP handshake, discovery, and `tools/list` share one probe budget, because a caller cannot tell those phases apart. The routed `tools/call` gets its own, larger budget, stamped when its request is written. A single session-wide deadline would spend the tool's execution time on the round trips that merely chose the destination, and would cap every routed tool — including `orbit.command.exec` and `orbit.workflow` action `ship` — at whatever classification left over.

Destination sessions reuse the direct proxy's [SSH connection defaults](../mcp-bridge/2_design.md#direct-ssh-stdio): private hashed control sockets and a 60-second idle master, with native user SSH settings taking precedence. A routed call also reuses the MCP session itself: after an intact answer, the `ssh` child and the remote `orbit mcp serve` it started are parked — at most one per destination, whatever its SSH argv and handshake binding — for the same 60 seconds, and the next matching call checks it out exclusively after a bounded `ping` health check instead of spawning and initializing a new one [ORB-24377], re-landed with the reuse health check and per-destination parking by [ORB-24631]. Discovery, identity confirmation, `tools/list` and both request budgets still run per call, so this shares the transport without caching destination health or replaying a call. A session whose last answer was lost (`outcome_unknown`), that was refused before dispatch, or that still has anything unread is closed, never parked; a parked session that fails its health check or this call's discovery is discarded and replaced by a fresh one before anything is dispatched. Opening any fresh session to a destination — a differently-shaped routed call or a listing — first closes the session parked for it, so an idle parked runtime never holds the destination's runtime lock against the fresh one. Listing (`orbit.workspace.list`, `orbit host list`) always opens fresh sessions. See [the decision](./4_decisions.md#routed-calls-reuse-the-transport-never-what-a-destination-said).

**A lost answer after dispatch is `outcome_unknown`, not `unreachable_destination`.** Once the request is on the wire the destination may have run and committed it, and killing the SSH child does not undo remote work. `unreachable_destination` means a delivery miss, which invites a retry; retrying a possibly-committed `orbit.task.add` or `orbit.workflow` action `ship` duplicates it. A loss *before* the request is written — including a failed write — is still `unreachable_destination`, because nothing was delivered. `outcome_unknown` is a post-dispatch outcome and does not enter the precedence ladder.

A routed reply without usable `structuredContent` is also an unusable answer: `result: null`, `{}`, or missing/null `structuredContent` produce `outcome_unknown` because the destination may have committed the call. The mux does not automatically replay it.

**Each budget covers the write as well as the answer.** A destination that stops draining stdin, or a stalled transport, would otherwise hold a large request's write forever, with the deadline consulted only afterwards. A write still blocked at its deadline kills the session so the write ends; it is `unreachable_destination` when the request line provably never fully left, and otherwise — for a routed `tools/call` — `outcome_unknown`. The deadline is also checked before each queued message is read, so a destination streaming unrelated messages cannot keep a read alive past it.

**Peer requests are handled before response correlation.** Each peer chooses its own request IDs, so a destination's `ping` can use the same ID as the mux's outstanding call. The mux answers `ping` with an empty result, preserving string, numeric, and null IDs, and rejects unsupported methods with JSON-RPC `-32601` because it advertises no optional client capabilities. Notifications and unrelated replies do not complete a call; a matching response must carry JSON-RPC `2.0` and exactly one of `result` or `error`. Reading peer traffic and writing peer replies share the original absolute deadline. A failure to answer a peer after tool dispatch retains `outcome_unknown`.

## 7. Operator-configured control-plane uniqueness

A single control-plane per repository is an operator configuration responsibility, not a mux invariant. The mux does not check it. The would-be signal is matching `git_remote` across destinations with differing `owner_machine_id`. Independently inited checkouts have different `ws_*`, so the mux cannot observe the collision without fleet discovery. A violation surfaces as two independent control planes, not an error.

## 8. Relationship to v1 MCP

v1 local stdio, direct SSH stdio, and `orbit mcp listen` stay as specified in mcp-bridge. The mux is an explicit exception to v1 "byte-transparent / no Orbit process relays onward", **for the federated namespace only**. Automatic owner discovery, replication, relays-as-product, and fleet placement stay out. See [mcp-bridge 3_vision.md §5](../mcp-bridge/3_vision.md).

Role and toolset selection is applied at the mux, filtering the same MCP
surface on every local and remote destination. It limits what is listed and
dispatched; it does not grant caller authority or change the destination's
checkout capability checks [ORB-21263]. See the [MCP roles spec](./specs/mcp-roles.md).

## 9. Concerns & Honest Limitations

- v1 `--mode remote` keeps its byte-transparent relay; federated list and routing live only in `--mode federated`. Its argv carries the surface selection ([roles](./specs/mcp-roles.md#remote-and-federated)).
- The mux performs no placement and does not detect competing Owner declarations. Those remain operator configuration responsibilities.
- Availability is bounded by the chosen destination. Callers must handle visible routing failures; there is no transparent substitute result. The fan-out read (§6.1) is no exception: a destination it cannot read is reported as an item and a `degraded` entry, never answered from another host.
- Task reads remain owner-only because the coordination store is owner-authoritative. Use the owner selector for `orbit.task.list` and `orbit.task.show`; a replica selector receives `capability_refused`.
- Including unreachable hosts makes the list honest and larger; clients must read reachability rather than treating presence as liveness.
- Capability advertisement can lag destination Core. The destination refuse is the correctness boundary; the gateway is not a second authorization layer.
- Session authority (`agent` / `operator`) is resolved from argv at server start, for a remote-originated session exactly as for a local one [ORB-12564]. A federated or remote-proxy client started with `--operator` emits `orbit mcp serve --operator --remote-caller-machine-id <id>` for every destination it opens, and the destination serves that authority: Orbit is a single-user tool, and an SSH login to a destination is ownership of it, so a second authorization statement on the far side would sit in a file the caller can rewrite. This is a different axis from the capability classes above; a call must clear both, and those classes stay destination-derived because they describe the *checkout*. The caller-side guard is the one that matters: a client that declares itself an agent (managed run, agent envelope) never propagates `--operator`, and `child_env` strips `ORBIT_OPERATOR` from agent children. `--remote-caller-machine-id` is a caller-chosen label: its presence marks the transport as `ssh-mcp`, it names the machine in audit rows, and it selects the remote drain receipt namespace and claim bind/settle machine fence. The journal compares it with the admitted execution machine, bound run and phase; an initialize worker binding must name the same execution machine. It grants no capability and authenticates no machine. Local account access and SSH login are already owner access in this single-user model, so the fence prevents mixed attempts among cooperating executors; a caller able to start the server can choose another label, including locally from a managed agent context. A leftover `~/.orbit/mcp-callers.toml` or `~/.orbit/mcp-ssh-acceptance/` is inert and is neither warned about nor reported. See [the decision](./4_decisions.md#an-ssh-login-to-a-destination-is-ownership-of-it). The removed caller-authorization spec is in git history.
- Transport authentication, selector expiry, health freshness, and cloud coordination-store details are deliberately unresolved. See [3_vision.md](./3_vision.md). Probe cadence stays a vision open question; it does not change live-delivery error precedence.
- Mixed Orbit versions across destinations can advertise different surfaces; `tool_not_on_this_host` and `capability_refused` must remain distinguishable from "the mux is confused." Before delivery, the mux checks each argument against the destination's advertised schema when that tool surface is advertised, and refuses an undeclared argument as `tool_not_on_this_host`, naming it. A governed tool omitted from advertisement only because this caller lacks authorization has no advertised schema to check, so the mux forwards the call to the destination's audited capability refusal. Exempt from argument checking are the mux's own routing keys (`workspace`, `model`, a family's `action`), the transport wrapper keys the protocol ignores (`_meta`, `task_list_compact`), the host-owned worker projection fields in the next bullet, and the path-free `artifacts` payload of an `orbit.task.artifact` put, which the destination's handler checks. Outside that projection list the mux keeps no per-tool argument list, so a destination's own `invalid_input` stays a refusal of a value, never of an argument it predates.
- Host-owned worker projections are the one authenticated argument exception ([ORB-31790]). The markers `_worker_read`, `_worker_update` and `_worker_steering` carry the projection's fields, not the public schema's, so the mux passes them through and the destination authenticates them. The projection's own fields are exempt only for `orbit.task.show` from a host-bound worker session (`worker_host_call` with a `worker_invocation` binding), and only the fields the `_worker_read` value names: `task_metadata` → `metadata_page`; `comments` → `pilot_artifacts`; `terminal_transitions` and `defect_filings` → `since`; `tags` → `tags`; `call_state` → `key`; `search` → `query` and `tags`; `filtered` → `status`, `priority`, `parent_id`, `job_run_id`, `external_ref` and `has_external_ref_system`. At the forwarding route, `OwnerRoute::call` binds the invocation to the worker session with `OwnerRoute::bind_session` before its coordinator call (orbit-runtime `stored/task_access/owner.rs`). Routed calls reach it through `ClaimOwner::call` or `Run::route_worker_tool`, which check the input with `check_routed_call` and then delegate. The host-owned `task_metadata` read reaches it without either: `OwnerRead::request` sends the projection to `OwnerRoute::read`, which opens a host-owned session (`worker_host_call: true`) and invokes `OwnerRoute::call` itself, so the binding is applied there rather than in `ClaimOwner::call`. At the destination, when `initialize` carries a worker binding, `OrbitToolServer::apply_initialize` (orbit-mcp `adapter/dispatch.rs`) requires SSH-MCP transport, validates the binding's execution machine ID against the SSH caller-machine label, and rejects a conflicting session binding. Every worker route, projections included, passes the gate in `worker_tools::execute` (orbit-core `adapter/tool_host/worker_tools.rs`) before dispatch: it refuses `_worker_*` keys from a session that is not host-bound (`check_worker_host_input`), and for a bound session checks that the destination machine and workspace match the binding's owner machine and workspace (`worker owner destination mismatch`). The `task_metadata` projection is then answered by `worker_read` through `owner_task_metadata_page`. A page that names `ids` comes from the settled snapshot, outside the commit boundary and without recovery; a whole scan keeps the coordinated read section. The host-bound session is the hidden `--worker-host` launch that the runtime SSH route selects. Undeclared siblings are still checked: an unknown argument beside `metadata_page`, `metadata_page` under `_worker_read: tags`, `metadata_page` from a session that is not host-bound, or an arbitrary `_`-prefixed key such as `_unrelated` is refused as `tool_not_on_this_host` before delivery.
- Two destinations that each declare Owner for the same `git_remote` are a configuration mistake the mux will serve as two control planes.

## Task References

- [ORB-11008] — recorded the federated multi-host MCP policy
- [ORB-11009] — specified the implementable mux contract (PR #1139)
- [ORB-11010] — closed the PR #1139 review contract holes in this folder
- [ORB-11011] — sequenced the shipped federated MCP mux
- [ORB-11012] — mapped destination checkout role to `capability_refused`
- [ORB-11013] — implemented destination config, selectors, and routing errors
- [ORB-11014] — federated `orbit.workspace.list`
- [ORB-11015] — fail-closed routing of host-qualified selectors
- [ORB-11016] — registered the federated serve path and aligned current docs
- [ORB-11017] — federated workspace param is the host-qualified selector
- [ORB-11023] — routed delivery gets its own budget; a lost answer after
  dispatch is `outcome_unknown`
- [ORB-11044] — implicit local membership: local workspaces listed and routed without SSH
- [ORB-12564] — `--operator` propagates into every destination the client opens
- [ORB-14448] — host file and `orbit host` commands (specified in host-registry)
- [ORB-14449] — task-prefix routing and `--host` (host-registry)
- [ORB-21214] — fleet-notice tools classified `control_plane`; workspace-less notice list aggregated per owner
- [ORB-21171] — named `orbit.attention` the fan-out read: unclassified, candidate reads to every destination, merged once
- [ORB-21263] — filtered the federated MCP surface through a shared role and toolset selection
- [ORB-24377] — parked one idle SSH MCP session per destination and reused it across routed calls
- [ORB-24631] — re-landed that session pool with a bounded `ping` reuse check and one parked session per destination
- [ORB-31790] — let host-bound worker projection fields cross the argument gate; the mux exempts only the named fields and the destination authenticates them
- [ORB-34927] — operator acts stage 2: `orbit.decision.raise` raises an act with no task, the second named exception to the selector rule
- [ORB-35761] — kept taskless act raises from a replica-bound session off the replica checkout, so the destination resolves `decision.host_workspace`

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

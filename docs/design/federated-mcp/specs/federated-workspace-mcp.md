---
type: design
summary: "Spec: Federated workspace MCP mux, selector, capabilities, list schema, and fail-closed routing"
last_validated: 2026-12-30
title: Spec — Federated workspace MCP
owner: grok
status: Draft
feature: federated-mcp
tags: [federated-mcp, mcp, spec]
related_features: [federated-mcp, host-registry, mcp-bridge]
related_artifacts: [ORB-21171, ORB-14449, ORB-14448, ORB-11044, ORB-11023, ORB-11017, ORB-11015, ORB-11014, ORB-11013, ORB-11010, ORB-11009, ORB-11008]
created_date: 2026-08-23
---

# Spec: Federated workspace MCP

The federated MCP surface is a **mux of operator-configured destinations**. It presents one caller-facing MCP namespace, lists every configured destination's workspaces as live descriptors, and routes a structured, caller-uninterpreted host-qualified selector to the encoded destination. It is **not** a host-registry evolution, **not** a fleet inventory, and **not** automatic owner discovery. Direct SSH stdio to one chosen host remains v1. The federated list is implemented in [ORB-11014]; fail-closed routing of copied `hm_*/ws_*` selectors is implemented in [ORB-11015]; federated `tools/list` workspace-param advertisement and `orbit.task.show` requiring that selector are implemented in [ORB-11017].

## Why This Exists

Without this contract, an implementation will key selectors on renameable `host_id`, invent a second ownership model, lump runs and task issuance as one "mutations" blob, omit down hosts from the list, or violate mcp-bridge's no-relay rule (or ship a mux the corpus still forbids). [ORB-11008] recorded the policy; [ORB-11009] (PR #1139) opened this spec; [ORB-11010] closes the contract holes that review named.

## Mux, not fleet registry

1. Remote destinations are operator-configured SSH remotes. The gateway does not register, retire, or enumerate a fleet of machines as host-registry records. [ORB-14448] provides `orbit host add`, which registers them in the host-registry host file ([host-commands](../../host-registry/specs/host-commands.md)); the gateway reads that file and does not manage its entries.
2. The accepting machine is an implicit local destination, using its existing stable `machine_id` and workspace registry. That is this host's own membership, not fleet discovery.
3. The gateway does not auto-discover the owner checkout of a repository and does not perform placement.
4. The gateway must not reinterpret a selector against its own local catalog. A copied `hm_*/ws_*` selector is delivered to the destination encoded in the token: the local in-process host when that destination is this machine, otherwise the configured SSH remote.
5. A caller that chooses one host and speaks v1 MCP (local stdio, direct SSH stdio, or `orbit mcp listen`) never enters this mux.

## Destination membership file

Remote federated membership is the machine-global host file `~/.orbit/hosts.toml`, written by `orbit host add` and owned by host-registry ([host-commands](../../host-registry/specs/host-commands.md), [ORB-14448]). It is not part of workspace `config.toml` or `workspaces.json`. Each entry supplies the `ssh` target and `machine_id` the mux routes by; its `name` is a host-registry field the mux reads for display and to resolve a `host` argument of `orbit.attention` and `orbit.decision.raise`, never to route a selector, and `task_prefix` builds the task-ID routing table the mux uses for id-only task calls. Local workspaces require no entry: federated serve always includes the accepting machine. A missing file or an empty `hosts` list is a valid local-only configuration.

```toml
schema_version = 1

[[hosts]]
name = "orbit-linux"
machine_id = "hm_alpha"
ssh = "orbit-linux"
task_prefix = "AL"
```

The host file is validated at config load, before the gateway advertises tools or accepts any `tools/call`: a duplicate `machine_id` makes the whole file invalid with `ambiguous_destination`, and every other host-file invariant fails closed with its own code: `host_name_conflict` (duplicate name), `task_prefix_conflict` (duplicate prefix), `host_is_local` (an entry naming this machine), or `invalid_input` (malformed SSH target or identity field).

The retired `~/.orbit/mcp-destinations.toml` is never parsed. Its presence,
alone or beside `hosts.toml`, fails every host-registry load with
`host_file_conflict`, naming the file and the remedy. Move it aside, run
`orbit host add <ssh-target>` for each `ssh` row, then delete the moved file.
The JSON keys `legacy` on rows and lists remain constant `false`, and mutation
results retain `migrated: []`; no mutation reports action `migrated`.

## Selector identity

1. The machine-qualified selector is **structured, caller-uninterpreted**. Encoding `hm_<id>/ws_*` is normative (example: `hm_<id>/ws_orbit`). The stable key is `machine_id` (`hm_…`), not the renameable `machine.name`.
2. Callers must not parse the token and must not construct it from `machine.name` or by concatenating remembered identifiers. The only caller-facing way to obtain a selector is to copy the `selector` field from federated `orbit_workspace_list`.
3. Display names such as `orbit-linux/ws_orbit` are not selectors.
4. The selector is addressing data, not a path, URL, logical-only workspace ID, or authorization credential. Possession of a selector is not authorization.
5. Every workspace-scoped federated tool accepts the selector. The gateway routes that call to the encoded destination. Federated `tools/list` advertises that callers must copy `selector` from federated `orbit.workspace.list` and must not treat cwd, a registered name, or a bare `ws_*` as valid. Federated `orbit.task.show` does not inherit the v1 id-only default. Amendment ([ORB-14449]): an id-only call to an id-routed task tool is delivered to the host its task-id prefix names ([host-routing](../../host-registry/specs/host-routing.md)), and its schema marks `workspace` optional. A call that carries a selector is routed by that selector.
6. A token that is not uniquely host-qualified (a bare `ws_*`, a display host name, a v1 session-defaulted `ws_*`, or any other form that does not match the normative encoding) is `unknown_selector` **before forwarding**, not `ambiguous_destination`. The exceptions are the named fan-out read in [Fan-out read](#fan-out-read) and `orbit.decision.raise`, which routes by its task IDs or `host` as described in [Decision raise without a selector](#decision-raise-without-a-selector).
7. Duplicate `machine_id` across configured destinations is a **config-load** `ambiguous_destination`. The mux must not treat that collision as a per-call routing outcome.
8. Federated serve does not take `--workspace ws_*`. A bound session, if any, may only hold a host-qualified selector. v1 `orbit mcp serve --workspace` and the v1 `tools/list` snapshot stay unchanged.

## Decision raise without a selector

`orbit.decision.raise` is the second named exception to the host-qualified selector rule. Without a `workspace` selector the mux routes it by what the call names, first match wins:

1. **Task IDs.** The raise's `task_id` and the task IDs its acts name route by task-ID prefix to the host that holds them. They must all sit on one host; a `host` naming another host is refused as `invalid_input`.
2. **`host`.** Otherwise `host` routes the call to that one destination. It takes a case-insensitive host or display name, or an exact `machine_id`. A host value matching multiple destinations returns `ambiguous_destination` before delivery. An unmatched value returns `unknown_host`. The mux rewrites the resolved `host` to the destination's `machine_id` before delivery.
3. **Neither.** A session bound to a workspace routes by that workspace. Otherwise a raise with `acts` runs on the accepting machine, and a raise without `acts` must carry a task ID. A taskless act raise from a session bound to a replica workspace still routes to that host, but the mux omits the ambient workspace argument so the destination resolves `decision.host_workspace` instead of the replica checkout [ORB-35761].

A `workspace` selector routes the call by its `machine_id`; a `host` naming another machine is refused as `invalid_input`. The workspace selector itself cannot produce per-call `ambiguous_destination`, but an accompanying `host` is resolved separately and can produce that error.

## Tool classes

Capability class is assigned by **what the tool does**, not by a per-tool registry field and not by naming `orbit_task_add` alone.

| Class | Rule | Examples (not an exhaustive registry) |
|---|---|---|
| `control_plane` | Task issuance and coordination-store writes | `orbit_task_add`, `orbit.task.update` |
| `execute` | Anything that touches runs, logs, or scheduler state | job-run inspect/cancel, log read, routine/scheduler mutations |
| unclassified | Discovery and list tools, and the fan-out read whose destinations each derive only what they are authoritative for | `orbit_workspace_list` (federated), `orbit_attention`, other list/discovery tools |

Unclassified tools are **not** subject to `capability_refused`. A destination may still fail them for other routing classes (`unknown_selector`, `unreachable_destination`, `tool_not_on_this_host`, and so on).

## Capabilities vs checkout roles

Capabilities distinguish at least `control_plane` and `execute`. They map onto existing host-registry catalog roles; do not invent a parallel ownership vocabulary.

**The destination's local catalog role determines capability class.** Federated-list advertisement is a hint and may lag the destination. Destination Core refusal remains the correctness boundary. The gateway does **not** enforce by rewriting the destination, and "typically also `execute`" is not a refusal input.

| Catalog role (v1) | Classes the destination holds | Destination Core |
|---|---|---|
| Owner checkout | `control_plane`. May also hold `execute` when that checkout runs locally; that second class is independent of the owner role. | Control-plane authority for that workspace's coordination. Refuses `execute`-class tools only when it does not hold `execute` (for example a future control-plane-only store). |
| Replica checkout | `execute` | Execution binding. Refuses `control_plane` tools. |

A workspace whose logical record has absent `owner_machine_id` (`Option` on `Workspace` in `crates/orbit-types/src/workspace/registry.rs`) **cannot advertise `control_plane`**. Standalone registries that predate host identity may omit the field; they are not a control-plane authority.

1. Destination-host Core **refuses the other class** with named error `capability_refused`.
2. The gateway may advertise capabilities. Advertisement is not authorization and is not a second enforcement layer.
3. If a caller routes a `control_plane` tool (`orbit_task_add`, `orbit.task.update`, or any other coordination-store write) to an execution-binding host, the destination refuses with `capability_refused`. The gateway **must not** silently send it to the owner. No implicit failover.

## Split authority ("mutations" is not one blob)

Routing delivers a call; it does not move authority.

| Concern | Authority |
|---|---|
| Runs, logs, scheduler state | **Destination host** that received the call |
| Task issuance and the coordination store | **Declared control-plane authority** for that workspace (the owner checkout today; may later be cloud-offloaded) |

Do not specify a single "mutations" permission that covers both columns. A replica may accept execute-class work against its own runs/logs/scheduler and must still refuse task issuance.

Federated `orbit_workspace_list` is an aggregate of live descriptors, not an aggregate task or store query.

## Fan-out read

`orbit.attention` is the one **fan-out read** [ORB-21171]. A call without a host-qualified selector is not `unknown_selector`; the mux:

1. enumerates the implicit local destination and every host-file destination, narrowed by the call's `host` (a value naming no destination is an error), and skips peers the accepting machine has acknowledged offline;
2. reads each destination in parallel under the one fixed 20-second outer deadline for the whole fan-out, one `tools/call` of `orbit.attention` per batch of up to 16 in-scope workspaces from that destination's live snapshot — the active ones when no workspace was named, else that destination's `ws_*` ids for the named workspaces — sequential batch after batch on each destination, each carrying its batch, the item filters and `candidate_read: true`, and never `since` or `limit`. When no workspace is named and the snapshot lists no active workspace, the destination gets one `all: true` read instead; a destination that lists none of the named workspaces is out of scope and gets no read. An older destination that rejects the unknown `candidate_read` field is retried with public arguments. A refused multi-workspace batch is split within the same deadline so the available members still deliver alongside the `attention_read_refused` diagnostic, and whatever a destination delivered before the deadline or before a failure is kept and merged;
3. refuses a caller-supplied `candidate_read` with `candidate_read_not_permitted` before any hop. Destinations honour the field only on a session whose `clientInfo.name` is `orbit-federated-mux`; that self-reported name keeps ordinary clients on the public page size and is not authentication;
4. turns each destination it cannot read into a `host_unhealthy` item (severity `critical` when it owns an in-scope workspace, else `high`) plus a `degraded` entry whose code is its routing identity: `unreachable_destination` for no answer, an answer past the deadline or a `machine_id` that differs from the pin, `tool_not_on_this_host` for a binary without the tool; a reachable destination that refuses the read's input (such as a workspace selector refusal) carries `attention_read_refused` instead and keeps its `reachability` `reachable`;
5. merges the remaining items, attributes each to its host, attaches the `selector` the destination lists, and applies ordering, the delta cursor and the public limit once.

On this tool, `host`, `all`, and `workspace` — including a host-qualified selector — are fleet scope, narrowed by `host`. The mux reports an unread owner of a named workspace as `degraded` (`source_unavailable`) or, with an active offline mark, in `acknowledged`. A session bound to one host-qualified workspace, with none of those arguments, still routes to that one destination while it has no active mark. The read writes nothing, caches nothing, and never substitutes one host's answer for another's, so it is consistent with the non-goals below. The full contract is [operator-attention attention-federation](../../operator-attention/specs/attention-federation.md).

## Single control-plane per repository is operator configuration

A single control-plane per repository is an **operator configuration responsibility**, not a mux invariant. The mux does **not** detect competing owners and does **not** raise an error when two destinations each declare Owner.

The would-be signal is matching `git_remote` across destinations with differing `owner_machine_id`. Independently inited checkouts also have different `ws_*`, so the mux cannot observe the collision without the fleet discovery this design forbids. A violation surfaces as **two independent control planes**, not as a routing or config error.

## Federated `orbit_workspace_list`

Federated `orbit_workspace_list` is a **new session-unbound response shape**, not a compatible extension of v1 `orbit.workspace.list`.

Implemented in [ORB-11014] as `orbit mcp serve --mode federated`
(`crates/orbit-mcp/src/federated/`), with implicit local membership in
[ORB-11044]. Remote membership is loaded once at startup from the host file
(`hosts.toml`); the accepting machine is always prepended. Every list call then probes
each destination live — local in-process, remotes over the v1 SSH argv — and
caches nothing. The response envelope is `{"workspaces": [...]}` — no envelope
`machine_id`. After [ORB-11015] the mux advertises the canonical MCP tool
surface. This list stays session-unbound and answered by the mux. A call with a
copied selector is delivered to its encoded destination; an id-only call to an
id-routed task tool follows the task-id-prefix route described above.

v1 (`crates/orbit-mcp/src/remote/discovery.rs`) returns `{"machine_id": "hm_…", "workspaces": […]}` with `machine_id` on the **envelope**, and filters to `Active` workspaces that are locally checked out on the accepting machine.

Each destination validates checkout roots against its filesystem on every
list call without persisting status changes. A removed checkout is excluded
from the v1 list; the federated destination envelope retains its row with
`status: invalid`, which the mux projects as `checkout_health: invalid`.
Restoring the checkout makes it active on the next discovery call.

Federated list does **not** inherit that envelope or that filter:

1. **Session-unbound.** The tool must not require a workspace selector. Session/initialize workspace metadata is not an input and not a filter.
2. **`machine_id` on each descriptor**, not on the envelope. Each descriptor keeps today's v1 workspace fields (`id`, `name`, `ship_mode`, `owner_machine_id`, `git_remote`, `base_branch`, `status`, `created_at`, `updated_at`) and adds:

   When present, `git_remote` passes through the shared `redact_git_remote` projection, as in `orbit workspace show`. Both local and federated destination envelopes apply it, and the accepting mux applies it again when building a descriptor so credentials from an older destination are never relayed. Optional fields retain their existing presence rules; the stored workspace record is unchanged.

   | Field | Meaning |
   |---|---|
   | `selector` | Structured, caller-uninterpreted host-qualified route token (`hm_<id>/ws_*`). Copy this field; do not parse it. |
   | `machine_name` | Destination display identity (renameable `machine.name`; display only) |
   | `machine_id` | Destination stable identity (`hm_…`) |
   | `reachability` | Whether the configured destination answers: `reachable` or `unreachable` |
   | `checkout_health` | Repo-root presence at that destination: `active`, `invalid`, or `unknown` if the host cannot be probed |
   | `capabilities` | Classes the destination currently **advertises** for that workspace (a hint; see Capabilities vs checkout roles) |

   `machine_name` is the accepting machine's `machine.name` for the implicit local destination. For configured remotes it is the operator's `ssh` target. Since [ORB-14448] the discovery envelope also carries the destination's own `machine_name`, but the mux still attributes the configured target, so a list row never changes with what a remote reports about itself. [ORB-12725] renamed this key from `host`, retiring *host* for the machine sense across Orbit.

   The federated-only keys are exactly `selector`, `machine_name`, `machine_id`, `reachability`, `checkout_health`, and `capabilities`. `capabilities` is an array whose values are `control_plane` and/or `execute`. These names are protocol keys; implementations must not substitute a combined `health` key or the prose labels used to describe them.

3. **Do not overload one `health` field** with SSH/MCP reachability and repo-root presence.
4. **Include unreachable and inactive destinations.** Configured workspaces on unreachable or inactive destinations are included, not omitted. A down destination appears with an explicit unreachable (and, if checkout cannot be probed, unknown/unhealthy) projection. Omission makes every later call a stale-route surprise.

   Every configured destination therefore contributes at least one row. A destination that fails, times out, or answers under a `machine_id` other than its config pin yields one row with `reachability=unreachable`, `checkout_health=unknown`, `selector=null`, and no v1 workspace fields — there is no observed workspace to name, and inventing one would let a caller address a route that was never seen. A destination that answers with no workspaces yields the same row shape with `reachability=reachable`, which is a different fact from silence.
5. v1 `orbit.workspace.list` on a single accepting machine is unchanged: it remains machine-local, envelope-keyed, and Active-and-locally-checked-out, and is documented in mcp-bridge / host-registry current-behavior docs.

## Fail-closed routing

The gateway delivers a workspace-scoped federated call to the destination encoded in the selector. It does not fall back to a local workspace, another host with a matching `ws_*`, a default workspace, or a cached host-local runtime.

Routing decides on **live delivery**, not cached list health. Probe cadence and list freshness remain a vision open question; they do not change which error a live call returns.

| Class | Error identity | When |
|---|---|---|
| unknown | `unknown_selector` | Token never valid: it does not uniquely name a configured destination+workspace, including a token that is not uniquely host-qualified (bare `ws_*`) |
| ambiguous | `ambiguous_destination` | Duplicate configured `machine_id` at **config load**, or a per-call `orbit.decision.raise` `host` value matching multiple destinations before delivery. A workspace selector itself cannot produce this error per call. |
| unreachable | `unreachable_destination` | Configured destination does not answer, up to and including a `tools/call` request that could not be written |
| stale-route | `stale_route` | Destination is configured; a live probe shows that workspace is absent |
| unhealthy | `unhealthy_checkout` | Destination answers but the checkout is not usable (repo-root missing / invalid) |
| tool not advertised | `tool_not_on_this_host` | Destination is identified; the tool is not on that host's advertised surface |
| capability refuse | `capability_refused` | Destination Core holds the workspace but refuses the tool's capability class |

`stale_route` vs `unknown_selector`: destination configured but workspace absent after a live probe → `stale_route`; selector never valid → `unknown_selector`.

`tool_not_on_this_host` is distinct from `unknown_selector`. `capability_refused` is distinct from both: the tool may be advertised elsewhere on that host, but this checkout role will not execute it.

### Caller-facing precedence

When more than one class could apply, return the first that matches:

`unknown_selector` → `ambiguous_destination` (config) → `unreachable_destination` → `stale_route` → `unhealthy_checkout` → `tool_not_on_this_host` → `capability_refused`

Unreachable wins over capability and stale because those are undecidable without the host. Cached list health must not reorder this list.

### Delivery budget and post-dispatch outcome

Classification and delivery are budgeted separately [ORB-11023]. SSH setup, the handshake, discovery, and `tools/list` share one probe budget; the routed `tools/call` is stamped with its own, larger budget when its request is written. Routed tools include long-running mutating ones, so the time spent choosing a destination must not be deducted from the time the tool gets to run.

Once that request is written the call may already have executed and committed on the destination, and killing the transport does not undo it. A lost answer there is therefore `outcome_unknown`, never `unreachable_destination`: the latter means a delivery miss and invites the retry that would duplicate the write. This is a post-dispatch outcome and does **not** enter the precedence ladder above — everything in that ladder is decided before the destination sees the call.

An unusable answer has the same ambiguity: malformed JSON, oversized response lines, and a result without usable `structuredContent` (including `result: null`, `{}`, or missing/null `structuredContent`) preserve `outcome_unknown`, along with the destination/tool/request identity and the failure diagnostics. This also applies to calls on the internal drain admission route. The mux does not automatically replay these requests. Malformed answers during read-only initialization or discovery remain `unreachable_destination`.

Both budgets bound writing a request as well as awaiting its answer, and unrelated messages the destination emits never extend them. A write still blocked at its deadline ends the session: `unreachable_destination` if the request line never fully left, otherwise `outcome_unknown` for a routed `tools/call`.

| Class | Error identity | When |
|---|---|---|
| outcome unknown | `outcome_unknown` | The routed tool or internal drain request was written and its answer was lost or unusable (budget exceeded, session ended, malformed JSON, or oversized response line) |

## mcp-bridge invariant exception

The mux replaces v1 "byte-transparent / no Orbit process relays onward" **for the federated namespace only**. v1 current-behavior text in [mcp-bridge 2_design.md](../../mcp-bridge/2_design.md) stays. `orbit mcp serve --mode remote` keeps its byte-transparent relay and is not changed by the mux, though its argv now carries the surface selection (`--remote-surface`, plus `--role` and `--toolset` when set); the federated mux is a separate mode that speaks MCP as a client, reusing that same `ssh -T -- <host> orbit mcp serve --remote-caller-machine-id …` argv so a destination sees a session shape it already supports.

Still excluded (not implied by the exception):

- automatic owner discovery;
- replication of tasks or stores;
- relays-as-product (a general Orbit relay outside the federated namespace);
- fleet placement.

See [mcp-bridge 3_vision.md §5](../../mcp-bridge/3_vision.md).

## Non-goals

The following remain out of this surface:

- task or store replication;
- synchronization;
- quorum election;
- detecting or rejecting competing control-plane authorities (operator configuration; see above);
- implicit failover;
- silent merging of host-local state. The [fan-out read](#fan-out-read) merges explicitly: every item names its host, and every destination it could not read is reported.

A disconnected or failed host therefore removes the affected route from useful service. Another host cannot answer in its place unless a separate, explicit authority design — not this mux — says so.

## Agent Signature

Specified by grok in [ORB-11009] (PR #1139), with contract holes closed in [ORB-11010], citing prior policy [ORB-11008]. Destination config, selector, and error identities implemented in [ORB-11013]; the federated list implemented by claude in [ORB-11014]; fail-closed routing of host-qualified selectors implemented in [ORB-11015]; federated workspace-param advertisement implemented in [ORB-11017]; implicit local membership implemented in [ORB-11044].

## Task References

- [ORB-11008] — recorded the federated multi-host MCP policy this spec implements
- [ORB-11009] — specified this mux contract (PR #1139)
- [ORB-11010] — closed the PR #1139 review contract holes
- [ORB-11013] — destination config, selector type, and routing errors
- [ORB-11014] — federated workspace list
- [ORB-11015] — fail-closed workspace-scoped routing
- [ORB-11017] — host-qualified federated `workspace` parameter
- [ORB-11023] — routed delivery budget and `outcome_unknown`
- [ORB-11044] — implicit local membership for federated serve
- [ORB-12725] — renamed the discovery key from `host` to `machine_name`
- [ORB-14448] — host file and `orbit host` commands (specified in host-registry)
- [ORB-14449] — task-prefix routing and `--host` (host-registry)
- [ORB-21171] — named `orbit.attention` the fan-out read
- [ORB-35761] — kept taskless act raises from a replica-bound session off the replica checkout, so the destination resolves `decision.host_workspace`

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

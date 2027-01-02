---
title: Operations as Data — Decisions
owner: claude
created_date: 2026-07-26
updated_date: 2026-12-21
last_validated: 2026-11-04
status: Accepted
feature: operations-as-data
doc_role: decisions
type: design
summary: Decision log for the operations-as-data registry — the split spec/handler table, what stays hand-written, capability governance, and the kernel v2 rules and planned migration.
tags: [operations-as-data, architecture, adr-0209]
paths: ["crates/orbit-common/src/governance/operation/**", "crates/orbit-core/src/adapter/tool_host/artifact_redaction/policy.rs", "crates/orbit-common/src/protocol/tool_input.rs", "crates/orbit-common/src/governance/authorization/mod.rs", "crates/orbit-common/src/governance/friction/**", "crates/orbit-common/src/governance/auto_task/**", "crates/orbit-common/src/governance/authorization/catalog/**", "crates/orbit-cli/src/command/auto_task/**", "crates/orbit-common/tests/common/mechanisms/governance.rs", "crates/orbit-cli/tests/tool/tool_list.rs", "crates/orbit-tools/src/mcp/rules.rs", "crates/orbit-cli/src/command/operation/spec.rs", "crates/orbit-cli/src/command/host_route/**", "crates/orbit-common/src/governance/workflow.rs", "crates/orbit-tools/src/builtin/orbit/workflow.rs"]
related_features: [operations-as-data]
related_artifacts: [ORB-10358, ORB-10453, ORB-10478, ORB-12563, ORB-12582, ORB-15932, ORB-15933, ORB-15935, ORB-15937, ORB-15938, ORB-15940, ORB-15941]
---

# Operations as Data — Decisions

> **Retired learning clauses:** [ORB-10736] / [Remove the native project-learning subsystem](../_archived/project-learnings/4_decisions.md#remove-the-native-project-learning-subsystem) removed the native
> project-learning CLI and tool operations. Learning-specific examples in
> earlier entries are retained as historical context only.

The parent bearing is **[North-star architecture bearing: operations as data behind an operation registry](../orbit-core/4_decisions.md#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry)** (north-star: operations as data behind an
operation registry), whose stored body carries the friction pilot outcome and
the touch-it-move-it ratchet. [Migrate the remaining nouns on a plan, not on contact](#migrate-the-remaining-nouns-on-a-plan-not-on-contact)
replaces that ratchet.

The last four entries came from the 2026-10-12 design review and were accepted
the same day. They govern kernel v2 and the migration plan in
[2_design.md](./2_design.md).

- **[Split spec/handler table joined by a typed verb enum](#split-spechandler-table-joined-by-a-typed-verb-enum)** — Accepted.
- **[Renderers and HTTP routes stay hand-written](#renderers-and-http-routes-stay-hand-written)** — Accepted; renderer selection amended by a later entry.
- **[Freeze the pre-migration surface as fixtures before migrating](#freeze-the-pre-migration-surface-as-fixtures-before-migrating)** — Accepted.
- **[Capability chokepoint for destructive operations outside MCP](#capability-chokepoint-for-destructive-operations-outside-mcp)** — Accepted.
- **[MCP advertisement is placement; the capability chokepoint is permission](#mcp-advertisement-is-placement-the-capability-chokepoint-is-permission)** — Accepted.
- **[Dashboard `web connect` grants operator by default](#dashboard-web-connect-grants-operator-by-default)** — Accepted.
- **[A governed row may be an identification floor, not only an operator gate](#a-governed-row-may-be-an-identification-floor-not-only-an-operator-gate)** — Accepted.
- **[The spec holds cross-surface facts; single-surface facts are an exhaustive match in that surface](#the-spec-holds-cross-surface-facts-single-surface-facts-are-an-exhaustive-match-in-that-surface)** — Accepted; followed by friction since [ORB-15932].
- **[Declare effect, aliases, and redaction in the spec, and validate input once at the tool entry](#declare-effect-aliases-and-redaction-in-the-spec-and-validate-input-once-at-the-tool-entry)** — Accepted; `effect` and redaction built on friction in [ORB-15932], input validation built in warn mode ([ORB-15933]).
- **[Migrated CLI verbs execute through the tool path](#migrated-cli-verbs-execute-through-the-tool-path)** — Accepted; built on auto-task in [ORB-15935] and the task reads in [ORB-15937].
- **[Migrate the remaining nouns on a plan, not on contact](#migrate-the-remaining-nouns-on-a-plan-not-on-contact)** — Accepted.
- **[ID routing was keyed by tool name in the MCP rule tables (superseded)](#superseded-id-routing-was-keyed-by-tool-name)** — Superseded by definition-site declarations via `OperationSpec::id_route` and `Tool::declared_id_route`.

## Split spec/handler table joined by a typed verb enum

**Recorded:** 2026-07-26 00:55:47.755882Z · [ORB-10358]
**Paths:** `crates/orbit-common/src/governance/operation/mod.rs`, `crates/orbit-common/src/governance/friction/**`

### Context
 [North-star architecture bearing: operations as data behind an operation registry](../orbit-core/4_decisions.md#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry) bearing 1 describes one operation table holding both the
serializable definition and its handler. Orbit's layering makes that
unreachable: every surface (`orbit-tools`, `orbit-cli`, `orbit-web`) must
read the definition, so it has to live at or below `orbit-common`; handlers need
`&OrbitRuntime`, which lives in `orbit-core`, well above it. Co-locating them
would either drag the runtime into the leaf crate or lift the specs above the
surfaces that consume them — both new dependency edges that `ARCHITECTURE.md`
forbids.


### Decision
 Split the table across the two crates and join it with the noun's
typed verb enum: `&'static [OperationSpec<V>]` in `orbit-common`, an exhaustive
`match` on `V` in `orbit-core`. `V` is the only thing both halves share, and
because both the spec lookup and the handler dispatch are exhaustive matches, a
verb that is declared but not implemented fails to compile.


### Consequences


- Compile-time completeness across a crate boundary with no codegen, no trait
  object, and no runtime registration phase.
- Adding a verb breaks the build in exactly two known places, which is a usable
  to-do list rather than a silent gap.
- Future noun migrations should adopt this shape rather than re-attempting
  co-location; [North-star architecture bearing: operations as data behind an operation registry](../orbit-core/4_decisions.md#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry)'s stored body records the correction.
- If [North-star architecture bearing: operations as data behind an operation registry](../orbit-core/4_decisions.md#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry) bearing 2 (knowledge/execution split) moves knowledge handlers
  below the surfaces, the halves could merge and this ADR would be superseded.
- Cost: "the operation table" is now two files in two crates, so a reader
  looking for an operation's behavior must follow the verb enum to find the
  handler — the definition alone does not tell you what happens.

## Renderers and HTTP routes stay hand-written

**Amended by:** [The spec holds cross-surface facts; single-surface facts are an exhaustive match in that surface](#the-spec-holds-cross-surface-facts-single-surface-facts-are-an-exhaustive-match-in-that-surface) moves the renderer *selection* (`CliRender`) out of the spec into a CLI surface table. [ORB-15932] did so for friction and removed `CliRender` from the kernel. Routes and renderers stay hand-written.

**Recorded:** 2026-07-26 00:55:47.967899Z · [ORB-10358]
**Paths:** `crates/orbit-common/src/governance/operation/mod.rs`, `crates/orbit-common/src/governance/friction/**`

### Context
 Once verbs are data, the obvious next step is to make the rest of
each surface data too: CLI output formatting and dashboard REST routes were both
candidates. Both would have grown the registry and both were rejected during the
friction pilot.


### Decision
 The spec declares *which* rendering a verb wants (`CliRender`) but
not how to render; the friction record and table printers stay in `orbit-cli` and
know friction field names. Dashboard route shapes, serde request bodies, and
HTTP-specific defaults stay hand-written in `orbit-web`, which takes only
tool names and parameter names from the registry.


### Consequences


- The registry stays a description of *operations*, not of presentation, which
  keeps it readable and keeps its blast radius to contract.
- A REST path remains an interface design decision made per route, not a
  mechanical consequence of adding a verb.
- Adding a friction verb that should be reachable over HTTP is still a two-place
  change (registry + route).
- A noun whose output has a genuinely new shape needs a new `CliRender` variant
  plus a renderer — also two places. (Since the amendment, it needs only a
  renderer arm in the noun's CLI surface table.)
- Cost: the dashboard is only partially derived, so it remains possible to add a
  verb and forget the route entirely; nothing fails, the verb is simply absent
  from the web UI, and no test catches it.

## Freeze the pre-migration surface as fixtures before migrating

**Recorded:** 2026-07-26 00:55:48.187121Z · [ORB-10358]
**Paths:** `crates/orbit-common/src/governance/operation/mod.rs`, `crates/orbit-common/src/governance/friction/**`

### Context
 The pilot's hard requirement was that CLI argv/output and MCP tool
schemas stay wire-compatible. Derived clap help output is only byte-stable
because the adapter reproduces `#[derive(Args)]`'s conventions (arg id,
SCREAMING_SNAKE value name, declaration-order display) — a correspondence
nothing in the type system enforces. Verifying it after the fact, from the
migrated code, proves nothing.


### Decision
 Capture the pre-migration surface before writing any migration
code, and commit it as test fixtures. For friction: `orbit friction [<verb>]
--help` for all eight pages, captured from the binary built at the prior commit
and frozen under `crates/orbit-cli/tests/help_goldens/friction/`, asserted
against the binary's `--help`. The already-in-tree `mcp_tools_list.json` snapshot serves the
same role for MCP, where an empty `git diff` is the proof.


### Consequences


- "Wire compatible" became a checkable claim rather than a review assertion; the
  friction migration reproduces all eight help pages and the MCP snapshot
  byte-for-byte.
- The fixtures keep working after the migration as a regression guard on the
  derived surface, including across clap upgrades.
- Every future noun migration must do this first — the cookbook makes it Step 0.
- Cost: the fixtures encode incidental formatting (clap's global-arg placement,
  column alignment), so an intentional, approved CLI change now requires
  re-blessing files whose diff is mostly noise — and the fixture must be
  distinguished from a genuine regression by a human reading the PR.

## Capability chokepoint for destructive operations outside MCP

**Recorded:** 2026-07-26 21:49:30.348935Z · [ORB-10453]
**Paths:** `crates/orbit-common/src/governance/authorization/mod.rs`, `crates/orbit-core/src/runtime/authorization.rs`, `crates/orbit-core/src/adapter/tool_execution.rs`, `crates/orbit-cli/src/main.rs`, `crates/orbit-cli/src/command/operation/registry.rs`

### Context

Orbit had a capability model — `McpCapability::{Agent, Operator, Runner}` with `McpToolPolicy`, granted per server via `orbit mcp serve --capabilities` — and it governed exactly one surface. Three gaps followed.

The CLI dispatch path had no capability check at all. `register_inactive` hid destructive builtins from MCP listing, but hiding is advertisement, not enforcement: CLI subcommands reached those same tools through the admin `runtime.run_tool` bypass, and `orbit workspace teardown`, `orbit audit prune`, and `orbit learning prune` destroy things without touching a tool at all. And `task.approval.required_for_agent` / `task.approval.delegate_approval` were registered config keys threaded builder → context → runtime with no enforcement call site anywhere, with `OrbitError::TaskApprovalRequired` mapped in error formatting but never constructed.

The net effect was that no single place decided "may this caller perform this operation", so any per-command guard could be routed around by the next entry point.

This is an **accident guard, not a security boundary**. Agents on a development box run as the same OS user and can bypass Orbit entirely with git, the filesystem, or a direct write to the data root. Any design implying otherwise — in particular a credential or password — is explicitly rejected: it buys no protection and invites relaxing the surrounding rails on the strength of a boundary that does not exist. The goal is that unintended destruction fails loudly and leaves a record.

### Decision

1. **Extend the existing capability model; do not add a second one.** `McpCapability` is the vocabulary for every surface. MCP becomes one consumer of the model rather than its owner.

2. **Declare governed operations once, as data.** `orbit_common::governance::authorization::GOVERNED_OPERATIONS` is a const registry of `{ id, surface, allowed: &[McpCapability], rationale }`. Call sites name an operation, never a capability; the requirement is resolved from the registry. It lives in the leaf crate for the same reason the operations-as-data registry does ([North-star architecture bearing: operations as data behind an operation registry](../orbit-core/4_decisions.md#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry) bearing 1): every consumer surface must read it without a new dependency edge.

3. **One decision function, one chokepoint per surface.** `authorization::authorize` is the only place the rule is evaluated. It is reached from exactly two enforcement points, each of which its whole surface must traverse: `OrbitRuntime::run_tool_with_context_and_role` for every tool call (CLI `tool run`, the CLI admin bypass, MCP `tools/call`, the dashboard, the v2 deterministic dispatcher, agent loops), and the `Commands::operation` dispatch in `orbit-cli`'s `main` for CLI commands that destroy without a tool. Neither reimplements any part of the rule.

4. **The run's sanction travels with the run, not with the environment.** The distinction drawn is out-of-scope destruction versus destruction the run exists to perform. `run_deterministic` stamps `McpCapability::Runner` onto the tool context it dispatches with, so `release_locks` keeps working while the agent hosted inside the same run — which builds its own context and never reaches that code — does not inherit the grant. The pipeline's git path (worktree force-removal, `branch -D`, `git clean -fd`, `checkout -B`, `merge --ff-only`, PR merge) is deliberately absent from the registry: it is sanctioned destruction, and gating it would break every ship.

5. **Ambiguity fails closed, with one explicit escape hatch.** Caller capabilities resolve in strict precedence: session grants (a validated MCP session, or a run-stamped context) > `ORBIT_OPERATOR` override > agent envelope (`ORBIT_AGENT_NAME` / `ORBIT_AGENT_MODEL` / `ORBIT_TASK_ACTOR_KIND=agent` / `ORBIT_MANAGED_RUN_CONTEXT`) > interactive terminal > nothing. An unidentified caller holds no capability and every governed operation denies. An interactive TTY on both stdin and stderr is the one positive human signal available without a credential, which is what keeps `orbit workspace teardown` frictionless for a person while refusing it to a headless agent. `ORBIT_OPERATOR=1` is the documented escape hatch — trivial to set on purpose, because it is not defending against a determined caller, it is making a deliberate act look deliberate. Every use records a `tracing::debug!` event (target `orbit.authorization`) and a success-status `authorization` audit row; it stays off stderr at the default level. *Superseded in part: an agent or managed-run declaration now outranks `ORBIT_OPERATOR`, so the order is session grants > agent declaration > `ORBIT_OPERATOR` > interactive terminal > nothing; the current rule is `CallerCapabilities::resolve_grants` in `crates/orbit-common/src/governance/authorization/caller.rs` (ORB-33914).*

6. **A denial is a distinct, recorded outcome.** `OrbitError::CapabilityDenied` is separate from `OrbitError::PolicyDenied` (`orbit-policy`'s path-scoping refusal): this one is about who is asking, not which path was touched. Both map to `AuditEventStatus::Denied` at every audit boundary, and the decision writes its own `command = 'authorization'` row so a denial is queryable with one predicate across every entry point, including surfaces that do not otherwise audit. The message names the required capability, why the operation is governed, what the caller was resolved as, and the escape hatch.

7. **Remove the approval config rather than wire it.** `task.approval.required_for_agent` / `delegate_approval` and `OrbitError::TaskApprovalRequired` are deleted. `required_for_agent` expressed "an agent may not unilaterally approve", which the capability model now states directly and enforces; `delegate_approval` had no consumer and no coherent meaning without a delegation surface. Keeping a second, unread knob for the same intent would reintroduce exactly the advertisement-versus-enforcement gap this ADR closes.

### Rejected alternatives

- **Per-subcommand guards.** Rejected: `orbit tool run` and every future entry point reopen the hole. This is the failure mode the task was filed against.
- **A credential, password, or keychain gate.** Rejected on the framing above — no protection, and it would misrepresent the boundary.
- **Making `ToolRegistry::execute` consult `ToolAvailability`.** Rejected: availability is an MCP advertisement concept, and enforcing it there would refuse operator callers the CLI legitimately serves, deepening rather than resolving the advertisement/enforcement conflation.
- **Converting the `register_inactive` builtins to `operator_only` policies.** Attractive — advertisement would then derive from the same declaration — but it changes what operator MCP sessions can see, and the capability chokepoint closes the actual bypass without that blast radius. Filed as ORB-10478, which also owns the residual gap noted in Consequences. Settled by [MCP advertisement is placement; the capability chokepoint is permission](#mcp-advertisement-is-placement-the-capability-chokepoint-is-permission): the two declarations stay separate, and a guardrail test pins their pairing.

### Consequences

- A single predicate (`command = 'authorization'`) answers "what was refused, to whom, and why" across CLI, MCP, dashboard, and engine. Denials are separable from failures in the audit trail for the first time.
- Adding a governed operation is one registry entry; the chokepoints need no edit. The capability required by an operation exists in exactly one enumerable place.
- Cost: a non-interactive caller with no session grant and no agent envelope — a shell script, a cron entry, a test binary — is now refused governed operations and must set `ORBIT_OPERATOR=1`. This is a real behavior change for automation that previously worked silently, and it landed as churn in three CLI integration tests. It is the intended trade: an unidentified caller performing destruction is precisely the accident being guarded against.
- Cost: the escape hatch is an environment variable an agent can set, so a *determined* agent is not stopped. That is by construction, not oversight — see the framing. The value delivered is the loud failure and the record, not prevention.
- Cost: the `governed_when` predicate for flag-gated commands (`--confirm`) lives in the `Commands::operation` arm, so a new destructive CLI command must say that it is one. The requirement itself still lives only in the registry, but the invocation-to-operation mapping is a second thing to remember. The compiler cannot catch a missing mapping.
- Residual gap, formerly tracked as **ORB-10478**, now closed: tools declared `McpExposure::OperatorOnly` (the friction `list` / `show` / `update` operations) were refused by the hub MCP *call* path (`admitted()`) but were absent from the registry, so `orbit tool run` still performed them for any caller. They were left ungoverned deliberately, because `OperatorOnly` encoded audience/placement rather than destructiveness and governing a read would have refused agents ordinary `orbit friction list`. See [MCP advertisement is placement; the capability chokepoint is permission](#mcp-advertisement-is-placement-the-capability-chokepoint-is-permission) for the resolution: `McpExposure` and `admitted()` no longer exist, the friction reads stay ungoverned on purpose, and the surviving pairing is pinned by a test.
- The registry is intentionally small and opt-in. It names the operations whose accidental invocation destroys something, not every mutating tool; broadening it is a judgment call to be made deliberately, per operation.

## MCP advertisement is placement; the capability chokepoint is permission

**Recorded:** 2026-08 · [ORB-10478] · **Implemented** in [ORB-10478]
**Paths:** `crates/orbit-common/src/governance/authorization/mod.rs`, `crates/orbit-common/src/governance/operation/mod.rs`, `crates/orbit-tools/src/builtin/orbit/tests/authorization.rs`

### Context

[Capability chokepoint for destructive operations outside MCP](#capability-chokepoint-for-destructive-operations-outside-mcp) closed the `orbit tool run` bypass but left one narrower question open, and ORB-10478 was filed to answer it: tools declared `McpExposure::OperatorOnly` were denied at the owner MCP *call* path by `admitted()`, yet were absent from `GOVERNED_OPERATIONS`, so the CLI performed them for any caller. Two surfaces encoded overlapping things, and one of them was acting as an authorization statement without being written as one.

Between the filing and this decision, most of that shape was deleted rather than reconciled. `McpExposure`, `allowed_capabilities()`, `admitted()`, and the `orbit-remote` crate that hosted them are all gone with the owner-route recomposition and the MCP v1 ownership cleanup. What is left is two axes and no overlap between their declarations:

- **Placement** — `OperationSpec::mcp_scope`, and `ToolRegistry::register_mcp` versus `register_inactive`. Decides which surfaces *list* a tool. `tools/list` originally performed no capability filtering (amended below on 2026-10-26), and `ToolRegistry::execute` never consults availability, so an unadvertised tool remains reachable through `orbit tool run`.
- **Permission** — `GOVERNED_OPERATIONS`, evaluated by `authorize` at `OrbitRuntime::authorize_tool_operation`, which every tool caller traverses.

The gap the earlier entry named has therefore closed by deletion, not by a fix: the friction `list` / `show` / `update` operations are ungoverned, no MCP path denies them, and an agent reads them from the CLI as before. What replaced it is the inverse pairing. `orbit.workflow.ship`, `orbit.workflow.run.{show,list,resume}` ([ORB-10534]) and `orbit.command.exec` ([ORB-10711]) were advertised to every MCP session and governed `operator` at the chokepoint, so an agent session was listed five tools it could not perform.

### Decision

1. **Placement is not permission, and the two declarations stay separate.** MCP advertisement is an audience decision — what an agent reading `tools/list` is pointed at. It authorizes nothing. `GOVERNED_OPERATIONS` is the only authorization statement Orbit makes about a tool, and it is surface-independent by construction: the same answer for an MCP call, `orbit tool run`, the dashboard, and the deterministic dispatcher. This is stated once, in `orbit_common::authorization`'s module documentation, with a one-line pointer from the placement field so neither axis can be read as the whole story.

2. **A disagreeing pairing is legitimate, but never accidental.** Advertised-and-governed is how the operator MCP surface is expressed; unadvertised-and-ungoverned is how `orbit friction show` is kept off the agent surface without being taken away from anyone. Both are fine. Silent drift into either is not, so `crates/orbit-tools/src/builtin/orbit/tests/authorization.rs` declares the placement of every governed tool operation as a table and asserts it against the live registry in both directions. Advertising a governed tool, governing an advertised one, or dropping either half fails the test until the table is updated. `orbit-tools` is the lowest crate that can see both axes, so the check needs no new dependency edge.

3. **The agent-reachable friction reads stay ungoverned, and that is now a test.** Because the chokepoint is surface-independent, governing the friction `list` / `show` operations would refuse an agent the CLI read as well as an MCP one. A pin asserts they stay off the registry.

4. **An advertised governed tool must not list `agent` among its allowed capabilities.** Governing an operation the ordinary MCP caller already holds the capability for buys nothing and dilutes the entries that do refuse. A second assertion enforces it.

Historical surface addition (2026-10-14): `orbit.task.retry_handoff` was advertised for
operator discovery and governed by the operator capability. The dashboard's
`handoff.retry` action uses the same operator floor. Managed agents are refused;
advertisement grants no execution authority. The retry reserves a durable receipt
for the existing handoff and uses normal owner landing, as specified in
[owner handoff retry](../distributed-drain/specs/task-pull.md#owner-retry-of-an-authorized-handoff).

Historical surface addition (2026-11-01): `orbit.task.repilot` was advertised for
operator discovery and governed by the operator capability. The `repilot` field
on `orbit.task.update` has the same operator floor. This explicitly authorizes
one new pilot; ordinary edits never authorize another assessment. Managed workers
cannot request it. Answering an already authorized decision option still uses
the canonical decision-answer path and its existing binding and caller checks.

Historical surface addition (2026-10-16): `orbit.task.requeue` was advertised for
operator discovery and governed by the operator capability, like
`review_reset`. Managed agents are refused at the tool entry as well.
Requeuing a blocked task supersedes its recorded escalation and preserves the
publication its failure handoff made; the next run still re-authenticates that
publication before adopting it, as described in
[stuck job runs](../../runbooks/RB-27-requeue-published-candidate.md#requeue-a-failure-handoff-task-onto-its-published-candidate).

Today these recovery operations are advertised as actions of `orbit.task.recover`,
not as the older dotted operation keys.

Current surface addition (2026-11-22): `orbit.task.resume_delivery` is
advertised through `orbit.task.recover` in the task-repair toolset. Its
governed row requires operator capability on ordinary routes. The activity
broker admits this action only for an authenticated live resident cycle with
the `recover` right in scope. The operation starts a review-only leaf and
records the cycle's action key. See the [resident authority spec](../resident-orchestrator/specs/mandate-and-authority.md#rights--tools).
That task-repair toolset entry came from [ORB-26835].

Current surface addition (2026-10-25): `orbit.decision.submit` is advertised
and governed by the operator capability. It is advertised because its real
caller — a registered decision channel's plugin backend — reaches Orbit
through MCP `tools/call` as well as `orbit tool run`, and must be able to
discover the tool it was granted; an agent session is refused at the governed
row, and advertisement grants it nothing. The session filtering amendment
below now omits it from an ordinary agent session's list. The one caller the
row cannot name is that plugin callback itself, which holds no capability,
only a host-issued callback session: the runtime chokepoint admits an
*identified* callback past the row and the submit handler decides it by the
channel registration binding and the per-request token, as specified in
[human decision channel](../human-decision-channel/2_design.md) §3.3. The
channel-administration operations stay unadvertised operator CLI verbs with
no MCP scope, like `orbit.decision.answer`.

Current surface addition (2026-10-29): `orbit.script.grant` and
`orbit.script.revoke` are governed `operator` and unadvertised. Script steps
phase 1 registers no MCP tool for them — the operator surface is `orbit
script grant|revoke` — so the rows exist to make both names operator-only in
`classify_agent_tool_grant` and at the chokepoint before any tool can be
called: an agent session or plugin callback naming either is refused rather
than defaulting to a grantable mutation. `GOVERNED_TOOL_PLACEMENT` records
both as unadvertised.

Current surface addition (2026-10-30): `orbit.visual.accept_dispute` is governed
`operator` and unadvertised (`mcp_scope: None`); the operator surface is `orbit visual
accept-dispute`. Accepting a disputed blocking visual finding overrides the reviewer's and
verifier's confirmation and lets a held candidate land, so an agent session is refused at
the row, and the tool entry also refuses a managed run and a claimed worker.
`GOVERNED_TOOL_PLACEMENT` records it unadvertised.

Surface removal (2026-11-07): `orbit.visual.accept_dispute`, its `orbit visual
accept-dispute` CLI and the `orbit.visual.capture` tool were removed with visual review
[ORB-22807]; their governed rows and placement entries went with them.

Current surface addition (2026-11-08): `orbit.memory.write` (governed `agent`
and `operator`) and `orbit.memory.propose` (governed `agent`, tool-only) are
advertised in the `experiments` toolset, which a crew memory dreaming run's
dispatch stamps, and `orbit.memory.show` (ungoverned) joins them. Their rows
are an identity floor, like the notice and resident rows: an unidentified
caller is refused, and core admits an agent's call only from a dreaming
task's run, for that task's key, while the run's activity lists the tools
only then ([crew memory](../_archived/crew-memory/2_design.md) §6). Copy, export and
reset stay unadvertised operator verbs. `GOVERNED_TOOL_PLACEMENT` records
write and propose advertised.

Current surface addition (2026-11-08): `orbit.memory.proposals`,
`orbit.memory.proposal.accept` and `orbit.memory.proposal.reject` are
unadvertised, governed `operator` operations. Listing can withdraw expired
proposals; acceptance changes the notes every model receives, and rejection
records the operator's decision. `GOVERNED_TOOL_PLACEMENT` records all three
unadvertised ([crew memory](../_archived/crew-memory/2_design.md) §8).

Current surface removal (2026-11-21): crew memory's operator verbs (history,
export, reset, copy, proposals and proposal accept/reject) and the operator
writer of `orbit.memory.write` are removed, and with them the `orbit memory`
CLI group. Show, write and propose remain as tool-only operations in the
`run-bound` MCP toolset, served only to a managed run whose dispatch stamp
names them, so `GOVERNED_TOOL_PLACEMENT` keeps write and propose advertised
to that server only; the write row is governed `agent` alone
([crew memory](../_archived/crew-memory/2_design.md) §1).

On 2026-12-06 the [runtime retirement decision](../_archived/crew-memory/4_decisions.md#retire-the-crew-memory-runtime) removed the remaining three run-bound operations and grants.

### Rejected alternatives

- **Give the exposure declaration a second axis — "which surface advertises" versus "which capability may perform" — and derive chokepoint enforcement from the second** (ORB-10478 option 1). Rejected: there is no longer a second advertisement axis to split. `McpExposure` is gone and `mcp_scope` is a plain placement decision, so this would mean *introducing* a policy framework to unify two declarations that already have one enforcement point between them — speculative v2 machinery for a drift that a ten-line table catches.
- **Narrow `OperatorOnly` to performable-only-by-operator, move the read-only friction triage tools to an agent exposure, and enforce `allowed_capabilities()` at the tool chokepoint** (option 2). Rejected: `OperatorOnly` no longer exists to narrow, and the chokepoint already enforces capabilities from a single declaration. The remaining content of the option — deriving enforcement from placement — would govern `orbit friction show` because it is unadvertised, which is precisely the CLI regression the earlier entry declined to ship.
- **Reconsidering the owner-path `admitted()` denial** (option 3's own follow-through). Not rejected but already satisfied: that denial was removed with the owner route, so MCP placement no longer acts as an authorization statement anywhere and there is nothing left to reconsider.
- **Leaving the pairing to a reader.** Rejected: it is exactly what the filing complained about — the relationship was true but only discoverable by holding two crates open, which is how it drifted in the first place.

**Note (2026-10-13):** `crates/orbit-tools/src/builtin/orbit/tests/authorization.rs`, named in decision 2, was retired with the orbit-tools unit tests in [ORB-13832]. Verification in [ORB-15943] confirmed that while the authorization matrix golden in `crates/orbit-cli/tests/output/output_goldens.rs` catches permission drift (such as adding `agent` to a non-floor advertised governed tool) via recorded `required_any` capabilities and verdicts, it does not fail on MCP advertisement placement changes alone because `ToolRegistry::all_schemas()` enumerates tools regardless of `mcp_scope`. A boundary assertion in `crates/orbit-cli/tests/output/output_goldens.rs::authorization_matrix_matches_live_registry` now asserts the declared placement (`GOVERNED_TOOL_PLACEMENT`) of every governed tool against the live registry in both directions and asserts that no advertised governed tool lists `agent`, restoring the verified placement and permission guard at the integration boundary.

### Consequences

- The question "may this caller perform this?" has one answer and one place to look, on every surface. "Will this caller be shown it?" is a different question with a different owner, and neither now implies the other by accident.
- **Amended 2026-10-26 ([ORB-18448]):** the filing measured twelve uncallable tools at 22% of the listed definition bytes, beyond the five originally accepted here. The current surface also includes operator-only routine and auto-drain controls. The shared MCP list adapter now uses the existing governed-operation catalog and the session's fixed capabilities to omit uncallable governed tools from `tools/list`. Operator sessions retain the full placed surface. Filtering is applied after the shared response cache and combined with workspace plugin hiding; it does not change registration, placement declarations, or call authorization. Calling an omitted name still reaches the same `capability_denied` refusal. The earlier explorer exception was removed in [ORB-20383], together with the invocation tool; see the removal decision below. Registered decision-channel callbacks retain their existing direct-call admission. The real MCP roundtrip checks cover agent/operator listings and direct calls, while the authorization matrix continues to guard registry placement and permission separately.
- **Experiments (2026-10-26, [ORB-18473]):** the nine `orbit.experiment.*` writes (`create`, `update`, `clone`, `start`, `pause`, `resume`, `reweight`, `conclude`, `abandon`) are governed `operator` and advertised, so an operator MCP session can define and steer experiments, while the filter above keeps them off an agent session's list. `show` and `list` are ungoverned reads an agent may call. `GOVERNED_TOOL_PLACEMENT` records all nine.
- Cost: adding a governed tool now requires one more line — its placement — in the guardrail table. That is the intended friction: the line is where the advertise-or-not decision gets made explicitly.
- An MCP session's capabilities are decided once, when its server process starts, and the process environment is never consulted per call: `orbit mcp serve` grants `agent`, `orbit mcp serve --operator` grants `agent` and `operator`, and `ORBIT_OPERATOR` in the server's environment grants nothing on this surface ([ORB-10927]). The flag is the only operator path over MCP — the deliberate act has to be in the argv the operator wrote, because an environment variable is inherited by whatever server an agent happens to launch. `orbit mcp listen` is agent-only for the stronger version of the same reason: the listener admits only a peer with the server's user id and still serves agent authority, so a listener is not an operator session for every accepted connection.
- Because the MCP chokepoint discards the process envelope by design, its denial names the remedy that surface actually has (`orbit mcp serve --operator`, or the CLI) rather than the `ORBIT_OPERATOR` override that is inert there. That is `CapabilityResolution` in `orbit_common::governance::authorization`: one enum on the envelope, carried into the denial, changing the remedy sentence and nothing about the decision.

## Dashboard `web connect` grants operator by default

**Recorded:** 2026-09-19 · [ORB-12563] · **Implemented** in [ORB-12563]
**Paths:** `crates/orbit-web/src/connect.rs`, `crates/orbit-web/src/lib.rs`, `crates/orbit-web/src/api/routines.rs`

### Context

[Capability chokepoint for destructive operations outside MCP](#capability-chokepoint-for-destructive-operations-outside-mcp) resolved caller capabilities in strict precedence, with an interactive TTY as the positive human signal and `ORBIT_OPERATOR=1` as the explicit escape hatch. `orbit web connect` spawns the remote dashboard as `ssh <host> "orbit web serve --no-open --port N [...]"`: that process has no TTY and no `ORBIT_OPERATOR`, so Operations controls (routine toggle, mint, clock, auto-drain, grants) rendered disabled. The session banner told the user to restart with `ORBIT_OPERATOR=1 orbit web serve`, which the connecting machine cannot do — `connect` owns the remote process. The same dashboard already exposes task ship / approve / reject / archive and run cancel / resume / replay, so withholding Operations bought no protection.

The MCP surface is a different case and is not reopened here: `orbit mcp serve --operator` remains the only operator path over MCP, because an environment variable is inherited by whatever server an agent happens to launch, and `orbit mcp listen` admits only a same-user peer and still serves agent authority, not operator.

### Decision

1. **Orbit is a single-user tool; the dashboard is not shared across users.** The person running `orbit web connect` over their own authenticated SSH session *is* the operator — the SSH login is the deliberate act.

2. **`orbit web serve --operator` stamps operator onto the dashboard session envelope** regardless of TTY or `ORBIT_OPERATOR`. Session grants win, matching the existing capability-precedence entry. *Superseded in part by [The dashboard takes operator authority from its session only](#the-dashboard-takes-operator-authority-from-its-session-only): `ORBIT_OPERATOR=1` and the server's terminal no longer grant when the flag is absent.*

3. **`orbit web connect` passes `--operator` by default.** `remote_serve_command` emits `orbit web serve --no-open --operator --port N [...]`. `--no-operator` restores the previous read-only Operations surface. Attaching to a pre-existing non-operator remote prints a notice; that process cannot be upgraded in place.

4. **MCP is unchanged.** `orbit mcp serve --operator` / `orbit mcp listen` keep the reasoning in the capability-precedence entry. The workspace-scope gate (aggregate view / inactive workspaces stay read-only) is unchanged. Operator grants still emit the existing `authorization` audit rows.

### Consequences

- A remote dashboard opened with `orbit web connect` has Operations controls enabled without an on-box detour.
- A caller that wants a read-only remote must say so (`--no-operator`).
- A pre-existing `orbit web serve` without `--operator` stays read-only until it is restarted; connect says so instead of leaving the user to discover disabled buttons.
- Since [ORB-34960], connect also fetches a ticket from the remote host (`orbit web open --no-open` over SSH) and opens the dashboard with it, so the browser it opens is enrolled under the [press binding spec](../operator-act/specs/press-binding.md).
- Local `orbit web serve` needs `--operator` for governed controls; the new default applies to `connect`, not to a local serve (see [The dashboard takes operator authority from its session only](#the-dashboard-takes-operator-authority-from-its-session-only)).

## The dashboard takes operator authority from its session only

**Recorded:** 2026-11-08 · [ORB-23047] · **Implemented** in [ORB-23047]
**Paths:** `crates/orbit-web/src/api/routines.rs`, `crates/orbit-common/src/governance/authorization/caller.rs`, `crates/orbit-common/src/governance/authorization/decision.rs`

### Context

The dashboard chokepoint (`authorized_caller`) resolved its caller with `CallerEnvelope::from_process_env`, so when `--operator` was absent it fell through to the server process's own signals. `orbit web connect --no-operator` starts the remote `orbit web serve` behind `ssh -tt`, which gives it a pty on stdin and stderr, and a `web serve` left running in a terminal has the same. Either way the caller resolved as an operator with provenance `interactive-terminal`: the "read-only" session performed every governed write (config, script grants, plugins, host edits), and any process that reached the loopback port with a forged Host and Origin was audited as a person at a terminal. The terminal identifies who started the server, not who sends a request; the HTTP API has no way to see who that is.

### Decision

1. **`--operator` is the dashboard's only operator grant.** The chokepoint builds its envelope with `CallerEnvelope::dashboard_session`, which reads the session grants `--operator` stamps at startup and nothing else: the server's terminal, `ORBIT_OPERATOR` and the agent envelope are ignored, as on MCP ([MCP advertisement is placement; the capability chokepoint is permission](#mcp-advertisement-is-placement-the-capability-chokepoint-is-permission)). A server without the flag resolves every caller as `unknown` and refuses governed writes.
2. **A granted dashboard write is attributed to the session.** Its `dashboard.operations` audit row records provenance `session`, never `interactive-terminal`, so the trail says the server's `--operator` grant authorized it rather than claiming a person was present.
3. **The denial names the dashboard's own remedy.** `CapabilityResolution::DashboardSession` carries into the denial, which points at `orbit web serve --operator` (or `orbit web connect`) instead of the inert `ORBIT_OPERATOR` override.
4. **No per-launch request credential.** The chosen fix for forged loopback requests is the distinct audit provenance above, not a request secret. The browser-session credential that could have carried one was removed in [ORB-22808], and the accident-guard framing of [Capability chokepoint for destructive operations outside MCP](#capability-chokepoint-for-destructive-operations-outside-mcp) still applies: an `--operator` dashboard serves its authority to any local process that reaches the loopback port, as [Web remains loopback-only](../remote-access/4_decisions.md#web-remains-loopback-only) states. *Replaced by the [press binding spec](../operator-act/specs/press-binding.md), which the operator approved on 2026-12-10 ([ORB-34922]): a write to an `--operator` dashboard needs a press token that an enrolled browser holds. This point was made when a forged press reached nothing outside the sandbox, and an act the operator presses now can. Points 1 to 3 stand. Stage 1 ([ORB-34960]) built the press key, the ticket, the token and a gate that checked every write and refused none. Stage 3 ([ORB-34964]) switched the gate on, so a local process without the press key no longer writes through the dashboard.*

### Consequences

- `orbit web connect --no-operator` and a terminal-started `orbit web serve` without the flag are read-only for governed controls.
- `ORBIT_OPERATOR=1 orbit web serve` no longer enables governed controls; restart with `--operator`. `orbit web connect` (which passes `--operator` by default) and the desktop sidecar (`web serve --operator`) are unchanged.
- The CLI keeps the process-envelope precedence: a person at a terminal running a governed CLI command is still the operator.

## A governed row may be an identification floor, not only an operator gate

**Recorded:** 2026-09-20 · [ORB-12582] · **Implemented** in [ORB-12582]
**Paths:** `crates/orbit-common/src/governance/authorization/mod.rs`, `crates/orbit-core/src/unit/distributed/probe.rs`, `crates/orbit-core/src/runtime/authorization.rs`, `crates/orbit-tools/src/builtin/orbit/tests/authorization.rs`, `crates/orbit-cli/tests/tool/tool_list.rs`

### Context

The distributed drain's read-only surface — `orbit.drain.probe` and `orbit.drain.receipt.lookup` [ORB-12495] — required the workspace's `agent` capability and checked it by reading `session.effective_capabilities` inside the application function, because the requirement admits an agent and therefore could not be expressed as an operator row under [MCP advertisement is placement; the capability chokepoint is permission](#mcp-advertisement-is-placement-the-capability-chokepoint-is-permission) decision 4.

That read is only correct on one surface. An MCP session's capabilities are stamped onto the session at `initialize`; a CLI caller's are not, and never were: `orbit tool run` builds its envelope in `local_tool_session_context` with machine identity, transport, and a trace ID, and expresses authority as `CapabilityEnforcement::Enforce` over the process envelope, which only the chokepoint resolves. The session's capability set is empty by construction, so both tools refused every `orbit tool run` call — including the owner's own, on the owner's own checkout — while `orbit tool list` advertised them as active and the MCP server answered the same calls normally. The unit test that should have caught it synthesized `effective_capabilities: {Agent}` for its "owner-local session", a session no production CLI caller sends.

### Decision

1. **The requirement is a governed row like every other.** Both tools list `allowed: [Agent, Operator]` in `GOVERNED_OPERATIONS`, and the application functions perform no capability check of their own. The chokepoint already knows how to resolve a caller on every surface — session grants, then `ORBIT_OPERATOR`, then agent envelope, then interactive terminal, then nothing — so routing the decision through it is what makes the CLI and MCP answers identical, which is the property the surface was documented to have. *Superseded in part: the resolution order is now session grants, agent or managed-run declaration, `ORBIT_OPERATOR`, interactive terminal, nothing, so a declaring agent is admitted as `agent` and the override does not outrank it; the current rule is `CallerCapabilities::resolve_grants` in `crates/orbit-common/src/governance/authorization/caller.rs` (ORB-33914).*

2. **A row that lists `agent` is a floor, and is declared as one.** It says every caller this process can identify may perform the operation and a caller it cannot may not. That is a third reason to appear in the registry, beside out-of-scope destruction and the `Runner` carve-out, and it is written into the registry's own documentation. The pairing rule from decision 4 of the previous entry stands for every other advertised governed tool; the exception is enumerated in `AGENT_FLOOR_GOVERNED_TOOLS` in the guardrail test, which now asserts both directions — an undeclared advertised tool may not list `agent`, and a declared one must.

3. **A handler that needs one more distinction asks for the resolved set.** The receipt lookup's cross-attempt rule (naming another machine's receipt namespace requires `operator`) is input-dependent and cannot be a tool-name-keyed row, so it calls `runtime::authorization::resolved_caller_capabilities`, which applies the shared resolution rather than reading the session. The probe's reported `session.capabilities` come from the same place, so its diagnostics name what the chokepoint actually resolved instead of an empty set.

4. **The owner-local CLI route is covered by the binary, not by a synthesized session.** `crates/orbit-cli/tests/tool/tool_list.rs` spawns `orbit tool run` for both tools against a temp workspace, beside the equivalent coverage [ORB-12581] added for `orbit.drain.claims`.

### Rejected alternatives

- **Have `local_tool_session_context` state the capabilities the CLI caller holds.** Attractive — it is the other half of the same observation — but session grants outrank the override in `CallerCapabilities::resolve`, so pre-resolving `ORBIT_OPERATOR=1` into the session would erase `CallerProvenance::OperatorOverride` and with it the `debug!` record (target `orbit.authorization`) and the audit row that record the escape hatch use. The chokepoint must see the raw envelope.
- **Leave the check in the application function and widen it to accept a CLI caller.** Rejected: it would be a second capability resolver, disagreeing with the chokepoint the moment either changed — the precise failure mode the chokepoint exists to prevent.
- **Stamp the resolved capability set back onto the session context for every tool call.** Tempting, and it would let any handler read the session safely, but the tool host captures the session before the chokepoint runs, so the stamp would have to move the resolution ahead of the decision or be applied in two places. A named helper for the one handler that needs it is smaller and keeps a single resolution point.

### Consequences

- The owner's own machine can call its own read-only drain surface. Both tools answer `orbit tool run` for an operator (TTY or `ORBIT_OPERATOR=1`) and for an agent envelope, matching what `orbit tool list` advertises, and continue to answer an `agent` MCP session.
- A capability-less MCP session is still refused, and now with a denial that names the operation, the required capability, and the remedy for its surface, rather than a bare `capability_refused`.
- Cost: a CLI caller with no session grant, no agent envelope, and no TTY — a bare shell script or a cron entry — is refused both tools and must identify itself, the same trade the original chokepoint entry recorded for governed operations generally.
- Cost: the guardrail table now has an exception list, asserted in both directions, so adding a name requires the same deliberate line as adding a governed tool does. [ORB-13625] added the distributed drain's executor lifecycle — `orbit.task.pull`, `orbit.drain.claim.bind`, `orbit.drain.claim.settle` — on the same floor: a follower's drain holds `agent` and nothing more, and attempt ownership is fenced by the claim journal against the session's own machine, not by a stronger capability. [ORB-24115] added `orbit.drain.claim.effort`, a follower's late effort report for a claim it settled, on the same floor and equally unadvertised: the claim journal accepts it only from the claim's executing machine for its bound run.

## The spec holds cross-surface facts; single-surface facts are an exhaustive match in that surface

**Recorded:** 2026-10-12 · accepted from the 2026-10-12 design review; first applied by [ORB-15932]

### Context

The friction pilot put every fact it could express as data into the spec,
including the CLI's choice of renderer (`CliRender`, whose `TagList` variant
existed only for friction). Facts it could not express stayed on the surfaces,
several of them more than once and behind wildcard arms: the read/write class of
a friction verb was decided in `FrictionOperationTool::execution_kind`
(`_ => Mutating`), in the `Commands::Friction` arm of the CLI registry
(`== List`, else the full runtime), in the redaction policy, and in claimed-worker
routing. Two of those disagreed about `show`, `stats` and `tags`. The
remaining nouns bring more single-surface facts: MCP schema conditionals for
guarded task creation, CLI renderers, ID-addressed routing.

### Decision

Every per-verb fact has exactly one home, chosen by who needs it:

1. A fact needed by two or more surfaces, or by the single tool entry every
   surface traverses, is a field of the spec in `orbit-common`.
2. A fact needed by one surface only is an exhaustive `match` on the verb enum
   in that surface's crate.
3. A surface table for a migrated noun has no wildcard arm. Adding a verb must
   fail to compile wherever a decision about it is owed.

This applies to every noun that migrates and to every new per-verb fact,
including ones nobody has met yet: ask which surfaces need it, then place it.

### Rejected alternatives

- **Everything in the spec.** Kernel enums would grow a variant per noun quirk
  (`CliRender::TagList` was the first), and MCP-only JSON Schema fragments or
  CLI-only request shaping would sit in the leaf crate every surface compiles
  against.
- **Per-surface override tables with a default.** Shorter, but a default is a
  wildcard: a new verb silently inherits whatever the default says, which is how
  `execution_kind` and the CLI runtime choice drifted apart.

### Consequences

- A new verb produces a compile-error checklist across every surface that has a
  decision to make about it, not just the spec and the handler.
- `CliRender` leaves the spec for a CLI renderer table; MCP schema extensions get
  an `orbit-tools` table.
- Cost: one noun's behaviour lives in the spec plus up to one table per surface,
  so reading a verb end to end means opening several files, and adding a verb
  means editing each of them.

## Declare effect, aliases, and redaction in the spec, and validate input once at the tool entry

**Recorded:** 2026-10-12 · accepted from the 2026-10-12 design review; `effect` and `redact` built on friction by [ORB-15932], input validation by [ORB-15933]
**Paths (historical; friction handlers now live in `crates/orbit-core/src/app/friction/mod.rs`):** `crates/orbit-common/src/governance/operation/mod.rs`, `crates/orbit-core/src/adapter/tool_host/friction_tools.rs`, `crates/orbit-core/src/adapter/tool_host/artifact_redaction/policy.rs`, `crates/orbit-tools/src/builtin/orbit/operation.rs`, `crates/orbit-common/src/protocol/tool_input.rs`

### Context

The friction spec declares parameter names, but nothing checks input against
it. Each handler re-reads input by string name and silently accepts spellings
the spec does not list (`required_string(&input, &["body", "description"],
"body")`). Unknown fields are refused only by tools that call
`reject_unknown_tool_fields` themselves, and friction does not. The redaction
policy names `title`, `body` and the `description` alias in a separate file.
The dashboard added its own field-name check (`FrictionCall::set`) to catch
drift the tool entry does not.

### Decision

1. The spec declares each verb's `effect` (`Read` or `Write`) and each
   parameter's `aliases` and `redact` class. Tool execution kind, the CLI's
   default runtime need, the read route for claimed workers and the redaction
   field lists are derived from them.
2. `OperationSpec::parse_input` validates every call once, in the generic
   operation tool's `execute`, which every surface reaches: it resolves aliases,
   refuses retired and unknown fields, checks types, required presence and
   `at_least_one_of`. Handlers read canonical names only.
3. Validation checks presence and shape. Content rules stay in handlers.
4. Unknown-field refusal is introduced per noun as warn-and-audit first, then
   refusal after the 30-day compatibility window.

### Rejected alternatives

- **Typed per-verb request structs (`#[derive(Deserialize)]` with serde
  aliases).** Gives handlers compile-time field access, but declares every
  parameter twice, once in the spec and once in the struct, unless one is
  generated from the other. Kept open as [3_vision.md](./3_vision.md) question 2.
- **Validate in each adapter.** Three validators (CLI, MCP, dashboard) that
  agree only by care, and the deterministic dispatcher would have none.
- **Status quo.** Handlers stay the fifth copy of every parameter name, and the
  aliases they accept stay invisible to every surface and to the compatibility
  window.

### Consequences

- MCP, the CLI, the dashboard and the dispatcher get the same refusal, with the
  same did-you-mean hint, for the same bad input.
- Retiring an alias under the compatibility window is deleting one array entry.
- `rejects_agent_field` and task `add`'s retired creation-time fields became
  `retired_fields` entries.
- Cost: refusing unknown fields is a wire change for callers that send extra
  fields today, and each noun spends a 30-day window in which a mistyped field is
  logged but still ignored.
- Friction's claimed-worker routing stayed an exhaustive surface table in
  [ORB-15932] instead of deriving its read arm from `effect`: its write arms
  carry logic (the `add` → claim rewrite), and a derived read route beside an
  exhaustive verb match would need a wildcard arm.
- Cost: `parse_input` has to reproduce the existing leniency exactly — a
  `StringList` that accepts a string, an array or a comma-separated string — or
  a migration changes what callers may send.

## Migrated CLI verbs execute through the tool path

**Recorded:** 2026-10-12 · accepted from the 2026-10-12 design review; first applied by [ORB-15935] · **Implemented** for auto-task in [ORB-15935], the task reads in [ORB-15937] and the task writes in [ORB-15938]; no workflow-run CLI verb migrates ([ORB-15941])
**Paths:** `crates/orbit-cli/src/command/friction.rs`, `crates/orbit-cli/src/command/auto_task/command.rs`, `crates/orbit-core/src/adapter/tool_host/auto_task_tools.rs`, `crates/orbit-common/src/governance/authorization/catalog/application.rs`, `crates/orbit-common/src/governance/authorization/catalog/operations.rs` and `crates/orbit-common/src/governance/authorization/catalog/types.rs` (anchors repaired in [ORB-21745]), `crates/orbit-cli/src/command/task/operation.rs`, `crates/orbit-core/src/app/task/write.rs`

### Context

The friction CLI executes every verb with `runtime.run_tool`, so the CLI and MCP
reach the same handler through the same capability chokepoint. The task,
auto-task, routine and workflow-run CLIs call core services directly and build
their own parameters: `TaskAddParams` is assembled from input in the CLI's
`add.rs` and again in the tool handler, with different attribution
(`mutation_identity` versus the `model` parameter) and different write
screening.

### Decision

Every migrated CLI verb executes through `run_tool`. A verb the CLI has and MCP
does not becomes a spec with `mcp_scope: None`: registered, unadvertised, and
dispatched the same way. A noun migration that would keep a direct core call is
not a migration.

### Rejected alternatives

- **Derive the CLI from the spec but keep calling the core service.** Keeps
  today's CLI behaviour exactly, but leaves two input-to-parameter mappings and
  two authorization paths per verb, which is the duplication the feature
  exists to remove.

### Consequences

- One handler, one input mapping and one authorization decision per verb, on
  every surface.
- Cost: for task, auto-task, routine and workflow run, migration changes
  behaviour. Capability resolution, audit rows, attribution and write screening
  move to the tool path, so each migration PR documents a behaviour diff on top
  of its help goldens and MCP snapshot.
- Cost: CLI-only verbs become tools, and an unadvertised tool is still reachable
  through `orbit tool run`. A destructive CLI-only verb such as `auto-task
  delete` needs a `GOVERNED_OPERATIONS` row, and a re-blessed authorization
  matrix golden, in the same PR.

**Auto-task outcome ([ORB-15935]).** The six CLI-only verbs (`show`, `toggle`,
`delete`, `restore`, `recover`, `reset`) are tools with `mcp_scope: None`.
`orbit.auto_task.delete` and `orbit.auto_task.reset` are governed `operator`
and unadvertised, and `GOVERNED_TOOL_PLACEMENT` records both: delete discards a
definition's cursor and delivery consumer state, and reset forgets coverage
debt and may abandon an executing action. `toggle`, `restore` and `recover`
stay ungoverned. `toggle` has the authority `orbit.auto_task.update`'s
`enabled` already has, `restore` reinstates a shipped default disabled, and
`recover` never covers, waives or discards an obligation. Shipped activities'
`tool_disallow_list` still names only `add`, `mint` and `update`: the five
CLI-only tools are not in the agent-facing schema set an activity list is
validated against, so a deny-mode activity never grants them. The dashboard's
`auto_task.toggle` and `auto_task.mint` rows are unchanged: the dashboard still
calls the runtime directly and still refuses a non-operator.

**Condition stall clear ([ORB-20156]).** `orbit.automation.clear_stall` is
governed `operator` and unadvertised (`mcp_scope: None`), and
`GOVERNED_TOOL_PLACEMENT` records it: clearing a `match_storm`,
`too_many_matches`, `loop_suspected` or `oscillating` stall lets a condition
fire again, so only an operator decides it, with a required reason kept in the
condition audit.

**Experiment delete ([ORB-20370]).** `orbit.experiment.delete` is governed
`operator` and unadvertised (`mcp_scope: None`), and `GOVERNED_TOOL_PLACEMENT`
records it: deleting an experiment removes its record and event log for good,
and the owner asked for no MCP tool, so it is reached only through
`orbit experiment delete` (and `orbit tool run`). It deletes only a draft,
concluded or abandoned experiment with no live arm assignment and no
concluded arm, so nothing a task or promotion task cites goes away.

**Agent invocation and explorer removed ([ORB-20383]).** The owner's
2026-11-07 direction, recorded in the on-call brief on [ORB-22604], approved
the breaking changes and asked to remove `agent_invoke` and the explorer,
including skills, config and dashboard surfaces. Experiment `exp-2b6d910d`
was concluded with no arm on 2026-11-07. This supersedes the earlier December 1
compatibility date and the requirement to await an explorer-route verdict.

The `orbit run agent` command and `orbit.agent.invoke` tool are removed,
with their operator admission, managed explorer admission, activities and
pipelines. The `agent-invoke` MCP toolset and its special advertisement and
authorization exceptions are removed. Operators dispatch work through tasks
and `orbit run ship`, or use their provider's CLI for a one-off question.
Managed implement and review-repair runs perform their own investigation.

Legacy `workflow.explore.*` and `workflow.purpose_crews.explorer` config
loads with a deprecation warning and is ignored. Stored invocation answers,
run accounting and concluded experiment explorer-uptake fields remain
readable. The task pilot's separate `explore_brief.*` feature was removed later
[ORB-22805].

**Operator attention.** `orbit.attention` is advertised in the default `tasks-read` toolset, annotated read-only, and governed for Agent and Operator. It derives task-level waits without widening source rights. A bound MCP session refuses `all`, `host` and another workspace with `scope_not_permitted`; local CLI callers may select the local registry. Reading the feed changes no state or configuration.

**Fleet notices ([ORB-21211]).** `orbit.notice.post` and `orbit.notice.close`
are governed for the `agent`, `operator` and `runner` capabilities and
`Advertised` in `GOVERNED_TOOL_PLACEMENT`, but registered in the opt-in
`notice` toolset, so a default `orbit mcp serve` never lists them. The catalog
row only requires an identified caller: core derives the poster class
(operator, orchestrator or managed agent) from the session and enforces that
class's rights and limits itself. The reads, `orbit.notice.list` and
`orbit.notice.show`, are ungoverned like the other reads, because every caller
that can reach the workspace may read notices.

**Field-level rows ([ORB-18545]).** A governed `Tool` row may name an input
rather than a tool: `orbit.task.grant_tools` is checked at the chokepoint, in
`authorize_registered_tool`, beside `orbit.task.add`'s or `orbit.task.update`'s
own row whenever the input carries `granted_tools`, as
`orbit.routine.control` is for `expected_enabled`. It is not a registered tool,
so `GOVERNED_TOOL_PLACEMENT` records it unadvertised; denials and operator
overrides are audited under its id like any other row.
`orbit.task.link_delivery` is the same kind of row for `orbit.task.update`'s
`delivery_pr` and `delivery_head`, which link a pull request opened by hand as
the task's delivery ([RB-33](../../runbooks/RB-33-settle-merged-delivery-prs.md#a-pull-request-you-opened-by-hand)).
The update handler records its one decision, and both fields stay with the
operator whether or not the act council is on.
`orbit.auto_task.stop_review` covers `orbit.auto_task` `add`, `update`,
`toggle` and `delete` when they add, switch off, loosen or remove a review Orbit
ships, and `update` when it carries `waive_batch`.
Which definitions are reviews is read from the shipped bodies (a template tag
ending in `code-review` or `security-review`), so the auto-task handler decides
it instead of the chokepoint. A council releases no change to a shipped review
except switching it on, and no waiver.

The measured differences against the pre-migration CLI, from an isolated
fixture run of every verb with and without `ORBIT_OPERATOR=1`:

- **Capability.** `delete` and `reset` now refuse a caller with no capability (a
  non-interactive shell without `ORBIT_OPERATOR=1` or an agent envelope); the
  old CLI performed them. The refusal covers `reset`'s preview (no
  `--reason`) too, because the row governs the tool. A person at a terminal
  is unaffected. An operator override writes an `authorization` audit row.
  The CLI integration tests that delete or reset now set `ORBIT_OPERATOR=1`.
  The other verbs answer as before.
- **Audit rows.** The CLI's own `auto-task <verb>` row is unchanged: same
  subcommand label, `target_id` the definition name (`list` none), same role.
  `add` and `update` now add `artifact_redaction` rows when they redact.
  `delete` still writes its core row.
- **Redaction.** CLI `add` and `update` now redact the template's free text
  (title, body, criteria) and the description before they are stored, as the
  tool always did; the old CLI stored a credential-shaped token verbatim.
- **Output.** `add` and `update` JSON gains `redactions`/`redactions_applied`,
  and `update` gains `effective_enabled`. `list` JSON with `--all` gains
  `inactive_plugin` on an inactive row. `show`, `list`, `toggle`, `mint`,
  `restore`, `recover`, `reset` and `delete` JSON otherwise match, and every
  text rendering is byte-identical.
- **Attribution.** Unchanged: `created_by`/`updated_by`/`deleted_by` resolve to
  the same actor (`operator`, or `unknown` for an unidentified caller).
- **Input.** Optional strings and list items are trimmed, as for every
  registry-derived CLI. Flag-combination errors (`--waive-batch` without
  `--waiver-reason`, `--replay-history` with `--adopt-settings`) are refused by
  the CLI's `prepare` table or the handler with an `invalid input` error rather
  than by clap's usage error. `add` checks `required_tools` before the write on
  every surface, so a refused tool name no longer leaves a definition behind
  over MCP.

**Task reads outcome ([ORB-15937]).** `show`, `list`, `eligible` and `lint`
execute through `run_tool`; `orbit.task.lint` is a CLI-only tool
(`mcp_scope: None`, registered inactive as before). None is governed. The
Step 0 baseline ran 74 argv cases (text and `--json`, every flag and the
refusals) on one fixture with the old and new binaries, then on a fixture
the new binary built, because a binary that joins another binary's store
generation skips its CLI audit row. Standard output was identical in every
case except `lint`'s elapsed milliseconds. The measured and reviewed
differences:

- **Audit rows.** The CLI rows keep their subcommand labels and target IDs;
  `list` and `eligible` rows now carry target type `task`, as `show` and
  `lint` did.
- **Usage errors.** `lint <ID> --status …` and `list`/`eligible --limit 0`
  were clap usage errors (exit 2, no audit row). The handler now refuses them
  (exit 1, `invalid input`, a failed audit row). The `lint` message is
  "`status` narrows the sweep and cannot be combined with `id`".
- **One answer on every surface.** The MCP and `orbit tool run` `show` full
  record gains the `next_step` and `final_recovery` the CLI printed. `list`
  accepts `external_ref` and `has_ref`, and applies `priority` outside the
  bounded view, which it previously ignored. An empty `list` page reports
  `unindexed_bundle_count`, which the CLI turns into its existing reindex
  error. Counting missing bundles remains observational, including an
  unselected explicit data root without a workspace config; replica reads
  keep owner task bundles hidden. The CLI `show` resolves relation targets
  through the bounded status index MCP uses, so a cross-workspace reference
  gets the same status label on both.
- **Field selection.** CLI `show --fields delivery` now returns the delivery
  observation, as the tool always did. A blank `--fields ''` is dropped, which
  shows the full record, instead of being refused; an empty selector over MCP
  is still refused, with the message "task show field selectors must not be
  empty".
- **Unknown fields.** `orbit.task.eligible` used to refuse an unknown field;
  like every migrated verb it now warns and audits it in warn mode (§4).
- **Input.** Optional strings are trimmed, as for every registry-derived CLI.
- **Schemas.** The MCP snapshot moved only for `orbit.task.list` (the
  `external_ref` and `has_ref` filters and the `priority` wording). The
  inactive `orbit.task.lint` schema now matches its spec.

**Task writes outcome ([ORB-15938]).** `add` and `update` execute through
`run_tool`, and one core handler assembles their parameters on every surface.
The operator command's options that MCP does not have travel in a hidden
`cli_options` object that only the task command may send
([2_design.md §9](./2_design.md#phase-3b-task-writes-implemented)). Neither
tool is governed anew. The Step 0 baseline ran 59 argv cases (every `add` and
`update` flag, the environment identities and the refusals) and the audit
list on a fixture each binary built, comparing standard output, standard
error and exit codes after normalising timestamps, paths, hashes and randomly
drawn crews. `update --host` routing is covered by the existing replica
routing tests, which pass unchanged. Every case matched except these, all
reviewed:

- **Redaction.** `add` and `update` now redact credential-shaped text in
  free-text fields (title, description, comment and the other `redact`
  parameters) before it is stored, as the tool always did; the old CLI
  stored it verbatim. The JSON gains `redactions_applied` and `redactions`,
  and each redaction writes an `artifact_redaction` audit row.
- **Usage errors.** `update --note` without `--approve`, `--approve` with a
  field edit or status, `--force` without `--status`, and an unknown
  `--pr-status` were clap usage errors (exit 2, `usage_error`, no audit row). The handler or `prepare` table now refuses them
  (exit 1, `invalid input`, a failed audit row): "`note` is recorded on an
  approval; pass it with `approve`", "`approve` takes the task's next approval
  step and cannot be combined with field edits or a status: <fields>",
  "`force` applies a status change; pass it with `status`", and "unknown PR
  status '<value>': expected `approve` or `request-changes` (empty string
  clears)".
- **Input.** Optional strings and list items are trimmed, as for every
  registry-derived CLI. An explicit JSON `null` is absent, except `update`'s
  `crew: null`, which is still refused.
  Ordinary task writes retain the legacy singleton `relations` object and
  trimmed, case-insensitive `true`/`false` strings for `allow_missing_context`
  and update's `allow_drop_system_tags`. The task adapter normalizes only
  those fields after guarded-mode preemption and before strict spec parsing;
  guarded contracts and other nouns keep their existing shape checks. A
  `relations` array replaces the list, `[]` clears it, and `null` preserves it.
- **Attribution.** The CLI passes `--model`, else the environment's agent
  model or name, as the tool's `model`, so attribution goes through tool
  identity resolution. The baseline's `created_by`, `updated_by` and history
  actors are unchanged.
- **Unknown and retired fields (historical migration behavior).** At the time
  of this migration, the tool registry's schema check refused retired and
  unknown fields first with "unknown field '<name>'". The specs kept the
  tools' own retired-field messages for a direct handler call, and both
  writes refused unknown fields rather than warn (§4).
- **Schemas and help.** The MCP snapshot and the `add` and `update` help
  goldens are byte-identical.
- **Not migrated.** The dashboard's task create and update routes still
  call the runtime directly.

**Workflow-run outcome ([ORB-15941]).** The five workflow tools are served by
the generic tool from a tool-only noun ([2_design.md §9](./2_design.md#phase-4-workflow-run-implemented)).
No `orbit run` or `orbit job` subcommand migrates. Each overlapping
subcommand is a wider operation than its tool. A local caller with no
capability runs `run ship`, `run show`, `run history`, `run auto --stop`
and `job resume`; the tools are governed `operator` and refuse that caller.
`run_tool` would therefore govern a CLI the baseline leaves open. Serving the
CLI-only inputs instead takes a new `mcp_scope: None` tool, which moves the
authorization golden this phase must keep. Phase 3c kept contention
hand-wired for the same reason. The inventory:

| CLI subcommand | Tool | Verdict |
|---|---|---|
| `run ship` | `orbit.workflow.ship` | Keep. Adds `--complete`, which the tool refuses by contract ([ORB-11187]); auto-selection with no task IDs; `--strict-worker-containment`; and the registry-checkout ship-mode fallback |
| `run show` | `orbit.workflow.run.show` | Keep. Optional ID defaulting to the latest run, `--step`, `--no-reconcile` and `--verbose`, plus pull-claim, crew-window, drain-summary, lock-holder and root-cause sections the tool does not return |
| `run history` | `orbit.workflow.run.list` | Keep. `--task`, several states, a relative `--since`, `--incidents` and a default of 50 rows, answered as `{runs}` where the tool answers `{items}`. `--failures` is CLI-only and answers `{failures}`: one row per task and root cause |
| `run auto` | `orbit.workflow.auto` | Keep. A different operation: `--pull`, complexity pools, `--allow-crew` and strict containment, with no resize, force or status; those are `run concurrency` and `run readiness` |
| `job resume` | `orbit.workflow.run.resume` | Keep. Another noun's CLI, with `--wait` |
| `run ship-sweep`, `task-pilot`, `job`, `logs`, `events`, `trace`, `settlements`, `cancel`, `concurrency`, `extend`, `readiness`, `profiles` | none | Keep: no workflow tool to share a handler with |

The Step 0 baseline ran 87 cases against a fixture each binary built: 67
`tool run` calls across the five tools with and without capability and under
a run ID, three tool schemas, six help pages, ten CLI counterparts (four
of them without capability) and the audit list. Standard output,
standard error and exit codes were compared after normalising paths and
times. The help pages, schemas and CLI cases are identical, and the MCP
snapshot and authorization golden are unchanged. These differences remain,
all reviewed:

- **Input checked at the tool entry.** A non-object input is refused as
  "orbit.workflow.ship input must be a JSON object" rather than "missing
  `task_ids`". A negative `run.list` `limit` is refused as "must be a
  non-negative integer" rather than "must be a positive integer". A
  non-boolean bounded `include_catalog` names the field in backticks. A
  `workflow.auto` call with neither `action` nor `workspace` names `action`,
  the first declared field, where it named `workspace`.
- **Types before content.** Auto's `for_seconds: "abc"` is refused as "must
  be a non-negative integer" rather than with the drain's window message.
  When several fields are malformed, the first mistyped one is named: a
  string `complete` before an out-of-range `concurrency`. Values of the
  right type still get the drain control's own messages.
- **Null is absent.** `run.show` with `view: null` reads the full record and
  `run.list` with `include_catalog: null` lists, where both were refused.
- **Unknown fields (migration capture, 2026-10-13; current workflow operations refuse unknown fields).** Ship, run show, list and resume warned about and audited an
  unknown field ("ignored unknown input field"), adding one `unknown_field`
  audit row per call; the field had no effect. `workflow.auto` refused
  them as before, and its bounded and status modes keep their allowlists.

**Review and lifecycle outcome ([ORB-15940]).** `orbit task review-reset`
and `orbit task reconcile-review` already executed through `run_tool`, so
they keep the tool path; they are now registry-derived
([2_design.md §9](./2_design.md#phase-3d-task-review-and-lifecycle-implemented)).
Reject and delete have no CLI. The Step 0 baseline ran 33 cases against a
fixture each binary built: the four reconcile-review actions and review-reset
on the CLI with and without operator authority and in text and JSON, 17 `tool
run` calls across the four tools (unknown, misspelled and identity fields,
a bad action, missing fields, a string boolean, a managed run, and reject
and delete while inactive), the tool list and the audit list. The six help
goldens, the tool list, the MCP snapshot and the authorization golden are
unchanged, and so is every other case after normalising paths and times,
except these, both reviewed:

- **Types at the tool entry.** `review_reset` with
  `adopt_configured_budget: "true"` is refused as "`adopt_configured_budget`
  must be a boolean"; the old tool read the string as `false` and went on.
- **One authorization row.** `reconcile_review` with no `id` is refused at
  the tool entry, so it writes one operator-override audit row where the old
  tool wrote two. Its message is unchanged.

`orbit task reconcile-review status --reconciliation` is trimmed like every
optional string on a registry-derived CLI, and `review-reset` sends
`adopt_configured_budget` only when the flag is set; the handler's default is
the value the old command sent. Delete still accepts `force` as a `"true"`
or `"false"` string.

Phase 5 migrated the search query path. Its Step 0 captured 62 calls on
isolated fixtures, including representative plain/JSON queries, partial-match
notes, tag/status/limit filters, query refusals, reindex and tool friction
listings, with and without `ORBIT_OPERATOR=1`. The candidate matches search
output, exit status and stderr in that capture, and all 48 CLI audit rows have
the same command, subcommand, target, role and status. Search remains
ungoverned and read-only; it writes no task/friction attribution. Root search
and reindex help are frozen from the pre-migration binary.

The generic adapter trims optional strings and list entries and drops blank
list entries before dispatch, as for the earlier migrated CLIs. The tool keeps
its legacy string booleans and scalar-tag semantics. Supplying a canonical
field together with its alias is now refused by the shared parser instead of
silently choosing one, and unknown fields at the generic entry then warned and audited. Current search operations refuse them.
The ordinary tool transport's existing schema admission still runs first.
The tool's u32 limit bound now also applies to the query CLI. These parser
rules are shared kernel behavior; the representative capture does not claim
exhaustive equivalence for malformed inputs.

## Migrate the remaining nouns on a plan, not on contact

**Recorded:** 2026-10-12 · accepted from the 2026-10-12 design review; migration tasks tagged `operations-as-data`, starting with [ORB-15932]

### Context

The friction pilot ([ORB-10358], 2026-07-26) set the touch-it-move-it ratchet:
the next feature that touches a hand-wired noun migrates it. In the eleven weeks
since, task, auto-task and workflow run all changed often, and no noun migrated.
The ratchet depended on a reviewer noticing, at review time, that a change
counted as touching a noun, and on the author accepting a migration as the price
of an unrelated feature. Neither happened.

### Decision

Migrate the remaining nouns in a planned order, one Orbit task per phase (tagged
`operations-as-data`), as in [2_design.md §9](./2_design.md#9-migration-plan).
Migration progress was measured with two counts: hand-written
`impl Tool for` under `crates/orbit-tools/src/builtin/orbit/`, and
`OrbitBuiltinAction` variants that are not the `Desktop*` actions or a noun's
single variant. The tracked code-health sweep is disabled by default, runs every
4,320 minutes when enabled, and does not collect these counts. This amends the adoption model of bearing 1 of
[North-star architecture bearing: operations as data behind an operation registry](../orbit-core/4_decisions.md#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry)
only; the migration is still incremental, one noun at a time.

### Rejected alternatives

- **Keep the ratchet.** Its eleven-week record is the evidence against it.
- **A CI check that fails on a new hand-written tool.** Turns the ratchet into a
  merge gate, which Orbit does not use on `agent-main`; a reported count gives
  the same visibility without blocking unrelated work.
- **Big-bang migration.** Rejected by the north-star decision for the same
  reasons it gave: churn across every surface with no incremental payoff.

### Consequences

- The scoped transition ends at phase 5. Explicit exceptions remain hand-wired
  where there is no equivalent second surface; §9 records each verdict.
- Cost: migration tasks compete with feature work for drain capacity, and a
  phase runs even when no feature currently needs that noun.

## Superseded: ID routing was keyed by tool name

> **Superseded on 2026-11-02.** The decision below records the former
> name-list implementation and no longer describes current routing. Builtin
> routes are declared through [`OperationSpec::id_route`](../../../crates/orbit-common/src/governance/operation/spec.rs)
> or [`Tool::declared_id_route`](../../../crates/orbit-tools/src/tool.rs), then
> resolved from registered builtin definitions in
> [`mcp/rules.rs`](../../../crates/orbit-tools/src/mcp/rules.rs).

**Recorded:** 2026-10-13 · [ORB-15937]
**Historical code anchors:** `crates/orbit-cli/src/command/operation/spec.rs::task_operation`, `crates/orbit-cli/src/command/host_route/preflight.rs::routed_command_id`, former `ID_ROUTED_TASK_TOOLS` name list

### Context

At the time, the accepted decision treated ID routing as a cross-surface fact:
`orbit task show` and `orbit.task.show` over MCP both followed a task ID to the
host its prefix named and the workspace that owned it. Under
[The spec holds cross-surface facts](#the-spec-holds-cross-surface-facts-single-surface-facts-are-an-exhaustive-match-in-that-surface),
that pointed at a spec field. Two tool-name lists held it for every task-ID
tool, migrated or not: `ID_ROUTED_TASK_TOOLS` (host prefix
routing: `show`, `update`, `reject`, `delete`, `artifact get`/`put`, the
review tools) with `NOT_ID_ROUTED_TOOLS` giving the reason a required-ID tool
such as `orbit.friction.show` does not route, and `ID_RESOLVED_WORKSPACE_TOOLS`
(owner workspace binding: `show` and `artifact get`). The federated MCP, the MCP
server, `orbit tool run` and the CLI host preflight read them by tool name.
Phase 3a migrated only `show` of those tools. Later, `lint` accepted an
optional ID for its workspace sweep, so it no longer belonged in the
required-ID exclusion table. It kept the selected workspace on both its
single-task and sweep paths.

### Decision

The decision kept ID routing keyed by tool name in those lists. A migrated
verb's CLI derived its routing from them by its spec's `tool_name`, as
`task_operation` and the host preflight did, and wrote no routing of its own.
It proposed revisiting the choice when every tool in the lists had a spec, so
a `routing` field could replace them without leaving a second home behind.

### Rejected alternatives

- **A `routing` field on `OperationSpec`.** Until the last task-ID tool
  migrated, the fact would have lived in the field for migrated verbs and in
  the lists for the rest, two homes for one fact. The lists also recorded the
  negative case with its reason, which a field on migrated specs alone would
  not have covered.
- **A CLI override per verb, as before.** The hand-wired task arm restated
  the owner binding for `show` beside the shared list; that copy is the kind
  of drift the shared list was introduced to stop ([ORB-12263]).

### Consequences

- In that design, every surface routed a task ID from the same two lists, and
  the routing tests (`global_artifacts_and_workspace_selectors`, the
  `host_routing` and `workspace_selector` suites) guarded them.
- Cost: the lists were strings, not compiler-checked against the registry. A
  renamed tool silently lost its routing until a routing test failed, and a
  new task-ID verb had to be added to a list by hand rather than being
  prompted by a compile error.

## A multiplexed tool's action is an enum parameter; per-action rules are guarded modes

**Recorded:** 2026-10-13 · [ORB-15941]

### Context

`orbit.workflow` action `auto` and `orbit.routine.control` multiplex several modes
behind selectors. Each mode accepts its own fields and may reach a different
host action: auto's `status` is a desktop read accepting `workspace`, `task`,
`concurrency`, `limit` and `allow_crew`, while `start`, `stop` and `resize` reach the drain
control, which refuses a field from another action by name ("`force` is a
stop setting; start does not accept it"). Routine control's `list` and
`toggle` differ in the same way. The kernel declares one flat parameter list
per operation.

### Decision

A multiplexed tool is one operation, and its selector is a
`ParamType::Enum` naming every action. The spec declares the union of the
actions' fields with their shipped types, so type checks and unknown-field
handling cover every action. Which fields an action accepts, and which host
action serves it, belongs to the noun's surface table. An action served by
another host action is a `guarded_mode` that checks its own allowlist. An
action served by the verb's handler leaves its field rules to that handler.
This applies to each multiplexed tool that migrates. Phase 5 kept
`orbit.routine.control` hand-wired because its routine CLI operations have
different contracts; a future equivalent surface can use this shape.

### Rejected alternatives

- **A kernel `Action` parameter kind with per-action field sets.**
  `parse_input` would refuse a field outside the named action's set, so the
  spec would hold the whole contract. But each action is served by one table
  or the other, and its field rule belongs where it is served. A
  kernel-level set would duplicate the drain control's worded refusals or
  replace them with generic ones. It would also add a variant every surface
  adapter must handle, for two tools.
- **One operation per action** (`orbit.workflow.auto.status`, …). Clean
  specs, but it renames shipped tools and moves the MCP snapshot and the
  authorization golden.

### Consequences

- The MCP schema stays flat and identical to the shipped one; the actions
  are still listed in the selector's description.
- Cost: no surface can read an action's accepted fields from the spec. A
  reader opens the surface table or the handler to learn them, and a field
  meant for one action passes the type check on every action, so the action
  rule must be written and tested where the action is served.
- **Amended 2026-10-13 ([ORB-15940]):** a command line may spell the actions
  as subcommands. `orbit task reconcile-review` shipped one subcommand per
  action, each with its own arguments, so the kernel gained
  `CliArgKind::Actions`: a CLI binding on the selector that lists each
  action's subcommand and arguments. It is not the rejected kernel field
  set. `parse_input` never reads it, the wire schema stays flat, and the
  handler still owns which fields an action accepts. The subcommand's
  arguments say only what that command line offers.

## Task References

- [ORB-15932], [ORB-15933], [ORB-15935] — first applications of the 2026-10-12
  kernel v2 decisions (friction kernel port, input validation, auto-task).
- [ORB-10358] — piloted [North-star architecture bearing: operations as data behind an operation registry](../orbit-core/4_decisions.md#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry) bearing 1 on the friction noun; produced the
  split table, the derived adapters, and the frozen-surface method.
- [ORB-15932] — built kernel v2's structure on friction: `effect`, `redact`,
  `NounSpec`, the generic tool and CLI adapters, and the CLI surface tables
  that replaced `CliRender`.
- [ORB-15933] — built `parse_input` at the tool entry on friction in warn mode,
  with `aliases`, `retired_fields` and `at_least_one_of` in the spec.
- [ORB-15935] — migrated auto-task through the tool path, governing its
  destructive CLI-only verbs.
- [ORB-15937] — migrated the task read verbs through the tool path and kept ID
  routing keyed by tool name.
- [ORB-15938] — migrated task `add` and `update` through the tool path, with
  the operator command's options in a hidden `cli_options` object.
- [ORB-15940] — migrated the task review and lifecycle tools, spelled
  reconcile-review's actions as CLI subcommands, and kept the tool-less task
  subcommands hand-wired.
- [ORB-15941] — migrated the workflow-run tools onto a tool-only noun, kept
  every `orbit run` and `orbit job` subcommand hand-wired, and settled the
  multiplexed-action shape.
- [ORB-18545] — added the field-level `orbit.task.grant_tools` row that gates
  a task's operator-granted tools.
- [ORB-11187] — made completion authority an operator decision the ship tool
  does not accept.
- [ORB-12263] — made `orbit tool run` and `orbit task artifact get` share the
  owner-workspace list with MCP instead of keeping their own.
- [ORB-18473] — added the experiment noun with operator-only, advertised
  writes.
- [ORB-10453] — recorded that destructive-operation authorization had no
  chokepoint outside the MCP surface.
- [ORB-10478] — reconciled MCP tool advertisement with capability
  enforcement for operator-only tools.
- [ORB-10534] — exposed the workflow execution surface as operator-only
  MCP tools.
- [ORB-10711] — added claim-gated remote command execution.
- [ORB-10736] — removed the native project-learning subsystem from Orbit.
- [ORB-10927] — fixed governed tools being permanently unreachable over
  MCP because no session was ever granted.
- [ORB-12495] — exposed key-bound claim lifecycle APIs with read-only
  preflight for distributed drain.
- [ORB-12563] — made dashboard `web connect` grant operator capability by
  default.
- [ORB-12581] — recorded that `orbit.drain.claims` was unreachable from
  every surface.
- [ORB-12582] — recorded that the drain read-only surface refused every
  `orbit tool run` call.
- [ORB-13625] — enabled follower pull with owner mutation tools and the
  routed PullPeer for distributed drain.
- [ORB-13832] — retired orbit-tools unit tests to the keep list.
- [ORB-15943] — verified the authorization golden still catches tool
  placement and permission drift.
- [ORB-18448] — stopped advertising operator-only tools to agent MCP
  sessions that can never call them.
- [ORB-20156] — added the operator-only condition `clear_stall` tool.
- [ORB-20370] — added the operator-only, unadvertised experiment `delete` tool.
- [ORB-20383] — removes both operator invocation and explorer delegation.
- [ORB-21211] — added the governed fleet notice writes in the opt-in `notice`
  toolset.

- [ORB-21745] — repaired the authorization catalog source anchors after the
  catalog split.
- [ORB-22604] — recorded the on-call direction approving removal of agent invocation and the explorer
- [ORB-22805] — removed the explore brief feature and its `workflow.explore_brief.*` keys
- [ORB-22807] — removed the visual review tools, including the governed
  `orbit.visual.accept_dispute` row.
- [ORB-22808] — deprecated unused config keys and simplified the config surface
- [ORB-23047] — took dashboard governed-write authority from session state only
- [ORB-34922] — the press binding spec, which replaces "no per-launch request credential"
- [ORB-34960] — built stage 1 of the press binding: key, ticket, token, `orbit web open` and a gate that refuses nothing yet
- [ORB-34964] — switched the press gate on: a write to an `--operator` dashboard needs an enrolled browser or the forward socket
- [ORB-24115] — added `orbit.drain.claim.effort` for a follower's late effort report on the governed floor
- [ORB-26835] — placed the brokered resident recovery action in the task-repair toolset.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

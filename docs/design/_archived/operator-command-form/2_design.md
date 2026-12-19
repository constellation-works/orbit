---
title: Operator Command Form — Design
owner: gemini
created_date: 2026-12-09
updated_date: 2026-12-19
last_validated: 2026-12-09
status: Deprecated
feature: operator-command-form
doc_role: design
type: design
summary: "How seats execute granted operator acts via narrow federated MCP tools under attended-seat session bindings, preserving ORBIT_OPERATOR=1 parity and avoiding env prefixes and ssh wrappers."
tags: [operator-command-form, federated-mcp, permissions, formation]
paths: ["crates/orbit-common/src/governance/authorization/**", "crates/orbit-core/src/app/resident/**", "crates/orbit-mcp/src/federated/**", "crates/orbit-tools/src/builtin/orbit/**"]
related_features: [federated-mcp, human-decision-channel, standing-residents, granted-tools]
related_artifacts: [ORB-33886, ORB-33882, ORB-33806, ORB-12564, ORB-21263]
---

# Operator Command Form — Design

[Overview](./1_overview.md) · [Decisions](./4_decisions.md)

This document specifies how an interactive Formation seat executes granted operator-only Orbit acts in a command form that a seat-home permit (`formation#326`, [ORB-33882]) can allow, without `ORBIT_OPERATOR=1` prefixes, without `ssh` wrappers, and without weakening Orbit's operator authorization boundary. It builds on [federated MCP](../../federated-mcp/2_design.md) and extends the attended-seat session-rights binding in [decision routing §6.2](../../human-decision-channel/specs/decision-routing.md#62-an-attended-shift-if-the-residue-calls-for-it) across federated hosts. Nothing here is implemented yet; this document remains `Draft` until the operator approves it.

---

## 1. Today's Refusals and Why Permits Alone Miss Them

### 1.1 How `ORBIT_OPERATOR=1` and CLI routing work today

Orbit's capability chokepoint resolves every caller through `CallerEnvelope` and `CallerCapabilities::resolve` in [`crates/orbit-common/src/governance/authorization/caller.rs`](../../../../crates/orbit-common/src/governance/authorization/caller.rs):

- **CLI invocations (`CapabilityResolution::ProcessEnvelope`)** read `CallerEnvelope::from_process_env`:
  1. Non-empty `session_capabilities` wins (`CallerProvenance::Session`).
  2. Otherwise, if `agent_context_declared(env)` is true (`ORBIT_AGENT_NAME`, `ORBIT_AGENT_MODEL`, `ORBIT_MANAGED_RUN_CONTEXT`, or `ORBIT_TASK_ACTOR_KIND=agent` in [`crates/orbit-common/src/governance/authorization/env.rs`](../../../../crates/orbit-common/src/governance/authorization/env.rs)), the caller receives `McpCapability::Agent` only (`CallerProvenance::AgentEnvelope`), even if `ORBIT_OPERATOR=1` is set.
  3. Otherwise, `ORBIT_OPERATOR` (`1|true|yes|on`) grants `McpCapability::Operator` (`CallerProvenance::OperatorOverride`) and writes an `authorization` audit row ([`crates/orbit-runtime/src/stored/authorization.rs`](../../../../crates/orbit-runtime/src/stored/authorization.rs)).
  4. Otherwise, an interactive terminal (`stdin.is_terminal() && stderr.is_terminal()`) grants `McpCapability::Operator` (`CallerProvenance::InteractiveTerminal`).
  5. Otherwise, an unmanaged local transport or bare piped shell holds no capability (`LocalCli` / `Unknown`).
- **Child environment scrubbing:** [`crates/orbit-common/src/security/child_env.rs`](../../../../crates/orbit-common/src/security/child_env.rs) treats `ORBIT_OPERATOR` as a privilege-bearing `ORBIT_*` variable (`is_privilege_bearing_orbit_name`) and strips it from allowlisted, crew-overlaid, and inherited child environments for managed agent runs.
- **MCP sessions (`CapabilityResolution::SessionOnly`)** read `CallerEnvelope::mcp_session`, which ignores `ORBIT_OPERATOR` and `interactive_terminal` completely. Capabilities are fixed once at server startup (`orbit mcp serve` -> `Agent`; `orbit mcp serve --operator` -> `Operator`).
- **CLI remote routing refuses operator lifecycle switches and lacks config routing:** [`crates/orbit-cli/src/command/host_route/`](../../../../crates/orbit-cli/src/command/host_route/mod.rs) routes many task verbs by ID prefix, but [`unroutable_update_refusals`](../../../../crates/orbit-cli/src/command/task/operation.rs) explicitly refuses `--approve`, `--force`, and `--discard-candidate` with a prompt to run `ssh <host> orbit task update ...`, and `orbit config set` has no host-routing arm in `may_route`.

### 1.2 Why permits cannot cover `ORBIT_OPERATOR=1` or `ssh`

Inside a provider session (Claude Code or Codex), shell tools run with piped `stdin` and `stderr`, so `interactive_terminal` is false. Seats therefore reached for `ORBIT_OPERATOR=1 orbit ...` locally and `ssh <owner-host> "..."` for owner-host actions. Under `formation#326`, Formation's `house check` rejects any permit prefix containing an environment assignment or starting with a remote runner (`ssh`), and Claude Code's `Bash(...)` matcher does not strip unknown environment variables or inspect inside `ssh` command strings. Two of the four refusal kinds observed on 2026-12-08—captains approving under `ORBIT_OPERATOR=1` and operator-only verbs run over `ssh` on the owner host—therefore stay blocked even with seat-home permits.

---

## 2. Claude Code Permission-Matching Facts

Every provider permission-matching assumption this design relies on is recorded below with its provenance. None of these rules has been executed in an automated or manual test in Orbit yet; all Claude Code behaviors are taken from documentation (`formation#326` and Claude Code's permissions documentation) and remain items for `formation#326` Stage 0 to verify in a live run.

| # | Permission-matching fact relied on | Status | Source |
|---|---|---|---|
| F1 | `permissions.allow` `Bash(...)` rules strip only a fixed set of known-safe leading environment variables (e.g. `NODE_ENV=test`) and do **not** match past an unknown assignment such as `ORBIT_OPERATOR=1`. | **From documentation (not tested)** | Claude Code permissions docs; cited in [ORB-33886] and `formation#326 §1` |
| F2 | `permissions.allow` `Bash(...)` rules strip a fixed set of local wrappers (`timeout`, `time`, `nice`, `nohup`, `stdbuf`, `command`, `builtin`, `noglob`), **not** `ssh`. Because `ssh` is the leading executable and the remote command is a quoted argument, a narrow prefix cannot allow one remote Orbit verb without allowing arbitrary remote commands. | **From documentation (not tested)** | Claude Code permissions docs; cited in [ORB-33886] and `formation#326 §1` |
| F3 | `permissions.allow` evaluates MCP tools under `mcp__<server>__<tool>` in a separate namespace from `Bash(...)`, without shell parsing, environment-variable prefixes, or `ssh`. | **From documentation (not tested)** | Claude Code permissions docs; `formation#326 §1, §4` |
| F4 | An MCP allow rule permits a tool **whole** (`mcp__<server>__<tool>`); `permissions.allow` cannot allow one argument or `action` on a shared MCP tool while prompting on another. | **From documentation (not tested)** | `formation#326 §1` |
| F5 | Compound shell commands (`&&`, `\|\|`, `;`, `\|`) require each subcommand to match an allow rule independently. | **From documentation (not tested)** | Claude Code permissions docs; `formation#326 §1` |
| F6 | Each session started in a seat home loads that folder's `.mcp.json` and runs its own stdio MCP server process; if multiple sessions or subagents share one server process, they share its server-minted `origin_session_id`. | **Not checked** | [decision routing §11](../../human-decision-channel/specs/decision-routing.md#11-concerns--honest-limitations); `formation#326 §3, §13` (Stage 0 check) |
| F7 | Claude Code treats `.claude/` configuration files as protected (prompting or classifier-gating edits in auto mode). | **From documentation (not tested)** | `formation#326 §8` |
| F8 | Codex reads MCP server definitions from `.codex/config.toml` and experimental shell prefix rules from `.codex/rules/formation.rules`; its MCP approval behavior in a seat home is unverified. | **From documentation (not tested)** | `formation#326 §4, §13` (Stage 4 check) |

---

## 3. Chosen Mechanism and Alternatives Rejected

### 3.1 Chosen mechanism: Narrow MCP tools on the federated server, authorized by Orbit's attended-seat binding

A seat runs granted operator-only acts through **dedicated, narrow MCP tools on Orbit's federated MCP server (`orbit mcp serve --mode federated`)**, launched **without `--operator`**, and authorized inside Orbit by the **attended-seat session-rights binding** specified in [decision routing §6.2](../../human-decision-channel/specs/decision-routing.md#62-an-attended-shift-if-the-residue-calls-for-it) (extended across federated destinations in §5 below).

How the two layers fit together:

1. **Formation seat home (host UX permit layer):** The operator's `formation home apply --confirm` writes `.mcp.json` (and `.codex/config.toml`) in the rank's home with `orbit mcp serve --mode federated --role <rank-role>` (never `--operator`), and writes the permitted `mcp__orbit__<tool>` entries into `.claude/settings.json` only when the rank holds the matching standing grant in Formation's catalog.
2. **Orbit federated MCP + Core (authority layer):** The federated server runs with `McpSessionAuthority::Agent` and mints an in-memory `origin_session_id` at startup. Until the session attends a seat via `orbit.resident.control` (`takeover` + `attend`, requiring human approval through `resident_authority`), it holds `McpCapability::Agent` only. Once attended, Orbit's cycle guard (`admit_resident_cycle_call` in [`crates/orbit-core/src/app/resident/guard/grant.rs`](../../../../crates/orbit-core/src/app/resident/guard/grant.rs)) authorizes only the operations covered by that mandate's human-granted `ResidentRight`s, within its covered workspaces, before its deadline, and subject to `[consensus.decisions]` and the consensus floor.

### 3.2 Why it beats the alternatives

| Alternative | Why it fails or is strictly worse |
|---|---|
| **CLI flag in place of `ORBIT_OPERATOR=1`** (e.g. `orbit --operator ...` or `orbit task update --approve --operator`) | **Allows self-elevation by naming a flag:** In a piped provider shell (`interactive_terminal == false`, `ORBIT_AGENT_*` unset), `CallerEnvelope::from_process_env` cannot tell a granted seat from an ungranted caller. If a CLI flag granted `Operator` like `ORBIT_OPERATOR=1` does today, any seat could pass `--operator` on an ad-hoc prompt or append `--operator` to a broader `Bash(orbit task update *)` permit meant for ordinary comments. A one-shot CLI subprocess also has no host-minted `origin_session_id` for Orbit to bind to a mandate, and Orbit does not read Formation's catalog ([decision routing §9](../../human-decision-channel/specs/decision-routing.md#9-delivery)). Finally, a CLI flag does not solve `ssh` wrapping because `orbit task update --approve` and `orbit config set` do not route across hosts in [`crates/orbit-cli/src/command/host_route/`](../../../../crates/orbit-cli/src/command/host_route/mod.rs). |
| **Blanket `--operator` on the seat home's `.mcp.json`** (`orbit mcp serve --mode federated --operator`) | **Over-broad and bypasses Orbit grants:** Under `CallerEnvelope::mcp_session`, `--operator` grants full `McpCapability::Operator` to *every* tool served by that MCP server across *all* enabled toolsets. Because Claude Code allows an MCP tool whole (Fact F4), permitting `mcp__orbit__orbit_task_update` for comments on an `--operator` server would grant `TaskFieldWriter::Operator` powers (`granted_tools`, `repilot`, review-skip tags) on every update, and Orbit would perform no per-right, deadline, workspace-scope, or consensus check (`holding no Orbit grant` would still execute operator acts whenever `.mcp.json` carried `--operator`). |
| **Static mandate flag on `.mcp.json`** (`orbit mcp serve --mandate <id>`) | **Already rejected in [decision routing §10](../../human-decision-channel/specs/decision-routing.md#10-alternatives-rejected):** A static launch flag grants a mandate to every session launched from that configuration with no per-shift human consent (`resident_authority`), no takeover/release boundary, and no session-scoped lifetime. |
| **Broadening CLI host-routing without MCP** | Even if `host_route/` learned to route `--approve` and `config set`, CLI calls still lack a session identity to replace `ORBIT_OPERATOR=1` without falling back to a self-asserted CLI flag. Using federated MCP handles both the command form (`mcp__<server>__<tool>`) and cross-host transport in one mechanism ([CP-3](../../../standards/principles/principles.md#cp-3-one-way-to-do-a-thing)). |

---

## 4. Operator Check Strength and Grant Enforcement

### 4.1 No weaker than `ORBIT_OPERATOR=1` today

Today, `ORBIT_OPERATOR=1` has three properties: (1) managed runs and declared agent envelopes (`agent_context_declared`) ignore it and `child_env.rs` scrubs it; (2) MCP sessions (`CapabilityResolution::SessionOnly`) ignore it; and (3) every non-agent use writes an `authorization` audit row with `CallerProvenance::OperatorOverride` ([`crates/orbit-runtime/src/stored/authorization.rs`](../../../../crates/orbit-runtime/src/stored/authorization.rs)).

The attended-seat MCP path matches every property and tightens the boundary:

| Property | `ORBIT_OPERATOR=1` today | Chosen mechanism (attended-seat federated MCP) |
|---|---|---|
| **Managed runs / `agent_context_declared`** | Refused (`AgentEnvelope` wins; `child_env.rs` strips `ORBIT_OPERATOR`). | Refused (`orbit mcp serve` rejects worker bindings with `--operator`; `origin_session_id` is server-minted in memory and never propagated via `child_env.rs`; managed runs hold `AgentEnvelope`). |
| **MCP `SessionOnly` guard** | Ignores `ORBIT_OPERATOR` and TTY. | Unchanged: `orbit mcp serve --mode federated` runs as `Agent` (`--operator` is absent). |
| **How authority is acquired** | Any non-agent shell process sets `ORBIT_OPERATOR=1` with no prior approval. | The seat must attend a mandate (`orbit.resident.control` `takeover` + `attend`), which requires human operator approval on the consensus floor (`resident_authority`) or an interactive-terminal operator naming that `origin_session_id` ([decision routing §6.2](../../human-decision-channel/specs/decision-routing.md#62-an-attended-shift-if-the-residue-calls-for-it)). |
| **Scope of granted power** | All operator operations on all workspaces on that host, with no expiry. | Only the mandate's `ResidentRight`s, only its covered workspaces, only until its deadline / `release` / server exit, and still subject to `[consensus.decisions]` and the consensus floor (`resident_config_floor_reason`, etc.). |
| **Audit attribution** | `operator` actor + `authorization` row; `decision-routing.md` notes task resolutions did not mark the override. | `resident:<mandate>:attended:<n>` ledger row on the mandate, `resident_action` replay protection, `origin_session_id` (and `remote_caller_machine_id` when over SSH) on audit rows, never recorded as `human:<user>` or `operator`. |

### 4.2 Holding no grant still means no operator act

Because host permits (Formation) and runtime authorization (Orbit) are evaluated independently, **neither layer can grant an operator act on its own**:

1. **No Orbit mandate / session not attending:** Calling any operator-only tool (`orbit.config.set`, `orbit.task.approve`, `orbit.task.recover`, `orbit.workflow`, etc.) on the seat's MCP server hits [`authorize`](../../../../crates/orbit-common/src/governance/authorization/decision.rs) under `CallerEnvelope::mcp_session` with `[McpCapability::Agent]`. The call fails closed with `CapabilityDenied` and writes a `Denied` `authorization` row—even if `.claude/settings.json` allows the MCP tool.
2. **Attending a mandate that lacks the required `ResidentRight` (or is `observe_only`):** `admit_resident_cycle_call` refuses with `resident_right_refused` before dispatch.
3. **Out-of-scope workspace or expired deadline:** `admit_resident_cycle_call` refuses with `resident_scope_refused` or `resident_right_refused` (`deadline <= Utc::now()`).
4. **Operation reserved for the human operator (consensus floor):** Operations with no `ResidentRight` (such as `orbit.command.exec`, `orbit.task.delete`, `orbit.resident.grant` widening, `orbit.config.set` on floor keys `consensus.*` / `acts.*` / `resident.*` / credentials) stay refused (`resident_tool_refused`, `resident_config_floor`, or routed to a `resident_authority` decision request).
5. **No Formation permit:** Even if the seat holds the Orbit grant, omitting the tool from `.claude/settings.json` causes the provider host to prompt the operator before calling it.

---

## 5. Remote (Owner-Host) Acts Without `ssh`

### 5.1 Existing federated transport

`orbit mcp serve --mode federated` already removes `ssh` from the caller's command:

- A seat's `.mcp.json` launches `orbit mcp serve --mode federated` locally on the seat's machine (Host A).
- Host A reads `~/.orbit/hosts.toml` (`orbit host add`) and connects to remote destinations internally over pooled SSH stdio sessions (`SshDestinationProbe` in [`crates/orbit-mcp/src/federated/probe/ssh.rs`](../../../../crates/orbit-mcp/src/federated/probe/ssh.rs)), with separate probe and delivery budgets and `outcome_unknown` handling on post-dispatch loss ([federated MCP §6](../../federated-mcp/2_design.md#delivery-budget-and-post-dispatch-ambiguity)).
- Workspace-scoped tools (`orbit.config.set`, `orbit.workflow`, etc.) address a remote owner workspace using the host-qualified `selector` (`hm_<id>/ws_*`) copied from `orbit.workspace.list`.
- ID-routed task tools (`McpIdRouteDeclaration::Task` in [`crates/orbit-mcp/src/federated/task_route.rs`](../../../../crates/orbit-mcp/src/federated/task_route.rs)) route directly by task-id prefix (`ORB-NNNNN`) to the owner host.

### 5.2 Extending attended-seat binding across federated hosts

[Decision routing §11](../../human-decision-channel/specs/decision-routing.md#11-concerns--honest-limitations) noted that attended-seat state is single-owner-host today. Supporting owner-host acts from a seat running on another machine (Host A acting on Owner Host B) requires one cross-host binding rule, using plumbing Orbit already carries:

1. **Session identity already crosses the SSH hop.** When Host A's federated mux starts, `OrbitToolServer` mints `origin_session_id` in memory ([`crates/orbit-mcp/src/adapter/mod.rs`](../../../../crates/orbit-mcp/src/adapter/mod.rs)). `SshDestinationProbe` forwards that `origin_session_id` in `initialize._meta.orbit.origin_session_id` ([`crates/orbit-mcp/src/federated/probe/session/lifecycle.rs`](../../../../crates/orbit-mcp/src/federated/probe/session/lifecycle.rs)), and Host B accepts it on `SshMcp` sessions ([`crates/orbit-mcp/src/adapter/dispatch.rs`](../../../../crates/orbit-mcp/src/adapter/dispatch.rs)).
2. **Never propagate `--operator` from the seat's mux.** Host A's mux runs with `McpSessionAuthority::Agent`, so `remote_serve_command` ([`crates/orbit-mcp/src/remote/proxy.rs`](../../../../crates/orbit-mcp/src/remote/proxy.rs)) starts Host B's destination server as `orbit mcp serve --remote-caller-machine-id <host_A>` **without `--operator`**.
3. **Owner host B holds the attended binding.** When the seat on Host A calls `orbit.resident.control` (`takeover` + `attend`) naming its mandate task on Host B, the federated mux routes that ID-addressed call to Host B. Host B records the human-approved `(mandate_task_id, origin_session_id, deadline)` binding in Host B's store.
4. **Owner host B enforces the grant.** Subsequent calls from Host A's seat (`orbit.task.approve`, `orbit.config.set`, `orbit.task.recover`, etc.) arrive at Host B with `origin_session_id` in the session context; Host B's `admit_resident_cycle_call` verifies the live attended binding, rights, workspace scope, deadline, and ledger on Host B before executing.

### 5.3 What remains outside workspace-scoped federated MCP

- **Host-global configuration (`orbit config set --global`) and host registry (`orbit host add`):** `orbit.config.set` is workspace-scoped (`McpToolScope::WorkspaceRequired`) and edits only workspace `config.toml`. Editing a remote host's global `~/.orbit/config.toml` or `~/.orbit/hosts.toml` is a machine-administration act, not a workspace seat act; if a seat's host edits require global config, that remains an operator terminal/`ssh` act rather than adding a remote global-config MCP tool.

---

## 6. Tool Surface and Mapping of the 2026-12-08 Acts

Because Claude Code permits an MCP tool whole (Fact F4), any operator-only act offered to seats must sit on its own narrow tool rather than overloading a general agent write tool like `orbit.task.update`.

| 2026-12-08 refusal | Existing surface | Proposed seat MCP tool & toolset | Orbit grant & consensus bound |
|---|---|---|---|
| **Captain approving (`ORBIT_OPERATOR=1 orbit task update <id> --approve` / remote `ssh`)** | `orbit task update --approve` is CLI-only (`UPDATE_CLI_SWITCHES`), refused remotely (`unroutable_update_refusals`). `orbit.task.update` accepts `status: "backlog"` from `proposed`, shares `TasksWrite` with everyday writes, and has no `--approve` for `review -> done`. | **New narrow tool `orbit.task.approve`** (ID-routed `McpIdRouteDeclaration::Task`, in a dedicated or `TaskRepair`/`Dispatch` toolset—never `TasksWrite`). Accepts only `id`, optional `note`, `comment`, `workspace`, and `fields`/`field` (mirroring `APPROVE_ALLOWED_FIELDS` in [`crates/orbit-core/src/app/task/write/add_update.rs`](../../../../crates/orbit-core/src/app/task/write/add_update.rs)); no field edits, no `status`, no `force`. | Governed operator-only operation (`[McpCapability::Operator]`) plus resident right mapping (`Promote` / `PromoteHeld` for `proposed -> backlog`; `Merge` or dedicated `Approve` check for `review -> done`, subject to completion gates and `[consensus.decisions]`). |
| **Sergeant / chief workspace config edits (`orbit config set` / remote `ssh`)** | `orbit.config.set` already exists on MCP ([`crates/orbit-tools/src/builtin/orbit/config.rs`](../../../../crates/orbit-tools/src/builtin/orbit/config.rs)), workspace-scoped (`McpToolScope::WorkspaceRequired`), with `old_value` CAS and `resident_config_floor_reason`. | **Reuse `orbit.config.set`** on the federated server (in `McpToolset::Pipelines`, selectable via `--role` / `--toolset`). | Already gated by `ResidentRight::Config` in `admit_resident_cycle_call` and `[consensus.decisions]` (`LeaderApproval` default in `catalog/operation.rs`). Floor keys (`consensus.*`, `acts.*`, `resident.*`, credentials) stay refused. |
| **Captain releasing hold fields (`--release-hold`)** | `orbit.task.update` already accepts `hold: {}` over MCP (`TasksWrite`), ID-routed via `task_route.rs`. | **Reuse `orbit.task.update`** (`hold: {}`) with an `mcp__orbit__orbit_task_update` permit. | Ordinary `TasksWrite` update (unless resolving a typed `pilot_admission` hold, which stays operator-decided). |
| **Other operator-only recovery / dispatch verbs** | `orbit.task.recover` (`requeue`, `repilot`, `resume_delivery`, `recover_claim`, `retry_handoff`, `revoke_handoff`, `reconcile_review`, `review_reset`), `orbit.workflow` (`ship`, `land`, `refresh`), `orbit.pipeline.invoke`/`.cancel`, `orbit.auto_task.add`/`.update`. | **Reuse existing MCP tools** for resident-right-gated actions on the federated server, trimming per-rank advertisement with `--role` / `--toolset` ([MCP roles spec](../../federated-mcp/specs/mcp-roles.md)). Tool advertisement does not override the resident guard. | The action classifier, `resident_guard_class` in [`crates/orbit-core/src/adapter/tool_host/resident_guard.rs`](../../../../crates/orbit-core/src/adapter/tool_host/resident_guard.rs), maps `requeue` / `repilot` to `Dispatch`, `resume_delivery` / `recover_claim` to `Recover`, and `retry_handoff` / `reconcile_review` to `Merge`. It returns `Refused` for `review_reset` and `revoke_handoff`; those actions are rejected as `resident_tool_refused` regardless of the resident's rights. |

---

## 7. Security Comparison Against `formation#326 §8`

`formation#326 §8` analyzes eight ways a seat's host permissions could widen on a single-user machine ([STD-05 §R1, §R5](../../../standards/STD-05-security-boundaries/STD-05.md)). Because Orbit does not rely on Formation's permission files as an authority boundary, combining seat homes with attended-seat federated MCP preserves every defense in `formation#326 §8` and closes the authority gap between them:

| Vector (`formation#326 §8` or new MCP vector) | `formation#326 §8` (host layer) | This design (Orbit layer) |
|---|---|---|
| **Seat enters a day grant in Formation** | `home apply` reads only the versioned catalog file. | Orbit ignores Formation's files altogether ([decision routing §9](../../human-decision-channel/specs/decision-routing.md#9-delivery)); day grants in Formation cannot affect `admit_resident_cycle_call`. |
| **Seat edits Formation's catalog or `.claude/settings.json`** | Operator runs `home apply --confirm`; host protects `.claude/`; `home check` flags `drifted`. | Adding `mcp__orbit__orbit_config_set` or `mcp__orbit__orbit_task_approve` to `.claude/settings.json` confers zero authority in Orbit: without an attended mandate holding the matching `ResidentRight`, Orbit refuses with `CapabilityDenied` / `resident_right_refused`. |
| **Seat edits `.mcp.json` to add `--operator`** | `home apply` only writes it from operator terminal; `home check` flags `drifted`. | `.mcp.json` never carries `--operator` for any seat, so any `--operator` addition is immediately detectable as `drifted` and is forbidden by role rules. (Same-OS-user direct edits remain an accident guard, per `STD-05 §R5`.) |
| **Seat widens its own Orbit grant (`orbit.resident.grant` / `resident.default_rights`)** | Outside Formation's catalog. | Any widening from an MCP session or non-native-operator raises a `resident_authority` floor request (`ConsensusList::OperatorOnly`), changing nothing until the human answers it. |
| **New MCP vector: whole-tool permission (`mcp__orbit__orbit_task_update`)** | Not applicable to `Bash(...)` prefixes; noted as a limit in `formation#326 §1`. | Operator-only acts are separated onto dedicated narrow tools (`orbit.task.approve`, `orbit.config.set`, `orbit.task.recover`), and Orbit enforces per-right, per-key (`resident_config_floor_reason`), and per-transition checks inside Core. |
| **New MCP vector: shared server process / subagents (Fact F6)** | Subagents inside a session share the home's `.mcp.json`. | Each stdio MCP process mints one `origin_session_id`; managed runs (`orbit run`) spawn their own sandboxed child environments and never inherit the seat's MCP server or `origin_session_id`. Within one interactive session, subagents inherit the session's MCP server as part of the same seat shift. |
| **New MCP vector: forged `origin_session_id` over SSH** | `ssh` authentication is operator ownership (`STD-05 §R5`). | Local clients cannot set `origin_session_id` (`adapter/dispatch.rs:295` restricts adoption to `McpTransport::SshMcp`). Over SSH, an account login is already full host ownership ([ORB-12564]), able to run `ORBIT_OPERATOR=1` directly; thus forwarding `origin_session_id` over `SshMcp` is no weaker than today. |

---

## 8. Concerns & Honest Limitations

- **Depends on [decision routing §6.2](../../human-decision-channel/specs/decision-routing.md#62-an-attended-shift-if-the-residue-calls-for-it) (attended shifts), which is approved but not yet built.** Until Stage 5 of decision routing lands, interactive sessions have no `attend` binding in `admit_resident_cycle_call`. Running `orbit mcp serve --mode federated --operator` in a seat's `.mcp.json` as an interim shortcut would give that seat's enabled toolsets full `Operator` power without per-right checks and is explicitly **not** recommended here; if an interim exception is ever wanted before Stage 5, it requires its own separate operator decision.
- **Claude Code and Codex permission facts are unverified in live runs.** Facts F1–F8 are from documentation and design inspection, not tested in Orbit or Formation. `formation#326` Stage 0 must verify F3, F4, F6, and F7 (and Stage 4 must verify F8 for Codex) before building Orbit changes on top of them.
- **2026-12-08 `config set` scope was not audited.** Whether the sergeant's and chief's `config set` refusals on 2026-12-08 targeted workspace `config.toml` (covered by `orbit.config.set`) or `--global` host config (left outside workspace-scoped MCP) is not recorded in the shift summary and should be checked in Stage 0.
- **Role/surface budget interaction ([MCP roles spec](../../federated-mcp/specs/mcp-roles.md)).** Adding `orbit.task.approve` or enabling `Pipelines` (`orbit.config.set`) on a seat's MCP role changes that role's advertised surface and `mcp_role_budgets.json`; role placement and budget sizing must be decided in the implementation task once this design is approved.
- **Single-user accident guard ([STD-05 §R5](../../../standards/STD-05-security-boundaries/STD-05.md)).** Because all local sessions run as the operator's OS user, neither `ORBIT_OPERATOR=1` nor attended-seat MCP prevents a determined process running as that same user from mutating Orbit files or launching a raw SSH session. The boundary prevents accidental or ungranted agent elevation and ensures an explicit, audited record.
- **Not checked in this design:** `orbit.task.approve` interaction with `review -> done` completion gates (`ensure_completion_gates`, `ensure_completion_run_stopped`) when called from a seat rather than a human CLI; Codex's per-tool MCP approval UX in `.codex/config.toml`; and exact `McpRole` membership for `orbit.task.approve`.

## Task References

- [ORB-33886] — authored this design draft.
- [ORB-33882] — Formation seat-home design (`formation#326`) whose permit limits prompted this design.
- [ORB-33806] — decision-routing spec defining the attended-seat session-rights binding (`decision-routing.md §6.2`).
- [ORB-12564] — established SSH-login ownership and caller-side operator propagation rules for remote and federated MCP.
- [ORB-21263] — introduced MCP roles and toolsets (`--role`, `--toolset`) for surface sizing.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

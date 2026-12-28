---
type: design
summary: "Spec: task ids route to the host their prefix names; --host names a host for workspace and pull selection"
last_validated: 2026-10-20
title: Spec — Host routing
owner: opus
status: Implemented
feature: host-registry
tags: [host-registry, federated-mcp, task-migration, spec]
related_features: [host-registry, federated-mcp, task-migration, distributed-drain]
related_artifacts: [ORB-14449, ORB-14448, ORB-14447]
created_date: 2026-10-06
---

# Spec: Host routing

A task ID's prefix names the host that holds it. Routed CLI calls and federated MCP calls
that address one task by ID without an explicit workspace selector deliver it to that host.
If the prefix is the local host's, the call runs in-process. If it is a registered remote
host's, the call goes there over the federated route. Any other prefix fails closed. Direct
v1 MCP servers do not relay: an ID-only call for a remote prefix returns `task_prefix_remote`.
Separately, `--host` names a host for workspace and pull selection, and resolves to the
host-qualified selector that the host itself lists. Status: implemented in [ORB-14449], on top of
[host-commands](./host-commands.md) ([ORB-14448]).

## Why This Exists

The prefix already names a task's only writer ([2_design.md](../2_design.md) §2,
[task-migration decisions](../../task-migration/4_decisions.md)). Nothing routed by it:

- A replica's worktree GC sent every id to its workspace owner, so the Mac asked the box
  about DANI-10433, the Mac's own task, every hour ([ORB-14447]).
- CLI and federated callers needed an explicit selector or an `ssh` hop to read another
  host's task.

The rule is the decision
[A task id routes to the host its prefix names](../4_decisions.md#a-task-id-routes-to-the-host-its-prefix-names).

## Prefix table

Each process builds one table:

- the local `machine.task_prefix` maps to the local host;
- each host-file entry's `task_prefix` maps to that host.

Host-file validation keeps prefixes unique, so lookup is exact and never ambiguous. The
table is read from the host file and never from a probe. A readable regular retired
`~/.orbit/mcp-destinations.toml` is never parsed and contributes no rows: its presence,
alone or beside `hosts.toml`, fails every host-registry load with `host_file_conflict`.
Move it aside, run `orbit host add <ssh-target>` for each `ssh` row, then delete the
moved file.

## Routed calls

**Id-routed tools** take exactly one task id as their target and accept an optional
`workspace`. Today these are `orbit.task.show`, `orbit.task.update`, `orbit.task.reject`,
`orbit.task.delete`, `orbit.task.artifact` action `get`, `orbit.task.artifact` action `put`,
`orbit.task.recover` action `review_reset`, `orbit.task.recover` action `reconcile_review`, `orbit.task.recover` action `repilot` and
`orbit.task.recover` action `requeue` ([ORB-23280]). `orbit.task.recover` actions `recover_claim`, `retry_handoff` and `revoke_handoff` are not id-routed.

Each builtin declares its route at its definition site, in `OperationSpec::id_route` or
`Tool::declared_id_route` for hand-written tools. The registry's MCP definition build rejects
unclassified or misdeclared tools, and a boundary test checks builtin classifications.
Workspace-scoped tools without an id target are never prefix-routed. `orbit.task.add`,
`list`, `eligible`, `lint`, `pull` and `locks*` keep their selector behavior.

For an id-routed tool:

1. **Explicit selector wins.** When the CLI `--workspace` or the tool's `workspace` field is
   given, behavior is exactly as today.
   - A read through a selector that is not the prefix's host reads that host's mirror.
   - A write there is refused by that host's existing sole-writer rule.
2. **Local prefix.** The call runs in-process, as today.
3. **Registered remote prefix.** The call is delivered to that host through the federated
   client route, the same one pull drains use for their owner. Delivery budgets,
   `outcome_unknown` and the error ladder of
   [federated-workspace-mcp](../../federated-mcp/specs/federated-workspace-mcp.md#fail-closed-routing)
   apply unchanged. The destination resolves the id through its own task registry, as its v1
   id-only path does, and that resolution applies the destination's own checks. An id-routed
   call carries no selector, so the federated rule that refuses task reads on a replica
   selector (`capability_refused`) does not come into play. The prefix's host is the
   task's writer by definition. The `task_reads` entry in the federated conformance reference
   includes the id-only routed case.
4. **Anything else** fails with `unknown_task_prefix`, naming the prefix and pointing to
   `orbit host list` and `orbit host add`.

### Where routing applies

- **CLI.** Every `orbit task` subcommand that wraps an id-routed tool, and
  `orbit tool run <id-routed tool>`. A routed `orbit task artifact get --out <FILE>` writes
  the holder's stored bytes, text or binary, through the same export as a local read, and
  reports the stored `size`. Without `--out` it prints only text and refuses any other
  payload with the `ssh <host> orbit task artifact get … --out <FILE>` to run.
- **Federated MCP** (`--mode federated`). An id-only call routes by prefix. This amends the
  federated rule that `orbit.task.show` requires a host-qualified selector. A call that
  carries a selector keeps that rule.
- **v1 MCP servers** (`--mode local`, `--mode remote`, `mcp listen`) do not relay, per
  mcp-bridge. An id-only call there whose prefix belongs to a registered remote host fails
  with `task_prefix_remote`, which names that host and its selector. It does not report
  `not_found`.
- **Replica worktree GC.** A lookup for an id with the local prefix reads the local store. An
  id with the owner's prefix goes to the owner through the claim route, as today. An id
  with another registered host's prefix goes to that host. An unregistered prefix is skipped
  with `task_prefix_unroutable` and makes no remote call. This supersedes the interim rule
  in [ORB-14447].

### What routing never does

- **No search.** It never asks several hosts and takes an answer.
- **No mirror fallback.** It never falls back to a local mirror when the prefix's host is
  unreachable. The error says when a local mirror exists and how to read it explicitly with
  `--workspace`.
- **No ownership routing.** It never routes by workspace ownership, caller cwd or session
  defaults.

## Authority

A routed call carries the caller's authority and nothing more:

- An operator CLI is an operator on the destination, under the existing federated session
  rules.
- A process with an agent envelope routes as an agent and never propagates `--operator`.
- The destination's sole-writer rule is the final check, so a write that reaches the wrong
  host is refused there.

## `--host`

`--host <host>` resolves like `orbit host show`: an exact host name or `machine_id`, and the
local host is allowed.

It is accepted:

- with `--workspace` on the routable task commands: `orbit task show`, `update`,
  `artifact put|get`, `review-reset`, `reconcile-review …`, `requeue` and `repilot`, and on
  `orbit tool run`;
- with `--workspace` on `orbit task recover-claim` and `orbit task revoke-handoff`, which are not
  id-routed: the CLI defines `--host` for them and preflight resolves it (the local host resolves
  to its workspace id, and local dispatch then strips it), but the CLI subcommand does not deliver
  them to another host — run them on that host with `ssh <target> orbit …`;
- with `--pull` on `orbit run auto`.

To resolve, Orbit reads the host's live workspace list and matches the workspace value by
name or `ws_*` id. It then copies that descriptor's `selector`. The selector is never built
by concatenation, which keeps federated selector rule 2.

| Condition | Error |
|---|---|
| host not registered | `unknown_host` |
| host does not answer | `unreachable_destination` |
| host answers but does not list the workspace | `stale_route`, listing the host's workspaces |
| name matches more than one workspace on that host | `unknown_selector` |

`--pull <hm_…/ws_…>` keeps working. `--pull <workspace>` without `--host` is refused unless
the value is a full selector: Orbit never picks a host by itself.

Commands that open a host-local runtime directly reject `--host` at parse time. These include
`task list`, `task add`, other task commands outside the sets above, `run history`,
`run logs`, `run show`, `doctor`, `workspace …`, `config …`, `update` and the deploy targets.
Pass `--host` after the routable task subcommand, rather than on the `task` group.
The error gives the command to run on that host:
`ssh <entry ssh target> orbit …`. Arguments containing whitespace or shell metacharacters
are quoted for the remote login shell, and the remote command is quoted as one SSH argument
so those quotes survive pasting the hint into a local POSIX shell.
Other host-local commands read files and process state the
tool surface does not expose, and relaying them would make the CLI a remote shell.
Local-only task commands also refuse a remote-qualified `--workspace` before opening a
runtime. For remote task listing or creation, use `orbit tool run orbit.task.list` or
`orbit tool run orbit.task.add` with `--host <host> --workspace <workspace>` and the tool's
JSON input, or run the task command on that host over SSH.

## Non-goals

- No cross-host fan-out for `task list`, search or eligibility.
- No prefix routing for `task add`; it still goes to the selected workspace's control plane.
- No relay from v1 MCP servers.
- No new authority, credential or principal.

## Agent Signature

Specified by opus during on-call ORB-14441 at the owner's direction (2026-10-07), for
implementation in [ORB-14449].

## Task References

- [DANI-10433] identified replica worktree GC querying the wrong host (historical incident citation).
- [ORB-14441] coordinated the operator-approved host-registry specifications and delivery.
- [ORB-14447] fixed replica GC lookup of locally owned task IDs.
- [ORB-14448] implemented the host file and orbit host operations.
- [ORB-14449] implemented task-prefix routing and --host selection.
- [ORB-23280] consolidated MCP tool families behind an action field, including the id-routed task tools.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

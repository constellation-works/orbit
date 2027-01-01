---
summary: "Host Registry — Design"
type: design
title: "Host Registry — Design"
owner: codex
created_date: 2026-07-16
updated_date: 2026-11-27
last_validated: 2026-11-27
status: Accepted
feature: host-registry
doc_role: design
tags: [host-registry, machine-identity, workspace-catalog, runtime-composition]
paths: ["crates/orbit-types/src/identity/machine.rs", "crates/orbit-types/src/workspace/registry.rs", "crates/orbit-registry/src/machine_identity.rs", "crates/orbit-registry/src/hosts.rs", "crates/orbit-cmd/src/hosts/**", "crates/orbit-cli/src/command/host/**", "crates/orbit-registry/src/workspace_registry/**", "crates/orbit-cmd/src/registry/runtime/**", "crates/orbit-config/src/**", "crates/orbit-cli/src/command/init/**", "crates/orbit-cli/src/command/workspace/**", "crates/orbit-cli/src/command/mcp/**", "crates/orbit-web/src/lib.rs", "crates/orbit-web/src/state/**", "crates/orbit-mcp/src/remote/identity.rs", "crates/orbit-mcp/src/remote/discovery.rs"]
related_features: [host-registry, mcp-session-context, remote-access]
related_artifacts: [ORB-14448, ORB-14449, ORB-14451]
---

# Host Registry — Design

## 1. Boundary and dependency direction

The live implementation has six layers.

| Layer | Owns | Must not own |
|---|---|---|
| orbit-types | Workspace identity DTOs, machine/workspace identifier validation, lifecycle enums and schema constants | Files, runtime construction, transport |
| orbit-registry | Machine identity lifecycle; workspace catalog parsing, mutation, validation, health and file I/O; the host file's schema, validation and atomic writes | CLI orchestration, MCP framing, Core execution |
| orbit-config | Global machine settings schema and config.toml I/O | Workspace catalog persistence and runtime composition |
| orbit-core `app::host` | Shared `orbit host` operations and the dependents they report | SSH probing, replica-checkout opening, transport |
| orbit-cmd | Registry-aware selection, Core construction and host routing; adapters for `app::host`'s federated probe and read-only pull-drain inspection | Host-operation rules, validation or writes |
| CLI, Web and MCP server | User/API inputs, presentation, refresh timing and dispatch through shared operations | Alternate catalog semantics |

MachineIdentity lives in orbit-registry. The machine settings schema and config.toml I/O live in orbit-config. Shared primitives such as validate_machine_id, validate_machine_name and the machine-ID namespace constants live in orbit-types so identity validation remains persistence-neutral.

Registry loads that need canonicalization re-read `workspaces.json` while holding
`with_registry_lock` before persisting it. This preserves registrations written
after the initial read. Loads that need no canonicalization remain lock-free; callers that
already hold the re-entrant registry lock can keep it across their complete
read-modify-write operation. Read-only loaders never persist canonicalization.

## 2. Machine identity

The current file is:

    [machine]
    id = "hm_0123456789abcdef"
    name = "build-host"
    task_prefix = "BH"

### Field rules

- machine.id is generated once, starts with hm_, and accepts only an ASCII alphanumeric, underscore or hyphen suffix. Paths, hostnames, SSH targets and URIs are not valid substitutes.
- machine.name is a human display name. It is changeable and must be non-empty, trimmed, path-free and control-character-free.
- machine.task_prefix is chosen once for task allocation. Fresh values are two to five uppercase ASCII letters and cannot use reserved artifact namespaces. Existing migrated installations may retain ORB.
- The [machine] table has no machine mode. Topology is not a persisted identity decision.

orbit init is the creation surface. A fresh non-interactive initialization requires both machine name and task prefix. Repeated initialization without `--force` returns the existing identity without rewriting it.

A legacy ~/.orbit/host.toml left as the only identity source is refused naming both files, telling the operator to copy `machine_id` as `[machine] id`, `host_id` as `machine.name` and `task_prefix` as `machine.task_prefix` into ~/.orbit/config.toml by hand and delete `host.toml`. When an existing [machine] table is present, a leftover host.toml is ignored.

Strict consumers call load_machine_identity. An absent identity, or a malformed or incomplete [machine] table, is an error rather than a hostname fallback. inspect_machine_identity exposes an absent identity for bootstrap callers, except that a sole legacy host.toml is refused as above rather than migrated. MCP identity presentation is intentionally more tolerant: an absent local identity may be represented for audit as host/local, but that fallback is not persisted.

### Display-name changes

machine.name is the changeable display name. `orbit config set --global machine.name <value>` changes it while leaving machine.id and machine.task_prefix intact. `orbit host rename` renames remote host entries only and refuses the local host, and workspaces.json no longer maintains an owner_host_ids display-name projection.

### Task-prefix composition

RegisteredRuntimeFactory projects task_prefix into the global task allocator before opening a runtime. A pristine legacy allocator may adopt the configured prefix. Once allocation or task bindings have begun, a conflicting prefix fails closed rather than renaming issued IDs.

The prefix is also the unit of task *authority* across hosts: the host whose prefix an id carries is that task's sole writer, and copies on other hosts are read-only mirrors. That model, and the export/import consequences, live in [task-migration](../task-migration/4_decisions.md). The prefix is also the routing key: an id-addressed task call goes to the host its prefix names ([specs/host-routing.md](./specs/host-routing.md), [ORB-14449]). The prefix table is the local `machine.task_prefix` plus each host-file entry's prefix; the host file refuses duplicate prefixes, so a lookup is exact.

## 2a. Remote hosts

`~/.orbit/hosts.toml` (schema version 1) is the operator's record of remote Orbit hosts, beside workspaces.json. The full contract is [specs/host-commands.md](./specs/host-commands.md); this section summarises what the code does.

- An entry requires `name`, `machine_id`, `ssh` and `task_prefix`, and may carry `host_os` (`linux`, `macos` or `windows`) and an operator's `offline` acknowledgement. `orbit host add` reads identity and the optional OS snapshot from the remote. [ORB-16763] added that snapshot for creation-time crew selection: it counts only registered hosts with recent claims in the workspace, and an OS change requires removing and adding the host again to refresh the stored value. Reachability, version, pull protocol and workspaces are never stored.
- Load validates every entry: `name` passes the machine-name validator and is unique case-insensitively across entries and the local `machine.name`; `machine_id` is valid, unique (`ambiguous_destination`) and never the local id (`host_is_local`); `task_prefix` is a valid stored prefix, unique, and never the local prefix (`task_prefix_conflict`); `ssh` is an SSH alias or `user@host` with no leading `-`, whitespace or shell metacharacters. Unknown keys and any other `schema_version` fail the load and keep the bytes.
- Writes validate first, serialize canonically sorted by name, and replace the file atomically under a lock. The commit re-reads both host files under that lock and refuses if either changed since the command loaded them.
- `orbit_registry::hosts::load_host_routes` is the one loader for federated serve, follower pull drains and replica worktree GC.
- The retired `~/.orbit/mcp-destinations.toml` is never parsed. Its presence alone or beside `hosts.toml` fails every load with `host_file_conflict`, naming the path and the remedy: move it aside, run `orbit host add <ssh-target>` for each `ssh` row, then delete the moved file. JSON compatibility fields remain: `legacy` on host rows and lists is always `false`, and `HostChange.migrated` is always `[]`.

The shared `orbit host` operations live in `orbit-core::app::host`: the CLI dispatches to `app::host::run`, and the dashboard calls the same app operations. `orbit-cmd` supplies the app's ports: a federated MCP probe and a read-only opener for registered replica checkouts whose pull drains are inspected when reporting dependents. The probe uses (`ssh -T -F <orbit-ssh-config> -- <target> orbit mcp serve --remote-caller-machine-id <local id>`, agent authority, federated probe budget) and reads the discovery envelope's `machine_id`, `machine_name`, `task_prefix`, `binary_version`, `protocol_fingerprint` and optional `host_os`. A probe that answers with a different `machine_id` or `task_prefix` than the entry fails closed with `host_identity_mismatch`; the entry is never rewritten from a probe.

## 3. Workspace catalog

~/.orbit/workspaces.json has schema version 1 and three distinct parts:

- workspaces are logical records: stable ID, name, owner_machine_id, Git/ship metadata, lifecycle status and timestamps;
- checkouts are machine-local bindings: workspace ID, repo_root, orbit_dir, role, optional replica owner and path overrides;
- publication_bindings are optional owner-local bindings to dedicated task-publication repositories.

A logical workspace may exist without a local checkout. Runtime callers require both. The catalog allows at most one local checkout per logical workspace and rejects duplicate workspace IDs or names. Load and save reject a `repo_root` or `path_override` claimed by more than one checkout. `register_checkout` refuses a reused `repo_root`. Distinct checkouts may share an `orbit_dir`.

### Owner and replica roles

An identity-bearing machine must use explicit ownership data:

- an owner checkout has no checkout-level owner_machine_id, and the logical owner must equal the local machine_id;
- a replica checkout names a non-local owner_machine_id, and that value must equal the logical workspace owner;
- all persisted machine IDs pass the same orbit-types validator;
- ownership is never inferred from paths, Git remotes, SSH destinations or caller audit labels.

Installations without host identity retain a narrow standalone compatibility path: a missing checkout role may canonicalize to owner. Once host identity exists, missing or contradictory roles fail closed, and so does a replica whose logical owner is missing; an owner checkout with no logical owner has it canonicalized to the local `machine_id`.

### Parsing and writes

- A missing workspaces.json loads as an empty schema-v1 registry.
- Malformed JSON, unknown fields, invalid role tokens, duplicate identities, broken checkout references, contradictions and unsupported future schemas fail without rewriting the file.
- An unversioned (pre-path-free) catalog is refused by name and left unchanged; rebuild it by re-running `orbit workspace init` in each checkout. A legacy owner_host_ids key is accepted and dropped during the current compatibility release.
- Successful saves validate a clone, serialize canonical JSON, and use atomic replacement. Rejected mutations leave the prior file intact.
- Canonicalization sorts and deduplicates path overrides.

## 4. Checkout-path health

validate_workspaces is deliberately narrow. For each logical workspace with a local checkout:

- an existing repo_root yields active;
- a missing repo_root yields invalid;
- a checkoutless logical workspace keeps its existing catalog status.

This is path presence, not a repository, database, network or owner-health probe. Run sweep persists status changes. Workspace listing (CLI `workspace list`, MCP `orbit.workspace.list` and its federated destination, and the dashboard's `/api/workspaces` snapshot) reads one registry snapshot through a shared host-scoped operation that derives the same status in memory and writes nothing: no status change and no schema migration. Each surface then applies its own row selection: the CLI lists the catalog (replica checkouts only with `--all`), MCP lists locally bound workspaces, and the dashboard lists one entry per local checkout binding.

## 5. Registered runtime composition

RegisteredRuntimeFactory is the application seam between Registry and Core.

### Selection

CLI selectors may be a registered name, logical ws_* ID, or a resolvable local checkout/worktree path. Name and ID matches must be unique. Path selection must resolve to a registered checkout, path override, or matching Git common directory. Unknown, ambiguous, inactive and checkoutless selections fail.

MCP uses the same server-side registry selection for workspace-scoped calls. It never falls back to the MCP server's process cwd. The client-provided workspace value is addressing input; the server writes the resolved logical ID into the tool session context.

### Binding

The Core `WorkspaceRuntimeBinding` carries both identities:

- `logical_workspace_id`, the registered catalog ID used to select the workspace;
- `task_partition_id`, the `workspace_id` read from the selected checkout's `.orbit/config.yaml` and used to address its task partition.

The config workspace ID can differ from the logical registry ID on legacy installations. The factory passes both IDs to Core without silently rewriting either; the binding also carries the registered repo root and effective ship mode.

RegisteredRuntimeFactory also carries replica ownership into Core's coordination-write guard. Registry selects and describes local state; Core remains authoritative for command/tool validation and mutation.

## 6. Outer callers

### CLI

The main CLI opens ordinary runtimes through RegisteredRuntimeFactory using cwd, --root and optional --workspace. `task show` and `task artifact get` are the exceptions, on both the human subcommands and `orbit tool run orbit.task.show` and `orbit tool run orbit.task.artifact`: without `--workspace` or a tool-input `workspace` it opens the checkout the coordination task registry names as the task ID's owner, so it works from a foreign checkout, a linked worktree, and from a directory that is no workspace at all, and it reports the owning workspace name and logical ID. With an explicit workspace selector it is the ordinary registered bootstrap, and the selector filters. Linked-worktree runtime identities are not selectors. Workspace init, sync, role, list, show, source-remote, ship-mode, publication, remove and teardown are the current workspace CLI surface. `orbit host add|list|show|rename|remove` manages remote hosts ([§2a](#2a-remote-hosts), [specs/host-commands.md](./specs/host-commands.md), [ORB-14448]). The command entry is machine-global; host detail and removal inspect registered replica checkout runtimes observationally for dependents. It leaves `[machine]` alone and lists the local host first, read in-process; change the machine display name with `orbit config set --global machine.name <value>`. `orbit doctor` adds a `hosts` row that probes every registered host. `workspace init --role replica` reports whether the owner has a host entry and never adds one. There is no workspace owner-link command.

Before any runtime opens, the CLI routes a call that addresses one task by id (`task show`, `update`, `artifact get|put`, `review-reset`, `reconcile-review`, `requeue`, `repilot`, and `orbit tool run` of an id-routed tool) by the id's prefix when it carries no `--workspace`, tool-input `workspace`, `--root` or `ORBIT_ROOT`. A local prefix runs in-process as above. A registered host's prefix is delivered there over the federated client route with the caller's own authority, and the answer names that host. Any other prefix fails with `unknown_task_prefix`, and an unreachable holder with `owner_unreachable`, which names a local mirror's workspace when one exists. A claimed worker never prefix-routes. A selector naming a registered remote host is delivered there the same way for these routable task commands, `orbit tool run` and a plugin's `orbit <ns> <verb>`. `--host <host>` on those task subcommands (including `repilot`), on `recover-claim` and `revoke-handoff` (with `--workspace`), on `retry-handoff` (with `--owner-workspace`), on `orbit tool run` (with `--workspace`) and on `orbit run auto --pull` reads that host's live list and substitutes the selector it lists; host-local commands, including `task list` and `task add`, reject `--host` with the `ssh <target> orbit …` to run instead. Local-only task commands also refuse remote-qualified `--workspace` selectors with an SSH or `orbit tool run` hint ([specs/host-routing.md](./specs/host-routing.md#--host)).

### Web

The Observe › Fleet view and `/api/hosts` routes manage the serving host's host file through the same `orbit-core::app::host` operations dispatched by `orbit host`, and answer with the app's JSON and error codes ([specs/host-commands.md](./specs/host-commands.md#dashboard)): [ORB-14451] implemented the original Settings › Hosts integration, and [ORB-25239] moved it to Observe › Fleet. The list reads a host-file snapshot under the rule below: after a successful load an unchanged fingerprint (the modification times and sizes of the host file, the legacy destinations file and `config.toml`) serves the snapshot without reloading; a failed load clears the fingerprint, so every later request retries until a load succeeds — including when the files return to the identity of the last successful load — and a file that fails to load is reported beside the last valid snapshot. Mutations load the file themselves, as the CLI does, and need the operator capability (the governed dashboard operation `host.edit`).

`/api/on/<host>/<path>` resolves `<host>` against the same snapshot, by name or `machine_id`, and forwards the request to that host's own dashboard over an on-demand SSH forward ([remote-access specs/host-forward.md](../remote-access/specs/host-forward.md)). Each new tunnel checks the remote's own `machine_id` against the entry and refuses a mismatch. `GET /api/hosts/<host>/connection` reports reachability, attach or spawn, version, protocol and skew from that check. The host file gains no fields; tunnel state is held in memory and never persisted.

Orbit Web loads local workspaces from orbit-registry, derives checkout-path health, and opens active runtimes lazily through orbit-cmd. Each request pins one immutable registry generation. A successful refresh swaps the complete snapshot and evicts incompatible cached runtimes; a failed refresh retains the last valid snapshot. An invalid initial load fails startup.

### MCP

orbit-mcp reads orbit-registry identity state to describe the accepting process and exposes machine-local discovery definitions. The CLI MCP server resolves each workspace-scoped call against the accepting machine's registry, composes the runtime, and dispatches through Core. `orbit.task.show` and `orbit.task.artifact` action `get` are the exceptions ([ORB-23280]): an id-only call follows the globally unique task ID through the host task registry. These servers do not relay: an id-only call to an id-routed tool whose prefix is a registered remote host's fails with `task_prefix_remote`, naming that host, instead of reporting the task missing. Ambient initialize metadata — including a linked-worktree runtime identity — is not a filter. An explicit per-call `workspace` remains fail-closed.

orbit.workspace.list returns active logical workspaces that have a checkout registered on the accepting machine. Its envelope carries the accepting machine's `machine_id` and, additively, its `machine_name`, `task_prefix`, `binary_version`, `protocol_fingerprint` and optional `host_os`; the private federated discovery path carries the same keys. This includes locally registered replicas and excludes active checkoutless catalog entries; owner_machine_id is not a discovery filter. Remote MCP uses direct SSH stdio, and the local proxy does not resolve workspaces, inspect checkouts or read the remote registry.

caller_machine_id and caller_ip are audit metadata. Neither participates in catalog ownership or authorization.

## 7. Database compatibility

Older databases may retain tables and migration records from the removed fleet-registry implementation. Current v1 identity, catalog, health, runtime selection, routing and authorization do not read them. Their presence must never be treated as current authority. Any cleanup still has to preserve supported database upgrades and the immutability of already-shipped Store migrations.

## 8. Failure summary

| Condition | Result |
|---|---|
| [machine] absent on strict path | Actionable initialization error |
| legacy host.toml present and config has no identity | Error naming both files with the manual repair; file left unchanged |
| legacy host.toml present beside [machine] | Ignored; [machine] wins |
| [machine] malformed or incomplete | Error; no hostname fallback |
| workspaces.json absent | Empty registry |
| workspaces.json malformed, contradictory, future or pre-path-free (no schema_version) | Error; original bytes retained |
| selector unknown, ambiguous, inactive or checkoutless | Runtime construction refused |
| task prefix conflicts after allocation | Runtime construction refused |
| hosts.toml malformed, unknown key, future schema or duplicate name/id/prefix | Every consumer refuses; original bytes retained |
| mcp-destinations.toml present, alone or beside hosts.toml | `host_file_conflict` on every consumer |
| id-only task call, prefix neither local nor registered | `unknown_task_prefix`; no host is dialed |
| id-only task call, prefix's host does not answer | `owner_unreachable`; no local mirror fallback |
| id-only task call to a v1 MCP server, prefix is a registered remote host's | `task_prefix_remote` |
| `--host` unknown, unreachable, or not listing the workspace | `unknown_host`, `unreachable_destination`, `stale_route` |
| Web refresh cannot load registry | Last valid in-memory snapshot retained |
| Web cannot load hosts.toml | Last valid host snapshot retained; Observe › Fleet shows the error |
| initial Web registry load fails | Server startup fails |

## Task References

- [ORB-14448] implemented the host file and orbit host operations.
- [ORB-14449] implemented task-prefix routing and --host selection.
- [ORB-14451] implemented dashboard Settings › Hosts through shared registry operations.
- [ORB-16763] added registration-time host OS facts for serving-host crew selection.
- [ORB-23280] consolidated MCP tool families behind an action field, so id-routed artifact and recovery calls name an action.
- [ORB-25239] moved dashboard host management from Settings › Hosts to Observe › Fleet.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

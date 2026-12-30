---
type: design
summary: "Spec: operator-registered remote hosts — the host file, orbit host add/list/show/rename/remove, dashboard Observe › Fleet, live identity probe, retired destinations file recovery"
last_validated: 2026-12-05
title: Spec — Host commands
owner: opus
status: Draft
feature: host-registry
tags: [host-registry, federated-mcp, distributed-drain, spec]
related_features: [host-registry, federated-mcp, distributed-drain]
related_artifacts: [ORB-14448, ORB-14449, ORB-14451, ORB-14447, ORB-14261, ORB-12725, ORB-30351]
created_date: 2026-10-06
---

# Spec: Host commands

The operator registers each remote Orbit host once, with `orbit host add`. From then on the
machine-global host file is the only record of remote membership. Federated MCP, pull drains,
replica worktree GC and task-prefix routing ([host-routing](./host-routing.md)) all read it.
An entry stores the operator's name for the host, its SSH target, and the host's stable
`machine_id` and `task_prefix`. It may also store `host_os`, the operating system reported
when the host is registered; that snapshot supports creation-time crew-pool selection. Reachability,
Orbit version, pull protocol and workspaces are read live from the host and never persisted.
The OS snapshot is not refreshed by probes; remove and add the host again to refresh it.
Operators manage entries from the CLI or from the dashboard's Observe › Fleet view. Status:
the host file, `orbit host`, the envelope fields, the doctor row and retired-file recovery are
implemented ([ORB-14448]), and so is the dashboard view: [ORB-14451] implemented the
original Settings › Hosts integration, and [ORB-25239] moved it to Observe › Fleet.

`orbit-core::app::host` owns the shared operations. The CLI dispatches `orbit host` to its
`run` entry, and the dashboard calls the same app operations. `orbit-cmd` supplies the app's
federated probe, read-only pull-drain checkout inspection and registered-host routing adapters.

## Why This Exists

Before this spec, remote membership was a hand-edited `~/.orbit/mcp-destinations.toml` row
with two keys, `ssh` and `machine_id`. Nothing wrote the file. Five error messages told the
operator to edit it, and no host knew another host's task prefix, version or protocol. The
results:

- a replica's worktree GC asked its workspace owner about a task the replica had minted
  itself, every hour for weeks (DANI-10433, [ORB-14447]);
- owner/follower pull-protocol skew ([ORB-14261]) surfaced only when admission refused;
- operators copied `hm_…/ws_…` selectors into `--pull` by hand.

The reasoning, and the boundary that keeps this from becoming a fleet control plane, is the
decision
[The host registry is operator configuration, not a fleet control plane](../4_decisions.md#the-host-registry-is-operator-configuration-not-a-fleet-control-plane).

## Vocabulary

- **Host**: one Orbit installation, identified by its `[machine] id`. The **local host** is
  the installation running the command. A **remote host** is one reached over SSH.
- **Host name**: the operator's name for a host. For the local host it is `machine.name`.
  For a remote host it is the entry's `name`, which defaults to the remote's own
  `machine.name`.
- `machine` remains the identity vocabulary: `[machine]`, `machine_id` and the `hm_`
  namespace are unchanged. `host` is the operator-facing noun for an addressable
  installation. The local identity stays in `[machine]` in the global `config.toml`, as
  decided in [ORB-12725]. This spec adds nothing there.

## Host file

Path: `~/.orbit/hosts.toml`. It is machine-global and owned by orbit-registry, beside
`workspaces.json`. It is never read from a workspace `config.toml`.

```toml
schema_version = 1

[[hosts]]
name = "example-host"
machine_id = "hm_0123456789abcdef"
ssh = "example-host"
task_prefix = "ORB"
host_os = "macos" # optional; reported by the host during registration
```

### Invariants

1. `schema_version` and each entry's `name`, `machine_id`, `ssh` and `task_prefix` are
   required. The top-level `hosts` array and each entry's `host_os` and `offline` are optional. Unknown
   keys and an unsupported `schema_version` fail the load and leave the file's bytes intact.
2. `name` passes the `machine.name` validator. It is unique, compared case-insensitively,
   across all entries and the local `machine.name`.
3. `machine_id` passes `validate_machine_id`, is unique, and is never the local machine id.
4. `task_prefix` passes the task-prefix validator, is unique, and is never the local
   `machine.task_prefix`. Prefix uniqueness is what makes
   [host-routing](./host-routing.md) unambiguous. A hand edit that duplicates a prefix fails
   the load with `task_prefix_conflict`.
5. `ssh` follows the rules of the existing destination `ssh` key: an SSH alias or
   `user@host`.
6. No entry field records reachability, version, protocol, workspaces, last-seen time or
   health.
7. When present, `host_os` is the remote's `linux`, `macos` or `windows` value at registration.
   It supports creation-time crew-pool selection for registered hosts serving a workspace. Older
   entries or hosts that did not report an OS remain unknown; probes do not rewrite the stored
   value, so remove and add the host again to refresh it.
8. Writes validate a clone, serialize canonically (entries sorted by `name`) and replace the
   file atomically. A refused mutation leaves the prior bytes. Hand edits are allowed and go
   through the same validation on load.
9. An `offline` table records `reason`, `set_by` and `since`, with an optional `until`.
   The mark expires when `until` is reached. Older Orbit builds refuse host files
   containing this table. Clear the mark with `orbit host online` before downgrading.

## Identity probe

`host add`, `host list`, `host show` and `orbit doctor` read a host's identity from the host
itself. Each probe opens the session federated serve already uses
(`ssh -T -F <orbit-ssh-config> -- <target> orbit mcp serve --remote-caller-machine-id <local id>`)
with agent authority, and every caller shares that SSH transport. The probe calls the private
federated discovery tool `orbit_federated_destination_workspace_list`, not the public
`orbit.workspace.list`. The budget depends on the caller:

- `host add`, `host list` and `host show` use the ordinary federated probe budget
  (`DEFAULT_PROBE_TIMEOUT`, 20 seconds).
- `orbit doctor` uses its own two-second per-host budget (`DOCTOR_PROBE_TIMEOUT`), because it
  reports a snapshot and does not need the longer budget.

Private destination discovery and the public tool differ in which checkouts they list. The public
`orbit.workspace.list` lists only Active workspaces. Private discovery lists every workspace with a
checkout registered on the destination, Invalid checkouts included, so the mux can report their
health instead of silently dropping them. Both answer with the same envelope keys.

The v1 `orbit.workspace.list` envelope already carries `machine_id`. It gains five additive
fields:

| Field | Source on the remote |
|---|---|
| `machine_name` | `[machine] name` |
| `task_prefix` | `[machine] task_prefix` |
| `binary_version` | the running binary's version (the same value the drain probe reports) |
| `protocol_fingerprint` | `distributed_drain_protocol_fingerprint()` |
| `host_os` | The remote host's OS (`linux`, `macos` or `windows`), when it reports one |

Rules:

- The probe is read-only and runs with the caller's ordinary session authority. It never
  adds `--operator`.
- A remote whose envelope lacks `task_prefix` predates this spec. `host add` refuses it with
  `host_too_old`, naming the remote's version. `host list` shows that row's missing fields as
  unknown.
- If a probe returns a `machine_id` or `task_prefix` that differs from the entry, the call
  fails with `host_identity_mismatch`, naming both values. The entry is never rewritten from
  a probe. A reinstalled or replaced host is removed and added again.
- A host that does not answer is reported as `unreachable_destination`, named by its SSH
  target, with the last lines ssh wrote to stderr (for example `Could not resolve
  hostname`) when the session ended before answering. Control characters in them are
  dropped.
- Doctor's two-second budget can end a slow but reachable host's probe before it answers.
  For a host without an active offline mark, Doctor's single aggregate `hosts` row then
  warns, in its message rather than as a structured per-host error code, that the host is
  `unreachable_destination`, although `host list` and `host add` accept the same answer
  under the ordinary 20-second budget. That warning therefore does not show that the host
  is unreachable at the ordinary budget. For a host with an active offline mark, the same
  timeout is not reported as `unreachable_destination`: Doctor reports the acknowledgement,
  including its reason, and skips the host's unreachable warning classification.

## Commands

Every command takes `--json`, an alias of `--format json`. `<host>` resolves by exact host
name (case-insensitive) or exact `machine_id`. If these keys identify different machines,
including the local host, the command returns `ambiguous_destination` before probing or
writing. A selector matching both keys on the same machine resolves to that machine.
An unmatched selector is `unknown_host`.

### `orbit host add <ssh-target> [--name <name>]`

Probes the target, validates the would-be entry against the invariants, and writes it.
Output is the entry plus the live probe summary. It refuses with an actionable error, and
writes nothing, when:

| Condition | Error |
|---|---|
| target does not answer within the probe budget | `unreachable_destination` |
| probe reports the local machine id | `host_is_local` |
| `machine_id` already registered in `hosts.toml` | `host_exists` (names the entry) |
| name already used by an entry or the local host | `host_name_conflict` (points at `--name`) |
| prefix already used by an entry, or by the local host on a different machine | `task_prefix_conflict` |
| envelope lacks `task_prefix` | `host_too_old` |

Adding a host writes nothing on that host. Registration is one-directional: a follower needs
an entry for its owner, and the owner needs none for the follower.

### `orbit host list [--no-probe]`

The local host comes first, marked `local` and read in-process. Then each entry, sorted by
name. Each JSON row has name, machine_id, ssh, task_prefix, reachable, binary_version,
protocol_fingerprint, optional `host_os`, a skew flag, and workspaces with their role on that
host (`owner`, or `replica` of `<owner machine_id>`), `base_branch` and effective `ship_mode`. A probed remote row prefers the live OS
when the remote reports it; `--no-probe` uses the stored snapshot.

- Hosts are probed in parallel, each within its own probe budget.
- An unreachable host is listed with its cached fields and the error class, never omitted.
- The skew flag is set when `binary_version` or `protocol_fingerprint` differs from the local
  host's.
- `--no-probe` prints cached fields only and opens no session.
- The human form is a table, one host per row: name (with its `local` and `SKEW`
  marks), machine_id, ssh, prefix, reachable, version, protocol, workspaces and error.
  `--format json` and `--json` print the object `{host_file, legacy, hosts}`, and
  `--format ndjson` prints one host per line. The list and each row retain `legacy: false` for JSON compatibility.
- With a probe, `reachable` reports whether the host answered. With `--no-probe`, remote rows
  have `reachable: null`; the local row stays `reachable: true`. A host that answers with
  another identity is reachable and carries `host_identity_mismatch` as its error.
  `error.message` does not repeat `error.code`.
- The local row's `workspaces` is this machine's workspace catalog. A catalog file that does
  not exist lists none, with no error: the catalog is readable and holds no membership for this host.
  One that cannot be read or is malformed also lists none, but its row carries an `error` whose
  `code` is `workspace_catalog_unreadable`, so the empty list means unknown, not absent. The
  message names the cause: a malformed document, or a schema version newer than this build supports
  (upgrade Orbit). A reader tells the two apart by checking the row's `error` before it takes an empty
  `workspaces` list as no membership.
- Fleet's dashboard treats this row as unknown, not absent. It keeps a registration receipt for the
  serving host while the row carries an `error`, so the receipt is not retired as a lost registration.
  That is Fleet's own handling and the scope of this statement. It does not show that other readers of
  `orbit host list --json` make the same distinction; a reader that treats an empty list as an absence
  must check `error` first.
- With or without a probe, an active acknowledgement appears as `offline` in JSON
  and as acknowledged offline with its reason in the table. A probe that confirms
  the registered identity adds a responded indication. An unreachable probe on a
  marked host carries no unreachable error.
- Exit status is 0 when the file loads, whatever the hosts' reachability, because the
  command is a report. `orbit doctor` is the gate.

### `orbit host show <host>`

One host, probed as in `list`. It also lists what on this machine depends on that host:
local replica checkouts whose owner is the host, and pull-drain runs whose destination is
the host. Those runs are read as stored: `show` reports the `pending` and `running`
pull-drain records without determining whether their process is alive, so a stale
`pending` or `running` record may appear. For the local host, it shows `[machine]` and the
local workspaces.

### `orbit host rename <host> <new-name>`

Renames a remote entry. The new name must satisfy invariant 2; a name in use is
`host_name_conflict`, asking for another new name. Renaming the local host is refused with a
pointer to `orbit config set --global machine.name <value>`.

### `orbit host remove <host> [--force]`

Refuses with `host_in_use` while a local replica checkout names the host as owner or a
`pending` or `running` `orbit run auto --pull` drain record targets it. Removal reads those
records as stored, as `show` does, without determining process liveness, so a stale record
can refuse removal. The error lists the dependents. `--force` removes the entry anyway and
prints which dependents will lose their route. Removing the local host is `host_is_local`.

### `orbit host offline <host> --reason <reason> [--until <timestamp>]`

Acknowledges planned downtime for a registered remote host. The reason must be non-empty
and on one line. The command records the OS login (or the local machine name when no login
can be resolved) and the current time. Supply a future RFC 3339 timestamp to make the mark
lapse automatically. Running the command again replaces the mark.

`orbit host online <host>` clears the mark, including an expired one. If the mark is already
clear, the command reports that and leaves the file alone. Both commands use the
host's existing name or machine ID and write only the host file. The host keeps its SSH route,
task prefix and other registered fields. Pull admission and lockstep still apply.

Attention skips probing a marked host and reports it under `acknowledged`, once per read.
`orbit doctor` and `orbit run readiness` also show the reason. Doctor can still detect that a
marked host has responded, so the operator can clear the mark.

Operators read the acknowledgement for the reason and deadline. Agents use it to recognize
planned downtime. Each report adds at most one row per active mark and omits the field when
there are no marks. A single outage contributes one row per poll (24 rows across 24 polls),
with no history accumulated in the response.

## Dashboard

Orbit Web manages the serving host's host file with the same operations as the CLI.
Status: implemented ([ORB-14451], on the [ORB-14448] operations).

### API

| Route | Effect |
|---|---|
| `GET /api/hosts[?probe=false]` | Same rows and JSON shape as `orbit host list --json` |
| `GET /api/hosts/:host` | `orbit host show --json`, dependents included |
| `POST /api/hosts` with `{ssh, name?}` | `orbit host add` |
| `PATCH /api/hosts/:host` with `{name}` | `orbit host rename` |
| `DELETE /api/hosts/:host[?force=true]` | `orbit host remove [--force]` |

- Each route calls the shared `orbit-core::app::host` operation used by the CLI. `orbit-cmd`
  supplies its probe and pull-drain ports; there is no second implementation of validation or
  writes.
- Answers are the CLI's `--json` output, and so are the errors: `{error, code}` with the CLI's
  code. The HTTP status follows the code: `invalid_input` 400, `unknown_host` 404, a refusal
  about the file or its entries (`host_exists`, `host_name_conflict`, `task_prefix_conflict`,
  `host_is_local`, `host_in_use`, `host_identity_mismatch`, `host_too_old`,
  `host_file_conflict`, `ambiguous_destination`) 409, and a host that did not answer
  (`unreachable_destination`, `outcome_unknown`,
  `process_timeout`) 502. Add answers 201.
- A body with a missing, mistyped or unknown field is `invalid_input`.
- A `host_in_use` refusal also carries `dependents`, shaped as in `orbit host show`, so the
  view can list them beside its force confirmation.
- The list adds four fields to the CLI shape: `host_edit` (below); `workspace_register`, the
  session's verdict for the replica registration below, in the same shape; `generation`, the
  host-file snapshot it was read from; and `load_error` (`{code, message}` or null), set when
  a newer file failed to load (see Freshness).
- Mutating routes pass the existing origin guard (`api/origin.rs`) like every other dashboard
  mutation. The guard mitigates CSRF and DNS rebinding. Access control remains the loopback
  bind plus the SSH tunnel.
- Add, rename and remove are the governed dashboard operation `host.edit`, which needs the
  operator capability, as a config write does: a dashboard served without `--operator` answers
  them `authorization_denied` (403) before reading the body. The list reports the session's
  verdict as `host_edit` (`{authorized, reason}`), and the view is read-only when it is
  refused. `orbit host` from a terminal is not governed.
- Each authorized add, rename or remove that reaches the host edit attempts to append a
  `dashboard.operations` row (target type `host.edit`) to the machine's global store after the
  mutation runs. The row records the host (the add's registered name on success, or the requested
  one), operation arguments (`add`, `rename` or `remove`, with `force` for a remove), the outcome,
  and the dashboard session id. Audit persistence is best effort: if resolving, opening or writing
  the store fails, the server logs the failure and returns the mutation's original result, so an
  edit can succeed or be refused without a persisted row. The audit stores the refusal's display
  text, not the response code: invalid SSH input displays as `invalid input: …` while its response
  code is `invalid_input`; registry refusals may include their code in the display text, such as
  `host_in_use`. A non-operator session that reaches admission writes one `denied` row, whatever
  its request carries. Admission runs before the body is read, so an add, rename or remove from
  such a session gets HTTP 403 JSON with code `authorization_denied`, and one attempted `host.edit`
  row is written before any body is parsed. Its target is the requested host, or `unread` for an
  add, whose body is not read. Its arguments carry the `operation`, and `force` for a remove on
  `DELETE`. That row is the only durable record of the denial; there is no separate
  authorization-decision record. Like the other rows it is best effort: a failed write is logged,
  and the 403 is still returned. Rejections before admission write no row. These are origin guard
  refusals and request extraction failures such as an unreadable path or query. Admission decides
  the capability before it validates the global host root, so a non-operator session gets the 403
  whatever the root. A root host-edit validation rejects (not absolute, or carrying a `.` or `..`
  component) writes no denied row, so it cannot choose where audit storage lives. An operator
  session on such a root gets `invalid_input` and no write. For an operator session, a missing or invalid JSON body is refused
  before the edit and writes no row. A valid body whose edit is refused, including an invalid SSH
  target, reaches the edit and triggers an audit write attempt.
- The `ssh` value is checked by the host-file `ssh` validator before any process starts: a
  leading `-`, whitespace and shell metacharacters are refused. The target is passed after
  `--`. No route accepts a command or extra ssh options.
- Probes run off the async runtime, each within the federated probe budget, so one
  unreachable host never stalls other panels.

### Replica registration and the owner's host entry

`POST /api/workspaces` registers a checkout on the serving host as a replica
([host onboarding §4](../../host-onboarding/2_design.md#4-the-register-action)). It runs the
operation `orbit workspace init --role replica` runs, as the governed dashboard operation
`workspace.register` (operator only, 403 before the body is read).

| Field | Meaning |
|---|---|
| `root` | The checkout: absolute, or `~/…` under this host's home directory |
| `owner` | The owner's `machine_id` |
| `workspace` | `{id, name, base_branch, ship_mode, git_remote}` and optional `retired_names` as the owner records them |
| `owner_ssh` | Optional SSH target for a host entry for the owner |
| `dry_run` | Validate and report; write nothing |
| `role` | Optional; anything but `replica` is `role_not_replica` |

- There is no `force`, and none of init's extras: an unknown field is `invalid_input`.
- Every check runs before any write, and each refusal leaves the registry and the host file
  untouched: `root_missing`, `not_git_work_tree` (not the top of a work tree),
  `origin_missing`, `origin_mismatch` and `owner_is_local` answer 422; `path_registered` (the
  path is registered with other values), `workspace_registered` (the workspace is
  registered here at another path) and `identity_conflict` (the checkout's retained
  `.orbit/config.yaml` names a different workspace, as after a registry-only removal) answer
  409; `invalid_input` and `role_not_replica` 400.
  `invalid_input` also covers a checkout `origin` that carries credentials and a workspace name
  whose seeded routine names another workspace on this host already defines, so a dry run
  refuses both before the host entry is written. A request that fails after adding the entry
  still records `host_entry_added: true` in its row.
- For an existing replica, the dry run checks the owner's new name and retired names against the
  local registry. Sync checks them again under the registry lock before moving routine breakers
  and fires. A name reserved as another workspace's retired forward is refused as `invalid_input`.
- The answer names the `outcome` (`would_register`, `registered`, 201, or
  `already_registered` for a request identical to the existing registration, which writes
  nothing), the absolute `root`, `gitignore_entry_added`, `host_entry` (`present`, `added`,
  `would_add` or `missing`) and `writes`, the list of what is or would be written.
- **The host-entry exception.** This is the one dashboard route besides Observe › Fleet that
  can change the host file, and only by adding. With `owner_ssh` and no entry for `owner`, it
  runs `orbit host add` with a probe that refuses any answer other than `owner`
  (`host_identity_mismatch`, 409): the entry is added only for the owner, and a refused probe
  adds no entry and registers nothing. It never renames or removes an entry. Without
  `owner_ssh` the registration still succeeds, and the replica readiness report's
  `owner-host` row fails with `orbit host add <ssh-target>`.
- Each request that reaches the operation writes one `dashboard.operations` row (target type
  `workspace.register`) to the global store, a dry run and a refusal included. The row names
  the forwarded caller, the workspace, the checkout path, the owner and `host_entry_added`; a
  session refused before its body is read writes a `denied` row naming the caller.

### View

The view is Observe › Fleet (`#fleet`). Legacy `#config/hosts` links normalize in place and retain host/workspace context.

- The **Hosts** tab includes the local host and every registered entry. Cards show identity and reachability; above six hosts the table puts unreachable hosts first. An unreachable host remains visible with its error state.
- The **Workspaces** tab opens membership cells in drawers. The **Hosts** tab shows cards, or a table above six hosts; selecting a host opens its diagnostic drawer with protocol, compatibility, workspace roles, probe errors and drain diagnostics. Health readings stay in the list. Add (SSH target, optional name), Rename and Remove open editors naming the serving registry. Local entries cannot be renamed or removed.
- A remove refused with `host_in_use` lists the dependents and offers an explicit force
  confirmation.
- Keyboard and focus behave as in [user-interface 2_design §6](../../user-interface/2_design.md#6-top-level-navigation).
- Opening the view and its Reload button first list registered hosts with `probe=false`,
  show checking reachability for pending remote probes, then fill in live fields when the
  probe finishes. An unreachable destination gets a plain-language explanation with a
  network and SSH check and a Reload step; the probe diagnostic remains in the host dialog's failure disclosure. An add shows the new host as its identity probe found it.
  The dashboard's periodic refresh lists with `probe=false` and keeps each row's last probed
  fields, so identity discovery is not repeated in the background. A row marked not probed has not been
  asked since the view opened. A row probed while marked offline loses that reading once the mark clears,
  because the reading is no answer for an unmarked host. Such a row shows reading unavailable for
  Reachability and Unavailable for Protocol, with its membership unknown, until Reload or reopening the
  view probes it again; it is never labelled not probed.
- While the view is open, each refresh reads host resources and a single aggregate of every workspace's
  drain state through `/api/on/<host>/host/resources` and
  `/api/on/<host>/fleet/drains`. The selected host shares the topbar's in-flight
  resource read or its result received within the last second; switching hosts clears it.
  Other hosts read resources independently, and every panel refresh rereads drain state
  for hosts that are not already known unreachable. A missing workspace row shows drain
  unavailable rather than idle. Older remote
  hosts without the aggregate, its independent drain/pull fields or its
  `owner_admissions_stopped` flag retain the per-workspace readiness compatibility path until they are upgraded. The serving host is answered locally. The Hosts list shows CPU load/utilization, memory, disk and I/O (Linux PSI full avg60), with stale or unavailable readings left unknown. The diagnostic drawer shows drain warnings; use the host picker to switch the dashboard to a host. Unreachable or unprobed hosts are not asked for health readings,
  and a failed reading is shown without suppressing other hosts. The dashboard fleet poll
  uses the same rule for `/api/on/<host>/fleet/drains`: a remote known unreachable stays
  in the registry, is shown as unreachable, and is not requested again until ten minutes
  have passed or a probe reports it reachable. These readings remain view
  state and do not change the host file.

### Freshness

The dashboard rereads the host file when it changes, using the generation-swap rule of the
registry snapshot ([2_design.md](../2_design.md) §6). A host added from the CLI appears on the
next refresh without a restart. Each request compares the modification time and size of the
host file, the legacy destinations file and the global `config.toml` with the fingerprint
sampled before the last successful load. While that fingerprint is unchanged, the fast path
serves the last valid snapshot without reloading. A host file that fails to load shows an
error banner on the view, and the last valid snapshot stays in use, as the registry snapshot
does. A failed load clears the fingerprint, so after a failed load every request retries
until one succeeds — including when the files return to the identity of the last successful
load, for example when removing a retired file restores that identity — and the successful
retry clears the banner. Mutations never use the snapshot: they load the file themselves and
refuse a concurrent edit, as the CLI does.

A dashboard reached through `orbit web connect <host>` edits that host's host file, not the
caller's.

## Consumers

- **Federated serve.** The destinations are the host file's entries (`ssh`, `machine_id`)
  plus the implicit local destination. Selector, list and routing behavior in
  [federated-workspace-mcp](../../federated-mcp/specs/federated-workspace-mcp.md) is
  otherwise unchanged. Config-load `ambiguous_destination` is still enforced for hand edits.
- **Pull drains and replica worktree GC.** Their owner route resolves through the same
  loader.
- **Messages.** Every message that told the operator to add a row to
  `~/.orbit/mcp-destinations.toml` names `orbit host add <ssh-target>` instead. That
  includes worktree GC, follower admission, pull settlement, the settlement hint and
  `workspace init --role replica`. `workspace init --role replica` reports an owner
  `machine_id` with no entry and never adds one itself.
- **`orbit doctor`** gains a `hosts` row:
  - fail when the host file is invalid, when the retired destinations file exists, or when a
    host this machine pulls from or holds a replica of has a different
    `protocol_fingerprint`, or a version the pull admission ladder would refuse;
  - warn when an entry is unreachable, on any other version difference.

## Retired destinations file

The retired `~/.orbit/mcp-destinations.toml` is never parsed. Its presence,
alone or beside `hosts.toml`, fails every host-registry load with
`host_file_conflict`, naming the file and the remedy. Move it aside, run
`orbit host add <ssh-target>` for each `ssh` row, then delete the moved file.
The JSON keys `legacy` on rows and lists remain constant `false`, and mutation
results retain `migrated: []`; no mutation reports action `migrated`.

The legacy `~/.orbit/host.toml`, singular, is unrelated to this file. It is
refused with the manual repair when it is the only identity source, and ignored
when `[machine]` already exists in `~/.orbit/config.toml`.

## Failure summary

| Condition | Result |
|---|---|
| host file malformed, unknown key, future schema | load fails, bytes kept, actionable error |
| duplicate name, machine_id or prefix (hand edit) | load fails (`host_name_conflict` / `ambiguous_destination` / `task_prefix_conflict`) |
| legacy destinations file present, alone or beside the host file | `host_file_conflict` on every consumer |
| probe identity differs from entry | `host_identity_mismatch`; entry unchanged |
| remote too old to report `task_prefix` | `host add` refuses `host_too_old`; `list` shows unknown |
| host unreachable | `add` refuses; `list`/`show` report it; routed calls follow federated `unreachable_destination` |
| remove while depended on | `host_in_use` unless `--force` |

## Non-goals

- No presence heartbeat, cached health or last-seen state in the host file. The dashboard's
  live health readings are separate from registry membership and identity discovery.
- No placement, failover, leases or leader election, and no choosing between hosts.
- No database tables. The legacy fleet-registry tables stay unread.
- No discovery: nothing scans SSH config, the tailnet or mDNS.
- No registration on the far side, and no credential storage. SSH authentication stays with
  ssh.
- No change to local identity, which stays in `[machine]`.

## Agent Signature

Specified by opus during on-call ORB-14441 at the owner's direction (2026-10-07), for
implementation in [ORB-14448] and [ORB-14451] (dashboard).

## Task References

- [DANI-10433] identified replica worktree GC querying the wrong host (historical incident citation).
- [ORB-12725] moved local machine identity into global config and removed owner display-name projections.
- [ORB-14261] added follower handoff repair after base conflicts.
- [ORB-14441] coordinated the operator-approved host-registry specifications and delivery.
- [ORB-14447] fixed replica GC lookup of locally owned task IDs.
- [ORB-14448] implemented the host file and orbit host operations.
- [ORB-14449] implemented task-prefix routing and --host selection.
- [ORB-14451] implemented dashboard Settings › Hosts through shared registry operations.
- [ORB-25239] moved dashboard host management from Settings › Hosts to Observe › Fleet.
- [ORB-30351] added the replica registration route and its owner host-entry exception.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

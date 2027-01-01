---
title: Run Orbit across hosts
description: "Register another Orbit host, reach its tasks by ID prefix or with --host, and fix routing errors."
reader: "an operator who runs Orbit on more than one machine"
question: "how do I reach another machine's tasks and workspaces, and fix routing errors?"
---

Register a remote host once on the machine that needs to reach it. Task
commands, [federated MCP](/how-to/mcp-integration/#register-the-federated-mux),
[pull drains](/how-to/distributed-drain/) and the dashboard's host picker then
route to it over SSH. SSH supplies the authentication.

## Add another host

Install and initialize Orbit on both machines. Give each a different task
prefix at `orbit init`: the prefix identifies the machine that mints a task,
and `orbit config set` cannot change it.

On the calling machine, make sure SSH logs in without a prompt and `orbit` is
on the remote `PATH`. Then register an SSH alias or `user@host`:

```bash
orbit host add orbit-owner --name owner
orbit host list
orbit host show owner
```

`orbit-owner` is the SSH target and `owner` is your local name for the host.
Without `--name`, the host keeps the remote's `machine.name`. Registration
reads the remote's machine ID and task prefix and writes
[`~/.orbit/hosts.toml`](/reference/config/#host-registry) on this machine. It
writes nothing on the remote, so registering A on B does not register B on A.

`host list` shows this machine first, then each registered host with its
reachability, Orbit version, pull protocol and workspaces. **SKEW** marks a
host whose version or protocol differs from this machine's.

`host show` adds the replica checkouts on this machine that use the host. A
replica checkout pulls work from another machine's backlog. It also lists the
pull drains recorded as pending or running that target the host. Those drain
records are the stored state. `host show` does not check whether their process
is still alive, so a stale pending or running drain can appear.

```bash
orbit host list --no-probe    # stored fields only; contacts no host
orbit host list --json
```

Host arguments take an exact name (case-insensitive) or a `machine_id`.

## Acknowledge planned downtime

Mark a registered host offline while you perform planned maintenance:

```bash
orbit host offline \
  --reason "Planned maintenance" \
  owner
```

`--reason` is required. Add `--until <TIMESTAMP>` to expire the acknowledgement
at an RFC 3339 timestamp; omit it when there is no scheduled end. The
acknowledgement stays on the registered entry in `~/.orbit/hosts.toml`; the
host remains registered. When maintenance ends, clear the acknowledgement:

```bash
orbit host online owner
```

While the acknowledgement is active, `orbit host list` shows one of two states
in its `REACHABLE` column: `acknowledged offline`, or `acknowledged offline
(responded)` when the probe succeeds. The table adds an `OFFLINE REASON` column.
`orbit host show` includes the reason and, when set, the expiry time.
`orbit run readiness` and `orbit attention` also report it as
`<HOST> acknowledged offline: <REASON>`.

## Route a task by its prefix

Suppose the registered owner mints IDs with the prefix `BOX`. From the other
machine:

```bash
orbit task show BOX-123
```

A task command that names one ID goes to the host that owns its prefix. This
machine's prefix runs locally and a registered remote prefix goes over SSH.
The rule covers `show`, `update`, `artifact get` and `put`, `review-reset`,
`reconcile-review`, `repilot` and `requeue`, and the same operations through
`orbit tool run`. Over `orbit tool run` and
[Federated MCP](/how-to/mcp-integration/#register-the-federated-mux),
`reject`, `delete` and `resume_delivery` route the same way.

If the owning host is unreachable, the call fails with `owner_unreachable`.
It never falls back to a local mirror. To read a mirror, knowing it may be
behind, name the workspace:

```bash
orbit task show BOX-123 --workspace project
```

## Select a workspace with `--host`

Pair `--host` with `--workspace` to address a workspace on a named host:

```bash
orbit task show BOX-123 --host owner --workspace project
```

`project` is a workspace name or `ws_*` ID on that host. Pass `--host` after
the subcommand. The prefix-routed task commands (`show`, `update`,
`artifact get` and `put`, `review-reset`, `reconcile-review`, `repilot` and
`requeue`), `recover-claim` and `revoke-handoff`, `retry-handoff` (with
`--owner-workspace`), `orbit decision raise`, `orbit tool run` and
`orbit run auto --pull` accept it.

Host-local commands such as `orbit workspace`, `orbit config`, `orbit doctor`,
`orbit task list` and `orbit task add` do not. Run those on the remote over
SSH, or use the task tools through the federated MCP server.

## See another host in the dashboard

A registered host appears in the dashboard's **Host** picker. Select it to
see its tasks, runs and logs without opening a second dashboard. See
[Switch hosts](/how-to/dashboard/fleet/#switch-hosts).

## Pull work from another host

Registering a host does not make this machine work for it. To run tasks from
another machine's backlog, register a checkout as a replica and start a pull
drain: follow [Set up a distributed drain](/how-to/distributed-drain/).
From the replica checkout, run `orbit workspace readiness` to check whether it
can pull. **Observe › Fleet › Workspaces** also shows which hosts own or
replicate each workspace and offers a registration command for a new replica.

## Rename or remove a host

Rename changes only the local name. Remove refuses with `host_in_use` while a
replica checkout on this machine depends on the host, or while a pull drain
recorded as pending or running targets it. Remove reads those drain records as
stored, without checking whether their process is alive, so a stale record can
block removal. `orbit host show` lists those dependents. `--force` removes the
entry anyway and leaves them without a route.

```bash
orbit host rename owner build-box
orbit host remove build-box
```

This machine is always listed and cannot be removed. Rename it with
`orbit config set --global machine.name <value>`. You can also manage hosts
in the dashboard's [Observe › Fleet](/how-to/dashboard/fleet/#fleet) page.

## Troubleshoot by error code

Start with `orbit host list` and `orbit doctor` on the calling machine. `host
list` is a report: an unreachable host does not make it fail. The `hosts` row
in `orbit doctor` is the health check. It warns on unreachable transports
(`unreachable_destination`) and on local probe failures (`probe_failed`).

- `probe failed (probe_failed): write SSH defaults …` means the local SSH setup
  failed before Orbit contacted the destination. Check the local path and error
  in the diagnostic. It does not establish whether the destination is
  reachable.
- `… is unreachable (unreachable_destination)` reports a failed transport
  probe.
- An identity mismatch (`host_identity_mismatch`) means the remote answered but
  its machine ID or task prefix differs from the registered entry. This is an
  error, as is version or protocol skew with a replica's owner.

| Code | What to do |
|---|---|
| `unknown_host` | Use an exact name or machine ID from `orbit host list`, or register the host with `orbit host add`. |
| `unknown_task_prefix` | Register the machine that minted the task, or pass `--workspace` to read a mirror. |
| `task_prefix_remote` | A plain local or remote MCP server does not relay to other hosts. Use federated MCP, or connect to the host the error names. |
| `unreachable_destination` / `owner_unreachable` | Check the SSH target, non-interactive login and `orbit` on the remote `PATH`. |
| `probe_failed` | Read the named cause. For `write SSH defaults`, local SSH setup failed before remote probing; resolve the write error at the named local path and rerun `orbit doctor`. Reachability was not established. |
| `host_too_old` | Upgrade Orbit on the remote. |
| `host_exists` | That machine ID is already registered. Inspect or rename the existing entry. |
| `host_name_conflict` | Choose another name. Names are unique across remote entries and this machine. |
| `task_prefix_conflict` | Two machines claim one prefix. Verify which machine each entry reaches. A prefix is fixed at initialization, so renaming a host does not resolve this. |
| `host_is_local` | The target is this machine, which is already listed. |
| `host_identity_mismatch` | SSH now reaches a different installation. Check the target; if the host was replaced, remove and add it again. |
| `host_in_use` | Run `orbit host show <host>`, then move the listed replica checkouts or stop their pull drains. A listed drain may be a stale record with no live process, because `host show` does not check liveness. |
| `stale_route` / `unknown_selector` | The host lists no such workspace, or the name matches more than one. Use the exact `ws_*` ID from its live list. |
| `host_file_conflict` | Follow the [retired destinations file recovery](/reference/config/#legacy-migration). |

# Remote access: MCP and destination authority

## Contents

- [Direct and federated MCP](#direct-and-federated-mcp)
  - [Role and toolset selection](#role-and-toolset-selection)
  - [Retired destinations file](#retired-destinations-file)
  - [Registration failures and remedies](#registration-failures-and-remedies)
- [Authority on the destination](#authority-on-the-destination)
- [TCP MCP](#tcp-mcp)

Remote access reads or operates the accepting host's live store; it does not
replicate tasks. First identify the owning host and workspace: see
[multi-host.md](multi-host.md) for owner/replica setup,
[distributed-drain-setup.md](../../orbit/references/setup/distributed-drain-setup.md)
for the single-owner drain preflight and recovery, and
[publication-bind.md](publication-bind.md) for offline snapshots.

## Direct and federated MCP

```bash
orbit mcp serve --workspace <workspace-id>
orbit mcp serve --mode remote <ssh-host>
orbit mcp serve --mode federated
```

Local stdio is what a client launches. Remote mode relays one non-interactive,
non-PTY SSH connection to a destination Orbit. Federated mode joins the local
host and every registered remote host into one tool surface. There is no
`orbit mcp connect`; use `serve --mode remote`.

### Role and toolset selection

Choose the role and extra toolsets per [MCP roles and
toolsets](configuration-mcp-roles.md#mcp-roles-and-toolsets). `serve` and
`listen` default to this machine's global `machine.mcp.role` and
`machine.mcp.toolsets`; `--role` and `--toolset` override them per server.
Remote mode forwards the selection to its destination; federated mode applies
it to each destination. A directly launched server on another machine uses that
machine's global settings.

The selection controls which tools MCP advertises and dispatches; it grants no
authority. Even the `operator` role needs the separate `--operator` choice for
operator-only capabilities. To see what a remote or federated client actually
gets, initialize that connection and call tools/list;
`orbit tool list --role <role>` reports the built-in role baseline, not
remote-specific or extra configured toolsets.

For federation, register each remote host on the calling machine:

```bash
orbit host add <ssh-config-alias>          # reads machine_id, name, task prefix from the host
orbit host add user@10.0.0.7 --name build  # name defaults to the remote's machine.name
orbit host list                            # live reachability, version, protocol, workspaces
orbit host show <name|hm_id>               # one host and what here depends on it
orbit host rename <name|hm_id> <new-name>
orbit host remove <name|hm_id> [--force]   # refused while a replica or pull drain uses it
```

`orbit host add` probes over the SSH session federation uses and writes
`~/.orbit/hosts.toml`; never edit that file to register a host. It refuses a
duplicate machine id, name or task prefix, this machine, an unreachable target
and a remote too old to report its task prefix. Local membership is automatic.
A missing host file gives a local-only mux; an invalid one fails closed.

A registered unreachable host stays visible in discovery. `orbit host list`
flags a host whose `binary_version` or `protocol_fingerprint` differs from this
machine's, and `orbit doctor` reports it in its `hosts` row.

That row warns on unreachable transports (`unreachable_destination`), local or
other probe failures (`probe_failed`), missing replica owners, and
version/protocol differences on other hosts. Doctor probes have a two-second
session budget per host, so a slow but reachable host can show unreachable
there; `orbit host list` uses the ordinary, longer budget. SSH configuration
still applies.

`probe failed (probe_failed): write SSH defaults …` means local SSH setup failed
before Orbit contacted the destination: check the local path and error named,
and note it says nothing about reachability. `… is unreachable
(unreachable_destination)` reports a failed transport probe.

Invalid or conflicting host files, identity mismatch (`host_identity_mismatch`:
the remote answered but its machine ID or task prefix differs from the entry)
and version/protocol skew on a replica's owner are errors. Use `orbit host list`
for live details, register missing owners, restore SSH reachability and deploy
matching builds.

The local `[machine]` identity must exist first (run `orbit init`); without it
listing fails even with `--no-probe` and a valid registry. After that, `orbit
host list` is a report that exits zero when the registry loads, even when remote
probes fail (shown in the affected rows). `orbit doctor` is the health gate.

### Retired destinations file

`~/.orbit/mcp-destinations.toml` is no longer read. Its presence, alone or
beside `hosts.toml`, fails every host-registry load with `host_file_conflict`,
and `orbit doctor` reports an error. Move it aside, run
`orbit host add <ssh-target>` for each `ssh` row to register the hosts in
`hosts.toml`, then delete the moved file. There is no automatic migration.

### Registration failures and remedies

| Code | Remedy |
|---|---|
| `host_exists` | Use the existing entry; `orbit host rename` changes its display name. |
| `host_name_conflict` | Pick an unused `--name`, or rename the conflicting entry. |
| `task_prefix_conflict` | Reach the intended host or initialize a distinct host with an unused prefix; prefixes are immutable. |
| `host_is_local` | Use the automatically listed local host; it needs no registration. |
| `host_too_old` | Upgrade the remote to a build reporting its machine identity and task prefix, then add it again. |
| `host_identity_mismatch` | Verify the SSH alias reaches the intended machine. When replacing a host deliberately, reconcile its dependents before removing and re-adding the entry. |
| `host_in_use` | Inspect `orbit host show` and reconcile the named replica checkouts or pull drains first. `--force` deliberately leaves those dependents without a route. |
| `host_file_conflict` | Move the retired destinations file aside, re-register its hosts as above, then delete it. |

Routing and reachability remedies:
[tool-surface-routing.md](../../orbit/references/tool-surface-routing.md#routing-failures-and-remedies).

```bash
orbit mcp init --federated --client codex
```

This adds a separate client integration, keeping the ordinary one. Federation
is session-unbound: for workspace-scoped calls, pass the host-qualified
`selector` from `orbit_workspace_list` unchanged. Single-task calls may omit
the selector and route by task prefix; see
[tool-surface-routing.md](../../orbit/references/tool-surface-routing.md#task-ids-and-host-selection).
Do not pass `--workspace` or a positional SSH destination to federated mode.

A direct server may bind a session with `--workspace`; explicit per-call
selectors take precedence. `--root` is not an MCP workspace-routing mechanism.

## Authority on the destination

Bare local `serve` and ordinary `mcp init` are agent-only;
`workspace init --mcp` deliberately installs a local operator integration.

Over SSH, `--operator` travels. Orbit is single-user, and SSH login to a machine
is ownership of it: anyone who can run `ssh box "orbit mcp serve --operator"`
can equally run `ssh box "ORBIT_OPERATOR=1 orbit tool run …"`. So the
destination serves the authority in the argv it was started with, as locally,
with no destination-side callers file, forced command or per-caller setup:

```bash
orbit mcp serve --mode federated --operator
orbit mcp serve --mode remote <ssh-host> --operator
```

Without `--operator` on the calling side, remote sessions hold `agent`. Orbit
governs agents, not people: a client inside a managed run, or with an agent
envelope in its environment, never propagates operator into a destination's
argv, whatever its launcher held. To deny a caller, remove its key from the
destination's `~/.ssh/authorized_keys`; that is the destination's only
boundary.

`--remote-caller-machine-id` is a caller-chosen machine label. It marks the
session's transport as SSH MCP without proving SSH origination, names the
calling machine in audit rows, and selects the remote drain receipt namespace.
Claim bind/settle uses it as the machine fence: the journal compares it with the
claim's execution machine, bound run and phase. An initialize
`_meta.orbit.worker_invocation` must name that same execution machine.

The label grants no capability and authenticates no machine. That is acceptable
under Orbit's single-user trust model, where local account access and SSH login
already mean owner access. It prevents accidental mixing of attempts among
cooperating executors; a caller able to start a server can pick another
machine's label, even locally from a managed agent context. It does not isolate
mutually untrusted callers sharing the account.

## TCP MCP

```bash
orbit mcp listen
orbit mcp listen 0.0.0.0:7879 --allow-non-loopback
```

Default is loopback port 7879. A connection is accepted only when the peer's
user id is the server's; any other user is refused before any MCP message is
read. A remote TCP peer has no local user id and is refused; reach the listener
through an SSH tunnel as this user. Local same-user processes can connect to
loopback, and a browser page can send HTTP requests there; the listener rejects
HTTP framing before its body reaches MCP dispatch.

Non-loopback exposure is an explicit choice, not a remedy for a missing
capability, and admits no other users. SSH caller-policy configuration does not
make a raw TCP socket or dashboard an authenticated per-user service.

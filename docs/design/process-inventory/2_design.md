---
title: Process Inventory — Design
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-05
last_validated: 2026-12-05
status: Draft
feature: process-inventory
doc_role: design
type: design
summary: "Proposed tables, lifecycle, registrars, read surfaces and rules for a host-level inventory of live Orbit processes and their listeners, built on the existing process identity token"
tags: [process-inventory, host-registry, process-supervision]
paths: ["crates/orbit-common/src/process/identity.rs", "crates/orbit-store/src/driver/sqlite/host/schema/**", "crates/orbit-web/src/serve.rs", "crates/orbit-web/src/ssh_tunnel.rs", "crates/orbit-mcp/src/listener.rs", "crates/orbit-runtime/src/host/plugin/broker/mod.rs"]
related_features: [process-inventory, host-registry, process-supervision, remote-access, policy-sandbox]
related_artifacts: [ORB-32340, ORB-10594, ORB-10496]
---

# Process Inventory — Design

This doc proposes the mechanism. Nothing in it is built. §1 records what exists today,
read at `agent-main` `9be940e5f4` on 2026-12-05; §2 to §7 are the proposal; §8 lists the
limits. It leaves out a scan for ports that Orbit did not open itself and any use of the
inventory to stop a process, both of which are named in §8.

## 1. What exists today

**Process identity.** `job_runs` carries `pid` and `pid_start_time`. The token in
`pid_start_time` is written by
[`process/identity.rs`](../../../crates/orbit-common/src/process/identity.rs)
(`ps-lstart-utc-v2:pidns=<inode>:<lstart>`): the kernel's start time for the pid plus
the PID namespace the writer stood in [ORB-10594]. `probe_process_liveness` judges a
recorded pid against its token and answers alive, exited or unknown [ORB-10496]. A
reader in another PID namespace refuses to judge. Linux reads `/proc`, macOS reads
libproc, and a host that cannot probe answers unknown. This is the form
[STD-03@2](../../standards/STD-03-concurrency-and-process-safety/STD-03.md) §R14
requires of any persisted reference to a process.

**Other pid records.** `worker_process_binding` in the authority store maps a pid to a
worker identity. `agent_executions` and the plugin invocation table keep the pid of a
finished command as history. None of them describes a live server.

**Listeners.** Orbit opens a listener at six sites, and records none of them:

| Listener | Kind | Opened in |
|---|---|---|
| Dashboard HTTP | TCP, loopback only | `crates/orbit-web/src/serve.rs` |
| Dashboard private forwarding | Unix socket, owner only | `crates/orbit-web/src/forward_socket.rs` |
| Lease intake | Unix socket | `crates/orbit-web/src/lease/intake/socket.rs` |
| MCP over TCP | TCP | `crates/orbit-mcp/src/listener.rs` |
| Plugin broker, one per run | Unix socket | `crates/orbit-runtime/src/host/plugin/broker/mod.rs` |
| Dashboard tunnel to a registered host | TCP, loopback, held by an `ssh` child | `crates/orbit-web/src/ssh_tunnel.rs` |

**Health checks.** `orbit doctor` has `job-runs` (orphaned runs with no live worker),
`stale-locks` (lock files whose recorded holder is dead) and `clock-unit` (the installed
timer). No check lists servers or listeners.

**Not found.** Two lexical searches of the Orbit task store and the friction store
returned no earlier task, friction or design for a process or port inventory.

## 2. Tables

Two tables in the host store (`~/.orbit/orbit.db`), added by an appended migration
([STD-03@2](../../standards/STD-03-concurrency-and-process-safety/STD-03.md) §R23). The
host store is the right home because a port belongs to the machine, not to a workspace.

```sql
CREATE TABLE process_inventory (
    entry_id        TEXT PRIMARY KEY,   -- minted by the registrar
    pid             INTEGER NOT NULL,
    pid_start_time  TEXT NOT NULL,      -- the identity token, never a bare pid
    role            TEXT NOT NULL,      -- web | mcp | broker | tunnel
    binary_version  TEXT NOT NULL,
    workspace_id    TEXT,               -- when the process serves one workspace
    run_id          TEXT,               -- when a job run started it
    registrar       TEXT NOT NULL,      -- self | spawner
    started_at      TEXT NOT NULL
);

CREATE TABLE process_endpoints (
    entry_id   TEXT NOT NULL REFERENCES process_inventory(entry_id) ON DELETE CASCADE,
    kind       TEXT NOT NULL,           -- tcp | unix
    address    TEXT NOT NULL,           -- "127.0.0.1:7878" or a socket path
    purpose    TEXT NOT NULL,           -- dashboard | forward | lease-intake | mcp | broker | tunnel
    bound_at   TEXT NOT NULL,
    PRIMARY KEY (kind, address)
);
```

- **Run workers are not stored here.** `job_runs` already holds their pid and token, and
  a second copy would be a second truth to keep in step. The read surfaces in §5 join
  live runs in, so the view is complete while each fact has one home. This is open
  decision 2 in the [overview](./1_overview.md#4-open-decisions-for-the-operator).
- **No command line.** Arguments can carry secrets and paths. `role` and
  `binary_version` say what the process is.
- **No boot id.** The token is built from the absolute start time, so a pid reused after
  a reboot does not match.
- **`(kind, address)` is unique.** Two live processes cannot both hold one listener, so
  a second claim on an address is either a dead holder to reap or a real conflict to
  report (§3).

## 3. Lifecycle

The table is a cache of operating-system state. It is not kept current by a background
writer. It is written on lifecycle events and checked on every read.

1. **Register at start.** A process inserts its entry once it knows its role, with the
   token for its own pid.
2. **Record an endpoint after the bind succeeds.** The bind is the truth; the row
   follows it. A failed bind writes nothing.
3. **Delete on clean exit.** Graceful shutdown, including on SIGTERM, deletes the entry
   and its endpoints in one transaction.
4. **Verify on read.** A reader probes each entry with `probe_process_liveness`:
   - *alive*: reported live;
   - *exited*, which includes a live pid with a different token: deleted in the same
     pass and reported as reaped;
   - *unknown*, or a token from a foreign PID namespace: reported as unverified and left
     in place. Unknown is never proof that a process is gone (STD-03 §R14).
5. **Reap on register.** Before inserting, a starting process runs the same verification
   over the rows that would conflict with its own. An endpoint whose holder is dead is
   replaced. An endpoint whose holder is alive is a conflict, reported with the holder's
   role and pid.

**No heartbeat in the first version.** Every reader is on the same host, where the probe
is exact and costs nothing. A heartbeat adds a periodic write to a shared store and buys
only two things: noticing a process that is alive but hung, and serving a reader on
another machine. Neither is a recorded need.

## 4. Registrars

| Process | Role | Registers | Endpoints |
|---|---|---|---|
| `orbit web serve` | `web` | itself | dashboard HTTP, private forwarding socket, lease intake socket |
| MCP server on TCP | `mcp` | itself | its TCP listener |
| Plugin broker | `broker` | the run worker that owns the socket, with `run_id` | the broker socket |
| `ssh` child holding a dashboard tunnel | `tunnel` | the dashboard server that spawned it | the local forward port |

- **A sandboxed child never registers itself.** Under Bubblewrap a worker has a private
  PID namespace, so the pid it sees for itself means nothing to the host [ORB-10594].
  Its host-side spawner writes and removes the row, with the host's pid and token.
- **A stdio MCP server holds no listener and lives as long as its client.** It is left
  out until a need names it.
- **The dashboard's handover re-exec keeps the pid and changes the binary.** The new
  image re-registers: same pid and token, new `binary_version`.

## 5. Read surfaces

- **`orbit ps`.** One row per live Orbit process on this host: role, pid, binary version,
  workspace or run, age and endpoints. Inventory entries and live `job_runs` rows are
  shown together. Unverified entries are marked, not hidden. `--json` returns the same
  rows. Run inside a sandbox, every row is unverified, and the output says why.
- **`orbit doctor` check `processes`.** `warning` when an entry runs a binary version
  other than the one answering, when a registration reported an endpoint conflict, or
  when entries were reaped since the last check; otherwise `ok` with the counts.
- **Dashboard.** The same rows under Observe, beside the Fleet view, for this host.
  A registered host's rows come through the existing host forward, which runs the read
  on that host, so verification stays local to the processes.

The name and placement of the command are open decision 6.

## 6. Rules

- **A row is a claim, never authority.** Nothing grants, denies or routes on the
  inventory. Any process that can write the host store can write a row, so the table is
  self-reported state under
  [STD-05@1](../../standards/STD-05-security-boundaries/STD-05.md) §R1 and §R2.
- **Nothing is signalled from a row.** A command that stops a process re-verifies the
  identity itself and goes through the owner's existing stop path (run cancellation, the
  supervisor). The inventory can say what to look at; it never names a kill target.
- **Listing a listener does not make it safe.** The loopback rules for each listener
  stay where they are (STD-05 §R16 to §R19). The inventory only shows that it exists.
- **Rows hold no secret.** No token, no environment, no command line.

## 7. Slices

Each slice is usable alone, and each is a task to file only after the open decisions
settle.

| Slice | Contents | What it shows |
|---|---|---|
| 1 | The two tables, verify-on-read, the dashboard server as the first registrar, `orbit ps` | Whether the lifecycle holds across a crash, a `kill -9`, a reboot and a handover |
| 2 | The MCP TCP server, broker sockets and tunnel children | Every listener in §1 on one screen |
| 3 | Live runs joined into `orbit ps`; the `processes` doctor check | One answer for servers and runs; version skew after an update |
| 4 | The dashboard view, local and through the host forward | The same answer for a registered host |

## 8. Concerns & Honest Limitations

- **Nothing is validated.** No part of this is built, and no number in it is measured.
  §1 was read from source and runbooks, not from a running host.
- **The motivating failure is not on record.** The proposal starts from a request for
  the table [ORB-32340]. If the need turns out to be one question, such as which
  dashboard ports are open, a doctor check that probes the known listeners may answer it
  with no table at all.
- **Stale between reads.** A dead process's row stays until the next reader or the next
  registration. Nothing is wrong in the meantime only because nothing trusts a row
  unchecked. A consumer that skips verification would reintroduce the problem.
- **Only registered listeners appear.** A port opened by an agent's own child process,
  such as a dev server in a worktree, is invisible. Showing those needs an OS scan
  (`lsof`, `/proc/net`), which is best-effort, platform-specific and a different feature.
- **A crash between bind and insert leaves a live listener with no row,** and a crash
  before the delete leaves a row with no process. The second is reaped on read. The
  first is invisible until the process exits.
- **Hosts that cannot probe show everything as unverified.** `probe_process_liveness`
  answers unknown on a non-Unix host, and unknown rows are never reaped, so the table
  can grow there. Native Windows is compile-checked only today. A lock file that each
  process holds for its lifetime would answer liveness without a probe; it is the
  fallback in open decision 4, not part of this design.
- **A forged row is possible.** A local process that can write `orbit.db` can insert a
  row for any pid. §6 keeps that harmless by granting nothing from the table, and that
  rule has to survive every later consumer.
- **One more writer on the host store.** Each registration and exit is one short
  transaction. The contention this adds beside the run and audit writers is not measured.
- **Sandbox write access is not traced.** Which sandbox profiles can write `orbit.db`
  was not followed past the runtime-grant code's file names. The spawner-registers rule
  in §4 does not depend on the answer.

## Task References

- [ORB-32340] — the advisor record in which the operator asked for this proposal
- [ORB-10594] — added the PID namespace to the process identity token
- [ORB-10496] — added liveness judged against the identity token captured with a pid

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

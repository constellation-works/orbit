---
title: Process Inventory — Design
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-07
last_validated: 2026-12-07
status: Draft
feature: process-inventory
doc_role: design
type: design
summary: "Proposed inventory of live Orbit processes and their listeners: the process list is read from the existing generation participant registry, and three host-store tables hold endpoint rows and bind-order metadata"
tags: [process-inventory, host-registry, process-supervision]
paths: ["crates/orbit-common/src/fs/generation/registry.rs", "crates/orbit-common/src/process/identity/mod.rs", "crates/orbit-store/src/driver/sqlite/host/schema/**", "crates/orbit-web/src/serve.rs", "crates/orbit-web/src/ssh_tunnel.rs", "crates/orbit-mcp/src/listener.rs", "crates/orbit-runtime/src/host/plugin/broker/mod.rs"]
related_features: [process-inventory, state-compatibility, host-registry, process-supervision, remote-access, policy-sandbox]
related_artifacts: [ORB-32340, ORB-10594, ORB-10496, ORB-32467, ORB-32512, ORB-32469, ORB-32471, ORB-32518, ORB-32555, ORB-32558, ORB-32589, ORB-32591, ORB-32600, ORB-32708]
---

# Process Inventory — Design

This doc proposes the mechanism. Only slice 1 of §9 is built (the participant read and `orbit ps`); the rest is not. §1 records what exists today,
read at `agent-main` `a4655eec4` on 2026-12-05. §2 compares two ways to build the
inventory and recommends one. §3 to §9 describe the recommended one. §10 lists the
limits. It leaves out a scan for ports that Orbit did not open itself and any use of the
inventory to stop a process, both of which are named in §10.

## 1. What exists today

**The generation participant registry.** Orbit already keeps a list of its live
processes, for upgrade admission. Each process that can write under an authority root
writes a record in `.generation-participants/` and holds an exclusive lock on that file
for its lifetime
([`fs/generation/registry.rs`](../../../crates/orbit-common/src/fs/generation/registry.rs)).

- A record holds the pid, a role (`command`, `mcp serve`, `mcp listen`, `dashboard`,
  `drain`, `clock tick`), the start of the running image, the access mode, the SHA-256
  of the executable and its compatibility identity. The file name is `<pid>-<nonce>`,
  new for each registration.
- The lock is the liveness. A record whose lock can be taken belongs to a process that
  has exited, and the registry removes it at the next registration.
- The CLI sets the role per command: `orbit mcp listen` and `orbit web serve` register
  as `mcp listen` and `dashboard`, and a pipeline worker registers as `drain`
  ([`operation/registry.rs`](../../../crates/orbit-cli/src/command/operation/registry.rs)).
- Coverage is conditional. A process that cannot write under the root, such as a
  sandboxed child or one on a read-only mount, registers nothing.
- The records are advisory by their own contract: they name blockers for an update and
  let a newer binary ask a live process to yield.
- The readers are all upgrade-related, but they are not one kind. Update admission names
  the blockers in its refusal messages. Generation join admission
  ([`admission/join.rs`](../../../crates/orbit-common/src/fs/generation/admission/join.rs))
  reads the list to decide whether a joiner waits or is refused, and the sweep tick and
  run resume read the pending switch. The read-only observer `upgrade_standing`
  ([`observe.rs`](../../../crates/orbit-common/src/fs/generation/observe.rs), `barrier` at
  lines 51-86) reads live records for the task readmission check
  ([`upgrade_readmission.rs`](../../../crates/orbit-core/src/app/task/upgrade_readmission.rs),
  lines 22-38). Drain admission reaches that check, as do backlog exclusion and an
  operator's requeue reset. The observer itself never joins, records or changes anything.
  The record has no listener, no workspace, no run and no display version; the digest is
  not one.

**Process identity.** `job_runs` carries `pid` and `pid_start_time`. The token in
`pid_start_time` is written by
[`process/identity/mod.rs`](../../../crates/orbit-common/src/process/identity/mod.rs).
Linux writes `linux-start-v3:pidns=<inode>:<boot_id>:<start_ticks>` using the
writer's PID namespace, the kernel boot ID, and the process's raw start ticks.
Those values survive a wall-clock step. Linux still probes recorded
`ps-lstart-utc-v1:` and `ps-lstart-utc-v2:` tokens using the original wall-clock
calculation, which remains sensitive to clock steps. Other Unix hosts still
write v2. This is the process reference
[STD-03@2](../../standards/STD-03-concurrency-and-process-safety/STD-03.md) §R14
requires of a persisted reference to a process. `probe_process_liveness` judges a
recorded pid against its token [ORB-10496], and its answers are wider than their names:

- *alive* covers an identity match, and also a visible pid with no token, with a legacy
  token, or whose identity probe could not run. It means "not shown dead", not
  "verified".
- *exited* covers an absent pid and a visible pid whose token differs.
- *unknown* is a token written in another PID namespace, or a host that cannot probe.
  A token with no namespace recorded is probed as if it were local.

The probe does not verify the procfs view it reads. Its `pidns=` label is the caller's
namespace. A writer whose procfs is an ancestor's can store a start identity from
an unrelated entry under its own label. §6 treats such a token as unverified.

**Other pid records.** None of these describes a live server.

- `worker_process_binding` in the authority store is keyed by `(pid, identity)` and
  binds a worker process to its run.
- `agent_executions` holds the identity a run dispatched with (crew, effort), not a pid.
- `audit_events` records the pid of the process that ran each call, and a brokered call
  adds the `peer_pid` of the agent that asked.

**Listeners.** Orbit opens a listener on at least these paths. The list is what a source
read found, not a proof that there is no other.

| Listener | Kind | Opened in | Held by |
|---|---|---|---|
| Dashboard HTTP | TCP, loopback only | `crates/orbit-web/src/serve.rs` | the dashboard process |
| Dashboard private forwarding | Unix socket, owner only; operator dashboards only | `crates/orbit-web/src/forward_socket.rs` | the dashboard process |
| Lease intake, **disabled** | Unix socket; not bound at baseline | `crates/orbit-web/src/lease/intake/socket.rs`, reached only through `bind_lease_intake` in `serve.rs`, which returns before binding | the dashboard process, if re-enabled |
| MCP over TCP | TCP | `crates/orbit-mcp/src/listener.rs` | the `mcp listen` process |
| Plugin broker, one per run | Unix socket | `crates/orbit-runtime/src/host/plugin/broker/mod.rs` | threads in the process that runs the activity |
| Tunnel to a registered host | TCP, loopback | `crates/orbit-web/src/ssh_tunnel.rs` | an `ssh` child of the dashboard, or of `orbit web connect` |
| Client side of a private forward | Unix socket in a private directory, one per forwarded connection | `crates/orbit-web/src/forward_socket.rs` | an `ssh` child of the dashboard |

Six rows are active. The lease intake row is disabled scaffolding: the
`LEASE_INTAKE_PEER_USER` constant is `None`
([`serve.rs:45-48`](../../../crates/orbit-web/src/serve.rs)), so `bind_lease_intake`
returns before binding (`serve.rs:445-455`). The `lease.intake.peer_user` key is listed as
retired and ignored ([`key.rs:289-298`](../../../crates/orbit-config/src/registry/key.rs)).
The Unix intake implementation is kept but inactive. Its owner in §5 and its handover step
in §4 apply only if it is re-enabled.

Some of this is already known in memory: the dashboard keeps its bound TCP address and
serves its private socket path through the host API. What is missing is one durable
place that lists every listener on the machine.

**Health checks.** `orbit doctor` has `job-runs` (orphaned runs with no live worker),
`stale-locks` and `clock-unit` (the installed timer). `stale-locks` tests only whether
the recorded holder's pid is present; it does not compare a start identity. No check
lists servers or listeners.

**Not found.** Two lexical searches of the Orbit task store and the friction store
returned no earlier task, friction or design for a process or port inventory.

## 2. Two ways to build it

| | A. Read the participant registry, add endpoint and ordering tables | B. A second registry: process rows with pid and identity token |
|---|---|---|
| Process list | Exists. Needs a public read function | New table, new registration in every process |
| Liveness | The record lock, released by the kernel when the process ends | A token probe on every read |
| Reused pid | Cannot mislead: the lock belongs to an open file, not to a pid | Caught on an identity match. Linux start times have one-second resolution |
| Host that cannot probe | Works wherever the file lock works | Every row is unresolved (§10) |
| Sandboxed child | Registers nothing, so it is unlisted | Its spawner would write the row |
| Stale rows | The registry removes them at each registration | Readers or a later bind writer must reap |
| New writes | Endpoint rows and ordering metadata | Process rows and endpoint rows |
| Cost | A read-only dependency on upgrade-admission state | A second truth about which processes are alive |

**Settled: A.** The process half of the request is already built and is kept
honest by the kernel. A second registry would have to be reconciled with the first
whenever they disagree. The identity token keeps two jobs under A: the `job_runs` join
and a listener held by a child process that is not an Orbit participant (§3).

The first revision of this proposal recommended B. It had missed the participant
registry. The operator chose A ([overview §4](./1_overview.md#4-settled-choices)).

## 3. Records

**Processes: nothing new is stored.** A public read function over the participant
registry returns each live record with its registration name and the authority root it
sits in. It reads without collecting, so removal of abandoned records stays with the
generation code. The participant record is not changed.

**Endpoints and ordering metadata: three tables** in the host store
(`~/.orbit/orbit.db`), added by an appended migration (STD-03 §R23). A port belongs
to the machine, not to a workspace.

```sql
CREATE TABLE process_endpoints (
    kind            TEXT NOT NULL,   -- tcp | unix
    address         TEXT NOT NULL,   -- "127.0.0.1:7878" or a socket path
    purpose         TEXT NOT NULL,   -- dashboard | forward | lease-intake | mcp | broker | tunnel
    registration    TEXT NOT NULL,   -- the owner's participant record name, "<pid>-<nonce>"
    authority_root  TEXT NOT NULL,   -- where that record lives
    bind_id         TEXT NOT NULL,   -- fresh unique token for this listener bind
    bind_seq        INTEGER NOT NULL, -- host-wide claim sequence, drawn before the bind (§4)
    run_id          TEXT,            -- the run a broker socket serves
    holder_pid      INTEGER,         -- set only when a child process holds the listener
    holder_pidns    TEXT,            -- holder namespace; NULL if unreadable or changed by a wrapper
    holder_start    TEXT,            -- that child's identity token; NULL when none was readable
    holder_start_capture TEXT,       -- 'verified' only when the spawn-time procfs check passed (§6); NULL otherwise
    bound_at        TEXT NOT NULL,
    PRIMARY KEY (kind, address)
);

CREATE TABLE process_endpoint_fence ( -- durable high-water mark, including retired claims
    kind      TEXT NOT NULL,
    address   TEXT NOT NULL,
    bind_seq  INTEGER NOT NULL,
    bind_id   TEXT NOT NULL,
    PRIMARY KEY (kind, address)
);

CREATE TABLE process_endpoint_seq (  -- one row; never reset, never deleted
    id        INTEGER PRIMARY KEY CHECK (id = 1),
    last_seq  INTEGER NOT NULL,
    store_id  TEXT NOT NULL          -- fresh random identity for this store incarnation
);
```

- **The owner is a registration, not a pid.** The registration name is new for every
  process image, so a row cannot be mistaken for one written by an earlier process with
  the same pid, or by the same pid before a re-exec.
- **Endpoints are not written into the participant record.** They change while a
  process runs, and rewriting a lock-held file in place risks a torn read that would
  hide a participant from an update.
- **`job_runs` stays canonical for runs.** A broker socket's row points at its run with
  `run_id` and at the process serving it with `registration`. The run worker is not
  copied into a process table, and the broker gets no pid of its own.
- **`holder_pid` is for listeners a child holds.** An `ssh` tunnel child is not an Orbit
  participant and can outlive its spawner. For a direct `ssh` child, record its pid with
  `holder_pidns`, the PID namespace the spawner stood in when it started the child, read
  from the spawner's own `/proc/self/ns/pid`. The child shares that namespace because
  fork and exec keep it. If a wrapper changes the child's PID namespace before starting
  `ssh`, or the spawner cannot read its own namespace, record `holder_pidns` as NULL.
  The token goes in `holder_start` as STD-03@2 §R14 requires, and its capture mark goes
  in `holder_start_capture`. A Linux procfs-derived token is recorded only after
  verifying that the procfs PID view used to read it matches the spawner's namespace as
  specified in §6; the existing token probe alone does not establish that view. When no
  token can be read at spawn, or the view cannot be verified, both columns stay NULL, and
  the holder is judged by §6 without a token.
- **One visible row per address.** `(kind, address)` holds the latest claim. The
  separate fence retains the highest published sequence and its bind identity even
  after that row is retired or reaped. Readers never display fence rows. Fence rows
  are not deleted while the store is in use: a delayed writer may still hold an older
  sequence, even after its participant's row is gone.
- **A bind has its own identity.** Generate a fresh collision-resistant `bind_id` for
  each successful listener bind, even when the same registration reuses an address.
  Keep it with that listener for retirement; retries of its record write use the same
  token. The token is opaque: it says whether two claims are the same bind, never which
  is newer. `bound_at` is descriptive, not an identity, an order or a delete guard.
- **A bind claim has its own sequence.** `bind_seq` is a host-wide counter. The owner
  draws the next value in one transaction on `process_endpoint_seq` before attempting
  the bind
  (`UPDATE process_endpoint_seq SET last_seq = last_seq + 1 RETURNING last_seq, store_id`, seeded
  by the migration) and keeps both values with the listener beside `bind_id`. Each newly
  initialized store gets a fresh collision-resistant `store_id`, generated once and
  persisted with the counter; reopening that store does not change it. Values only grow;
  a value drawn for a bind that then fails is simply unused. The sequence, not identity,
  fences a delayed write (§4 steps 2 and 4). It orders reservations, not successful OS
  binds, so a later successful bind can carry a lower sequence.
- **No command line and no secret.**

## 4. Lifecycle

The tables are a cache of operating-system state. No background writer keeps them
current. A listener writes them when it reserves before its bind, when a successful bind
is published (step 2), and when it is retired on close. They are checked on every read
and by a bind writer whose own write is rejected (step 2).

1. **Reserve before bind; record only after success.** Before attempting the OS bind,
   the owner draws the next `bind_seq` and reads its `store_id` in a committed write
   transaction on `process_endpoint_seq` (§3). It keeps them with the listener beside
   `bind_id`. If the reservation fails, the listener may still bind but stays unlisted
   (§10). If reservation succeeds and the OS bind fails, that sequence is consumed but
   no endpoint row or fence is published. A successful OS bind is only offered to the
   separate publication transaction in step 2. It is listed once that transaction
   commits. A declined or rolled-back publication leaves the bind serving unlisted,
   unless the TCP exception in step 2 publishes it.
2. **Publish through a durable address fence.** Each attempt, including a retry on a
   freshly opened connection, starts a SQLite write transaction after the OS bind
   succeeds and checks that its reserved `store_id` equals the singleton counter row's
   `store_id` in that same transaction. If the row is missing, unreadable or different, roll back and discard
   the pending claim: do not publish, read back or reap in that store, and do not draw
   a new sequence for the existing listener. It keeps serving unlisted. The check and
   all fence and endpoint writes use the same transaction and connection, so a check
   against one store cannot authorize a write to another. A connection still attached
   to an old unlinked database cannot publish to the replacement through that handle.

   After the identity check, compare `(bind_seq, bind_id)` with the fence for
   `(kind, address)`. With no fence,
   or a strictly greater sequence, advance the fence to this claim and upsert its
   endpoint row in the same transaction. With the same sequence and `bind_id`, a
   retry succeeds only if the matching endpoint row is still present; if it is absent,
   drop the write. A lower sequence, or the same sequence with a different identity,
   is rejected without changing either table, unless the TCP exception below applies.
   Commit the fence and row together;
   roll back both on failure. Thus an absent endpoint row never resets the ordering.
   An accepted newer claim may replace a live earlier owner: a Unix path can be
   rebound while the old listener remains open on the unlinked file. The table never
   reports a conflict. Port conflicts are not one of the needs this serves
   ([overview §1](./1_overview.md#1-motivation)).

   After a rejected write, read back the endpoint row. If it has the same `bind_id` and
   sequence, the claim is already stored. If it is missing, a concurrent retirement or reap
   may have removed it: do not insert unconditionally and do not retry without the fence;
   go to the TCP exception below. Otherwise the writer may conditionally reap only a row that
   step 6 would reap, using step 4's guard. The registry lookup behind that test is read-only;
   the only write is the guarded delete in the endpoint store. If the conditional delete finds
   a changed row, read it afresh; if it is missing, go to the TCP exception below. A row that
   is still present blocks the claim. Reaping never removes the fence. After this bounded
   cleanup the writer drops the rejected claim unless the TCP exception applies, and it keeps
   serving unlisted. The fence comparison and publication must be atomic even if read-back and
   liveness checks happen later.

   **TCP exception.** A rejected `tcp` claim may publish once more when both conditions hold;
   the writer need not be the actor that removed the stale row. It may already be absent when
   read back after another eligible actor's guarded retirement or reap, or the bounded cleanup
   above may remove it. The publishing transaction checks both conditions together with the
   store-identity and fence comparison, and it reads the state under the guard that retirement
   uses in step 2. A conflicting row still present at this guarded check blocks publication:

   - the claim's state is `open`, so its listener still holds the address it bound;
   - the row for `(tcp, address)` is absent.

   The claim then inserts its own row, with its `registration`, `bind_id` and `bind_seq`, and
   commits. The fence stays at its higher value. The exception is for TCP only. A successful
   bind on a Unix path does not show that the path names this listener, because an older
   listener can stay open on an unlinked inode after the path is rebound, so a missing row ends
   a Unix claim. For TCP, an open listener that does not set `SO_REUSEPORT` holds its exact
   address, so at most one open bound claim exists per address. Keeping the fence higher means
   a retry from the fence holder needs its own row, which is now gone or holds this claim, so
   that retry drops.

   A bind that is closed before its record lands must not record afterwards. The owner
   keeps one state per listener (`open` → `retired`) under a single guard. A write
   attempt or retry starts only from `open`; retire flips the state to `retired` first,
   cancels pending retries, waits for any attempt already in flight, and then deletes.
   A retry therefore cannot land after its own retirement, and the delete in step 4
   covers a write that was already in flight.
3. **Retire on close.** In a separate short write transaction, the owner deletes the
   row when it closes the listener: when a run's broker is dropped, when a tunnel is
   shut down, before a dashboard handover. The guarded delete leaves the fence and
   sequence counter intact. This is independent of the process exiting.
4. **Every delete compares the particular row observed or owned.** Retire using the
   listener's `(kind, address, registration, authority_root, bind_id)`; reap using
   those values from the row whose liveness was checked. Match all of them in the
   delete itself, atomically. A zero-row delete means the claim has already gone or
   changed; do not retry against the replacement. The delete guard protects a newer row
   from a stale delete; step 2's durable fence protects it from a stale write even
   after the row is deleted. Neither uses `bind_id` for order, and neither alone is
   enough. The same guard protects B from a reader or bind writer that decided to reap A
   before B was written.

   **Worked Unix sequence.** A Unix socket path `P` is held by listener A, which drew
   `bind_seq = 7` and `bind_id = a1`. A's first record write timed out on a busy store
   and is queued for retry. Meanwhile the path is rebound while A's listener still
   exists on the unlinked file: B draws `bind_seq = 8`, `bind_id = b2`, binds and records.

   | Step | Event | Row for `(unix, P)` |
   |---|---|---|
   | 1 | A binds; its write is delayed | none |
   | 2 | B draws 8, rebinds `P`, writes | `b2`, seq 8 |
   | 3 | A's retry arrives with `(a1, 7)`. `7 > 8` is false, so zero rows change. Read-back finds `b2`; a read-only complete lookup still finds B's registration, so the row is not eligible and A drops the write | `b2`, seq 8 |
   | 4 | A retires. Its state is `retired`, so nothing is pending. The delete matches `a1`, finds `b2`, and removes zero rows | `b2`, seq 8 |
   | 5 | B accepts a connection and is listed until B retires or its registration is gone | `b2`, seq 8 |

   If A retires before its retry fires, the retry is cancelled and never runs. In both
   orders A's `a1` never replaces `b2`, and A's retire never removes it.

   **Store recreation before retry.** A reserves `(store_id = old, seq = 7)` and
   binds `P`, but its record write is delayed. The host store is replaced with a
   newly initialized store whose identity is `new` and whose counter starts at zero.
   B reserves `(new, 1)`, binds `P` and records `(b2, 1)` there. A's retry opens the
   replacement at the same path and starts a write transaction. Its `old` identity
   does not equal `new`, so it rolls back without comparing sequence numbers, changing
   either table or reaping B. A stays unlisted; B's row and fence remain `(b2, 1)`.
   A must not reserve a new sequence for its already bound listener to bypass this
   rejection.

   **Retirement before retry.** Starting again with A open on the unlinked inode,
   B publishes `(b2, 8)`, then closes, unlinks `P` and retires its row (or a reader
   reaps it after B is gone). The fence remains `(b2, 8)`. A's delayed `(a1, 7)`
   write is rejected even though the endpoint row is absent. Read-back finds no row,
   and A drops the write because the TCP exception does not apply to a Unix path; its
   live registration cannot create a false claim for `P`.
   The same result holds if B's removal races between rejection and read-back.

   **Earlier reservation, later TCP bind.** A draws 7 and pauses before binding. B draws 8,
   binds `127.0.0.1:7878`, publishes and exits. A then binds the freed address, which succeeds
   because no live listener holds it, and A's listener stays open.

   | Step | Event | Row for `(tcp, 127.0.0.1:7878)` | Fence |
   |---|---|---|---|
   | 1 | A draws 7 and pauses before binding | none | none |
   | 2 | B draws 8, binds, publishes and exits. Its registration is gone on a complete lookup and no holder was recorded, so its row is reapable | `b2`, seq 8 | `(b2, 8)` |
   | 3 | A binds with `(a1, 7)` and listens. Its write is rejected by the fence; the bounded cleanup reaps B's exact row with the guarded delete | none | `(b2, 8)` |
   | 4 | The TCP exception applies: A's listener is `open` and the row is absent. A inserts `(a1, 7)` and leaves the fence alone | `a1`, seq 7 | `(b2, 8)` |
   | 5 | A accepts connections and stays listed until it retires. A retry of B's `(b2, 8)` claim finds no matching row and drops | `a1`, seq 7 | `(b2, 8)` |

   Alternatively, a reader may reap B's row before A's cleanup reads it back. A then finds the
   row absent and goes to the exception at once; with A still open, the guarded publication
   succeeds just as it does when A's cleanup removes the row. If the guarded check still finds
   a conflicting row, A remains unlisted. The fence stays at `(b2, 8)`. Lowering it to 7 would
   let a delayed retry of B's `(b2, 8)` pass the fence and replace A's row with B's stale claim.

   If B's registration is still live when A's cleanup ends, A drops its claim and stays
   unlisted, as §10 records. In the listed cases A keeps its listener, so no fresh bind is
   needed and no connection is interrupted.

   **Delayed TCP write against an active rebind.** On the same fixed address in a
   separate sequence, A draws 10 with `bind_id = a10`, binds, and has a record write
   already in flight when the store stalls. A closes its listener and starts retirement;
   retirement marks A retired but waits for that existing write. While it waits, B draws
   11 with `bind_id = b11`, binds the now-free address, publishes its row and remains
   active. When A's in-flight write reaches the fence, `10 > 11` is false. Read-back
   finds B's row. A read-only complete registry lookup sees B's live registration, so the
   row is not eligible: A issues no conditional delete and drops the write. The TCP exception
   does not apply, because A is `retired`. A's retirement
   delete still matches only A's `a10` row identity, so it leaves B's active `b11` row intact. Thus stale lower-order work cannot displace
   a newer active TCP claim.
5. **Re-exec.** The dashboard's handover closes its listener, removes the lease intake
   socket if one is bound (none is at baseline) and stops its tunnel children before it
   execs the new image. The new image records its own binds, which draw a later `bind_seq` and so replace by address. A
   row the old image failed to retire is keyed to the old registration and is removed once
   that registration is gone.
6. **Reap on read or bind.** A reader, or a bind writer after its rejected write (step 2),
   deletes a row only when a complete registry lookup shows that its exact owner
   registration is gone, and the holder check in §6 allows it: no `holder_pid` was
   recorded, or the recorded holder is observed as `gone`. The registry lookup is read-only
   and settles the owner only. A bind writer can therefore remove an eligible row before any
   inventory read, through the guarded delete in the endpoint store. The lookup says nothing
   about the holder, so a holder whose namespace is not `same` keeps the row even when its
   owner is gone. An unreadable owner, an incomplete registry lookup, or a holder observed as
   `matched`, `unresolved` or `inconclusive` keeps the row. No `holder_pid` is different from
   a recorded holder whose identity cannot be checked.
7. **Recording never affects the service.** The write is best-effort with a bounded
   wait. A process that has bound its listener keeps serving when the host store is
   busy, read-only or absent, logs a warning and stays unlisted.

**No heartbeat.** The kernel releases a record lock when its process ends, so liveness
needs no periodic write. A heartbeat would add one to a shared store and buy only two
things: noticing a process that is alive but hung, and serving a reader on another
machine. Neither is a recorded need.

## 5. Owners

| Listener | Owner registration | Extra fields |
|---|---|---|
| Dashboard HTTP, private forwarding socket (lease intake socket only if re-enabled) | the `dashboard` participant | — |
| MCP over TCP | the `mcp listen` participant | — |
| Plugin broker socket | the participant whose threads serve it | `run_id` |
| Tunnel to a registered host | the `dashboard` participant, or the `orbit web connect` command | `holder_pid`, `holder_pidns`, `holder_start` of the `ssh` child |

- **Per-connection listeners are left out.** The client side of a private forward lives
  for one forwarded connection in a private directory. Recording it would add a write
  per connection for a listener no other user can reach.
- **A process with no registration records no endpoint.** It has no owner to name. Its
  listeners are unlisted, and the read surfaces say the view may be incomplete (§7).
- **Stdio MCP servers, commands and clock ticks appear in the process list** because
  they are participants. They hold no listener.

## 6. Status: claims and observations

Every field a process wrote about itself is a claim. What the reader's host can check is
an observation. The read surfaces keep the two apart, in text and in JSON.

| Subject | Claimed | Observed |
|---|---|---|
| Participant | pid, role, image start, digest | `live`: the record's lock is held |
| Endpoint | address, purpose, owner, run | owner `live`, `gone`, or `unreadable` when the authority root or a registry lookup cannot be read completely |
| Child holder | pid, separate holder namespace (`holder_pidns`), identity token (`holder_start`) | `matched`, `unresolved`, `inconclusive` or `gone` |
| `job_runs` owner | pid, identity token (its `pidns=` field carries the namespace claim), and the token's capture mark | `matched`, `unresolved`, `inconclusive` or `gone` |

**Namespace scope comes first.** A recorded holder's PID names a process only in the PID
namespace the holder was started in. The reader settles the scope before it reads any
observation:

- **`same`** only when all of these hold: the row records `holder_pidns`; the reader's
  own namespace is readable (on Linux, the inode of `/proc/self/ns/pid`, which
  `current_pid_namespace()` returns); the two values are equal; and any `pidns=` field
  in `holder_start` is equal to them too.
- **`foreign`** when the reader's namespace and the recorded one are both known and
  differ.
- **`indeterminate`** when a side is missing: no recorded namespace, an unreadable
  reader namespace, a host without Linux PID namespaces, or recorded namespaces that
  disagree.

A `job_runs` owner has no `holder_pidns` column. Its scope is the `pidns=` field of its
token alone, and a tokenless or namespace-less owner is `indeterminate`.

Only `same` lets a kernel absence, zombie observation or token mismatch count as an
exit. It establishes the scope of a kernel signal check, but does **not** establish the
PID view of a mounted procfs: numeric entries use the PID namespace of the process
that mounted that procfs. The reader can share the holder's namespace while seeing an
ancestor's procfs.

**Verify the procfs view separately.** Before using a Linux procfs-derived zombie or
start-identity result, at spawn, at capture and at read time, establish that the procfs
mount's PID namespace equals the recorded namespace (at spawn, the spawner's namespace;
at capture, the writer's namespace). One way is to open and pin the procfs root, verify it
is procfs, and read `1/ns/pid` through that root: PID 1 is the init of the mount's PID namespace. Compare its namespace identity
with the independently read caller and recorded namespace identities. Resolve the PID 1
namespace and the numeric PID's stat through that same pinned mount, rejecting nested
overmounts or substitutions; do not reuse a cached verdict across a changed mount or
namespace. If the mount, namespace identity, or safe resolution cannot be verified,
the procfs view is unverified. Missing, unreadable or malformed procfs entries are not
proof of absence. The identity token's `pidns=` field describes the caller, not proof
of the mount view. In particular, the existing `process_is_alive` and
`probe_process_start_identity` primitives cannot alone establish this evidence; the
implementation needs a probe that exposes the kernel presence result separately and
binds procfs observations to a verified view.

**Capture provenance.** A stored start token is evidence only with a mark beside it that
says the writer verified its procfs view when it captured the token. Such a token is
`verified`; every other token is `unverified`. The mark is a claim the writer makes, like
the token itself (§8). The match is still an observation, which the reader makes with its
own verified view. Two kinds of token are `unverified` as the code stands: every `job_runs`
`pid_start_time` written before the mark exists, and any `holder_start` written without
one.

- The writers of `job_runs.pid_start_time` (`mark_job_run_running`,
  `claim_pending_job_run_owner` and `adopt_parked_job_run`) record the mark in a new
  nullable column, `pid_start_capture`. It is `verified` only when the procfs check above
  passed for the recorded pid's namespace. Existing rows read NULL. A forward migration
  adds the column with no backfill. At inventory time, read both `pid_start_capture` and
  `pid_start_time`: the mark establishes whether the stored token is trusted, and the
  token is compared with a start-identity observation from the reader's separately
  verified procfs view. A writer may also use the token for the run store's own owner
  checks, but the inventory needs its value for this comparison.
- A holder token and its `holder_start_capture` (§4) are recorded at spawn using the same
  verification rule. The inventory reads both and compares the token only when the mark
  is `verified`.

An unverified token keeps its `pidns=` label as the scope claim. The writer reads that
claim from its own `/proc/self/ns/pid` self-namespace link. This identifies the writer's
PID namespace; it does not verify which PID namespace governs numeric entries in a procfs
mount. Verify that mount's numeric PID view separately, as described above. Capture
provenance does not change the scope claim. Rules 4 and 5 treat an unverified token as
absent: it never produces `matched`, and it never produces `gone` from a differing
identity. A zombie read from a verified view still produces `gone` under rule 4, because
that observation comes from the view and the token is not consulted.

The identity statuses are stricter than `probe_process_liveness`. Evaluate a recorded
holder in this order; the first rule that applies decides:

1. Scope is not `same`, including a host that cannot probe and every host without Linux
   PID namespaces: `inconclusive`. Keep the row, whatever the PID does.
2. Scope is `same` and a kernel signal-0 presence check returns `ESRCH`: `gone`.
   This check uses the caller's PID namespace and needs no token or procfs-view proof.
3. Otherwise, a presence error such as `EPERM` or an unknown error is `unresolved`.
   A procfs view that differs from the recorded namespace or cannot be verified also
   yields `unresolved`, regardless of its numeric entry's state or start token.
4. With a verified same-namespace procfs view, a successfully read zombie state is
   `gone`. If the PID is visible and there is no verified `holder_start`, it is
   `unresolved`.
5. With that verified view, a successful start-identity read equal to a verified stored
   token is `matched`. A successful differing identity against a verified token is
   `gone`. An unverified or missing token, an unavailable, malformed or missing
   observation, and a race after the presence check, are all `unresolved`.

Do not reuse `probe_process_liveness` for a holder. It reads a tokenless PID as local
and reports an absent one as `Exited`, because only a `Foreign` token short-circuits
([`process/identity/mod.rs`](../../../crates/orbit-common/src/process/identity/mod.rs)).

Reaping uses the single predicate in §4. These cases show how the observations feed it:

| Case | Observation | Result when the owner's registration is completely observed gone |
|---|---|---|
| No child holder was recorded (`holder_pid` is absent) | There is no recorded child PID to check | Reap the row. |
| A holder was recorded, and its scope is `foreign` or `indeterminate` | The answer for the recorded PID is not evidence about the holder | `inconclusive`; keep the row. |
| A holder was recorded in `same` scope, and signal 0 returns `ESRCH` | The shared PID namespace has no such process | `gone`; reap the row, with or without a token or verified procfs view. |
| A live holder was recorded in namespace N; the reader is in N but uses an ancestor procfs | The ancestor's numeric entry for the same PID is a zombie or has a different start token | `unresolved`; keep the row. Neither observation identifies N's holder. |
| A holder was recorded in `same` scope, and the procfs view is unverifiable | The numeric entry cannot be attributed to the recorded PID | `unresolved`; keep the row, even if that entry is missing, a zombie or has a different token. |
| A holder was recorded in `same` scope and a verified procfs view reports a zombie or a different start identity | The observation is attributable to the recorded PID | `gone`; reap the row. |
| A holder was recorded in `same` scope, its PID is visible, and there is no `holder_start` | There is nothing to compare | `unresolved`; keep the row unless the verified view shows a zombie. |
| A holder was recorded in `same` scope, and the identity probe fails, or a presence check errors other than `ESRCH` | The probe failed or raced; no exit is confirmed | `unresolved`; keep the row. |

If the owner's registration lookup cannot establish a complete result, report the owner
as `unreadable` and keep the row, even when no holder is recorded or a holder appears
gone. The same applies to a partial registry scan; an incomplete list is not evidence
that the registration is absent.

A `job_runs` owner takes the same steps, with its scope read from its token. Its cases,
with the owner's registration treated as live:

| Case | Observation | Owner status |
|---|---|---|
| Verified token, same scope, verified view, identity equal | rule 5 | `matched` |
| Verified token, same scope, verified view, identity differs | rule 5 | `gone` |
| Unverified token, same scope, verified view, pid present, stored value equal to the current identity | a coincidentally equal value is not attributable to the owner | `unresolved`; the join is not made |
| Unverified token, same scope, verified view, pid present, identity differs | a differing timestamp may come from an unrelated entry | `unresolved`, not `gone` |
| Unverified token, same scope, verified view shows the pid as a zombie | rule 4, read from the view | `gone` |
| Same scope, signal 0 returns `ESRCH`, token of either provenance | kernel absence in the shared namespace | `gone`, as before |
| Same scope, procfs view unverifiable | rule 3 | `unresolved` |
| Scope `foreign` or `indeterminate`, including a tokenless owner | rule 1 | `inconclusive` |

A read needs a new probe or extended primitives that expose signal presence and verify
the procfs view as above. It takes the recorded namespace as its own input
(`holder_pidns` for an endpoint holder), not only the token's `pidns=` field, and
returns the statuses in the order above [ORB-32467], [ORB-32512], [ORB-32600].

What an observation does not prove:

- A held lock proves that a process holding the record is alive. It does not prove the
  pid, role or digest written inside the record.
- `matched` proves the pid is the process that was recorded. It does not prove that the
  process holds the listener.
- `gone` for a holder proves that the recorded process exited. It does not prove that no
  other process inherited the listener (§10).
- No status proves that an address is listening. The first version does not connect to
  a listener to check.

## 7. Read surfaces

- **`orbit ps` (slice 1, built [ORB-32469]).** Lists registered participants on the
  authority roots it visits. Long-lived roles appear by default; `--all` also adds
  commands and clock ticks. It shows role, pid, image start and whether the image is the
  one answering. It does not yet show endpoints or join `drain` participants to `job_runs`.
- **Before a binary update,** use `orbit ps --all` for the full participant-role view [ORB-32471];
  the default omits commands and clock ticks. It shows registered participants from
  the authority roots the reader visits, not every process that may still run the old
  image: processes without a registration are unlisted, and which roots a host-wide
  read must visit is unresolved (§10). A partial result also cannot establish that all
  registrations were found (below). Stopping stays with the operator and each owner's
  stop path (§8).
- **Proposed endpoint and run rows (slices 2–4).** When built, endpoint rows will show
  owner and holder status, and a `drain` participant will join its `job_runs` row only
  when the stored token is verified and matched (§6). An endpoint with a gone owner and
  a holder not observed gone remains an orphaned holder.
- **Degraded output is explicit.** Slice 1 carries `complete: false` and reasons when an
  authority root or participant-registry lookup cannot be read completely, the workspace
  is unresolved, the reader image is unknown, or the reader is in an activity. Later
  endpoint-table reads will report their own incompleteness too. A partial list is never
  presented as the whole and cannot establish that a registration is gone.
- **`--json`** returns the same current process rows, with `claimed` and `observed` as
  separate objects.
- **Proposed dashboard (slice 5).** The same rows under Observe, beside the Fleet view,
  for this host. A registered host's rows come through the existing host forward, which
  runs the read on that host.

Image skew is judged by digest: the participant record carries the executable's SHA-256,
and the reader compares it with its own. A display version would need a new field in the
participant record, and none of the three needs asks for one. There is no doctor check:
the operator chose `orbit ps` alone ([overview §4](./1_overview.md#4-settled-choices)).

## 8. Rules

- **A row is a claim, never authority.** Nothing grants, denies, routes or stops on the
  inventory. Any process that can write the host store or an authority root can write a
  row or a record, so both are self-reported state under
  [STD-05@1](../../standards/STD-05-security-boundaries/STD-05.md) §R1 and §R2.
- **Nothing is signalled from a row.** A command that stops a process re-verifies the
  identity itself and goes through the owner's existing stop path (run cancellation,
  the supervisor). The inventory can say what to look at; it never names a kill target.
- **Claims and observations stay distinguishable** in every output (§6).
- **The inventory reads the participant registry and never writes it.** It does not
  collect records, and it adds no field to them.
- **Listing a listener does not make it safe.** The loopback rules for each listener
  stay where they are (STD-05 §R16 to §R19).
- **Rows hold no secret.** No token, no environment, no command line.

## 9. Slices

Each slice is usable alone and is one task to file. Slice 1 is built; the others are not filed yet.

| Slice | Contents | What it shows |
|---|---|---|
| 1 | The public read function over participant records; `orbit ps` listing processes, with image skew ([ORB-32469], [ORB-32555], [ORB-32558], [ORB-32589], [ORB-32708]) | Whether the existing list answers the update need with no new table |
| 2 | The endpoint table (`process_endpoints`), durable per-address fence (`process_endpoint_fence`) and singleton host-wide reservation counter (`process_endpoint_seq`); the dashboard server records its listeners | Whether record, replace, retire and reap hold across a crash, a `kill -9`, a reboot and a handover |
| 3 | MCP TCP, broker sockets, tunnel children with their holder identity | Every recorded listener on one screen |
| 4 | The `job_runs` join, gated by its verified capture mark and matching the stored token to the reader's verified start-identity observation (§6) | Which run a `drain` process serves, before it is stopped |
| 5 | The dashboard view, local and through the host forward | The same answer for a registered host |

## 10. Concerns & Honest Limitations

- **The endpoint proposal is unbuilt.** Slice 1 is built and tested ([ORB-32469],
  [ORB-32555], [ORB-32558], [ORB-32589], [ORB-32708]); slices 2–5 are not. The host
  observations and performance claims were read from source and runbooks, not measured
  on a running host.
- **The needs are the operator's account.** The three needs in the
  [overview](./1_overview.md#1-motivation) were named by the operator [ORB-32340]. Two
  searches of the friction store found no record of them, so how often each is felt is
  not measured.
- **The update need meets the coverage limit first.** A process that is not a
  participant is not listed, so `orbit ps` can miss a process that still runs the old
  image. The output says when the view is incomplete; it cannot name what it cannot see.
- **The registry was built for upgrade admission.** Under A the inventory depends on
  state another feature owns. A change to how participants register changes the
  inventory's coverage.
- **The current registry read cannot prove absence by itself.** `live_participants`
  returns an empty or partial list when root validation or `read_dir` fails, and skips
  entries it cannot enumerate, open or decode. The inventory reader must expose lookup
  completeness separately from the records; it cannot interpret a missing row in that
  list as a gone registration. An incomplete lookup leaves the endpoint row in place
  and makes the view incomplete.
- **Coverage is conditional.** A process that cannot write under its authority root is
  not a participant, so it and its listeners are unlisted. Which processes that is in
  practice was not traced.
- **Which authority roots a host-wide read must visit was not traced.** The registry is
  kept per authority root. How a reader finds every root on a machine is open.
- **Bind order is drawn before the bind, not at it.** Reservation order can differ
  from successful bind order. For a Unix path, a legitimate later bind with an earlier
  sequence stays unlisted once a newer sequence has published at that address, even if its
  row is retired or reaped. The retained fence makes this necessary to prevent an older
  Unix listener from resurrecting a missing pathname. For TCP, the step 2 exception lists
  such a bind when its row is absent at the guarded check and the bind is still open, whether
  the writer's bounded cleanup or another eligible actor removed the stale row. A conflicting
  row still present at the check blocks publication. Fence rows grow with distinct addresses
  and cannot be safely garbage-collected while older writes may still arrive. Drawing after
  the bind would let a delayed writer overtake a newer bind.
- **The TCP exception needs bind exclusivity.** Step 2 lets a lower-sequence TCP claim
  publish because an open listener without `SO_REUSEPORT` holds its exact address. That
  needs the OS to refuse a second listener on the same address in the same network
  namespace, which the one-row-per-address key already assumes. No file in this repository
  sets `SO_REUSEPORT`. Whether macOS refuses the second bind the same way was not traced,
  so the exception is not established there [ORB-32591].
- **An in-flight write can outrank a later bind.** A record write that started before its
  listener closed can land after a lower-sequence bind has published at that address. The
  higher sequence is accepted and replaces that row with the stale claim. Nothing then
  retries the lower listener's write, so it stays unlisted after the stale row is retired.
  The TCP exception does not cover this, because no write of the lower listener is rejected
  first. This draft does not repair the case; it needs a rule for a closing listener's last
  write.
- **Every bind needs the host store once before it binds.** If the draw fails, the
  listener binds and stays unlisted (§4 step 7). Recreating the store gives it a new
  identity, so outstanding claims from the old incarnation cannot publish there; those
  listeners stay unlisted. The identity fence assumes a freshly initialized store, not
  restoration or cloning of an old database with the same identity and rolled-back
  counter or fences. Stop old writers before such a restore or clone is put into use.
- **The record lock across a re-exec was not traced.** §4 holds whether the new image
  keeps the old registration or takes a new one, because newer binds replace by address.
- **A forked child can keep a lock.** A file lock belongs to the open file, so a child
  that inherited the descriptor would keep a record live after its parent died. Whether
  any Orbit process forks without exec while registered was not checked.
- **Lock visibility from a sandbox is assumed, not tested.** A file lock does not
  depend on the PID namespace, so a sandboxed reader that can open the records should
  see liveness correctly. The pids it prints still mean nothing inside its namespace.
  Such a reader sees every holder row whose scope is not `same` (§6), so it keeps those
  rows and cannot reap any row with a holder recorded.
- **Stale between reads and binds.** An endpoint row whose owner died stays until a later
  read, or until a bind to the same address is rejected and its writer reaps the row (§4
  steps 2 and 6). Nothing is wrong in the meantime only because nothing trusts a row
  unchecked.
- **Missing rows.** An owner that crashes takes its own sockets with it, so that case
  leaves a row with no listener, which is reaped. A listener with no row comes from a
  failed registration, a failed endpoint write, a TCP bind whose blocking row still had a
  live owner when its cleanup ended, or a child that survives its spawner with no token
  recorded.
- **The identity probe has limits.** Linux start times have one-second resolution, so a
  pid reused within the same second would match. Other Unix hosts may run a bounded
  `ps` for each probe. A non-Unix host cannot probe, so every child holder and
  `job_runs` owner there is `inconclusive` and is never reaped by identity. Only Linux
  has the namespace identity §6 compares, so every other host keeps its holder rows
  whatever their PIDs do. The first version accepts that growth; whether macOS can
  establish a shared namespace was not traced. Native
  Windows is not compiled in CI. Windows is supported through WSL2
  ([toolchain](../../development/toolchain.md#windows)). Its only Windows check is the lexical
  [`check-windows-portability.py`](../../../scripts/portability/check-windows-portability.py) guard,
  which rejects Unix-only std APIs. A native `cargo check --target x86_64-pc-windows-msvc`
  is a manual step in [RB-05](../../runbooks/RB-05-compiler-cache.md#windows), outside CI.
- **Runs captured before the mark stay unjoined.** A `job_runs` token written before
  `pid_start_capture` exists has no evidence, and the procfs view it was read through is
  gone, so no later check can supply it. Those runs are never joined by identity. The
  run store's own checks (`is_owned_by`, reconcile and the audit run projection) still
  judge liveness from the unmarked token. This design changes only what the inventory
  accepts; those checks are outside it.
- **Only recorded listeners appear.** A port opened by an agent's own child process,
  such as a dev server in a worktree, is invisible. Showing those needs an OS scan
  (`lsof`, `/proc/net`), which is best-effort, platform-specific and a different
  feature.
- **A forged row is possible.** A local process that can write `orbit.db` can insert a
  row for any address. §8 keeps that harmless by granting nothing from the table, and
  that rule has to survive every later consumer.
- **One more writer on the host store.** A bind whose first publication attempt commits
  uses two short write transactions: reserve the host-wide sequence before the OS bind,
  then publish the endpoint and advance its per-address fence after bind success. Every
  publication attempt starts its own write transaction, whether it commits, is declined
  or rolls back, so each retry adds one. A first attempt that rolls back and a retry that
  commits take three in all. The guarded reap and the TCP exception's publish in step 2
  are write transactions too. A failed OS bind after a successful reservation uses only
  that reservation transaction; it consumes the sequence without publishing an endpoint
  row or fence. A failed reservation commits nothing, and the listener may still bind but
  stays unlisted. Retirement uses one separate guarded delete transaction and retains the
  fence and sequence counter [ORB-32518]. Contention beside the run and audit writers is
  not measured.

## Task References

- [ORB-32340] — the advisor record in which the operator asked for this proposal
- [ORB-10594] — added the PID namespace to the process identity token
- [ORB-10496] — added liveness judged against the identity token captured with a pid
- [ORB-32467] — the inventory design whose `job_runs` join the review found unmarked
- [ORB-32469] — built the public participant read and `orbit ps`
- [ORB-32471] — clarified which participant rows an update should inspect
- [ORB-32512] — the review that required capture marks for run-owner tokens
- [ORB-32518] — qualified the transaction count for publication retries
- [ORB-32555] — kept readable process rows when another authority fails validation
- [ORB-32558] — preserved JSON rows for non-UTF-8 authority paths
- [ORB-32589] — retained later process rows when an earlier authority changes
- [ORB-32591] — aligned the TCP rebind limitation with guarded row reaping
- [ORB-32600] — clarified the capture evidence used by a proposed `job_runs` join
- [ORB-32708] — kept global rows when a root alias retargets

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

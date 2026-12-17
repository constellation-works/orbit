---
title: Process Inventory — Overview
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-07
last_validated: 2026-12-07
status: Draft
stage: building
next: "Slice 2: the endpoint table, with the dashboard server recording its listeners"
feature: process-inventory
doc_role: overview
type: design
summary: "Proposal for one answer to which Orbit processes run on a machine and what they listen on: the process list is read from the existing generation participant registry, and three host-store tables hold endpoint rows and bind-order metadata"
tags: [process-inventory, host-registry, process-supervision, operator-attention]
paths: ["crates/orbit-common/src/fs/generation/registry.rs", "crates/orbit-common/src/process/identity/mod.rs", "crates/orbit-store/src/driver/sqlite/host/schema/**", "crates/orbit-web/src/serve.rs", "crates/orbit-mcp/src/listener.rs"]
related_features: [process-inventory, state-compatibility, host-registry, process-supervision, remote-access, policy-sandbox]
related_artifacts: [ORB-32340, ORB-10594, ORB-10496, ORB-32469, ORB-32543, ORB-32555, ORB-32558, ORB-32589, ORB-32708]
---

# Process Inventory — Overview

> **Status: building.** Slice 1 is built: a public read over the participant records and
> `orbit ps`. The endpoint table and everything after it (slices 2 to 5) is still a
> proposal. The design is in [2_design.md](./2_design.md). The operator settled its six choices on 2026-12-05;
> they are listed in [§4](#4-settled-choices).

The process inventory is one place that answers "which Orbit processes are running on
this machine, and what is each one listening on". Orbit already keeps the first half: a
registry of live processes, each proven alive by a file lock it holds. The proposal
reads that registry and adds three host-store tables for listener claims and their
ordering metadata: endpoint rows, per-address fences and a host-wide sequence counter.
Every stored field is a claim a process made about itself. A reader shows what the host
can confirm separately from what was claimed. The inventory describes; it never grants
or decides anything.

## 1. Motivation

Orbit knows its live processes for one purpose and its listeners for none.

- **Live processes are recorded, for upgrades only.** The generation participant
  registry lists every Orbit process that can write under an authority root, with its
  role, pid and executable digest
  ([`fs/generation/registry.rs`](../../../crates/orbit-common/src/fs/generation/registry.rs)).
  Its readers are all upgrade-related, but not all are update admission: update admission
  names the processes blocking an update, and a read-only observer, `upgrade_standing`,
  tells the task readmission check whether an upgrade still stands. Drain admission
  reaches that check. The callers are listed in
  [2_design.md §1](./2_design.md#1-what-exists-today).
- **Runs are recorded.** `job_runs` stores `pid` and `pid_start_time`, and `orbit
  doctor` reports orphaned runs (`job-runs`).
- **Listeners have no durable inventory.** Orbit opens listeners on at least six
  paths, and keeps a seventh, lease intake, disabled (the table in
  [2_design.md §1](./2_design.md#1-what-exists-today)). A process
  knows its own, and the dashboard serves two of its own through the host API. Nothing
  lists them all. The dashboard's loopback listener is unauthenticated by design, so
  which listeners exist on a machine is a question worth being able to answer.
- **The fallback is `pgrep`.** The QA sweep runbook finds candidate processes with
  `pgrep -fa cargo` and notes that a match alone does not establish ownership.
- **The host registry stops short on purpose.** It keeps identity and the workspace
  catalog and has no presence or heartbeat ([host-registry](../host-registry/1_overview.md)).

The operator named the needs that drive this [ORB-32340]. They pick the fields, and a
field that serves none of them is left out:

1. **Stopping Orbit for a binary update.** Finding every running Orbit process has meant
   chasing them down by hand.
2. **Finding the serving ports.** Which ports and sockets Orbit is serving on, without
   reading each process's output.
3. **Seeing both on the dashboard.**

The idea came up beside a design consideration to serve the task cache on a dedicated
port, which would add one more listener. Two searches of the friction store found no
record of these frictions; they are the operator's account.

## 2. Core Concepts

- **Participant** — a live Orbit process as the generation registry records it. The
  lock it holds on its record is its liveness.
- **Registration** — one participant record, named `<pid>-<nonce>`, new for every
  process image. Endpoints name their owner by registration, not by pid.
- **Endpoint** — one listener: a TCP address and port or a Unix socket path, with the
  purpose it serves and the registration that owns it.
- **Holder** — the process that holds a listener when it is not the owner itself, such
  as an `ssh` tunnel child. Its PID is recorded separately, with an optional PID
  namespace claim and an optional process-start token.
- **Identity token** — the process-start token (`linux-start-v3:…` on Linux), which
  carries the writer's PID namespace when available. Linux v3 records the boot ID
  and raw process start ticks. For a child holder,
  the token is stored separately from the holder PID. A token is evidence only with its
  capture mark ([2_design.md §6](./2_design.md#6-status-claims-and-observations)); every
  `job_runs` token written before the mark exists has none.
- **Claim and observation** — a claim is what a process wrote about itself. An
  observation is what the reader's host confirmed: a held lock, or a start identity
  that matches. Only an explicit match is shown as verified.

For a child holder, the namespace claim is independent of the optional start token.
The draft read rules use that claim to establish observation scope before checking the
token ([2_design.md §6](./2_design.md#6-status-claims-and-observations)); a missing token
does not erase a recorded namespace claim [ORB-32543].

## 3. At a Glance

Slice 1 is built; rows for slices 2–5 remain proposed. Each file is the existing
code the concern builds on.

| Concern | File | Task |
|---------|------|------|
| Live process list and `orbit ps` | [participant registry](../../../crates/orbit-common/src/fs/generation/registry.rs), [core read](../../../crates/orbit-core/src/app/inventory/list.rs), [CLI command](../../../crates/orbit-cli/src/command/inventory.rs) | [ORB-32469], [ORB-32555], [ORB-32558], [ORB-32589], [ORB-32708] |
| Identity token for child holders and the `job_runs` join | [process/identity/mod.rs](../../../crates/orbit-common/src/process/identity/mod.rs) | [ORB-10594], [ORB-10496] |
| Three host-store tables for endpoint rows and ordering metadata | [host/schema/](../../../crates/orbit-store/src/driver/sqlite/host/schema/) | — |
| Dashboard server records its TCP listener and its private forwarding socket | [serve.rs](../../../crates/orbit-web/src/serve.rs) | — |
| TCP MCP server records its listener | [listener.rs](../../../crates/orbit-mcp/src/listener.rs) | — |
| Plugin broker socket, recorded by the process that serves it | [broker/mod.rs](../../../crates/orbit-runtime/src/host/plugin/broker/mod.rs) | — |
| SSH tunnel children and their local ports | [ssh_tunnel.rs](../../../crates/orbit-web/src/ssh_tunnel.rs) | — |
| Comparison, records, lifecycle, status, read surfaces, rules and limits | [2_design.md](./2_design.md) | [ORB-32340] |

## 4. Settled choices

The operator settled these on 2026-12-05 [ORB-32340].

1. **The needs that drive this** are the three in [§1](#1-motivation): stopping Orbit
   for a binary update, finding the serving ports, and seeing both on the dashboard.
   Port conflicts are not among them, so the inventory reports none.
2. **The three new tables store endpoint claims and ordering metadata.**
   `process_endpoints` holds visible endpoint rows, `process_endpoint_fence` retains
   per-address published order, including retired claims, and `process_endpoint_seq`
   holds the host-wide reservation counter. Processes are read from the participant
   registry and runs from `job_runs` ([2_design.md §3](./2_design.md#3-records)).
3. **No heartbeat.** The kernel releases a record lock when its process ends
   ([2_design.md §4](./2_design.md#4-lifecycle)).
4. **Liveness is the lock each participant already holds,** not a new process table
   judged by identity token ([2_design.md §2](./2_design.md#2-two-ways-to-build-it);
   recorded in [4_decisions.md](./4_decisions.md#process-liveness-is-read-from-the-participant-registry-lock)).
5. **Only Orbit's own long-lived listeners are recorded.** Per-connection listeners and
   ports opened by an agent's child processes are out.
6. **The command is `orbit ps`.** There is no doctor check.

## Task References

- [ORB-32340] — the advisor record in which the operator asked for this proposal
- [ORB-10594] — added the PID namespace to the process identity token
- [ORB-10496] — added liveness judged against the identity token captured with a pid
- [ORB-32469] — built the public participant read and `orbit ps`
- [ORB-32543] — documented the holder namespace claim separately from its start token
- [ORB-32555] — kept readable process rows when another authority fails validation
- [ORB-32558] — preserved JSON rows for non-UTF-8 authority paths
- [ORB-32589] — retained later process rows when an earlier authority changes
- [ORB-32708] — kept global rows when a root alias retargets

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

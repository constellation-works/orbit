---
title: Process Inventory — Overview
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-05
last_validated: 2026-12-05
status: Draft
stage: designing
next: "The operator settles the six open decisions; no build task is filed"
feature: process-inventory
doc_role: overview
type: design
summary: "Proposal for one answer to which Orbit processes run on a machine and what they listen on: the process list is read from the existing generation participant registry, and a new host-store table records listeners as claims that readers check before believing"
tags: [process-inventory, host-registry, process-supervision, operator-attention]
paths: ["crates/orbit-common/src/fs/generation/registry.rs", "crates/orbit-common/src/process/identity.rs", "crates/orbit-store/src/driver/sqlite/host/schema/**", "crates/orbit-web/src/serve.rs", "crates/orbit-mcp/src/listener.rs"]
related_features: [process-inventory, state-compatibility, host-registry, process-supervision, remote-access, policy-sandbox]
related_artifacts: [ORB-32340, ORB-10594, ORB-10496]
---

# Process Inventory — Overview

> **Status: proposal.** Nothing here is built or approved. The design is in
> [2_design.md](./2_design.md); the choices that are the operator's are listed in
> [§4](#4-open-decisions-for-the-operator).

The process inventory is one place that answers "which Orbit processes are running on
this machine, and what is each one listening on". Orbit already keeps the first half: a
registry of live processes, each proven alive by a file lock it holds. The proposal
reads that registry and adds one table for the second half, the listeners. Every stored
field is a claim a process made about itself. A reader shows what the host can confirm
separately from what was claimed. The inventory describes; it never grants or decides
anything.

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

The request that started this proposal named the table, not a failure it would have
prevented [ORB-32340]. The gaps above are read from the code and runbooks; which of
them is felt in operation is the first open decision, and it should pick the fields.

## 2. Core Concepts

- **Participant** — a live Orbit process as the generation registry records it. The
  lock it holds on its record is its liveness.
- **Registration** — one participant record, named `<pid>-<nonce>`, new for every
  process image. Endpoints name their owner by registration, not by pid.
- **Endpoint** — one listener: a TCP address and port or a Unix socket path, with the
  purpose it serves and the registration that owns it.
- **Holder** — the process that holds a listener when it is not the owner itself, such
  as an `ssh` tunnel child. It is recorded by pid and identity token.
- **Identity token** — the existing process-start token (`ps-lstart-utc-v2:…`), which
  names a process by pid, start time and PID namespace.
- **Claim and observation** — a claim is what a process wrote about itself. An
  observation is what the reader's host confirmed: a held lock, or a start identity
  that matches. Only an explicit match is shown as verified.

## 3. At a Glance

Every row is proposed; the file is the existing code the concern builds on.

| Concern | File | Task |
|---------|------|------|
| Live process list, read as is | [generation/registry.rs](../../../crates/orbit-common/src/fs/generation/registry.rs) | — |
| Identity token for child holders and the `job_runs` join | [process/identity.rs](../../../crates/orbit-common/src/process/identity.rs) | [ORB-10594], [ORB-10496] |
| One new table in the host store, for endpoints | [host/schema/](../../../crates/orbit-store/src/driver/sqlite/host/schema/) | — |
| Dashboard server records its TCP listener and its private forwarding socket | [serve.rs](../../../crates/orbit-web/src/serve.rs) | — |
| TCP MCP server records its listener | [listener.rs](../../../crates/orbit-mcp/src/listener.rs) | — |
| Plugin broker socket, recorded by the process that serves it | [broker/mod.rs](../../../crates/orbit-runtime/src/host/plugin/broker/mod.rs) | — |
| SSH tunnel children and their local ports | [ssh_tunnel.rs](../../../crates/orbit-web/src/ssh_tunnel.rs) | — |
| Comparison, records, lifecycle, status, read surfaces, rules and limits | [2_design.md](./2_design.md) | [ORB-32340] |

## 4. Open decisions for the operator

Each has a recommendation; none is settled.

1. **Which need drives this.** Listening surfaces, image skew after an update, orphaned
   servers, or port conflicts. Recommendation: name one before building, and drop the
   fields it does not use.
2. **What the new table stores.** Only endpoints, with processes read from the
   participant registry and runs from `job_runs`, or a row for every process as well.
   Recommendation: only endpoints, so each fact has one home
   ([2_design.md §3](./2_design.md#3-records)).
3. **Heartbeat.** Recommendation: none. The kernel releases a record lock when its
   process ends ([2_design.md §4](./2_design.md#4-lifecycle)).
4. **Liveness primitive.** The lock each participant already holds, or a new process
   table judged by identity token. Recommendation: the existing lock. The first
   revision of this proposal recommended the token and had missed the registry
   ([2_design.md §2](./2_design.md#2-two-ways-to-build-it)).
5. **Endpoint scope.** Orbit's own long-lived listeners only, or also per-connection
   listeners and ports opened by an agent's child processes. Recommendation: Orbit's
   own long-lived ones. The rest needs an OS scan and is a separate, best-effort
   feature.
6. **The command.** `orbit ps`, a subcommand of `orbit host`, or a doctor check only.
   Recommendation: `orbit ps` plus a doctor check.

## Task References

- [ORB-32340] — the advisor record in which the operator asked for this proposal
- [ORB-10594] — added the PID namespace to the process identity token
- [ORB-10496] — added liveness judged against the identity token captured with a pid

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

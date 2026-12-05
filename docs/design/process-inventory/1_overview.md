---
title: Process Inventory — Overview
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-05
last_validated: 2026-12-05
status: Draft
stage: designing
next: "The operator reviews the proposal and its six open decisions; no build task is filed"
feature: process-inventory
doc_role: overview
type: design
summary: "Proposal for a host-level SQLite inventory of live Orbit processes and the endpoints they listen on, where every row is a claim that readers verify against the OS before believing it"
tags: [process-inventory, host-registry, process-supervision, operator-attention]
paths: ["crates/orbit-common/src/process/identity.rs", "crates/orbit-store/src/driver/sqlite/host/schema/**", "crates/orbit-web/src/serve.rs", "crates/orbit-mcp/src/listener.rs"]
related_features: [process-inventory, host-registry, process-supervision, remote-access, policy-sandbox]
related_artifacts: [ORB-32340, ORB-10594, ORB-10496]
---

# Process Inventory — Overview

> **Status: proposal.** Nothing here is built or approved. The design is in
> [2_design.md](./2_design.md); the choices that are the operator's are listed in
> [§4](#4-open-decisions-for-the-operator).

The process inventory is one place that answers "which Orbit processes are running on
this machine, and what is each one listening on". Each long-lived Orbit process records
itself and its endpoints in the host store when it starts. A row is a claim the process
makes about itself. Every reader checks the claim against the operating system before it
calls the process live, and removes the rows that fail. The inventory describes; it never
grants or decides anything.

## 1. Motivation

Orbit records a process identity for job runs and for nothing else.

- **Runs are covered.** `job_runs` stores `pid` and `pid_start_time`, and the identity
  helper in [`process/identity.rs`](../../../crates/orbit-common/src/process/identity.rs)
  tells a live owner from a dead one and from a reused pid. `orbit doctor` reports
  orphaned runs (`job-runs`) and lock files with a dead holder (`stale-locks`).
- **Servers are not.** The dashboard server, a TCP MCP server, a run's plugin broker and
  the SSH children that hold dashboard tunnels are long-lived processes that no table
  names. Nothing records which binary version each one runs.
- **Endpoints are not.** Orbit opens listeners at six sites (the table in
  [2_design.md §1](./2_design.md#1-what-exists-today)). None is recorded. The dashboard's
  loopback listener is unauthenticated by design, so which listeners exist on a machine
  is a question worth being able to answer.
- **The fallback is `pgrep`.** The QA sweep runbook finds candidate processes with
  `pgrep -fa cargo` and notes that a match alone does not establish ownership.
- **The host registry stops short on purpose.** It keeps identity and the workspace
  catalog and has no presence or heartbeat ([host-registry](../host-registry/1_overview.md)).

The request that started this proposal named the table, not a failure it would have
prevented [ORB-32340]. The gaps above are read from the code and runbooks; which of
them is felt in operation is the first open decision, and it should pick the columns.

## 2. Core Concepts

- **Process entry** — one row for one live Orbit process: its role, its identity, the
  binary version it runs and what started it.
- **Endpoint** — one listener a process holds: a TCP address and port or a Unix socket
  path, with the purpose it serves.
- **Identity token** — the existing process-start token (`ps-lstart-utc-v2:…`), which
  names a process by pid, start time and PID namespace, so a reused pid does not match.
- **Verify on read** — a reader probes each row's identity before reporting it live. A
  row whose process is gone is removed in the same pass. A row the reader cannot judge is
  reported as unverified and left alone.
- **Registrar** — the process that writes a row. A process registers itself, except a
  sandboxed child, which its host-side spawner registers.

## 3. At a Glance

Every row is proposed; the file is the existing code the concern builds on.

| Concern | File | Task |
|---------|------|------|
| Identity token and liveness probe, reused as is | [process/identity.rs](../../../crates/orbit-common/src/process/identity.rs) | [ORB-10594], [ORB-10496] |
| Two new tables in the host store | [host/schema/](../../../crates/orbit-store/src/driver/sqlite/host/schema/) | — |
| Dashboard server registers itself, its TCP listener and its two Unix sockets | [serve.rs](../../../crates/orbit-web/src/serve.rs) | — |
| TCP MCP server registers itself and its listener | [listener.rs](../../../crates/orbit-mcp/src/listener.rs) | — |
| Plugin broker socket, registered by the run that owns it | [broker/mod.rs](../../../crates/orbit-runtime/src/host/plugin/broker/mod.rs) | — |
| SSH tunnel children and their local ports | [ssh_tunnel.rs](../../../crates/orbit-web/src/ssh_tunnel.rs) | — |
| Tables, lifecycle, read surfaces, rules and limits | [2_design.md](./2_design.md) | [ORB-32340] |

## 4. Open decisions for the operator

Each has a recommendation; none is settled.

1. **Which need drives this.** Listening surfaces, version skew after an update, orphaned
   servers, or port conflicts. Recommendation: name one before building, and drop the
   columns it does not use.
2. **What the table stores.** Only the processes no other table records, with run workers
   joined in from `job_runs` at read time, or a row for every process. Recommendation:
   the first, so a run's pid has one home ([2_design.md §2](./2_design.md#2-tables)).
3. **Heartbeat.** Recommendation: none in the first version. Every reader is on the same
   host and the OS answer is exact ([2_design.md §3](./2_design.md#3-lifecycle)).
4. **Liveness primitive.** The existing identity token, or a lock file each process holds
   for its lifetime. Recommendation: the token, because it exists and already handles PID
   namespaces; the lock file is the fallback if a platform cannot probe.
5. **Endpoint scope.** Orbit's own listeners only, or also ports opened by an agent's
   child processes. Recommendation: Orbit's own. The second needs an OS scan and is a
   separate, best-effort feature.
6. **The command.** `orbit ps`, a subcommand of `orbit host`, or a doctor check only.
   Recommendation: `orbit ps` plus a doctor check.

## Task References

- [ORB-32340] — the advisor record in which the operator asked for this proposal
- [ORB-10594] — added the PID namespace to the process identity token
- [ORB-10496] — added liveness judged against the identity token captured with a pid

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

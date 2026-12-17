---
title: Process Inventory — Decisions
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-07
last_validated: 2026-12-07
status: Draft
feature: process-inventory
doc_role: decisions
type: design
summary: "Decision log for the process inventory: liveness is read from the participant registry lock, not a second process table"
tags: [process-inventory]
paths: ["crates/orbit-common/src/fs/generation/registry.rs", "crates/orbit-common/src/process/identity/mod.rs"]
related_features: [process-inventory]
related_artifacts: [ORB-32340]
---

# Process Inventory — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

## Process liveness is read from the participant registry lock

**Recorded:** 2026-12 · [ORB-32340]

### Context

A feature that shows which Orbit processes are alive can keep its own rows, each a pid
with a start-identity token probed on every read, or read the generation participant
registry, where each process holds a lock on its own record. The first revision of this
proposal chose its own rows.

### Decision

A feature that needs to know which Orbit processes are alive reads the participant
registry and keeps no process table of its own. It never writes or collects registry
records. A pid with a start-identity token is recorded only for a process that cannot be
a participant, such as a child that is not an Orbit binary. The operator settled this
for the process inventory, and it applies to any later reader of process liveness.

### Consequences

- The participant registry remains the one list of live Orbit processes, and the
  inventory adds no process rows. It stores endpoint claims and their ordering metadata
  in three host-store tables ([2_design.md §3](./2_design.md#3-records)).
- Cost: the reader inherits the registry's coverage and its owner. A process that cannot
  write under its authority root is unlisted, and a change made for upgrade admission
  changes what the inventory can see.

## A stored process-start token is evidence only with its capture mark

**Recorded:** 2026-12-05 · [ORB-32512]

### Context

A process-start token is a timestamp read through the procfs view of the process that
wrote it. The probe labels the token with the writer's PID namespace, but the label does
not say which procfs the timestamp came from. A writer whose procfs is an ancestor's can
store an unrelated process's timestamp under its own label, and the token's text cannot
show the difference. Existing `job_runs` rows already hold such tokens, with no record of
how they were captured.

### Decision

A feature that stores a pid with a start token records, beside the token, whether the
writer verified its procfs view at capture. A reader without that mark treats the token
as unverified: it keeps the namespace label as the scope, never produces `matched`, and
never produces `gone` from a differing identity. The mark is a separate column, not part
of the token text, so every existing reader of the token keeps the value it reads today.
This applies to any later table or record that stores a pid with a start token.

### Consequences

- The real alternative was a new token version, `ps-lstart-utc-v3:`, carrying the mark in
  the string. It was not chosen. The version-aware helpers (`is_stable_token`,
  `token_start_identity` and `token_pid_namespace`) match only the v1 and v2 prefixes, so
  a v3 value would lose its start value and its scope in every reader, including an older
  binary during a rollback.
- Cost: each table that stores a pid with a token needs a migration for its mark, and the
  rows written before it stay unverified for good.

## Task References

- [ORB-32340] — the advisor record in which the operator asked for this proposal
- [ORB-32512] — the review that required capture marks for run-owner tokens

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

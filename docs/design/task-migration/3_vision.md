---
title: Task Migration — Vision
owner: claude
created_date: 2026-09-10
updated_date: 2026-10-28
last_validated: 2026-10-30
status: Draft
feature: task-migration
doc_role: vision
type: design
summary: From one-shot export/import to a repeatable owner-wins sync between hosts that each mint under their own task_prefix.
tags: [task-migration, multi-host, task-prefix, sync]
paths: ["crates/orbit-store/src/migrate/task/**", "crates/orbit-cli/src/command/task/**", "crates/orbit-cmd/src/registry/runtime/mod.rs"]
related_features: [task-migration, host-registry, remote-access, federated-mcp]
related_artifacts: [ORB-00034, ORB-10721, ORB-12126]
---

# Task Migration — Vision

Export/import was built for a one-time move ([ORB-00034]). Per-host prefixes
([ORB-10721]) made a second live store safe to *create*. [ORB-12126] then
shipped owner-wins import, so scripts can keep foreign-prefix mirrors current
without hand-merging. A dedicated sync wrapper, automatic scheduling and the
other extensions below remain open; the import policy itself is implemented.

## 1. Open Questions

1. **Policy or command?** *Half-answered:* the import policy shipped as
   `--on-conflict=owner-wins` ([ORB-12126]) — it replaces a local bundle only
   when the incoming task's prefix differs from the local `task_prefix`, and
   never touches a local-prefix bundle. A convenience wrapper
   (`orbit task sync <ssh-dest>`: export on the peer over SSH, import locally,
   then the reverse) can come later or not at all; scripts already compose the
   two halves. Should the wrapper exist in the binary, or stay a runbook?
2. **Which direction is routable?** The reference fleet is one-way: the laptop
   can reach the box, the box cannot reach the laptop. Any sync therefore runs
   from the laptop side. If a future fleet is fully routable, does the sync
   become a routine on the box, or does it stay operator-driven?
3. **What does a mirror show?** A foreign-prefix task in `orbit task list` is
   read-only. The dashboard and MCP surfaces need to say so — a mutation
   attempt should fail with "owned by `<prefix>`", not silently succeed and
   diverge. Where does that guard live: the store (prefix ≠ local ⇒ refuse
   write), or each surface?
4. **Cross-host relations.** A `DANI-*` task may `depends_on` an `ORB-*` task.
   Import preserves foreign target ids verbatim (no renumbering), and the
   dependent is only dispatchable once its target's mirror has landed — so the
   sync order is pull-then-push. The shipped import rejects an unresolved target
   under a prefix known to the registry (or registered by this import); an
   unknown foreign-prefix target may dangle until its mirror arrives. Should
   surfaces make that transient state more visible?
5. **Frictions and learnings.** Only the task registry is in scope for
   [ORB-12126]. Friction rows live in a host-global store partitioned by
   workspace, with `(workspace_id, friction_id)` identity; they do not use the
   task registry's per-host prefix ownership. The docs corpus is versioned in
   Git. Any future cross-host synchronization for frictions needs its own
   authority and merge contract.
6. **Idempotency proof.** *Answered for now:* the shipped policy reuses the
   byte-identical bundle comparison, so a second identical run reports every
   task `already-present` and writes no `.idmap.json`. Open only at scale: does
   the manifest need a per-task content hash so the comparison is cheap over
   SSH?

## 2. Prior Work

### Single-writer replication

CouchDB-style multi-master replication needs conflict revisions because any
node may write any document. Orbit avoids that conflict: the task prefix names
the canonical owner, and only that owner's store accepts task mutations.
Replicas may hold read-only mirrors, while an admitted follower can execute a
fenced claim whose task access and settlement return through the owner. This
keeps one writer for each task without requiring the execution machine to own
it.

### Git remotes

`git fetch` never rewrites local branches; it updates `refs/remotes/*`, which
are read-only mirrors of someone else's history. Owner-wins import is the same
idea applied to task bundles: foreign-prefix bundles are the remote-tracking
refs; local-prefix bundles are your branches.

### Orbit-internal

- [host-registry](../host-registry/2_design.md) owns `task_prefix` and refuses
  a conflicting prefix once allocation has begun.
- [remote-access](../remote-access/1_overview.md) is the route for a client
  that owns no checkout: reach the owner over MCP instead of minting locally.
- [federated-mcp](../federated-mcp/1_overview.md) is the implemented cross-host
  discovery surface; a mirror that is visible but read-only is a natural fit for
  its capability split.
- [distributed-drain setup](../../runbooks/RB-35-distributed-drain-setup.md#procedure-owner-and-follower-setup)
  documents the shipped pull-claim path: an admitted follower executes an
  owner task without changing its ID or taking mutation authority.

## 3. What May Be Distinctive

Most task trackers solve multi-host by having exactly one host. Orbit's
distinctive move is that ownership rides on the id itself: a reader can tell
from `DANI-00012` alone which machine is the canonical writer, and an importer
can decide overwrite-or-skip without consulting any other state. An admitted
follower can collaborate by executing a fenced claim, while task mutations
still go through the owner. The historical [execute-where-you-mint decision](./4_decisions.md#execute-where-you-mint-superseded-for-claimed-execution)
is superseded for this claimed execution path; the owner remains the sole
authority.

## 4. References

**Orbit-internal**

- [1_overview](./1_overview.md) — the migration recipe and §5 authority rules
- [4_decisions](./4_decisions.md) — why prefix ownership and the superseded execute-where-you-mint rule

**External**

- Git remote-tracking branches — the fetch-never-rewrites-local model this mirrors.

## Task References

- [ORB-00034] introduced task export/import/reindex tooling.
- [ORB-10721] introduced per-host `task_prefix` and its allocator projection.
- [ORB-12126] implemented owner-wins import for foreign-prefix mirrors.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

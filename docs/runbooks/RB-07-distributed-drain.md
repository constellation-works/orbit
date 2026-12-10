---
id: RB-07-distributed-drain
type: runbook
summary: Set up, migrate, run, and recover a single-owner distributed drain — follower pull with owner-only landing, no follower merges.
tags: [operations, distributed-drain, multi-host, recovery]
paths:
  - "crates/orbit-core/src/unit/distributed/**"
  - "crates/orbit-cli/src/command/task/lint.rs"
  - "crates/orbit-core/src/app/task/context_repair.rs"
  - "crates/orbit-web/src/api/distributed.rs"
related_features: [distributed-drain, federated-mcp, host-registry, remote-access]
related_artifacts: [ORB-15639, ORB-14260, ORB-14194, ORB-13908, ORB-13941, ORB-14149, ORB-13663, ORB-13642, ORB-13625, ORB-12968, ORB-12516, ORB-12515, ORB-12500, ORB-12495, ORB-12564, ORB-12491, ORB-12490]
last_validated: 2026-11-29
---

# Set Up and Recover a Single-Owner Distributed Drain

A distributed drain runs one repository from one owner host and any number of follower hosts: followers pull the owner's tasks and hand back candidates, and only the owner lands them.

Use this runbook to collapse two independent owners, match follower
prerequisites, inspect the owner's drain surface, start a follower's pull
drain, migrate leftover epic/child/review state, and recover a claimed
attempt. Installing matching binaries is not a rollout: starting a follower's
drain is a separate, explicit operator action ([step 8](./RB-37-follower-drain.md#8-start-the-followers-pull-drain)).

## Choose a part

Find what you want to do or what you see, then follow that part. Each part assumes the
[prerequisites and safety](#prerequisites-and-safety) rules below.

| What you want or see | Part | First command |
| --- | --- | --- |
| Make one host the owner and the others its followers, check that setup, or undo it | [Set up an owner and its followers](./RB-35-distributed-drain-setup.md) | `orbit workspace init --role replica --owner <owner-machine-id>` |
| Check versions, roles, review crews, validation commands and operating systems on every host, or find why the owner keeps a task off a follower | [Inspect hosts before changing a distributed drain](./RB-36-distributed-drain-inspection.md) | `orbit --version` |
| Start a follower pulling the owner's work, or read what its pull drain claims, runs and settles | [Start and run a follower's pull drain](./RB-37-follower-drain.md) | `orbit run auto --pull <selector> --for 8h --concurrency 3` |
| A claim is stuck, a claimed leaf died, an interrupted claimed run refuses to resume, or a review was interrupted | [Inspect and recover distributed drain claims](./RB-38-claim-recovery.md) | `ORBIT_OPERATOR=1 orbit tool run orbit.drain.claims --input '{}'` |
| The owner should land follower deliveries, or a handed-off or stopped delivery's pull request was updated or merged outside Orbit | [Let the owner land follower deliveries](./RB-39-owner-landing.md) | Set `distributed_completion = "done"` under `[workflow]` on the owner |
| Leftover epic, child, review or reservation state, a retired `ship_sweep` routine, or a follower whose worktrees or store keep growing | [Clean up leftover state and replica hosts](./RB-40-replica-cleanup.md) | `orbit run history -j epic_pipeline --limit 50` |
| Read the recorded drain intent, or keep a drain going with the standing drain keeper | [Keep a drain going with the standing drain keeper](./RB-41-standing-drain.md) | `orbit run readiness --json` |
| Admissions are held for a scheduled shutdown or reboot, or throttled by CPU, memory, disk I/O or filesystem pressure | [Admissions held for a host shutdown or resource pressure](./RB-42-host-shutdown-and-pressure.md) | `orbit run readiness` |

## How the owner and followers connect

The owner serves probe, receipt reconciliation, task admission, bind and
settlement over a deterministic internal RPC selected by Orbit's runtime SSH
launch. A replica runs `orbit run auto --pull <selector>` to use it. The five
operations are absent from public MCP discovery and refused by public
`tools/call` under both canonical and formerly advertised names. Client names
and initialize metadata cannot enable internal access. Both endpoints must
support the internal transport revision; preflight fails closed with no public
fallback. CLI diagnostics below retain their authority requirements, and
completion approval remains an owner-dashboard action; revocation and recovery are also available as the operator commands `orbit task revoke-handoff` and `orbit task recover-claim` (and the matching operator tools `orbit.task.recover` action `revoke_handoff` and `orbit.task.recover` action `recover_claim`).
The follower never merges.

Internal worker reads and typed claim updates use host-owned session
provenance. The local runtime supplies it directly; the remote runtime selects
the hidden `--worker-host` SSH server mode. Managed worker processes cannot
launch that mode, even after removing their activity environment. Neither
initialize metadata nor tool arguments can grant it. Ordinary agent calls
containing `_worker_read` or `_worker_update` are refused before routing and
again at the owner. Allowed worker updates still pass through input redaction
and record any redaction audit against the claimed task.

Ordinary worker MCP calls to task and friction tools route to the bound remote
owner. Omitting `workspace`, sending `null`, or sending an empty or whitespace-only
string uses that owner destination. A non-string selector is refused as invalid
input; a string naming another workspace is denied as a worker binding mismatch.
Explicit selectors may name the bound owner destination, its logical workspace
ID, or the worker's current checkout path.

Cancellation, admission-stop, window-extension, worker-limit, pull-settlement
and receipt-lookup reports use typed outcome enums in the Rust API. Their JSON
`outcome` values remain the documented snake_case strings. These response
enums reject unknown tokens on deserialization; persisted audit and admission
records retain their existing representations.

## Prerequisites and safety

When upgrading a development build that wrote inline handoff settlements, stop its
handoff writers and replace them with the repaired build before resuming settlement.
The new binary's normal store open applies v57 (`handoff_settlement_sidecars`): it
moves attribution into a separate immutable row and restores lifecycle readability
for v0.30.0 clients. Already-running v0.30.0 clients can keep performing safe audited
operations; their handoffs predate attribution and
do not write the incompatible value. The database rejects inline handoff writes
from an already-running intermediate development client, with a diagnostic to
restart on the upgraded binary, and rolls back its deciding transaction. New
older-client opens are read-only under v57's `ReadCompatible` classification;
their audit appends and mutations are refused. Restart them on the repaired binary
to resume normal operation. Upgrade admission observes the v57 writer floor.

The move and ledger stamp are one transaction. An interrupted upgrade can be
retried; a reported attribution conflict refuses the open without partial repair.
Preserve both records and investigate their provenance before restoring consistent
evidence and retrying. Do not delete receipts, clear settlement evidence, relabel a
handoff as a release, or bypass a claim's authority checks to make the store open.
New inspection results retain handoff crew/model attribution, while the lifecycle
row itself contains only failure/release settlements. No release metadata or
layout-version change is involved.

- **One control plane per repository.** Two independently initialized owners of
  the same repo mint overlapping work. Collapse to one owner before any replica
  pull is even a future option.
- **No live host migration in this procedure.** Copy no private hostnames,
  credentials, or inventory. Use placeholders.
- **No automatic reclamation, automatic review, fleet registry, or follower
  merge.** Age, reservation TTL, and a missing local run are diagnostics, not
  death. `review` means a delivery handoff is waiting; it does not mean a
  reviewer ran.
- **Managed agents never become operators.** A client inside a managed run, or
  with an agent envelope, does not propagate `--operator` or `ORBIT_OPERATOR`.
- **Seeded schedules stay as they are.** This procedure enables no routine,
  and no routine ships work.

Placeholders:

| Placeholder | Meaning |
|---|---|
| `<owner-machine-id>` | Owner `machine.id` from `orbit config get machine.id` on the owner |
| `<workspace-id>` | Logical `ws_*` id from `orbit workspace show` |
| `<selector>` | Host-qualified selector from federated `orbit_workspace_list` |
| `<ssh-alias>` | An SSH config alias already able to log in as the owner |
| `<request-id>` | Durable ID of one intended admission request |
| `<archive>` | Path to a `tar.zst` from `orbit task export` |

## Moved sections

These sections moved out of RB-07 into their own runbooks; each anchor stays here so existing links continue to resolve.

- <a id="inspect-before-mutating"></a>Inspect before mutating: moved to [Inspect before mutating](./RB-36-distributed-drain-inspection.md#inspect-before-mutating).
- <a id="procedure-owner-and-follower-setup"></a>Procedure: owner and follower setup: moved to [Procedure: owner and follower setup](./RB-35-distributed-drain-setup.md#procedure-owner-and-follower-setup).
- <a id="8-start-the-followers-pull-drain"></a>8. Start the follower's pull drain: moved to [8. Start the follower's pull drain](./RB-37-follower-drain.md#8-start-the-followers-pull-drain).
- <a id="claim-inspection-and-manual-recovery"></a>Claim inspection and manual recovery: moved to [Claim inspection and manual recovery](./RB-38-claim-recovery.md#claim-inspection-and-manual-recovery).
- <a id="let-the-owner-land-follower-deliveries"></a>Let the owner land follower deliveries: moved to [Let the owner land follower deliveries](./RB-39-owner-landing.md#let-the-owner-land-follower-deliveries).
- <a id="migration-recipe-leftover-epic-child-review-and-reservations"></a>Migration recipe: leftover epic, child, review, and reservations: moved to [Migration recipe: leftover epic, child, review, and reservations](./RB-40-replica-cleanup.md#migration-recipe-leftover-epic-child-review-and-reservations).
- <a id="retired-ship-sweep"></a>Retired ship-sweep: moved to [Retired ship-sweep](./RB-40-replica-cleanup.md#retired-ship-sweep).
- <a id="replica-worktree-gc"></a>Replica worktree GC: moved to [Replica worktree GC](./RB-40-replica-cleanup.md#replica-worktree-gc).
- <a id="replica-store-gc"></a>Replica store GC: moved to [Replica store GC](./RB-40-replica-cleanup.md#replica-store-gc).
- <a id="drain-intent-standing-drain-phase-1"></a>Drain intent (standing drain phase 1): moved to [Drain intent (standing drain phase 1)](./RB-41-standing-drain.md#drain-intent-standing-drain-phase-1).
- <a id="standing-drain-keeper-phase-2"></a>Standing drain keeper (phase 2): moved to [Standing drain keeper (phase 2)](./RB-41-standing-drain.md#standing-drain-keeper-phase-2).
- <a id="scheduled-host-shutdown-or-reboot"></a>Scheduled host shutdown or reboot: moved to [Scheduled host shutdown or reboot](./RB-42-host-shutdown-and-pressure.md#scheduled-host-shutdown-or-reboot).
- <a id="host-resource-pressure"></a>Host resource pressure: moved to [Host resource pressure](./RB-42-host-shutdown-and-pressure.md#host-resource-pressure).
- <a id="verification"></a>Verification: moved to [Verification](./RB-35-distributed-drain-setup.md#verification).
- <a id="rollback"></a>Rollback: moved to [Rollback](./RB-35-distributed-drain-setup.md#rollback).

## Related references

- [Runbook conventions](./CONVENTIONS.md)
- [Bound concurrent builds](./RB-02-build-budget.md)
- [Inventory and protect Orbit state](./RB-17-state-and-backup.md)
- [Recover stuck job runs](./RB-18-stuck-job-runs.md)
- [Distributed drain design](../design/distributed-drain/2_design.md) and
  [task-pull spec](../design/distributed-drain/specs/task-pull.md)
- Embedded skill: [distributed-drain setup](../../crates/orbit-core/assets/skills/orbit/references/setup/distributed-drain-setup.md)

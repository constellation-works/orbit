---
id: RB-07-distributed-drain
type: runbook
summary: Set up, migrate, run, and recover a single-owner distributed drain — follower pull with owner-only landing, no follower merges.
reader: "an operator who sets up, runs or recovers a distributed drain across more than one host"
question: "which distributed-drain runbook do I follow, and what must hold before I change a host?"
tags: [operations, distributed-drain, multi-host, recovery]
paths:
  - "crates/orbit-core/src/unit/distributed/**"
  - "crates/orbit-cli/src/command/task/lint.rs"
  - "crates/orbit-core/src/app/task/context_repair.rs"
  - "crates/orbit-web/src/api/distributed.rs"
related_features: [distributed-drain, federated-mcp, host-registry, remote-access]
related_artifacts: [ORB-15639, ORB-14260, ORB-14194, ORB-13908, ORB-13941, ORB-14149, ORB-13663, ORB-13642, ORB-13625, ORB-12968, ORB-12516, ORB-12515, ORB-12500, ORB-12495, ORB-12564, ORB-12491, ORB-12490]
last_validated: 2026-11-29
created_date: 2026-09-19
---

# Set Up and Recover a Single-Owner Distributed Drain

Check the Orbit version, then choose the runbook for your distributed-drain task and read the shared rules. Start here when you do not know which part applies, or before changing an owner or follower host.

```sh
orbit --version
```

**On this page**

- [Choose a part](#choose-a-part)
- [Prerequisites and safety](#prerequisites-and-safety)
- [Upgrade a development build with inline handoff settlements](#upgrade-a-development-build-with-inline-handoff-settlements)
- [How the owner and followers connect](#how-the-owner-and-followers-connect)
- [Find a section that moved](#find-a-section-that-moved)
- [Related references](#related-references)

## Choose a part

Find what you want to do or what you see, then follow that part. Each part assumes the [prerequisites and safety](#prerequisites-and-safety) rules below, where the terms in this table are defined. Placeholders such as `<owner-machine-id>` are explained under [What the placeholders mean](#what-the-placeholders-mean).

| What you want or see | Part | First command |
| --- | --- | --- |
| Make one host the owner and the others its followers, check that setup, or undo it | [Set up an owner and its followers](./RB-35-distributed-drain-setup.md) | `orbit workspace init --role replica --owner <owner-machine-id>` |
| Check versions, roles, review crews, validation commands and operating systems on every host, or find why the owner keeps a task off a follower | [Inspect hosts before changing a distributed drain](./RB-36-distributed-drain-inspection.md) | `orbit --version` |
| Start a follower pulling the owner's work, or read what its pull drain claims, runs and settles | [Start and run a follower's pull drain](./RB-37-follower-drain.md) | `orbit run auto --pull <selector> --for 8h --concurrency 3` |
| A claim is stuck, a claimed leaf died, an interrupted claimed run refuses to resume, or a review was interrupted | [Inspect and recover distributed drain claims](./RB-38-claim-recovery.md) | `ORBIT_OPERATOR=1 orbit tool run orbit.drain.claims --input '{"state":"active"}'` |
| The owner should land follower deliveries, or a handed-off or stopped delivery's pull request was updated or merged outside Orbit | [Let the owner land follower deliveries](./RB-39-owner-landing.md) | Set `distributed_completion = "done"` under `[workflow]` on the owner |
| Leftover epic, child, review or reservation state, a retired `ship_sweep` routine, or a follower whose worktrees or store keep growing | [Clean up leftover state and replica hosts](./RB-40-replica-cleanup.md) | `orbit run history -j epic_pipeline --limit 50` |
| Read the recorded drain intent, or keep a drain going with the standing drain keeper | [Keep a drain going with the standing drain keeper](./RB-41-standing-drain.md) | `orbit run readiness --json` |
| Admissions are held for a scheduled shutdown or reboot, or throttled by CPU, memory, disk I/O or filesystem pressure | [Admissions held for a host shutdown or resource pressure](./RB-42-host-shutdown-and-pressure.md) | `orbit run readiness` |

The claim-inspection command above filters to active claims (`state: "active"`, or `task_id` for one task); an unfiltered listing also includes settled history and may be large.

## Prerequisites and safety

A distributed drain runs one repository from one owner host and any number of follower hosts. Followers pull the owner's tasks and hand back candidates, and only the owner lands them.

The page uses these terms. An **owner** is the one checkout whose logical `owner_machine_id` is the local machine. A **follower** is a replica checkout of the same workspace on another host. A **claim** is durable authority for one task execution attempt. A **handoff** is what a follower returns to the owner, with its candidate commits. A **leaf** is one task run that a drain starts. The [design overview](../design/distributed-drain/1_overview.md) holds the full glossary.

- **One control plane per repository.** Two independently initialized owners of the same repo mint overlapping work. Collapse to one owner before any replica pull is even a future option.
- **No live host migration in this procedure.** Copy no private hostnames, credentials, or inventory. Use placeholders.
- **No automatic reclamation, automatic review, fleet registry, or follower merge.** Age, reservation TTL, and a missing local run are diagnostics, not death. `review` means a delivery handoff is waiting; it does not mean a reviewer ran.
- **Managed agents never become operators.** A client inside a managed run, or with an agent envelope, does not propagate `--operator` or `ORBIT_OPERATOR`.
- **Seeded schedules stay as they are.** This procedure enables no routine, and no routine ships work.
- **Installing matching binaries is not a rollout.** Starting a follower's drain is a separate, explicit operator action: see [step 8](./RB-37-follower-drain.md#8-start-the-followers-pull-drain).

### What the placeholders mean

| Placeholder | Meaning |
|---|---|
| `<owner-machine-id>` | Owner `machine.id` from `orbit config get machine.id` on the owner |
| `<workspace-id>` | Logical `ws_*` id from `orbit workspace show` |
| `<selector>` | Host-qualified selector from federated `orbit_workspace_list` |
| `<ssh-alias>` | An SSH config alias already able to log in as the owner |
| `<request-id>` | Durable ID of one intended admission request |
| `<archive>` | Path to a `tar.zst` from `orbit task export` |

## Upgrade a development build with inline handoff settlements

Follow these steps when upgrading a development build that wrote inline handoff settlements.

### Upgrade steps

1. Stop the build's handoff writers.
2. Replace them with the repaired build before you resume settlement. The new binary's normal store open applies v57 (`handoff_settlement_sidecars`). It moves attribution into a separate immutable row and restores lifecycle readability for v0.30.0 clients. Upgrade admission observes the v57 writer floor.
3. Restart the read-only older clients described below on the repaired binary to resume normal operation.

### What older clients can do

- Already-running v0.30.0 clients can keep performing safe audited operations. Their handoffs predate attribution and do not write the incompatible value.
- The database rejects inline handoff writes from an already-running intermediate development client. The rejection carries a diagnostic to restart on the upgraded binary, and it rolls back its deciding transaction.
- New older-client opens are read-only under v57's `ReadCompatible` classification. Their audit appends and mutations are refused.

### A reported attribution conflict

The move and ledger stamp are one transaction. An interrupted upgrade can be retried. A reported attribution conflict refuses the open without partial repair.

1. Preserve both records, and investigate their provenance.
2. **Do not** delete receipts, clear settlement evidence, relabel a handoff as a release, or bypass a claim's authority checks to make the store open.
3. Restore consistent evidence, then retry the open.

### What the migration changes

- New inspection results retain handoff crew/model attribution, while the lifecycle row itself contains only failure/release settlements.
- No release metadata or layout-version change is involved.

## How the owner and followers connect

### The internal route

The owner serves seven operations over a deterministic internal RPC selected by Orbit's runtime SSH launch: probe, receipt reconciliation, task admission, bind, settlement, effort and live-leaf observation. A replica runs `orbit run auto --pull <selector>` to use it.

The seven operations are absent from public MCP discovery and refused by public `tools/call` under both canonical and formerly advertised names. Client names and initialize metadata cannot enable internal access. Both endpoints must support the internal transport revision; preflight fails closed with no public fallback.

### Operator recovery and approval

Completion approval remains an owner-dashboard action. Revocation and recovery are also available as the operator commands `orbit task revoke-handoff` and `orbit task recover-claim`, and as the matching operator tools `orbit.task.recover` action `revoke_handoff` and `orbit.task.recover` action `recover_claim`. The CLI diagnostics in the child runbooks keep their authority requirements. The follower never merges.

### Worker reads and claim updates

Internal worker reads and typed claim updates use host-owned session provenance. The local runtime supplies it directly; the remote runtime selects the hidden `--worker-host` SSH server mode.

Managed worker processes cannot launch that mode, even after removing their activity environment. Neither initialize metadata nor tool arguments can grant it.

Ordinary agent calls containing `_worker_read`, `_worker_update` or `_worker_steering` are refused before routing and again at the owner. Allowed worker updates still pass through input redaction and record any redaction audit against the claimed task.

### Routing worker MCP calls

Ordinary worker MCP calls to task and friction tools route to the bound remote owner. Omitting `workspace`, sending `null`, or sending an empty or whitespace-only string uses that owner destination. A non-string selector is refused as invalid input; a string naming another workspace is denied as a worker binding mismatch. Explicit selectors may name the bound owner destination, its logical workspace ID, or the worker's current checkout path.

### Typed outcome values for integrators

Cancellation, admission-stop, window-extension, worker-limit, pull-settlement and receipt-lookup reports use typed outcome enums in the Rust API. Their JSON `outcome` values remain the documented snake_case strings. These response enums reject unknown tokens on deserialization; persisted audit and admission records retain their existing representations.

## Find a section that moved

These sections moved out of RB-07 into their own runbooks; each anchor stays here so existing links continue to resolve.

| Section | Now in |
| --- | --- |
| <a id="inspect-before-mutating"></a>Inspect before mutating | [Inspect before mutating](./RB-36-distributed-drain-inspection.md#inspect-before-mutating) |
| <a id="procedure-owner-and-follower-setup"></a>Procedure: owner and follower setup | [Procedure: owner and follower setup](./RB-35-distributed-drain-setup.md#procedure-owner-and-follower-setup) |
| <a id="8-start-the-followers-pull-drain"></a>8. Start the follower's pull drain | [8. Start the follower's pull drain](./RB-37-follower-drain.md#8-start-the-followers-pull-drain) |
| <a id="claim-inspection-and-manual-recovery"></a>Claim inspection and manual recovery | [Claim inspection and manual recovery](./RB-38-claim-recovery.md#claim-inspection-and-manual-recovery) |
| <a id="let-the-owner-land-follower-deliveries"></a>Let the owner land follower deliveries | [Let the owner land follower deliveries](./RB-39-owner-landing.md#let-the-owner-land-follower-deliveries) |
| <a id="migration-recipe-leftover-epic-child-review-and-reservations"></a>Migration recipe: leftover epic, child, review, and reservations | [Migration recipe: leftover epic, child, review, and reservations](./RB-40-replica-cleanup.md#migration-recipe-leftover-epic-child-review-and-reservations) |
| <a id="retired-ship-sweep"></a>Retired ship-sweep | [Retired ship-sweep](./RB-40-replica-cleanup.md#retired-ship-sweep) |
| <a id="replica-worktree-gc"></a>Replica worktree GC | [Replica worktree GC](./RB-40-replica-cleanup.md#replica-worktree-gc) |
| <a id="replica-store-gc"></a>Replica store GC | [Replica store GC](./RB-40-replica-cleanup.md#replica-store-gc) |
| <a id="drain-intent-standing-drain-phase-1"></a>Drain intent (standing drain phase 1) | [Drain intent (standing drain phase 1)](./RB-41-standing-drain.md#drain-intent-standing-drain-phase-1) |
| <a id="standing-drain-keeper-phase-2"></a>Standing drain keeper (phase 2) | [Standing drain keeper (phase 2)](./RB-41-standing-drain.md#standing-drain-keeper-phase-2) |
| <a id="scheduled-host-shutdown-or-reboot"></a>Scheduled host shutdown or reboot | [Scheduled host shutdown or reboot](./RB-42-host-shutdown-and-pressure.md#scheduled-host-shutdown-or-reboot) |
| <a id="host-resource-pressure"></a>Host resource pressure | [Host resource pressure](./RB-42-host-shutdown-and-pressure.md#host-resource-pressure) |
| <a id="verification"></a>Verification | [Verification](./RB-35-distributed-drain-setup.md#verification) |
| <a id="rollback"></a>Rollback | [Rollback](./RB-35-distributed-drain-setup.md#rollback) |

## Related references

- [Runbook conventions](./CONVENTIONS.md)
- [Bound concurrent builds](./RB-02-build-budget.md)
- [Inventory and protect Orbit state](./RB-17-state-and-backup.md)
- [Recover stuck job runs](./RB-18-stuck-job-runs.md)
- [Distributed drain design](../design/distributed-drain/2_design.md) and
  [task-pull spec](../design/distributed-drain/specs/task-pull.md)
- Embedded skill: [distributed-drain setup](../../crates/orbit-core/assets/skills/orbit/references/setup/distributed-drain-setup.md)

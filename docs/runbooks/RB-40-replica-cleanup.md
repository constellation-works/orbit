---
id: RB-40-replica-cleanup
type: runbook
summary: "Clean up after a distributed drain: reconcile leftover epic, child, review and reservation state, retire the ship-sweep routine, and garbage-collect replica worktrees and the replica store."
reader: "an operator with leftover epic state, a retired ship-sweep routine, or a follower whose worktrees or store keep growing"
question: "how do I reconcile leftover state and keep a replica host clean?"
tags: [operations, distributed-drain, multi-host, cleanup]
paths: ["crates/orbit-core/src/unit/distributed/**"]
related_features: [distributed-drain, host-registry]
related_artifacts: []
last_validated: 2026-12-11
created_date: 2026-12-10
---

# Clean Up Leftover State and Replica Hosts

Reconcile leftover run and reservation state, retire ship-sweep, and enable cleanup on a replica to keep its worktrees and store from growing. Use this after a distributed drain; first read [prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) and [owner and follower setup](./RB-35-distributed-drain-setup.md#2-re-register-the-demoted-checkout-as-a-replica), where a replica is registered.

```bash
orbit run history -j epic_pipeline --limit 50
orbit run history --limit 50
orbit task list --tag epic
orbit task show <task-id> --fields status,context_files,job_run_id,job_run_machine
orbit task locks list
orbit doctor
```

Contents:

- [Reconcile leftover epic, child, review, and reservation state](#migration-recipe-leftover-epic-child-review-and-reservations)
- [Retire ship-sweep](#retired-ship-sweep)
- [Clean replica worktrees](#replica-worktree-gc)
- [Clean the replica store](#replica-store-gc)

## Migration recipe: leftover epic, child, review, and reservations

The commands above gather evidence for manual reconciliation; there is no public `epic retirement` command. An epic root is a parent task in a hierarchy; a child is a descendant task. Epic execution is retired, but the hierarchy remains readable.

Admission ignores the `epic` tag except when a root declared **no** own `context_files` and a descendant did. These inherited-only roots are withheld until an operator supplies their own context or retires them. Do not guess the union.

Refuse to treat the workspace as migrated while any of these remain unreconciled, **regardless of the root's status**. A root in `review` can still have a live completion step.

| Leftover | What to do |
|---|---|
| Non-terminal `epic_pipeline` run | Wait, cancel with evidence, or finish it; do not delete the run row. |
| Active child or family run | Inspect on its host; stop or complete it; do not ship the root as a leaf beside it. |
| Uncertain landing after a failed or interrupted family run, or a missing recorded run | Reconcile the branch, PR and local ref before reassignment. |
| Active reservation naming an epic-family task | Release only when the owning run is terminal and no newer claim holds it: `orbit task locks list`, then operator `orbit task locks release <reservation-id> --confirm`. |
| Inherited-only epic root | Copy descendant selectors you can prove from `orbit task show`, or restore pruned declarations from history; never invent files. |
| Historical epic worktrees | Let garbage collection (GC) reap them; keep decoding until `orbit doctor` / worktree GC shows they are gone. |

Failed-run triage is also retired. A failed claimed or family run parks the task in `blocked` with `job_run_machine`. Whoever inspected the evidence deliberately returns it to backlog with `orbit task update --status backlog`.

## Retired ship-sweep

The `ship_sweep` routine, its `workspace_ship_pipeline` job, `orbit run ship-sweep`, and `workflow.auto_ship` were removed. Owner-side dispatch uses an `orbit run auto` drain or an explicit `orbit run ship`; a follower uses a pull drain.

A workspace that still holds a `ship_sweep` routine loads it, reports it retired, and never fires it. `orbit workspace sync` retires the seeded copy. A config that still sets `workflow.auto_ship` loads with the ordinary unknown-key warning. Do not enable a dark routine to "turn on" distributed drain.

```bash
orbit routine list   # a leftover ship_sweep routine shows as retired
```

## Replica worktree GC

On the owner, delivery removes a task worktree once the run lands. The owner's `worktree-gc-<workspace>` routine is the hourly backstop. A follower's claimed-leaf worktrees live in its replica checkout, which no owner process touches. The replica schedules its own GC on its host clock.

Only that routine and the replica's store-gc routine fire on a replica. Ship sweep, task pilot, CI and Dependabot sweeps, and auto-tasks stay owner work. `orbit routine list` shows them as `owner-only` with the owner machine named. A toggle or pause is refused, and the sweep reports `skipped` with an `owner_only_in_replica:` reason.

The auto-task panel marks toggle and manual mint unavailable and names the owner; replica task minting remains refused. A delivery- or state-triggered routine stays owner work even when it targets one of the two GC jobs.

Enable the replica's GC on the follower as an operator, with `orbit_routine_control` (`action: toggle`) or the dashboard's Operations routines panel. You can also set `enabled: true` in the replica checkout's `.orbit/routines/worktree_gc.yaml`. Then confirm it is armed:

```bash
orbit routine list --workspace <replica-workspace>
orbit clock status
```

### How worktree GC routes tasks

An owner checkout reads task state from its local store. On a replica, GC reads this machine's prefix from the local store. Every other prefix is resolved through the host registry's task-prefix table, which names the prefix's holder: GC never infers the holder from mirrored task prefixes, and no pull is needed first to identify a host. A prefix the registry maps to the owner is asked through the owner's workspace route — the run's claim admission destination first, else this replica's registered workspace on the owner — so the claim admission only chooses the workspace selector after the registry already identified the holder as the owner. A different prefix registered to another host is looked up there by global task ID; it does not go through the owner's workspace route. A prefix no registered host claims cannot be routed, so GC makes no remote call for it, even when a stored mirror carries that prefix.

| Result | Meaning |
|---|---|
| `skipped:task_prefix_unroutable` | No registered host claims the task's prefix, so GC cannot choose a host and makes no remote call. |
| `skipped:task_unresolved` | The task is missing. |
| `skipped:owner_unreachable` | The task's authoritative host is unreachable. |
| `skipped:no_owner_route` | The matching owner or host is known, but this checkout cannot resolve a route to ask it. |

The last two appear in the run's `reap` output. GC reclaims a worktree only when its claim was accepted and settled, or every task it serves is `done`, `rejected` or `archived` in its authoritative store.

A task parked in `someday` is the other case. Its worktree goes once the task has stayed parked for the fixed 336 hours (14 days), counted from the latest move into `someday` in task history and not from the run's end. If history cannot supply that date, GC uses the task's last-update timestamp (`updated_at`) instead. A replica reads the task fields and history from the task's holder. Even then the worktree stays while a worker is live or undecidable, while the claim is not settled with its owner, or while a Git worktree lock holds it. A clean worktree also needs its run branch's commits to survive the branch's deletion, or it stays as `skipped:unpublished_commits`. A dirty worktree is removed only by the scheduled sweep, after the recoverability check in the next section. A recent effective timestamp keeps the worktree as `skipped:parked_too_recent`; `skipped:parked_age_unknown` applies only when neither task history nor `updated_at` supplies a usable timestamp. The policy and its parked skip reasons are in [worktrees of parked tasks](RB-24-worktree-reclaim.md#worktrees-of-parked-tasks); the operator view is in [parked worktrees](../config/13-operations.md#parked-worktrees).

### How GC protects a failed candidate

A failed leaf keeps its uncommitted candidate in its worktree. Once its task
is settled, a full sweep removes an ordinary dirty worktree only after
confirming the candidate is recoverable from the carry ref, the published
branch or a rescue patch. GC writes and verifies the patch first, pinning its
base on a local ref so an unpublished HEAD survives branch deletion. An
interrupted rebase uses a separate `rebase_ref` under
`refs/orbit/rebase-recovery/`, preserving working files, index stages and the
original branch tip instead of using those ordinary recovery sources. See
[dirty worktrees of settled tasks](RB-24-worktree-reclaim.md#dirty-worktrees-of-settled-tasks).

Full sweeps reclaim declared in-tree build output from each kept terminal
worktree, except a kept interrupted rebase, whose output stays with its
checkout. For output-only reclamation from one interrupted rebase, preview
eligible declared paths for its run with `--run <id>`:

```bash
orbit gc worktrees --reclaim --run <id>
```

Without `--run`, the command considers all eligible terminal worktrees and
eligible host validation targets in the workspace. Review the preview, then add
`--confirm` to apply the output-only reclamation for the same run while keeping
the checkout and rebase state (`--target-only` is an alias for `--reclaim`):

```bash
orbit gc worktrees --reclaim --run <id> --confirm
```

See [RB-24](RB-24-worktree-reclaim.md#interrupted-rebases) for the full
interrupted-rebase GC behavior.
`orbit run show <gc-run>` lists every kept worktree with its reason and
`retained_bytes`.

### How GC reclaims host validation output

A claimed leaf's required validation builds its host validation output outside the leaf's worktree, under the primary checkout owning the replica's Git common directory. If the replica checkout is a linked worktree, that is the primary clone it was added from. See [host validation output](RB-24-worktree-reclaim.md#host-validation-output).

Replica GC attributes each target to the leaf run whose worktree path hashes to its name, using the follower's own run records. Once that run is terminal with no live worker, the target goes with the leaf's worktree: in the sweep that reaps it, or in a later sweep after the worktree is gone.

After a settled claim, the drain's next pass also gives it back with the leaf's `target/`, unless `worktree.reclaim` is empty and the worktree remains. An unscoped `orbit gc worktrees` reports a row for every target it examines.

| Retained target result | Meaning |
|---|---|
| `skipped:run_not_terminal` | The leaf is running. |
| `skipped:host_target_in_use` | A lease is held. |
| `skipped:unattributed_host_target` | No follower record derives the target. |

## Replica store GC

The follower's host store is separate from the owner's. Command audit, resource history, run audit, and terminal run state for replicated workspaces live in the follower's `~/.orbit/orbit.db`. The owner's `store-gc-<workspace>` routine never opens that file. On a follower-only host every checkout is a replica, so the store stays untrimmed until a replica schedules `store_gc_pipeline` for itself.

The routine is seeded disabled, as on an owner checkout. Review the plans before enabling it on the follower:

```bash
orbit gc audit --json --workspace <replica-workspace>
orbit gc runs --json --workspace <replica-workspace>
orbit gc journal --json --workspace <replica-workspace>
```

Enable it with `orbit_routine_control` (`action: toggle`) or the dashboard's Operations routines panel, or set `enabled: true` in the replica checkout's `.orbit/routines/store_gc.yaml`. Then confirm it is armed:

```bash
orbit routine list --workspace <replica-workspace>
```

### What store GC deletes

The run applies all three plans against the local store. It deletes:

- Command-audit rows and per-minute resource history past their windows. These tables are host-wide on this machine.
- This workspace's run-audit rows, and run-audit rows and terminal run state whose workspace ID is no longer registered.
- Audit blobs nothing still names, and pipeline state of terminal runs older than `retention.runs_days`.
- Applied task commit journal rows older than 14 days, keeping each task's newest applied row.
- Old admission and backlog forecasts, subject to retention exceptions. See [store retention](RB-17-state-and-backup.md#runs-sweep) for the windows and retained rows.

Another registered workspace keeps its own window. Run rows and steps stay, and nothing is vacuumed. The activity does not call the owner or write its coordination store. Enabling it on the owner is unchanged: that routine still prunes only the owner's store, plus unregistered IDs in that same file.

One enabled replica routine is enough for the host-wide tables and unregistered workspace IDs. Each replicated workspace still needs its own routine, or a pass from that workspace, before its run audit and run state are pruned. A delivery- or state-triggered copy of the job stays owner work and is listed `owner-only`.

---
id: RB-40-replica-cleanup
type: runbook
summary: Clean up after a distributed drain: reconcile leftover epic, child, review and reservation state, retire the ship-sweep routine, and garbage-collect replica worktrees and the replica store.
reader: "an operator with leftover epic state, a retired ship-sweep routine, or a follower whose worktrees or store keep growing"
question: "how do I reconcile leftover state and keep a replica host clean?"
tags: [operations, distributed-drain, multi-host, cleanup]
paths: ["crates/orbit-core/src/unit/distributed/**"]
related_features: [distributed-drain, host-registry]
related_artifacts: []
last_validated: 2026-11-29
---

# Clean Up Leftover State and Replica Hosts

Use this runbook to reconcile leftover epic, child, review and reservation state, and to keep a follower's replica worktrees and store from growing. Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) first; a replica is registered in [owner and follower setup](./RB-35-distributed-drain-setup.md#2-re-register-the-demoted-checkout-as-a-replica).

## Migration recipe: leftover epic, child, review, and reservations

Epic execution is retired. Hierarchy remains for reading; admission ignores
the `epic` tag except for roots that declared **no** own `context_files` while
a descendant did. Those inherited-only roots are withheld until an operator
supplies own context or retires them. Do not guess the union.

There is no public `epic retirement` command. Gather the reconciliation evidence
manually using standard inspection commands:

```bash
orbit run history -j epic_pipeline --limit 50
orbit run history --limit 50
orbit task list --tag epic
orbit task show <task-id> --fields status,context_files,job_run_id,job_run_machine
orbit task locks list
orbit doctor
```

Refuse to treat the workspace as migrated while any of these remain
unreconciled, **regardless of the root's status** (a root in `review` can
still have a live completion step):

| Leftover | What to do |
|---|---|
| Non-terminal `epic_pipeline` run | Wait, cancel with evidence, or finish it; do not delete the run row |
| Active child/family run | Inspect on its host; stop or complete it; do not ship the root as a leaf beside it |
| Uncertain landing (failed/interrupted family run, or a missing recorded run) | Reconcile the branch/PR/local ref before reassignment |
| Active reservation naming an epic-family task | Release only when the owning run is terminal and no newer claim holds it: `orbit task locks list`, then operator `orbit task locks release <reservation-id> --confirm` |
| Inherited-only epic root | Copy descendant selectors you can prove from `orbit task show`, or restore pruned declarations from history; never invent files |
| Historical epic worktrees | Let GC reap them; keep decoding until `orbit doctor` / worktree GC shows they are gone |

Failed-run triage is also retired. A failed claimed or family run parks the
task in `blocked` with `job_run_machine`. Re-backlog is a deliberate
`orbit task update --status backlog`, made by whoever inspected the evidence.

## Retired ship-sweep

The `ship_sweep` routine, its `workspace_ship_pipeline` job, `orbit run
ship-sweep`, and `workflow.auto_ship` were removed. Owner-side dispatch is an
`orbit run auto` drain or an explicit `orbit run ship`; follower dispatch is a
pull drain. A workspace that still holds a `ship_sweep` routine loads it,
reports it retired, and never fires it; `orbit workspace sync` retires the
seeded copy. A config that still sets `workflow.auto_ship` loads with the
ordinary unknown-key warning. Do not enable a dark routine to "turn on" distributed
drain.

```bash
orbit routine list   # a leftover ship_sweep routine shows as retired
```

## Replica worktree GC

On the owner, delivery removes a task worktree once the run lands, and the
owner's `worktree-gc-<workspace>` routine is the hourly backstop. A follower's
claimed-leaf worktrees live in its replica checkout, which no owner process
touches, so the replica schedules its own GC on its host clock. That routine
and the replica's store-gc routine are the only ones a replica fires. Its ship
sweep, task pilot, CI and Dependabot sweeps and its auto-tasks stay owner
work: `orbit routine list` shows them as `owner-only` with the owner machine
named, a toggle or pause is refused, and the sweep reports them `skipped` with
an `owner_only_in_replica:` reason. The auto-task panel marks toggle and
manual mint unavailable and names the owner; replica task minting remains
refused. A delivery- or state-triggered routine stays owner work even when it
targets one of those two jobs.

Enable the replica's GC on the follower as an operator, with
`orbit_routine_control` (`action: toggle`) or the dashboard's Operations
routines panel. You can also set `enabled: true` in the replica checkout's
`.orbit/routines/worktree_gc.yaml`. Then confirm it is armed:

```bash
orbit routine list --workspace <replica-workspace>
orbit clock status
```

GC reads historical tasks carrying this machine's prefix from the local store.
It asks the owner only for the owner's prefix, through the run's claim route or
the replica's registered workspace. Existing admissions identify the owner's
prefix; before any pull, GC uses a single foreign prefix in this workspace's
stored task ids. Multiple foreign prefixes without admissions are ambiguous.
Other or ambiguous prefixes stay `skipped:task_prefix_unroutable` without an
owner call, and missing tasks stay `skipped:task_unresolved`. GC reclaims a
worktree only when its claim was accepted and settled or every task is settled
in its authoritative store. A worktree
whose owner is unreachable or unrouted stays, reported as
`skipped:owner_unreachable` or `skipped:no_owner_route` in the run's `reap`
output. A failed leaf keeps its uncommitted candidate in its worktree. Once its
task is settled, GC removes that worktree after it confirms the candidate is
recoverable: from the carry ref, from the published branch, or from a rescue
patch that GC writes and verifies first, pinning that patch's base on a local
ref so an unpublished HEAD survives branch deletion
([worktree-reclaim.md](RB-24-worktree-reclaim.md#dirty-worktrees-of-settled-tasks)).
Each kept worktree's declared build output is reclaimed on every sweep, and
`orbit run show <gc-run>` lists every kept worktree with its reason and
`retained_bytes`.

A claimed leaf's required validation builds its host validation output outside
the leaf's worktree, under the primary checkout that owns the replica's Git
common directory. When the replica checkout is itself a linked worktree, that
is the primary clone it was added from
([worktree-reclaim.md](RB-24-worktree-reclaim.md#host-validation-output)). The
replica's GC attributes each such target to the leaf run whose worktree path
hashes to its name, from the follower's own run records. Once that run is
terminal with no live worker, the target goes with the leaf's worktree: in the
sweep that reaps it, or in a later one after the worktree is gone. After a
settled claim, the drain's next pass also gives it back with the leaf's
`target/`, unless `worktree.reclaim` is empty and the worktree remains. A
running leaf keeps it as `skipped:run_not_terminal` and a held lease keeps
it as `skipped:host_target_in_use`. A target no follower record derives stays
as `skipped:unattributed_host_target`. An unscoped `orbit gc worktrees`
reports a row for every target it examines.

## Replica store GC

The follower's host store is not the owner's. Command audit, resource history,
and the run audit and terminal run state of the workspaces it replicates live
in the follower's own `~/.orbit/orbit.db`. The owner's `store-gc-<workspace>`
routine never opens that file. On a follower-only host every checkout is a
replica, so the store stays untrimmed until a replica schedules
`store_gc_pipeline` for itself.

That routine is seeded disabled, the same as on an owner checkout. Review the
plans, then enable it on the follower:

```bash
orbit gc audit --json --workspace <replica-workspace>
orbit gc runs --json --workspace <replica-workspace>
```

Enable it with `orbit_routine_control` (`action: toggle`) or the dashboard's
Operations routines panel, or set `enabled: true` in the replica checkout's
`.orbit/routines/store_gc.yaml`. Then confirm it is armed:

```bash
orbit routine list --workspace <replica-workspace>
```

The run applies both plans against the local store. It deletes command-audit
rows and per-minute resource history past their windows (those tables are
host-wide on this machine), this workspace's run-audit rows, run-audit rows
and terminal run state whose workspace id is no longer registered, the audit
blobs nothing still names, and the pipeline state of terminal runs older than
`retention.runs_days`. Another registered workspace keeps its own window. Run
rows and steps stay, and nothing is vacuumed. The activity does not call the
owner and does not write the owner's coordination store. Enabling it on the
owner is unchanged: that routine still prunes only the owner's store, plus
unregistered ids in that same file.

One enabled replica routine is enough for the host-wide tables and for
unregistered workspace ids. Each replicated workspace still needs its own
routine, or a pass from that workspace, before its run audit and run state
are pruned. A delivery- or state-triggered copy of the job stays owner work
and is listed `owner-only`.

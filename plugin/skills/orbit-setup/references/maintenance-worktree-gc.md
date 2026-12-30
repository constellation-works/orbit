# Maintenance: worktree garbage collection

## Contents

- [Worktree garbage collection](#worktree-garbage-collection)
  - [Workspace scratch](#workspace-scratch)

## Worktree garbage collection

Implementation pipelines create worktrees; deterministic collection or filing
jobs need not. Under the default seeding policy a fresh workspace seeds the
`worktree-gc` routine enabled for hourly collection, but automatic reclamation
needs the host's Orbit scheduler clock installed and enabled
([automation-scheduler.md](automation-scheduler.md)).

Without it, a workspace shipping on a schedule accumulates worktrees until the
disk fills. **Make sure the host clock is running before, not after, scheduling
ship traffic.**

```bash
orbit gc worktrees                          # report only — the default is non-destructive
orbit gc worktrees --estimate-bytes         # dry-run plus a recursive byte estimate
orbit gc worktrees --confirm                # actually remove
orbit gc worktrees --older-than-hours 24    # leave recent runs alone
orbit gc worktrees --run <run_id>           # restrict to one run
orbit gc worktrees --target-only            # report only each worktree's target/ build output
orbit gc worktrees --target-only --confirm  # delete target/ and keep the checkout
```

Collection reaps only worktrees whose task settled to `done`, `rejected` or
`archived`, or was parked in `someday` for 336 hours (14 days) from the status
change. A parked worktree also stays while its worker or claim is live, while
Git holds it locked, or while its run branch has commits on no published ref
and in no rescue patch (`skipped:unpublished_commits`). Live work's worktree is
never a candidate.

An ordinary dirty worktree (`skipped:dirty_rescue_candidate`) stays unless the
scheduled `worktree_gc_pipeline` can recover it from a matching carry ref or
published branch on `origin`, or a verified patch under
`.orbit/state/rescue/worktree-gc/`.

Interrupted rebases use a separate
`rebase_ref` under `refs/orbit/rebase-recovery/` to preserve working files,
index stages, the original branch tip and any edits `rebase --autostash` put
aside. A worktree whose put-aside edits are not proven saved stays
(`skipped:autostash_unsaved`); `detail` says why.

A worktree stopped in `merge --autostash` also stays, its commit saved under
`refs/orbit/autostash/`; so is any such commit of a worktree kept for another
reason, such as a Git lock. For a checkout deleted by hand, a sweep saves the
put-aside edits there (`saved_autostash`) or locks the entry against pruning.

The patch's base commit is pinned at
`refs/orbit/rescue/worktree-gc/<run>-<tree>` until a deleting sweep sees the
patch file is gone. `recovery` in the report names the source. Kept terminal
worktrees report `retained_bytes`; `orbit run show <gc-run>` lists them with
reasons.

Details: [worktree reclaim
runbook](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-24-worktree-reclaim.md).
Run the report a few times before relying on scheduled reclamation.

### Workspace scratch

The same `worktree_gc_pipeline` run prunes the checkout's `.orbit/tmp`
(`ORBIT_SCRATCH_DIR`), where operators and `orbit.task.artifact` action `put`
callers stage evidence, build output and CodeQL databases. Artifacts are copied
into the task store, so staged files are disposable once attached.

A top-level entry is removed when the **newest mtime anywhere inside it** is
older than `scratch_older_than_hours` (default `24`), so a just-staged file is
never at risk. Override for one run:

```bash
orbit run job worktree_gc_pipeline --wait --input scratch_older_than_hours=72
orbit run job worktree_gc_pipeline --wait --input scratch_older_than_hours=0   # everything not in use
```

For a workspace default, edit `scratch_older_than_hours` in
`worktree_gc_pipeline.yaml` under `.orbit/resources/jobs/`; for a host-wide default, edit
the shipped job at `~/.orbit/resources/jobs/worktree_gc_pipeline.yaml` (local
edits there are preserved, not refreshed from upstream). A run scoped to one
run id (`target_run_id`) leaves scratch alone.

Symlinks are removed as links, never followed out of `.orbit/tmp`. GC skips,
with a reason, any entry a live process holds open, uses as its working
directory or executes (from `/proc` on Linux, `lsof` on macOS; best effort, so
other users' processes are invisible), or whose path a pending, running or
retrying run's record or saved pipeline state names; retrying runs keep scratch
between attempts.

If the run inventory or required saved state cannot be read, the sweep fails
before deleting anything. A failed removal skips that entry and the sweep
continues.

`orbit run show <run> --json` reports under the `reap` step's `scratch` object,
beside the worktree figures: `bytes_reclaimed`, `entries_removed`,
`entries_skipped` (each in `entries` with its `reason`) and `entries_kept`. To
empty the directory by hand regardless of age, use `orbit gc tmp --confirm`;
without `--confirm` it only reports, and it refuses while job runs are active.

On a replica checkout (pulling work from an owner on another machine), new
claimed tasks live on the owner; historical tasks with this machine's prefix
stay local. A claimed leaf whose handoff the owner accepted and whose claim this
follower settled needs no task answer: the owner holds its delivery, so its
worktree is collected and `detail` names the settled claim.

For other worktrees, GC reads tasks with this machine's prefix from its local
store. Every other prefix is resolved through the host registry's task-prefix
table, which names the prefix's holder: GC never infers the holder from
mirrored task prefixes, and no pull is needed first to identify a host.

A prefix the registry maps to the owner is asked through the owner's workspace
route — the run's claim admission destination first, else this checkout's
registered workspace on the owner. The claim admission only chooses the
workspace selector after the registry already identified the holder as the
owner.

A prefix mapped to another registered host is asked on that host by global
task ID, outside the owner's workspace route. Multiple foreign mirrors are
fine: each prefix resolves independently.

A prefix no registered host claims keeps the worktree as
`skipped:task_prefix_unroutable`, with no remote call — even when a stored
mirror carries that prefix. Missing local or holder tasks stay
`skipped:task_unresolved`. Holder lookups use that host's tool surface (hosts
registered with `orbit host add`).

A transport failure keeps the worktree as `skipped:owner_unreachable`, error in
`detail`; rerun GC once the owner answers. `skipped:no_owner_route` means no
route to ask at all (no `orbit host add` entry for the owner, or the checkout is
not a registered workspace); `detail` says which.

A status lookup failing without a transport error is
`skipped:owner_lookup_failed`, reason in `detail`; it does not establish the
owner is down. The pull drain also reclaims each settled leaf's `target/` on its
next pass, so follower disk does not depend on this schedule.

A deleting sweep first restores owner access to read-only or unsearchable
directories inside the worktree (a test fixture can leave one), without
following symlinks, so the tree can be measured and deleted whole.

A selected worktree that still cannot be removed is reported as
`failed:<error>` and the sweep continues; the command exits 0 and the scheduled
run succeeds. Output counts `failed` apart from `removed`, `reclaimed`
(rebuildable output freed, not a whole worktree) and `kept`, and
`orbit run show <gc-run>` prints a `Failed worktree:` line with each path and
error. A dry run checks only the selection.

A directory under the worktree root that Git does not list as a worktree is
never removed (`skipped:not_registered_worktree`), unless it is the leftover of
a removal that failed partway: its `.git` link is missing or names a vanished
administrative directory, and it maps to a terminal run with no live worker
whose tasks are settled. GC then removes it as `removed`, reason in `detail`.

For any other such directory, `detail` gives the remedy: `git worktree repair
<path>` if it was moved, otherwise inspect it and delete it by hand once nothing
in it is needed.

`--target-only` (alias of `--reclaim`) reclaims the declared `worktree.reclaim`
paths, by default `target`, `.orbit/tmp/*-target` and `base-wt` under `.orbit/tmp/`,
which hold most of a worktree's size. It deletes only those paths and keeps the
checkout, uncommitted changes included, so a failed or blocked run can still be
rescued. It needs a terminal run with no live recorded worker, not a settled
task.

A running run is never touched, and a path holding anything Git tracks is kept
(`skipped:tracked_content`). A full scheduled sweep reclaims declared output
from each kept terminal worktree, except a kept interrupted rebase, whose
in-tree output stays with the checkout. Explicit `--reclaim` (alias
`--target-only`) is output-only and still reclaims eligible declared paths from
an interrupted-rebase worktree while keeping its checkout. `bytes_reclaimed` is
the size of the removed paths.

`worktree.reclaim_below_free_mib` adds admission-time reclamation: unset by
default, or a non-negative integer MiB (`u64`; `0` never triggers). While free
space beneath the state directory is below it, admission reclaims the declared
`worktree.reclaim` paths from the oldest terminal worktrees first, keeping
checkouts and protecting active runs.

Read the effective mark with `orbit config show --all`. Preview eligible output
with `orbit gc worktrees --reclaim --dry-run --estimate-bytes` (GC eligibility,
not a forced low-space admission). Actual admission reclamation records a
`worktree.reclaim` audit event with reclaimed bytes. Setting and limits:
[Configuration](configuration-settings-workflow.md#common-settings).

With `workflow.validation_env.build_output_env` configured, required validation
binds the workspace's output variables to host-owned output under
`.orbit/state/host-validation-targets/`, outside the checkout. Native Linux and
macOS collectors keep the same layout and lineage for historical output; an
empty mapping allocates nothing and never deletes old output. Other platforms
retain configured output for operator maintenance.

Darwin uses readable no-follow directory handles and `fchmod` on held
descriptors; unreadable directories or unprovable identities refuse reclamation
rather than relaxing permissions for measurement.

GC attributes each target to the runs whose recorded worktree path it was built
for, and reclaims it once they are terminal with no live worker and the checkout
is gone (or its kept output is being reclaimed).

A scratch checkout's target (base rerun, host evidence, recovery) is reclaimed
only through its base-cache lock or lease record, while GC holds that lock; a
held lock reports `skipped:host_target_in_use`. Targets with no such record stay
`skipped:unattributed_host_target`. The worktree-GC routine and pipeline use the
same collector.

Platform support does not authorize production deletion, resume paused routines
or change schedules; validate disposable native fixtures and get the required
review before rollout. Byte reports measure logical output, not physical disk
headroom.

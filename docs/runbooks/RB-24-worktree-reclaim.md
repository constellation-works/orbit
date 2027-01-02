---
id: RB-24-worktree-reclaim
type: runbook
summary: Reclaim declared rebuildable outputs from kept terminal run worktrees and their host validation output.
reader: "an operator reclaiming disk space from kept terminal run worktrees and host validation output"
question: "how do I safely reclaim output from kept worktrees, and what does worktree GC delete or keep?"
tags: [disk, worktree, gc]
paths: ["crates/orbit-engine/src/executor/automation/vcs/worktree/", "crates/orbit-engine/src/executor/automation/vcs/cleanup.rs", "crates/orbit-core/src/app/gc/"]
last_validated: 2026-10-19
created_date: 2026-10-09
---

# Reclaim kept worktree output

Preview and delete declared rebuildable build output from kept terminal run worktrees and host validation directories with `orbit gc worktrees --reclaim`, starting with a dry run. Use this runbook when `orbit doctor` warns of more than 10 GiB of reclaimable output, or to check what worktree garbage collection deletes or keeps.

```bash
orbit gc worktrees --reclaim
```

**On this page**

- [Preview and reclaim kept worktree output](#preview-and-reclaim-kept-worktree-output)
- [Configure reclaimable paths and disk thresholds](#configure-reclaimable-paths-and-disk-thresholds)
- [How scheduled and admission reclamation work](#how-scheduled-and-admission-reclamation-work)
- [Safety gates before any deletion](#safety-gates-before-any-deletion)
- [Host validation output](#host-validation-output)
- [Dirty worktrees of settled tasks](#dirty-worktrees-of-settled-tasks)
- [Worktrees of parked tasks](#worktrees-of-parked-tasks)
- [Relocated removal leftovers](#relocated-removal-leftovers)

## Preview and reclaim kept worktree output

A **worktree** is a linked Git checkout Orbit creates for a job run. A **terminal run** is a finished run (succeeded, failed, cancelled or blocked) with no live worker.

1. Preview without deleting (`--reclaim` without `--confirm`, or with `--dry-run`). It reports paths, matching patterns and file-size bytes.

   ```bash
   orbit gc worktrees --reclaim
   ```

2. Narrow a manual pass with `--run <id>` or `--older-than-hours <hours>` if needed. `--target-only` remains an alias for `--reclaim`.

   Overlapping patterns count each removed path once, against the first matching pattern. `orbit doctor` warns when kept worktrees and [host validation output](#host-validation-output) hold more than 10 GiB of reclaimable output and names this command.

3. Review the dry-run paths carefully before deleting.

   **Warning:** `--confirm` permanently deletes every matched path in kept terminal run worktrees and eligible host validation targets. Any evidence under `.orbit/tmp` that matches a `worktree.reclaim` pattern is deleted too.

4. Apply reclamation with `--confirm`. It is governed and requires the `operator` or `runner` capability; from a shell with no terminal, prefix `ORBIT_OPERATOR=1` as `orbit doctor` prints.

   ```bash
   orbit gc worktrees --reclaim --confirm
   ```

   Run branches, candidate commits, tracked files and unmatched evidence under `.orbit/tmp` stay. Resume rebuilds removed output.

## Configure reclaimable paths and disk thresholds

**Warning:** Only declare caches and build output in `worktree.reclaim`. Any evidence matching a declaration is reclaimable and will be deleted by manual, scheduled or admission reclamation.

Declare rebuildable output in the owner's workspace `.orbit/config.toml`:

```toml
[worktree]
reclaim = ["target", "node_modules", "website/node_modules", ".orbit/tmp/*target*", ".orbit/tmp/codeql-*", ".orbit/tmp/ci-fast-base"]
# Optional: reclaim during admission when the state filesystem is below 30 GiB.
reclaim_below_free_mib = 30720
```

The default `reclaim` list is `["target", ".orbit/tmp/*-target", ".orbit/tmp/base-wt"]` — Cargo output plus build directories and base checkouts agents leave under run scratch.

An explicit list replaces the earlier layer's list; `[]` disables reclamation. `reclaim_below_free_mib` is unset by default.

### Glob rules for `worktree.reclaim`

- Globs are relative to the worktree root; use forward slashes on every platform.
- `*` matches within one path component.
- `**` as a whole component matches zero or more components, including hidden directories.
- Other admitted characters are literal.
- Config load refuses backslashes, colons, NUL bytes, absolute paths, parent components, empty or dot components, and patterns matching the worktree root.

## How scheduled and admission reclamation work

The scheduled `worktree_gc_pipeline` performs a full sweep, reclaiming declared
output from every retained terminal worktree, including failed, blocked and
review candidates, except a kept interrupted rebase. Its in-tree output stays
with the checkout while that rebase worktree is retained. To reclaim only
declared output from one kept interrupted rebase while keeping its checkout and
rebase state, use the run-scoped preview and confirmation commands in
[Interrupted rebases](#interrupted-rebases). The age floor applies only to
whole-worktree removal; other retained terminal output can be reclaimed
immediately.

When `reclaim_below_free_mib` is set, actual admission checks free space beneath the state directory and visits oldest terminal worktrees with declared output first, stopping once the threshold is met.

Runs without matching output are skipped before collection and Git queries, even if free space remains low across admissions. The next admission checks for newly created output again.

Reclamation is best effort: a failure is reported and later passes can retry. Active runs, including another active run sharing a checkout, are protected.

### Failed removals

A worktree GC selects but cannot inspect or remove is reported as `failed:<error>` beside its path, and the sweep continues with the others. The command still exits 0 and the scheduled run still succeeds, so read the counts:

- `orbit gc worktrees` ends with `removed=`, `reclaimed=` (`would_remove=` and `would_reclaim=` in a dry run), `kept=` and `failed=`; JSON output and the `reap` step carry `removed`, `reclaimed`, `kept` and `failed`. `reclaimed` counts reports whose action is `reclaimed` or `would_reclaim`, and those are not counted as kept.
- `orbit run show <gc-run>` counts them too and prints one `Failed worktree:` line with the path and error for each.

A dry run checks only which worktrees are selected, so a removal it lists can still fail with `--confirm`. Before measuring and removing a selected directory, a deleting sweep restores the owner's read, write and search access to the directories inside it, without following symlinks.

## Safety gates before any deletion

Every deletion must pass all of these gates:

- The run is terminal, the checkout is a Git-registered real worktree, and no recorded worker is live or undecidable.
- Each matched path resolves strictly inside the worktree, with no symlink at the path or any ancestor beneath the worktree.
- Git reports ignored or untracked content, and no tracked file lies at or beneath the match.
- Git metadata is protected.
- Symlinks inside a matched directory are unlinked during recursive removal rather than followed.

Run branches, candidate commits, tracked files and unmatched evidence under `.orbit/tmp` stay. Resume applies the preserved candidate and rebuilds removed output.

### Why GC never runs checkout cleanup commands

Collection runs with host authority over agent-written checkouts and never runs a cleanup command. `cargo clean` can honor a checkout's `build.target-dir` pointing outside the checkout, and `make clean` or npm scripts can execute agent-written code.

Declared paths let Orbit check confinement and Git content before deletion without giving the checkout a host command execution path.

## Host validation output

Workspaces opt into managed host output through `workflow.validation_env.build_output_env` ([contract](../config/05-workflow-validation.md#workspace-build-output)). Required validation and host evidence then build into `<primary-repository>/.orbit/state/host-validation-targets/<sha256(canonical-checkout)>`, outside the checkout ([host build isolation](RB-05-compiler-cache.md#host-validation-builds-apart)).

The descriptor-bound collector runs on native Linux and macOS. The layout and canonical source keys stay compatible with historical implicit Cargo output; disabling bindings does not orphan or erase old output, leases or cache locks. Other platforms use the same isolation layout but retain output for operator maintenance, because the collector is unsupported there.

### Attribution and primary-checkout scope

Removing a run's worktree does not remove its host validation target. Each sweep re-derives every recorded run's worktree path using the runner's own rule (resolved managed worktree root plus worktree name) and hashes it.

A target is attributed only to the runs whose path produces its name, even when the worktree is already gone. The directory name alone never attributes it.

GC inventories the targets directory its runs build into: the primary checkout owning the workspace's Git common directory. For a workspace that is itself a linked worktree (such as a replica checkout from `git worktree add`), this is the primary clone's directory, not the workspace's own.

An unscoped sweep reports a row for every target there; any target this workspace's records do not derive (including another workspace's) stays `skipped:unattributed_host_target`. A `--run` sweep reports only that run's targets.

### When a run-attributed target is reclaimed

An attributed target is reclaimed (`would_reclaim`, then `reclaimed` with `--confirm`) when every run mapping its checkout is terminal with no live or undecidable recorded worker, and either:

- its checkout is gone, or this sweep removes or would remove it; or
- its checkout is kept, and the sweep reclaims kept output (`--reclaim`, the scheduled pipeline, or admission) with a non-empty `worktree.reclaim`.

`--older-than-hours` applies as for worktrees, except when the sweep reclaims kept output. Admission's prefilter also selects terminal runs with an attributed host target, reclaiming them oldest first. Sources, branches, refs, task artifacts, logs and other caches are never touched, and `detail` names the checkout each attributed target was built for.

### Detached scratch targets (base reruns, host evidence and recovery)

Base reruns, host-evidence and recovery checkouts are detached scratch checkouts that no run record names, removed after use. Their targets are attributed only through a durable record of what built them, and reclaimed only while GC holds the lock users hold while building there:

- `base-rerun`: runs under its base-result cache lock, `<git-common-dir>/orbit-baseline/<key>.lock`, which outlives the run and names the scratch checkout `orbit-baseline-<key>` whose path GC hashes.
- `host-evidence` and `recovery` (review-reconciliation): hold a lease at `.orbit/state/host-validation-leases/<target>.lock` beside a lineage record `<target>.json` naming the kind and canonical source checkout. The record is written before the target exists, and GC accepts it only when that source hashes to the target's name.

A dry run takes no lock and reports `skipped:host_target_in_use` when the lock records a holder, or `would_reclaim` with `bytes_reclaimed` otherwise.

A deleting sweep takes the lock without waiting. If a user holds it, the target stays `skipped:host_target_in_use`. If GC acquires it, GC holds it until removal finishes with the same no-follow checks, so no user can start meanwhile.

A reclaimed lease's record is retired; lock files are kept. `--older-than-hours` compares against the lock file's last change, updated on every acquire and release, and `detail` names the type and source checkout.

### Host target statuses

| Reported action | Meaning |
|---|---|
| `would_reclaim` / `reclaimed` | Eligible attributed target reported by dry-run or deleted with `--confirm`. |
| `skipped:source_retained` | Plain sweep kept output whose checkout is still retained. |
| `skipped:run_not_terminal` | Mapped run is still active; target is not measured. |
| `skipped:worker_alive` | Mapped run has a live or undecidable worker; target is not measured. |
| `skipped:host_target_in_use` | Scratch target lock is currently held by a builder. |
| `skipped:unattributed_host_target` | No run record, cache lock or lease derives it (including pre-record scratch targets). `--estimate-bytes` reports `retained_bytes`. |
| `skipped:not_a_real_directory` | Target is a symlink or file, never followed. |
| `failed:` | Substitution, permission/ACL refusal, unreadable directory or measurement failure; reports zero reclaimed bytes. |

### Descriptor-bound deletion safety and byte counts

GC opens the targets directory from `/` one component at a time without following symlinks, and classifies, measures and removes each target through that open handle, never by path again.

Before deletion, GC checks that the targets directory is still at its path and the target is the same directory (device and inode) it measured. Owner access is restored and entries are unlinked through each directory's handle, so a substituted component cannot redirect a permission change or delete outside the target. A substituted target fails as `failed:` and stays untouched. Symlinks inside are unlinked, not followed.

- **Linux:** holds directories with `O_PATH` and restores access through its held `/proc/self/fd` inode.
- **macOS:** opens readable directories with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` and restores owner access with `fchmod` on that descriptor, never via a checked path or `/dev/fd`.

Unreadable or unsearchable directories, ACL refusals, identity changes and measurement failures refuse reclamation (`failed:` with zero reclaimed bytes); GC never relaxes permissions to make measurement pass.

The byte count is measured logical entry size, including directory entries, not physical disk space or APFS headroom. A failure after partial removal reports zero rather than claiming a completed reclamation.

### Operational boundaries

The existing `worktree_gc_pipeline` and worktree-GC routine use this collector; no additional cleanup routine is needed. Native fixture coverage exercises dry-run, explicit confirmation, routine dispatch and a repeated routine pass, retaining active, kept-source, unattributed and leased output.

Support does not authorize production cleanup or change a paused routine, retention floor or schedule. Use action-time operator approval for production maintenance. Validate and review native platform evidence before rollout; fixture results establish behavior, not reclaimed production capacity.

## Dirty worktrees of settled tasks

A failed claimed leaf (a follower's claimed task run) keeps its uncommitted candidate in its worktree.

**Warning:** Manual `orbit gc worktrees --confirm` and delivery cleanup keep every dirty worktree. Only the scheduled `worktree_gc_pipeline` removes one, and only after verifying that the candidate is recoverable elsewhere.

### Gates and candidate snapshot

The scheduled pipeline removes a dirty worktree only when all of these hold:

- the run is terminal, older than the age floor, and has no live or undecidable worker;
- every task it serves is `done`, `rejected` or `archived` (or its claim is settled); and
- the candidate is recoverable elsewhere.

The candidate is every tracked change and every untracked path Git does not ignore, snapshotted as one tree through a scratch index without modifying the worktree's own index or files.

For an ordinary dirty checkout, if a staged path differs from the working candidate, GC keeps the checkout with a refusal reason because one tree cannot preserve both versions. This check applies even when a published ref holds the working candidate. Staged paths matching the candidate stay rescuable alongside ordinary unstaged edits. Interrupted rebases use a separate recovery described below.

### Recovery sources checked in order

For ordinary dirty worktrees, GC checks three recovery sources in order:

1. `carry_ref`: the run's durable carry ref on `origin` (`refs/orbit/candidates/<task>/<run>`), when its tree equals the snapshot.
2. `published_branch`: the run's branch on `origin`, when its tree equals the snapshot.
3. `rescue_patch`: a patch against the worktree's `HEAD`, written to `.orbit/state/rescue/worktree-gc/<run>-<tree>.patch` under the owning checkout.

For `rescue_patch`, GC verifies that the patch rebuilds the exact snapshot tree. It then points `refs/orbit/rescue/worktree-gc/<run>-<tree>` at that `HEAD` in the owning repository before removing the worktree and run branch. That ref keeps an unpublished `HEAD` — and files that commit added that the patch does not repeat — reachable after the branch is gone and Git expires reflogs.

### Interrupted rebases

A detached worktree in a rebase is eligible only when Git's rebase metadata
names a local branch and the same settlement and worker gates pass. Collection
validates rebase branch metadata (`head-name`) before running `git status`, so
malformed or missing metadata stays `skipped:branch_unknown` with a diagnostic
(including when a branch is checked out over a leftover rebase directory). A
`rebase-merge` or `rebase-apply` directory without `head-name` counts as missing
metadata, and an unfinished `git am` leaves one too. On a full
sweep, a kept interrupted rebase retains its ignored output, including while
its task remains unsettled. For output-only reclamation, pass `--run <id>` to
`orbit gc worktrees --reclaim` (`--target-only`) to preview eligible declared
paths for that run while keeping its checkout and rebase state. Without
`--run`, the command considers all eligible terminal worktrees and eligible
host validation targets in the workspace. Review the preview, then add
`--confirm` to apply the output-only reclamation for the same run:

```bash
orbit gc worktrees --reclaim --run <id>
```

```bash
orbit gc worktrees --reclaim --run <id> --confirm
```

With dirty rescue enabled, a full sweep that removes the worktree saves a
separate `rebase_ref` under `refs/orbit/rebase-recovery/`, instead of using the
ordinary dirty-worktree carry ref, published branch or rescue patch. The
recovery commit's tree contains the working files, its first two parents
retain the detached HEAD and original branch tip, and parents three through
six contain index stages 0 through 3 as trees. This preserves unmerged
versions and edits as well as the branch's unpublished commits. A dry run
reports `would_remove` without creating the ref.

Inspect the reported ref with `git show <ref>:<path>` for working content, `git show <ref>^2` for the original branch, or `git show <ref>^<stage-parent>:<path>` for an index version (parent 3 is stage 0, through parent 6 for stage 3). This is a recovery snapshot, not a resumable rebase. Keep the ref until its content is no longer needed; delete it explicitly with `git update-ref -d <ref>` when finished. If the snapshot cannot preserve the candidate or changes during collection, GC retains the worktree. In particular, an ignored path in the index keeps it: a scratch index could miss that path’s separate working version.

A rebase run with `--autostash` puts the staged and unstaged edits aside before
it starts, and records them only in a file under the rebase state directory.
Collection saves that stash commit as the recovery ref's parent 7 (and a second
one as parent 8, should both backends have left a file). To get the edits back, check out the original branch commit and apply it with its index:

```bash
git worktree add --detach <directory> '<ref>^2'
```

```bash
git -C <directory> stash apply --index '<ref>^7'
```

`skipped:autostash_unsaved` keeps a worktree whose put-aside edits are not
proven saved: the state file is not a short regular file that can be read, it
does not name a complete commit,
or the worktree is back on a branch while the file remains. `detail` says which.
For a worktree back on its branch, run `git rebase --quit` in it: Git moves the
edits to the stash list, which the repository keeps, and the next sweep can
collect the worktree.

### Interrupted merges

`git merge --autostash` records the edits it put aside only in
`MERGE_AUTOSTASH`, and `git gc` can expire that commit even while the worktree
stands. A settled worktree holding the file is kept as
`skipped:autostash_unsaved`, and a deleting sweep saves the commit under
`refs/orbit/autostash/<commit>`. Run `git merge --abort` in it to reapply the
edits, or `git merge --quit` to move them to the stash list; the next sweep can
then collect it.

### Kept worktrees

Another reason can keep a settled worktree before or after these cases: a Git
lock, a parked task's live claim, or a sweep that rescues no dirty candidate.
A deleting sweep still saves the commit of any put-aside edits under
`refs/orbit/autostash/<commit>`: each one that is valid, with the first named in
`recovery`. The action, its
reason and the lock do not change. A state file that cannot be proven saved is
named in `detail`. Restore with `git worktree add --detach <directory>
'<ref>^1'` and `git -C <directory> stash apply --index '<ref>'`.

### Checkouts deleted by hand

Only a prune run outside Orbit, such as a manual `git worktree prune`, can drop
the entry of a deleted checkout before the edits put aside by a rebase or
merge are saved. Every sweep looks for such entries first, whatever `--run`
names. Run setup, worktree removal and recovery also check for these entries
before pruning. Orbit skips the prune if it cannot inspect them.

- A deleting sweep saves each commit under `refs/orbit/autostash/<commit>` and
  reports `saved_autostash`; a dry run reports `would_save_autostash`. The
  entry can then be pruned. Restore with
  `git worktree add --detach <directory> '<ref>^1'` and
  `git -C <directory> stash apply --index '<ref>'`.
- Edits that cannot be proven saved report `skipped:autostash_unsaved`, and a
  deleting sweep locks the entry against every prune. Recover what it holds,
  then delete its `locked` file.

An entry whose `gitdir` record does not lead to a file counts as deleted too.

Collection reads these files, `gitdir`, `head-name`, `orig-head` and the lock
reason without following a link to the file, its state directory or the
worktree's Git directory, without blocking, and only when short. Each is opened
from its directory as held open, and the read is refused if the directory is
moved or replaced meanwhile. A refused read keeps the worktree or its entry. If
an entry's `gitdir` record cannot be read, Orbit logs the entry and reason and
skips `git worktree prune` for that pass instead of locking the entry; when no
put-aside files are observed there, the sweep reports `skipped:autostash_unsaved`.
A link left in place of a rebase state directory also keeps the entry of a
deleted checkout.

### Restore from a rescue patch and manage patch storage

- **Restore:** check out the `Base-Ref` named in the patch header (it points at the recorded commit) and run `git apply` on the patch.
- **Limits:** one patch is at most 16 MiB, and the rescue store holds at most 256 MiB.
- **Retention:** GC never deletes patch files. Apply or delete old patches there; while the store is full, dirty worktrees are kept.
- **Base-ref cleanup:** a deleting sweep drops a base ref whose patch file is gone, after which ordinary Git expiry can remove those objects.
- **Confinement:** a store path with a symlinked or non-directory component is refused, and GC keeps existing base refs rather than deciding from a redirected directory.

### Re-check, removal and sweep reports

The report's `recovery` names the `source`, its `location` (ref or patch file) and the `commit` (the ref's commit, or the commit the patch applies to).

Before removal, GC takes the snapshot again; for ordinary dirty worktrees it first reclaims declared output. If anything changed, it keeps the worktree. Otherwise it removes the worktree with `git worktree remove --force`; ignored files go with it, as with a clean removal.

A candidate GC cannot capture exactly (such as a nested repository or submodule changes), an ordinary candidate with distinct staged and working versions, or one whose patch exceeds a limit stays `skipped:dirty_rescue_candidate`, with `detail` giving the reason.

Each sweep reports kept terminal worktrees with `retained_bytes` (the size they still occupy). `orbit run show <gc-run>` lists them (`Kept worktree:`) with the reason alongside each rescued removal (`Rescued worktree:`). A live run's worktree is never measured.

## Worktrees of parked tasks

A run's worktree normally stays until every task it serves is `done`, `rejected` or `archived`. A task parked in `someday` stops holding it after a fixed 336 hours (two weeks), with no config key to change that age.

The age runs from the task's move into `someday`, read from task history (or its last update when history cannot be read), not from when the run finished. A long-finished run whose task was parked recently keeps its worktree as `skipped:parked_too_recent`. A replica reads that history from the task's holder. `rejected` and `archived` tasks keep immediate eligibility.

### Skip reasons for parked and settled worktrees

Both `orbit gc worktrees` and the scheduled `worktree_gc_pipeline` apply every settled-worktree gate plus these dry-run JSON statuses:

| Dry-run status | Meaning and operator action |
|---|---|
| `skipped:worker_alive` | Recorded worker is alive or undecidable. |
| `skipped:claim_live` | Claimed leaf's claim is not settled with its owner; `detail` names the claim phase. |
| `skipped:worktree_locked` | Git holds the worktree locked (`git worktree lock --reason <why>`); `detail` repeats the reason. Applies to every removal, not only parked ones. |
| `skipped:unpublished_commits` | Clean worktree whose run branch holds commits unreachable from other refs and absent on `origin`; `detail` counts them. Push the branch or move commits elsewhere. |
| `skipped:parked_too_recent` | Task entered `someday` fewer than 336 hours ago. |
| `skipped:parked_age_unknown` | Task store could not determine when the task was parked. |

Orbit takes no lease on a run worktree; a Git lock is how an operator or tool holds one. Git itself refuses to remove a locked worktree, so a lock taken after GC checks still keeps it.

Unpublished commits on a clean worktree may be the only copy of a run that committed before publication failed. Both the worktree and its branch stay until you push the branch or move its commits elsewhere.

### Clean versus dirty parked worktrees

A clean parked worktree is removed only when its branch's commits survive the branch:

- every commit is reachable from a non-run ref: the base or another local branch, a remote-tracking branch, a tag, a carry ref under `refs/orbit/candidates/` or a rescue base ref; or
- the run's carry ref or branch on `origin` contains the branch tip (then `recovery` names the ref and commit).

Other run branches (`orbit/*`) never vouch for each other. GC removes the worktree without `--force` and deletes the run branch only while it still points at the checked tip, so a commit made meanwhile keeps the branch (`removed:branch_retained`).

A dirty parked worktree follows [Dirty worktrees of settled tasks](#dirty-worktrees-of-settled-tasks). Only the scheduled pipeline removes it, after a carry ref or published branch holds its candidate or a verified rescue patch pins its `HEAD`. That keeps its commits reachable when its branch is deleted.

## Relocated removal leftovers

A full sweep also inventories `.trash-<name>-<pid>-<timestamp>` directories left by timed-out removal. That name identifies an attempt, not deletion authority. Dry-run applies the same safety checks before reporting `would_remove`.

| Leftover state | Reported status | Handling |
|---|---|---|
| Registered trash checkout | `skipped:registered_worktree` | Kept regardless of age or deleter liveness. |
| Unregistered, `.git` link resolves (even to another repo) or cannot be verified | `skipped:not_registered_worktree` | Kept; inspect and run `git worktree repair` for a moved checkout. Relative gitdir links resolve from that directory. |
| Unregistered, no `.git` link or link to absent admin dir; deleter alive within timeout | `skipped:deleter_alive` | Kept until deleter exits or removal timeout expires. |
| Same eligible directory; deleter dead or removal timeout expired | `would_remove` / removed | Eligible for raw leftover removal. |

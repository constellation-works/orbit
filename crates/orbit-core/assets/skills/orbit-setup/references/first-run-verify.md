# Setting Orbit up: verify and hand off

## Step 5 — Verify

```bash
orbit --version
orbit workspace show
orbit tool run orbit.task.list --input '{"workspace":"<workspace-id>"}'
orbit doctor
```

Run `orbit.task.list` before `orbit doctor`, unless the task registry is lost (see below).
`orbit init` and `orbit workspace init` both create the host's store database, and
`orbit workspace init` also creates its task registry.

If either file is still missing, a write-free `orbit doctor` prints a `runtime` error row.
With no task partitions (first-time setup), that row asks for `orbit task list` to create
the missing store from writable storage. If the task registry is missing while partitions
remain, it was lost: skip the listing, which recreates it empty, and follow the recovery
steps in doctor's row instead.

`orbit doctor` is the real check (config, database, disk, indexes, locks, runs).
Report its output, separating failures that affect the requested workflow from
optional capabilities not configured. Resolve relevant failures or report the
specific blocker; a passing `--version` alone is not enough.

## Step 6 — Hand off

- **First real task** — route through [task-authoring-contract.md](../../orbit/references/task-authoring-contract.md).
  Create it when requested; setup alone doesn't authorize unrelated work.
- **Feature tour** — summarize the README's feature section against the user's
  stated goal, not generically.

## What to set up next

Offer only additions relevant to the user's goal; none is required because setup succeeded:

1. **Crews and base branch** — register the workspace with `--base-branch` at
   the branch task PRs target (`workflow.base_branch` is only the config
   fallback), and set a default crew. → [configuration-settings-workflow.md](configuration-settings-workflow.md)
2. **The scheduler** — host clock, then routines, in the documented order.
   → [automation-scheduler.md](automation-scheduler.md)
3. **Recurring chores** — QA sweeps, friction curation, anything periodic.
   → [auto-tasks-authoring.md](auto-tasks-authoring.md)
4. **Task publication** — bind a dedicated snapshot repository and verify one
   publish/inspect cycle before relying on recovery. → [publication-bind.md](publication-bind.md)
5. **Upgrade convergence** — `orbit workspace sync --check`, then
   `orbit workspace sync` to refresh managed defaults. → [maintenance-upgrades.md](maintenance-upgrades.md)
6. **A replica execution host** — collapse to one owner, match binaries and
   protocol, and, when the owner's `review.timing` enables before-PR or
   before-landing review, ensure the follower can run the owner's captured
   reviewer from `workflow.purpose_crews.pre_landing_review` when non-empty,
   otherwise `workflow.purpose_crews.review`; then probe. Installation is not
   pull enablement.
   → [distributed-drain-setup.md](../../orbit/references/setup/distributed-drain-setup.md)

## Anti-patterns

- When commands differ from these examples, check the installed release and
  effective resource catalog; don't rebuild Orbit just to access a task.
- Don't pick a second machine's task prefix casually; it cannot change.
- Run `orbit init` before creating any task. Tasks created first (e.g. after
  `orbit workspace init` alone) mint `ORB-` ids, fixing the prefix: a later
  `orbit init --task-prefix <PREFIX>` is refused before writing anything.
- Don't enable every seeded routine at once. Enable worktree GC before scheduling ship traffic.
- Task search uses the local SQLite index; no model download.

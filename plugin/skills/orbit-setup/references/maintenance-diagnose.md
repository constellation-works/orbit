# Maintenance: diagnose and repair

Day-2 operations. The [first section](maintenance-worktree-gc.md) is what bites
busy workspaces; the rest is periodic hygiene.

## Contents

- [Diagnose and repair](#diagnose-and-repair)
- [Retired config key repair](#retired-config-key-repair)
- [Task locks](#task-locks)

## Diagnose and repair

```bash
orbit doctor            # config, database, disk, indexes, locks, runs
orbit doctor --json
```

Run it after an upgrade, after an interrupted run, and whenever something
misbehaves. Its repairs are deliberately narrow:

| Flag | Repairs |
|---|---|
| `--fix-stale-locks` | Lock files whose recorded holder process is dead. |
| `--fix-stale-task-locks` | Task reservations whose owner and task state are conclusively inactive. |
| `--fix-stale-artifacts` | Retires deprecated skills, jobs, activities, auto-tasks and routines Orbit itself wrote. Locally modified ones are preserved. |
| `--fix-retired-config-keys` | Backs up each edited `config.toml`, then removes retired, deprecated and safe unknown keys (including inert `crews.*.backend = "cli"` and empty `[runtime]`/`[operation]` tables). Moves `[[workflow.lock_modes]]` shared paths and the `[acts]` settings first, and saves a `tasks.id_start` floor ([details](#retired-config-key-repair)). A second successful run writes nothing. |
| `--fix-automation-pins` | Deletes this Orbit root and workspace's own state-routine attempt pins that no consumer or live run names. Legacy shared `refs/orbit/automation/<attempt>` pins and other roots' or workspaces' pins are kept and reported. If the lock shared with sweeps and other cleanups is busy, no pins are deleted; retry when it is available. |
| `--fix-state-directory-permissions` | Restricts writable Orbit state directories to owner-only, excluding run worktrees, Cargo target trees and child symlinks (Unix only). |
| `--fix-orphan-task-stores` | Deletes empty unclaimed task-store partitions, and populated ones (with their task bundles) whose bound checkout is absent beneath a populated, readable immediate parent. Unowned or unreachable populated partitions (including empty, missing or unreadable checkout parents) are left alone, as is any partition that cannot be read completely. Requires `--confirm`. |
| `--remove-graph` | Removes retired graph state from this worktree and the shared workspace. |

### Retired config key repair

The repair writes replacement values in two cases:

- The exact paths in `shared` entries of `[[workflow.lock_modes]]` move to
  `workflow.unlocked_context_paths`, added to the list in force. A table with
  only `exclusive` entries is deleted.
- Global `[acts]` settings that still apply move to `[decision]` and
  `[decision.council]`.

A `tasks.id_start` floor above `0` is saved into the task registry before any
config file is backed up or edited. The repair reports whether it was saved or
the registry had already passed it.

The repair checks every file first. Each of these cases refuses before any
config file is backed up or written:

1. A retired strict-containment or review-gate setting is not migrated: boolean
   `machine.worker_containment`; `machine.worker_containment_strict = true`
   without `machine.worker_containment = "strict"` in the same file; or an
   enabled retired review-gate key without `review.timing` in the same file.
2. A file sets `operation.review_policy = "after-landing"`.
3. `[[workflow.lock_modes]]` cannot be moved: it is not a list of tables, or an
   entry has no pattern or an unknown mode. A table with `shared` entries also
   refuses when it is in the global file, also has `exclusive` entries, has a
   pattern that does not name exact paths, has a path that a `!` pattern keeps
   locked, or when `workflow.unlocked_path_validation_commands` is set or the
   `workflow.unlocked_context_paths` in force is invalid.
4. The global `[[acts.allow]]` list still settles lines. Add each line you need
   with `orbit decision act add`, or delete the tables.
5. Removing keys would leave a workspace file holding only
   `[plugin_enablement]`. It would stop overriding
   `execution.codex.approval_policy`, `execution.codex.sandbox` and
   `execution.env.pass`, so set them in that file first.
6. `tasks.id_start` is not a whole number from `0` to `4294967295`, cannot be
   saved, or is above `0` on a machine with no identity and no issued task IDs.

An edited file that would fail config validation also stops the run before any
write.

Config load still translates deprecated `machine.worker_containment_strict` when
`machine.worker_containment` is unset (`true` → `"strict"`, `false` → `"warn"`,
with a deprecation warning).

When load or repair refuses boolean `machine.worker_containment` or an enabled retired review-gate key, set the canonical key in the same file first, then remove the retired key:

- boolean `machine.worker_containment` → `"strict"`, `"off"` or `"warn"`
- `operation.review_policy = "before-pr"` / `"before_pr"` or `review.before_pr = true` → `review.timing = "before_landing"` or `"before_pr"`
- `review.before_landing = true` → `review.timing = "before_landing"`

If the retired-key repair refuses on `operation.review_policy = "after-landing"`:
choose the consumer state with `orbit auto-task enable delivery-code-review`
or `orbit auto-task disable delivery-code-review`, set `review.timing` and `review.minutes` as needed, remove the legacy
policy manually, then rerun. This includes policies masked by another layer;
toggling the consumer alone does not permit automatic removal.

`--fix-stale-artifacts` catches a workspace up after an upgrade drops a shipped
definition. It works by content provenance: changes to template-owned fields are
local edits and are preserved.

Orbit compares a managed routine to the shipped template while ignoring
comments, `enabled` (the dashboard toggle), and the retired top-level `hosts:`
key. That lets `orbit workspace sync` and doctor recognize historical
Orbit-written files for refresh or retirement under the existing provenance
rules. Starting in 0.61.0, live loading rejects `hosts:`. If a routine you keep
still has that top-level key after sync, delete it to load the routine.

Orbit deletes outright only bytes it can prove it wrote; anything else it copies
to `.retired-managed/routines/` before removing it from the active catalog.
Changing a routine's cadence, target, policy or description is a real edit,
preserved and reported.

## Task locks

```bash
orbit task locks list                      # files held by active tasks and reservations
orbit task locks release <reservation_id> --confirm  # operator escape hatch
```

The listing also shows active reservations and distinct task counts, and
expires old reservations, recording their audit events. Drain readiness groups
name the holders blocking a waiting task. No-diff tasks hold no context locks;
other holders use admission's canonical selectors and unlocked-path rules.

Release only after confirming the holder is genuinely inactive, and only through
this surface, never by editing the store. The full sequence for a reservation
blocking a run is in
[common-failures.md](../../orbit-orchestrate/references/common-failures.md).

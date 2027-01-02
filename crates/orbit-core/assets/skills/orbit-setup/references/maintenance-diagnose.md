# Maintenance: diagnose and repair

Day-2 operations. The [first section](maintenance-worktree-gc.md) is what bites
busy workspaces; the rest is periodic hygiene.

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
| `--fix-retired-config-keys` | Saves a retired `tasks.id_start` floor above `0` into the task registry before any config file is backed up or edited, and reports whether it was saved or the registry had already passed it. Backs up each edited `config.toml` and removes safe unknown keys (including inert `crews.*.backend = "cli"` and empty `[runtime]`/`[operation]` tables) without translating or rewriting values. A second successful run writes nothing. Deprecated `machine.worker_containment_strict = true` without explicit `machine.worker_containment = "strict"` in the same file is refused by this repair (load still translates `machine.worker_containment_strict` when `machine.worker_containment` is unset). Boolean `machine.worker_containment`, enabled retired review-gate keys without canonical `review.timing`, `operation.review_policy = "after-landing"`, and a `tasks.id_start` that is not a whole number from `0` to `4294967295`, cannot be saved, or is above `0` on a machine with no identity and no issued task IDs all refuse before any write or backup. |
| `--fix-automation-pins` | Deletes this Orbit root and workspace's own state-routine attempt pins that no consumer or live run names. Legacy shared `refs/orbit/automation/<attempt>` pins and other roots' or workspaces' pins are kept and reported. If the lock shared with sweeps and other cleanups is busy, no pins are deleted; retry when it is available. |
| `--fix-state-directory-permissions` | Restricts writable Orbit state directories to owner-only, excluding run worktrees, Cargo target trees and child symlinks (Unix only). |
| `--fix-orphan-task-stores` | Deletes empty unclaimed task-store partitions, and populated ones (with their task bundles) whose bound checkout is absent beneath a populated, readable immediate parent. Unowned or unreachable populated partitions (including empty, missing or unreadable checkout parents) are left alone, as is any partition that cannot be read completely. Requires `--confirm`. |
| `--remove-graph` | Removes retired graph state from this worktree and the shared workspace. |

Config load still translates deprecated `machine.worker_containment_strict` when `machine.worker_containment` is unset (`true` → `"strict"`, `false` → `"warn"`, with a deprecation warning), but `orbit doctor --fix-retired-config-keys` refuses blind deletion of `machine.worker_containment_strict = true` unless `machine.worker_containment = "strict"` is set in the same file.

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

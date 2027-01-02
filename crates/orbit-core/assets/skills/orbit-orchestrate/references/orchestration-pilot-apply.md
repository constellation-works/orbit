# Inspect task-pilot preparation and apply

## Contents

- [Pinned source and apply outcomes](#pinned-source-and-apply-outcomes)
- [Routine preparation](#routine-preparation)
- [Partition outcomes](#partition-outcomes)

## Pinned source and apply outcomes

At the prepare activity boundary an omitted optional `base_branch` binds as an empty
string. Prepare treats omitted or empty as the registered workspace base branch,
else `workflow.base_branch`, and pins one `source_revision`, preserving primary
HEAD, index, dirty and untracked files.

A supplied non-empty `source_revision` (a full hexadecimal object ID that
resolves to a commit; names and abbreviations are refused) resolves directly to
its canonical commit ID, peeling an annotated tag, and inspection receives that
commit. It skips the explicit base-branch refresh from `origin`.

Without one and with an `origin` remote, prepare fetches that landing branch from origin and pins
the commit that run's own fetch read, reported as `origin/<base>`; a remote
failure stops manual preparation without a pinned source. Without an `origin`
remote it resolves `refs/heads/<base>`, likewise skipping the explicit
base-branch refresh.

On either skip-refresh route, a locally present commit resolves without remote
contact. In a partial clone, however, Git may still lazily fetch objects that
preparation actually reads directly (such as an absent commit or pinned
instruction blobs) from a configured promisor remote—including one named other
than `origin`—or fail offline.

The inspection checkout is a full-ancestry copy fetched with lazy fetching
disabled, so an object missing in the source (such as an unread blob) fails that
copy as a retryable inspection error even with a reachable promisor; reading it
in the source first hydrates it.

The source must already contain every ancestor of the pinned revision. When
that history cannot be materialized, inspection refuses to start the provider.

The refusal names the missing history and tells the operator to retry from a
complete source that contains the full history of the pin.

A zero exit from the copy is not proof the history arrived. Git can reject a
shallow root, leave the tip detached and clean, and still fail to traverse
the pin's parents. Use a source with complete ancestry, then run the pilot
again.

The local remote-tracking ref `refs/remotes/origin/<base>` is advanced only
best-effort, so it may differ from that pin or be absent. The prepared
`source_revision` identifies the inspected commit, not that ref.

State-triggered preparation best-effort fetches once during evaluation and pins
origin, keeping a local branch already ahead of origin; on fetch failure it uses the
local head captured before fetching. Its prepare step keeps that claim's pin. Each
pilot runs in its own detached checkout at that revision, with cwd, input paths and
read-only filesystem profile bound there. Task tools keep the owning logical
workspace, and apply still checks task snapshots with compare-and-set on that
authority.

Inspection checkouts use at most 16 exclusive slots in the common Git directory;
normal return, error and timeout remove the checkout before releasing its lease. A
crash releases the kernel lease, and the next holder reclaims the abandoned checkout
before reuse. No registered worktrees or primary branches are removed or modified.

Apply validates selector existence against the same snapshot, not a later working
tree: a newly merged file is not reported missing because the primary lagged origin,
and a later origin advance cannot admit a path absent at prepare.

## Routine preparation

The pilot agent inspects read-only; its deterministic apply step mutates validated
task selectors. It runs five partitions concurrently and returns selector proposals
plus duplicate, already-landed, dependency and conflicting-decision warnings. The
shipped `task_pilot` workspace routine seeds enabled by default, as does
`worktree-gc`.

It uses a `preparation_eligible` state trigger, not a periodic cron: each tick
fingerprints eligible tasks and queues only those without an applied assessment
after the 2-minute debounce or the 10-minute maximum wait. An assessed task stays
quiet across routine windows until a certified description or acceptance-criteria
edit stales its assessment; it then gets a fresh routine pilot unless a live
execution claim or an unresolved failed pilot holds it.

A person's or agent session's `context_files` edit on a proposed or backlog task
whose latest assessment holds a warning or admission hold queues one the same way
and releases an unresolved failed pilot; comments, plan and execution-summary
updates and the pilot's own selector writes do not. Other material or policy edits
never queue one; request another routine pilot explicitly.

An `--approve-proposed` drain still repilots a stale assessment automatically, as
in [proposed approval](orchestration-proposed-approval.md). Inspect the workspace's
actual `task_pilot.yaml` before relying on that cadence: a customized routine or
preserved legacy cron definition can differ from the shipped seed.

A local drain (`orbit run auto`, the dashboard start, MCP `orbit.workflow` action
`auto`) warns when no task pilot will prepare its tasks on this machine: the
workspace declares no `preparation_eligible` routine, or its routine names another
`owner_machine`, is disabled, or is paused here (`orbit routine resume <name>`). The
warning names the workspace, the machine and the fix.

It appears as a `Warning:` line at start, `task_pilot_warning` on every admission
pass (`drain_last_pass` in `orbit run show --json`), and
`capacity.task_pilot_warning` in readiness while the window is open; the dashboard
shows it in the Fleet drains row, the Drain card and the drain's run detail. Without
it, tasks needing an assessment show only `task_pilot_preparation_required`, a wait
that never clears. A pull drain does not warn, because its owner prepares the work.

The task-pilot pipeline never promotes or dispatches tasks; promotion and shipping
remain separate operator-authorized steps.

## Partition outcomes

Apply is isolated by partition, then by task. A partition with malformed
assessments (duplicate, or not matching the prepared task IDs) fails whole and
mutates none of its tasks. Within a valid partition each task settles alone: one
stale at the write boundary is `stale` with a reason, one with an invalid
assessment is `invalid`, and valid siblings and partitions still apply.

For non-CI-sweep applies, racing edits settle as `superseded`, not failures:
changed fields, material, status or ownership; an execution claim while
`in-progress` or `review` (`execution_claim`); workflow admission
(`workflow_admission`); terminal status; operator rejection; or a source move
under a routine claim. Each task keeps its `reason`, is not written, and needs
no repair.

For CI-sweep applies, a protecting claim never settles as `execution_claim`. The
write lock refuses it before admission: the outcome is `apply_failed` in the
report, the claim stays live, and no `task_pilot_unresolved` hold is recorded.
Status changes without a protecting claim follow
[CI-sweep outcomes](workflows-ci-sweep.md#withheld-and-settled-outcomes).

Each partition in the durable apply output has one outcome:

- `applied`: every task applied or was already applied.
- `superseded`: every task applied, was already applied, or was superseded, at
  least one superseded. Applied siblings may still appear in `applied_task_ids`, so
  read `task_outcomes`, not the label alone.
- `skipped_stale`: no task applied and every task was stale.
- `partial`: some tasks applied and others did not resolve.
- `failed`: no task applied and at least one did not resolve, or the partition
  was malformed.

Partition labels are not the final run result. When some tasks applied and others
remain unresolved, the final guard passes the run as held and counts it in
`held_count`. That count is the guard's decision about the run, not a hold on any
task: the guard itself writes no task history.

The durable per-task hold is the `pilot_unresolved` entry (`task_pilot_unresolved`)
that an apply or drain records for a task its pilot left undecided. A partition with
no assessment because its provider or inspection crew was unavailable records no
entry, so its unresolved tasks stay eligible for a later pilot even though the run is
held. A write refused by a protecting execution claim likewise records no
`task_pilot_unresolved` entry.

After targeted repair, the guard likewise passes an apply whose unresolved tasks are
all invalid assessments, even when none applied; the history check below applies to
them too.

Other failures remain failures: for example, no applied tasks with stale unresolved
work, a malformed apply envelope, or no unresolved tasks to justify the hold.

Before deciding on recovery, read the durable outcome with `orbit run show <run_id>`:
each partition's and task's outcome, the applied IDs, and whether the task's history
holds a `task_pilot_unresolved` entry. An applied sibling stays applied even when its
run is held. Retry only the tasks the run left unresolved that have no such entry; a
task with the entry waits for the operator's edit or approval.

Resuming the failed run reuses its successful prepare, pilot and apply checkpoints
without rerunning those agents. Review recorded outcomes before requesting a fresh
pilot for unresolved work. Zero-input discovery can also select eligible stale
assessments with existing selectors; see [pilot admission](orchestration-pilot-admission.md).
A superseded task was not written. Do not re-pilot the whole backlog for it.

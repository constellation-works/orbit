# Repair a stopped owner publication

## Contents

- [Explicit source repair of stopped owner publications](#explicit-source-repair-of-stopped-owner-publications)
- [Repair held before `pr_open`](#repair-held-before-pr_open)

## Explicit source repair of stopped owner publications

An operator on the owning host can inspect a published candidate without
resuming its failed attempt (owner/replica versions:
[Upgrading a workspace together](../../orbit-setup/references/multi-host-operations.md#upgrading-a-workspace-together)):

```bash
orbit tool run orbit.run --input '{"action":"resume","id":"<source-run>","source_repair":{"action":"inspect","task_id":"<task-id>"}}'
```

A before-landing review that does not accept leaves its repair on the preserved
candidate: `binding.head_sha` stays the published tip, `binding.candidate_head_sha`
is the reviewed tip, and `binding.candidate_ref` the ref holding the repair.
Submitting the inspected binding unchanged makes a later resume use the reviewer
content.

Order: ensure a valid execution plan when the task's status requires one,
refresh any stale `task-pilot` assessment while the task stays in `review`
(`orbit task repilot <task-id>` or `orbit.task.recover` action `repilot`),
freshly inspect the immutable source binding/policy, then submit the `binding`
unchanged with `action: "submit"`, `task_id`, a new `request_key`, acceptance
evidence, and a `diagnosis`.

Both `inspect` and `submit`/`reconcile` preflight task-pilot freshness and
admission holds before reserving an attempt, charging budget, moving the task
`in-progress`, or starting a worker.

When a managed `source_repair` readmits a held `review` task, the unresolved
`completion_hold` stays visible during `in-progress` and is re-evaluated or
restored against the actual candidate and current `[[completion.hold]]` rules
on return to `review` (`pr_promote`, pre-worktree failure/cancel/interruption,
or `action: "recover"`), failing closed when proof is unavailable.

Use `action: "recover"` on the original publishing run to idempotently restore
a stranded `in-progress` (or stopped-repair `blocked`) task back to `review`
and restore `completion_hold` continuity after a conclusively stopped repair
that left the published PR unchanged; an authenticated pre-worktree stop also
allows a fresh `request_key` on the same `(PR, head)` within the shared PR
repair budget of three without resetting the budget.

If a before-landing reviewer push (`landing_push`) stopped after advancing the
remote branch and before persisting `pr_auto_fix_pushed`,
`completion_hold_pending` stays active and replay never pushes again or
fabricates `pr_auto_fix_pushed`. Once the repair run stops, inspect the live PR
and call `action: "recover"` with `reconcile_observed_head` and `disposition`
to reconcile the gate idempotently with
`observed_publication_operator_disposition` provenance.

A task comment, with or without that call, neither starts nor changes a repair.
Where the status needs a plan before `in-progress`, submit refuses a missing or
placeholder plan before reserving; `backlog` and `in-progress` are exempt, as
their managed run authors the plan at start.

When the only correction is an empty or placeholder plan on an existing
reservation with no admitted run, use `action: "reconcile"` with the original
key, its inspected `reservation_digest`, a fresh binding and otherwise unchanged
evidence/policy. This explicit source decision creates a new attempt with
current required commands, configured review, `completion: "review"` and
`auto_fix: false`.

It grants no completion, merge or auto-fix authority, extends no historical
deadline, and inherits none from the source run. After a lost submission reply,
resend the identical key, binding, diagnosis, `unmet_acceptance` and
`policy_digest`; the durable reservation/link returns the same successor, even
stopped. Each newly published head needs a fresh inspection and key; automatic
fixes and explicit generations share the PR repair budget.

Generic resume still cannot replay an admitted source-repair attempt.

A successful owner publication whose candidate leaves acceptance unmet takes
this route, not ordinary continuation. Explicitly select and inspect the
original publishing `Success` run; inspection returns the binding plus
`review`, the current `policy_digest`, reservations and `reservation_digests`.

Submit the exact binding, the diagnosis, explicit `unmet_acceptance` evidence
naming the unmet criteria on this candidate, the inspected current
`policy_digest`, and a fresh key. This authorizes review-only source work on the
same PR; green requeue instead carries an unchanged candidate forward without
authorizing implementation.

Besides cancelled publications and failed publications with an applied requeue,
inspection supports these conclusively stopped failed owner shapes after final
recovery escalated:

- **The pipeline published its PR and the failure hook kept it.** Explicitly
  select the original publishing run, even when newer attempts failed at
  candidate adoption without producing source. Its kept-publication receipt
  must bind the unchanged task specification, and its original successful host
  publication chain, repository, branch, PR head and remote lease must agree.
  Inspection returns `binding.superseded` for every stopped completion retry
  and empty successor.

  - Completion retries must preserve the original checkpoint prefix, deadlines
    and recovery evidence without mutation or repair provenance. Submit the
    inspected current `policy_digest` and explicit `unmet_acceptance` with the
    exact binding, key and diagnosis. This admits source repair even with red
    hosted checks and expired completion, extending no historical deadline and
    inheriting no merge/auto-fix authority.

  - Current policy and complete stopped lineage are checked before source
    effects; dirty worktrees, active or ambiguous lineage and changed heads or
    specifications refuse.
  - If final recovery left its own fix uncommitted in the publisher's checkout,
    inspect with `"adopt_retained_edits": true`. The binding gains a
    `retained_patch` (digest, size, base and paths); the reply carries the exact
    patch as `retained_patch` text, or `retained_patch_base64` for non-UTF-8
    bytes.
    - Decode it, check its size and SHA-256 against the binding, then submit the
      binding unchanged; the successor applies those bytes over the same
      candidate and commits, validates and reviews them on the same PR. Changed,
      untracked, unmerged, Git-link (submodule) or unreadable edits refuse
      before any reservation, leaving the original checkout untouched.
- **Final recovery resumed the publishing run in place and it failed again.**
  Select that run. Beside the kept-publication receipt, its checkpoints must
  hold the host's applied `resume` receipt for this task and run, with no host
  repair commit, so final recovery cannot rerun. The binding's head is the PR's
  current head, reached only through the `pr_auto_fix_pushed` ledger entries
  that run recorded from its original push.

  - Submit with the same `unmet_acceptance` and `policy_digest`. The attempt is
    review-only, counts against the PR's repair budget, renews no deadline and
    leaves the receipt, deadlines and auto-fix ledger untouched.
- **An admitted source repair pushed before `pr_open` failed.** Its original
  system reservation and unique run link, successful branch adoption, host
  commit, prepare, synchronization, review/publication chain and push must
  agree. Without a successful `pr_open` checkpoint, the original admission
  supplies the PR identity. The old source evidence stays immutable.

  - Comparing its original task scope accounts for that attempt's host-recorded
    selector additions; other meaning/scope changes refuse admission.
- **The terminal failure hook published a repair.** The durable
  `pr_failure_handoff` checkpoint must name the exact task, run, failed step,
  setup owner/base, preservation commit, push and PR. The commit's preservation
  parent must be an authenticated host candidate or immutable setup base, and
  the handoff's recorded task specification must still match.

  - That specification covers description and acceptance criteria, not
    historical selector hints or review approval; inspection binds the full
    current meaning/scope for submission and source application. The retained
    handoff commit is selected even when it advances past the failed validation
    candidate. With its worktree and local branch gone, existing exact commit
    objects and the unchanged remote branch lease permit reconstruction.

  A local branch present at another head still refuses.

No route treats publication as validation. The new worktree integrates the exact
retained candidate onto the current remote base, keeps its PR and branch under
the exact lease, and requires fresh complete host gates and normal configured
review; the old candidate's checks never certified a handoff repair. Failure
receipts and historical checkpoints are kept; nothing here rewrites
requeue/history or amends held evidence.

Inspection and submission both freshly observe the origin repository, remote
branch and provider PR number, URL, head, branch and base branch. The PR must
stay open and unmerged with automatic merge explicitly disabled; a draft stays
a draft. Missing, contradictory or changed evidence refuses before reservation.
Selecting an older head cannot bypass a live/foreign/claimed source or a newer
attempt that may have written a candidate.

`binding.superseded` binds newer owner attempts between the source and the
task's current binding. Changing any voids the binding. Each must be
conclusively stopped without a new publication. A cancelled attempt may
qualify. A held or failed attempt must have stopped before completing
candidate adoption, with no uncommitted work and no handoff except
`no_candidate`. A failed attempt also needs escalated or requeued final
recovery.

A verified `blocked_adoption_conflict` may retain conflict markers
after adoption if implementation never began and the PR stayed unchanged.
Inspect the failed repair run or the original publisher and check that the
binding keeps any unpublished repair.

A failed attempt that reached implementation or left work behind is a resume
candidate, not a successor to set aside
([source-repair recovery](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-29-source-repair-recovery.md#a-cancelled-published-source-repair)).
Diagnose the named missing receipt or identity mismatch, then reinspect; never
invent a checkpoint, copy another run's admission, or weaken gates.

## Repair held before `pr_open`

Inspection needs a held run's successful `pr_open` checkpoint, so a repair run
held before one cannot be inspected for a new attempt. A GitHub quota hold at
`pr_open` leaves the repair pushed and the task `in-progress`; moving the task or
inspecting the older publisher does not get past the refusal. Once the run has
stopped, the operator either:

- reviews the PR and its required checks, merges it and runs
  `orbit task settle-merged <task-id>` (settlement does not check the merged head
  against the held run's validation); or
- runs `orbit task requeue <task-id> --discard-candidate --reason '<why>'`, which
  accepts this `in-progress` task, returns it to `backlog`, and attempts to close
  the undelivered Orbit pull request. The next run implements fresh, without the
  pushed repair. If the reply says `discard_closure: incomplete`, close the pull
  request yourself.

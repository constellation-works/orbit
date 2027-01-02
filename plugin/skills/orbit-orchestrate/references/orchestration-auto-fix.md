# Scope automatic check and conflict repairs

## Contents

- [Auto-fix authorization](#auto-fix-authorization)

## Auto-fix authorization

`orbit run auto --auto-fix` authorizes one manual drain to repair its PRs and
hand back eligible earlier Orbit delivery PRs to their owner leaves. It is
default-off and independent of `--complete`: repair alone never merges or reaches
`done`. An enabled standing-drain keeper can separately submit drains with
`workflow.standing_drain.auto_fix` (default false); enabling the keeper does not
authorize an operator action. The manual flag is not combinable with `--pull`
or `--stop`.

- The completion watcher (the only one) detects blockers. Pending checks wait.
  Failed required checks need conclusive candidate evidence (the failed head's
  error signature and log excerpt) before the job's `step_failure_recovery`
  repairs them.

  - An inherited red base or base-suspect failure can wait without spending a
    repair; see
    [hosted-check diagnosis](run-debugging-hosted-checks.md#hosted-check-failures-and-inherited-red-bases)
    for the evidence and owner-handoff landing limits. `pr_conflict_recovery`
    repairs conflicts against the current base.
- A missing protected check may get one agentless infrastructure rerun if the
  forge reads effective classic and ruleset policy with integration identity,
  binds the PR, repository, base, head, workflow, event and latest attempt, and
  reads complete workflow source, jobs and logs proving direct dependency on a
  failed API-read prerequisite with an explicit HTTP 502, 503 or 504.

  - Literal names and a bounded single-axis literal matrix are supported;
    ambiguous or dynamic dependencies hold. The workflow blob must match the
    event base and exact PR head, proving the merge-ref DAG; changed
    definitions hold. Credential/permission diagnostics veto recovery.
- The owner reserves it in the primary task's durable history under write lock
  before mutating, apart from the agent-repair budget: one per repository/PR
  across heads, resumes and siblings. Evidence, reply and current-attempt
  observations stay under
  `auto-fix/<run>/infrastructure-<workflow-run>-*.json`. A lost reply is
  reconciled by observation, never another mutation.

  - A second failure, missing protected result, superseded attempt, changed
    policy or identity, or completion deadline expiry holds the PR.
    Repair-only authority still cannot merge.
- If a required job's log is unreadable (including truncated with no complete
  failing command), auto-fix may rerun failed jobs once on the unchanged head,
  the provider authenticating one workflow and its full failed-job set. It
  spends the shared unchanged-head rerun budget within the original completion
  deadline. A second unreadable failure keeps the original stop; a readable
  result is classified as usual.
- Approvals, permissions, administrative rules, unknown status, unreadable
  evidence outside that retry, and optional failures alone launch no agent.
  A runner or network failure in a failed job's log holds as
  `delivery_runner_or_network` and launches no agent. Other non-repairable
  stops leave the leaf in `review` with the reason.
- Repairs take the ordinary commit, required final validation and
  lease-checked push; the watcher re-checks the new head, and a reviewed head
  is re-reviewed before merge.
- The crew comes from `workflow.purpose_crews.auto_fix`, else
  `workflow.low_complexity_crews`, via the run's frozen pool draw, restricted by
  `--allow-crew`; conflict recovery uses this pool too under `--auto-fix`.
  Task complexity and crew never change; nothing escalates.
- Each attempt is written to the primary task's history (PR, head, blocker,
  attempt number, crew, draw source) before any agent runs. One attempt per head
  and blocker may be live; the pair stays reserved while its run is live or its
  end unconfirmed. A run confirmed ended without a new head still counts toward
  the PR's three-attempt budget, but another run may retry the pair while budget
  remains.
  - A blocker hand-back admitting no attempt is not repeated for that head and
    blocker, and hand-backs cap at three per PR. One that only waited for a
    shared repair (`pr_auto_fix_shared_repair`) counts toward neither; passes
    skip a standing hold with a live leader as `shared_repair`.
  - Once the three-repair budget (not the hand-back cap) is spent, the leaf
    stops with `auto_fix_budget_exhausted`, listing watcher attempts and
    source-repair reservations sharing the budget.
- Closed or merged PRs and superseded heads get no repair.
- A blocked Orbit PR no run is delivering any more is repaired out of run. Each
  `--auto-fix` pass hands it back to the task's newest failed, timed-out or
  interrupted leaf, rewound to completion, when the task is in `review` or was
  blocked or requeued by that leaf's own delivery.
  - A leaf that succeeded without `--complete` qualifies when its PR later
    conflicts or fails a required check, but only while the PR still carries the
    head that leaf published or an Orbit-audited clean refresh of it. A head
    moved otherwise is listed as `publication_identity_changed` and left alone.

  - The same ledger bounds it; hand-backs record `pr_auto_fix_out_of_run`, and
    `orbit run readiness` lists live repairs and the latest pass's skips under
    `out_of_run_auto_fix`. Skips carry `state: "skipped"`, PR, reason, detail,
    observation time and drain liveness; blocker is null if refusal preceded a
    forge read.

  - Read the full persisted pass with
    `orbit run show <drain-run> --step adopt_orphans --json`
    under `step_output.auto_fix.skipped`. Capacity and resource holds name
    candidates without forge reads; the scan covers every `review`, `blocked`
    or `backlog` task recording a PR, not a window of recent leaves. A
    write-free pass scans and persists nothing.

  Operator holds, `no-auto-approve` tasks, PRs Orbit didn't open, and a leaf
  started with `--complete` under a drain without it are left alone.
- A `review` task whose newest leaf ended `held` with its PR open is handed back
  the same way when a fresh forge read can clear the hold:
  `delivery_check_evidence_inconclusive`, `delivery_runner_or_network`,
  `delivery_completion_budget_expired`, `delivery_evidence_stale`,
  `delivery_requirements_unsatisfied`, `delivery_base_checks_pending`,
  `delivery_forge_observation_unavailable`, or `delivery_check_runs_absent`
  - once the published head, or a head from an Orbit-audited clean base refresh
    of it, reports a pending or passed required check, or the forge positively
    confirms the base configures no required status checks (neither classic
    branch protection nor rulesets).

  - Until then (missing or unreadable policy stays unconfirmed) the pass lists
    `delivery_check_runs_absent` under its code and spends no hand-back.
    Completion reruns with a fresh budget, repairing only what its own watcher
    finds; the record and started entry carry `hold_code`.
  - An `auto_fix_stopped:` held leaf (`delivery_head_changed` or
    `delivery_repair_dispatched`) is handed back likewise once the published
    head, or a head from an Orbit-audited clean base refresh of it, has no
    conflict or pending/failed required checks and either a passed required
    check or a forge-confirmed zero-required-check base (missing or unreadable
    policy stays skipped under `auto_fix_stopped`).

  - A PR blocker goes through the ledger; otherwise the hand-back spends no
    repair budget and is bounded alone: wait 5 minutes after the hold, doubled
    per earlier hand-back of that PR and code (dashboard Fix PR skips the
    wait), stopping after 3 hand-backs per PR, head and code. A waiting or spent lineage is listed under
    `auto_fix.skipped` with the hold code as its `reason`.

  - A task a `completion.hold` rule keeps in review is skipped as
    `completion_held`.
    - An admitted check repair whose `step_failure_recovery` failed without
      publishing (`delivery_repair_dispatched` with `pr_auto_fix_check_repair:`)
      is observed without held-leaf backoff and retried through the repair
      ledger while budget remains (or handed back once checks pass on the
      published head or a head from an Orbit-audited clean base refresh of it,
      or reported with remaining budget when held or exhausted).
    - Other holds keep their own next step (see the [delivery-refusal
      table](run-debugging-delivery-holds.md#codes-and-next-steps)), and the
      source leaf still counts as `held`.
- The dashboard's **Fix PR** action on a `review` task starts the same
  hand-back for that task without a drain (operator session, governed as
  `auto_drain.auto_fix`); a refusal is a `409` coded `task_auto_fix_<reason>`.

Submission is asynchronous: confirm a `--complete` run's outcome with
`orbit run show <run_id>` and `orbit.task.show`.

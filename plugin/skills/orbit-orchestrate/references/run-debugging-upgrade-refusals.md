# Diagnose agent steps refused after an upgrade

## Contents

- [Upgrade-refused agent steps](#upgrade-refused-agent-steps)
  - [Placement](#placement)

## Upgrade-refused agent steps

Commands inside an Orbit-managed activity never start or wait on a generation
switch, so while an upgrade holds admission an agent's `orbit` commands fail at once
with `[upgrade_pending]` and the agent should report a blocker.

A blocker is an upgrade refusal when its kind includes `upgrade` with `admission`,
`pending` or `quiesce`, or `generation` with `switch` (e.g. `upgrade_pending`,
`upgrade_admission_refused`, `orbit.generation_switch_pending`). This covers any
agent step, reviewers included; step recovery can declare it too. A malformed
blocker (no well-formed kind, or empty evidence) is an ordinary result, not a stop.

Recognise it in `orbit run show <run_id> --json`:

- On an owner run, `run.state` is `held` — like the `task_blocked_by_agent` stop,
  not `failed` nor `interrupted` (the `upgrade_quiesce` pause).
- Match `run.error_code` (`upgrade_pending`) or the failure text: a normalized
  blocker's first line starts `[upgrade_pending] kind=<kind>`, then the agent's
  evidence; a declared-failure envelope keeps `error.code=upgrade_pending` in
  `run.error_code` and `error.message` in `run.error_message`. Both `run.error_message`
  and the failing `steps` entry's `error_message` carry the diagnostic.
- `steps_source` says where top-level `steps` came from: `audit` when the record
  holds only the job-level failure (usual for v2) and the audit trail has step
  entries — rebuilt, so `error_code` is always null; use `error_message` — else
  `record`, showing the record's job-level entries.

  - A `record` source keeps each entry's stored `error_code`, possibly null.
- On an audit-sourced step, `error_code` and `agent_response_json` are always null;
  `exit_code` is set only when the step's pipeline-state checkpoint is a command
  result (so the refused agent step's is null). `duration_ms` is computed when the audit recorded both `started_at`
  and `finished_at`.

  - An unfinished step of a terminal run takes the run's terminal `state`, with
    `outcome` `interrupted`; a finished step with no recorded outcome reads
    `finished`. `outcome` is null only for an unfinished step of a non-terminal
    run, whose `state` reads `running`. `started_at`, `finished_at` and
    `lock_wait_ms` are null when unrecorded. `error_diagnostic` is the audit's
    structured value when recorded.

  - Otherwise, when `error_message` carries a legacy worktree-integrity message
    (`worktree integrity violation`, a backticked failure code, then a JSON object),
    `error_diagnostic` is that object, redacted; else null. A legacy message also
    replaces `error_message` with a readable one for its code and reason, even when
    the structured value exists.
- `run.error_code` is `upgrade_pending` when finalized as `held` (or when the run
  record kept that code). `root_cause` is null on the owner run, and its
  `task_gate_pipeline` and `task_auto_pipeline` parents pass `pipeline_success_guard`.
- It is not reported as `upgrade_paused` (which covers `interrupted` under
  `upgrade_quiesce`); instead the owner run ends `held` (counted under `held` and
  excluded from the failure rate) and records a `pipeline.run.deferred` audit row.

What happens to the step and the task:

- No retry: neither step nor final recovery runs, and the candidate is kept.
- A claimed leaf releases its claim as `transient`, with the candidate on the
  release. A claimed PR leaf that published its head reuses it (unchanged, it needs
  no extra ref); a tip past it, or an unpublished tip, is first pushed to a durable
  ref. An ordinary `upgrade_pending` refusal carries neither `provider_limit` nor
  `owner_busy`, so it counts against two separate limits:
  - **Upgrade readmission episode:** owner runs and claimed leaves share one
    per-task episode across hosts, keyed once by run or claim. The first two
    qualifying refusals return the task to `backlog` under history event
    `upgrade_pending_requeued`; for a claim, the settlement has phase `revoked`
    and `last_event` `upgrade_pending_requeued`.
    - The third qualifying refusal blocks the task with its candidate kept under
      `upgrade_readmission_exhausted`; a claimed settlement has phase `failed`
      and that same `last_event`. The `orbit task show <task-id>` history note
      starts `upgrade readmission exhausted:` and names the attempt IDs,
      candidate, blocker, last progress and next action.
    - Check it with `orbit run settlements --json` for a claimed leaf. This
      limit is three outcomes per episode, with no time window; alternating
      refusal kinds, hosts or builds still count.
  - **Claim-release budget:** this separate per-task budget counts qualifying
    claimed releases only, not owner runs. An ordinary upgrade refusal counts
    toward its limit of two releases in 24 hours. If this budget alone is
    exhausted, the owner blocks the task under `claim_release_budget_exhausted`.
    - Check `orbit task show <task-id>` and `orbit run settlements --json`: task
      status is `blocked`; history has that event with a note starting `release
      budget exhausted (2 in 24h):`; the system comment starting `Blocked:
      follower drains released this claim` lists the counted timestamps, failure
      classes and reasons; the settlement has phase `failed` and `last_event`
      `claim_release_budget_exhausted` (`release.budget_exhausted: true` on the
      stored claim).
  - A claimed refusal can exhaust both on the same release. The readmission
    breaker owns the task history event (`upgrade_readmission_exhausted`); the
    settlement records `release.budget_exhausted: true` as the claim-budget
    cutoff. It does not add a second `claim_release_budget_exhausted` event.

- An owner `task_pr_pipeline` run spends no claim-release budget. Its first two
  qualifying refusals return the task to `backlog` under `upgrade_pending_requeued`;
  the third blocks it under `upgrade_readmission_exhausted` and keeps the candidate.

An episode ends only when the task moves to `review` or `done`, or an operator
records `upgrade_readmission_reset`. Requeues, probes, waiting and time do not
end it. To reset an exhausted episode, first confirm `orbit doctor` reports the
upgrade settled, then requeue the task (`orbit task requeue <task-id> --reason
'<why>'` from an operator shell, or from an agent session raise
`orbit.task.recover` action `requeue` as an `orbit` act via `orbit.decision`
action `raise`).

Requeue rechecks that the installed binary is compatible with live Orbit
processes and that no upgrade is waiting to switch the store generation. If the
upgrade is pending, processes still refuse the binary, or compatibility cannot
be observed, it refuses without writing. A successful requeue records the
operator, reason and previous attempts in `upgrade_readmission_reset`.

A resident cannot perform this reset. For a claim-release-budget-only block, an
operator requeues the task after its cutoff; that does not write
`upgrade_readmission_reset`.

- A refused push still holds, leaving the candidate on the holding host. Evidence:
  - Owner run: the task's `candidate_held` entry. Host-local means no `durable_ref`
    in its `decision`, the push diagnostic in `carry_failure`, and a note reading
    `host-local: …`; the `## Orbit upgrade` comment agrees and names the holding
    machine when the host has an identity. Pushed reads `durable at …` with
    `durable_ref`.
  - Claimed leaf: the owner's `claim_candidate_kept` entry, written when the release
    settles; no `candidate_held` entry or `## Orbit
    upgrade` comment is written, so their absence proves nothing.
    The note reads `durable at <ref>` when pushed; names the pull request, with
    neither `durable at` nor `only on`, when the published head was reused; and
    reads `only on <machine> (pushing it failed: <diagnostic>)` when the carry was
    rejected.

    - A claimed PR leaf stopped before its normal commit step (which precedes
      preparing or synchronizing the branch) has three possible outcomes. The
      leaf's `claim_candidate_carry` failure-hook output tells them apart; owner
      history cannot, since only the first writes an entry:
    - Preservable edits (uncommitted worktree changes): `carry: durable` (or
      `failed` if the push was rejected) with `partial: true`. The head is a
      `Partial implementation candidate [<task-id>]` commit with an
      `Orbit-Partial-Candidate-Run: <run-id>` trailer; it moves no branch, index or
      file. The note reads `durable at` or `only on`, then `stopped at <step>`.
    - Refused edits (protected or non-regular path, or unmerged changes): no
      partial commit, so the failed carry creates no resumable partial
      candidate. The hook reports `carry: failed` with a `reason` naming which
      of three refusals stopped it, and no branch or head.
      - The edits are not carried to `origin` and no `claim_candidate_kept`
        entry is written, but they stay uncommitted in the original worktree at
        refusal: the branch, index and files are unchanged. While that checkout
        is retained, the edits remain there locally. Ordinary worktree GC keeps
        a dirty checkout.
      - A sweep that rescues a dirty candidate removes it only after the
        candidate is recoverable: either a verified ref on `origin` (the run's
        carry ref or published branch) has exactly the candidate tree, or GC
        saves and verifies a rescue patch. Unmerged edits, checked first, give
        `task worktree '<path>' has unresolved merge conflicts`.

      - An untracked protected path (`??` in `git status`), of any file type, is
        refused next while candidate paths are listed: `task delivery refused protected untracked paths: […]`.
        Staging it drops it from that listing, so the last refusal applies: other
        protected or non-regular paths (staged, modified or irregular) give
        `partial candidate refused protected or non-regular paths: […]`.

      - All three report no branch or head and write no `claim_candidate_kept`
        entry; the reason reaches the owner in the claim's release failure.
    - No edits: `carry: none`, reason `the leaf left no uncommitted
      candidate`, no branch or head.
    - Refused and empty snapshots have no head to keep, so read the carry output,
      not missing `claim_candidate_kept` history. A kept entry from a pre-commit stop
      always names a `Partial
      implementation candidate` head.
    - A claimed-local leaf (`task_claimed_local_pipeline`) has no pre-commit hook and
      keeps a candidate only from its own commit; a stop before it records nothing.

### Placement

- Placement decides where the next run can resume it:
  - Durable: a run or claim on any host resumes from `origin` once the upgrade
    settles.
  - Host-local: only a run on the holding host, while its repository still has the
    commit. A claim elsewhere gets no candidate (`not_durable`) and starts afresh.
    Pushing the commit to `origin` by hand changes nothing: placement reads the
    durable ref in the history entry.

Three look-alike outcomes, told apart by state and code:

- `task_blocked_by_agent` ([recovery evidence](run-debugging-recovery-evidence.md#inspect-recovery-evidence-before-falling-back-to-audit-files)):
  run `held`; task blocked until an operator moves it back.
- `upgrade_quiesce` ([Check Parent And Child Runs](run-debugging-history.md#check-parent-and-child-runs)):
  a worker yields at a step boundary, keeps its checkpoint, and the run is
  `interrupted`; the clock resumes it once the generation settles.
- `upgrade_pending` (this section): owner runs end `held` (`upgrade_pending`,
  passing parent `pipeline_success_guard`s); claimed leaves release as
  `transient`.
  - Outcomes 1–2 in the shared readmission episode requeue the task
    (`upgrade_pending_requeued`); outcome 3 blocks it
    (`upgrade_readmission_exhausted`).
  - Separately, a claimed release can exhaust its 2-in-24h budget
    (`claim_release_budget_exhausted`). Check task history and claim settlement
    `last_event` to tell them apart.

To avoid this, let long agent steps finish before replacing the installed `orbit`,
or install with no drain live: a running step survives the swap, but its `orbit`
commands are refused while the upgrade holds admission.

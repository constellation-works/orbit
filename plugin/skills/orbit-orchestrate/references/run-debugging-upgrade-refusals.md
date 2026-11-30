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

- On an owner run, `run.state` is `failed` — not `held` (the
  `task_blocked_by_agent` stop) nor `interrupted` (the `upgrade_quiesce` pause).
- Match the failure text, not an error code: its first line starts
  `[upgrade_pending] kind=<kind>`, then the agent's evidence. `run.error_message`
  and the failing `steps` entry's `error_message` both carry it.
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
- `run.error_code` is `upgrade_pending` only when the run record kept that code,
  else null. `root_cause` is null: the owner run failed on its own.
- It is not reported as `upgrade_paused`, so `--failures` and the reliability
  counts treat it as a failure.

What happens to the step and the task:

- No retry: neither step nor final recovery runs, and the candidate is kept.
- A claimed leaf releases its claim as `transient`, with the candidate on the
  release. A claimed PR leaf that published its head reuses it (unchanged, it needs
  no extra ref); a tip past it, or an unpublished tip, is first pushed to a durable
  ref. An ordinary `upgrade_pending` refusal carries neither `provider_limit` nor
  `owner_busy`, so it counts against the task's **2-in-24h release budget**:
  - Within budget (fewer than 2 prior budgeted releases in 24h): the claim ends in
    phase `revoked` (`last_event` `claim_released`), the task returns to the owner's
    `backlog`, and its next claim resumes the kept candidate under the
    [placement rule](#placement). The leaf's crew sits out the rest of the drain's
    window.
  - Budget exhausted (3rd+ budgeted release within 24h): the owner fails the claim
    and moves the task to `blocked`, still keeping any committed candidate in
    `claim_candidate_kept`.

    | Owner evidence |
    |---|
    | Check `orbit task show <task-id>` (`orbit.task.show`) and `orbit run settlements --json`: `status` is `blocked`; history has a `claim_release_budget_exhausted` event whose `note` starts `release budget exhausted (2 in 24h): …`; a system comment starting `Blocked: follower drains released this claim … times within 24h for failures that were not the candidate's, and it failed again.` lists each counted release's timestamp, failure class and reason; the settlement/claim has `phase` `failed` and `last_event` `claim_release_budget_exhausted` (`release.budget_exhausted: true` on the stored claim). |

    No claim can start until an operator returns the task to `backlog`.
- An owner `task_pr_pipeline` run spends no release budget and never sets
  `blocked`: it commits what the agent left, pushes it to the durable ref
  `refs/orbit/candidates/<task-id>/<run-id>` on `origin`, and opens no pull
  request. Finalization returns the task to the backlog with history event
  `upgrade_pending_requeued`.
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
    - Refused edits (protected or non-regular path, or unmerged changes): no partial
      commit, so the failed carry creates no resumable partial candidate. The hook
      reports `carry: failed` with a `reason` naming which of three refusals stopped
      it, and no branch or head. The edits are not carried to `origin` and no
      `claim_candidate_kept` entry is written, but they stay uncommitted in the
      original worktree at refusal: the branch, index and files are unchanged. While
      that checkout is retained, the edits remain there locally. Ordinary worktree GC
      keeps a dirty checkout. A sweep that rescues a dirty candidate removes it only
      after the candidate is recoverable: either a verified ref on `origin` (the run's
      carry ref or published branch) has exactly the candidate tree, or GC saves and
      verifies a rescue patch. Unmerged edits,
      checked first, give `task worktree '<path>' has unresolved merge conflicts`.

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
- Owner requeues (`upgrade_pending_requeued`) and in-budget claimed releases
  (`claim_released`) never set `blocked`, so unlike a `task_blocked_by_agent` stop
  no operator move is needed: confirm the upgrade settled and the next run or claim
  picks up the candidate.

  - Only budget exhaustion sets `blocked` (`claim_release_budget_exhausted`, claim
    `phase: failed`); once the upgrade settles, an operator moves it back to
    `backlog` before a next claim can start. A host-local candidate resumes only
    on the holding host.

Three look-alike outcomes, told apart by state and code:

- `task_blocked_by_agent` ([recovery evidence](run-debugging-recovery-evidence.md#inspect-recovery-evidence-before-falling-back-to-audit-files)):
  run `held`; task blocked until an operator moves it back.
- `upgrade_quiesce` ([Check Parent And Child Runs](run-debugging-history.md#check-parent-and-child-runs)):
  a worker yields at a step boundary, keeps its checkpoint, and the run is
  `interrupted`; the clock resumes it once the generation settles.
- `upgrade_pending` (this section): the step stops mid-run, the run is `failed`;
  the task returns to the backlog with no operator action for owner runs
  (`upgrade_pending_requeued`) and in-budget claimed releases (`claim_released`),
  or goes `blocked` (`claim_release_budget_exhausted`) past the 2-in-24h budget.

To avoid this, let long agent steps finish before replacing the installed `orbit`,
or install with no drain live: a running step survives the swap, but its `orbit`
commands are refused while the upgrade holds admission.

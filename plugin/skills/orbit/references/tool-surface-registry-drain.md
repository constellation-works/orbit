# Tools: registry tool details for drain and recovery

## Contents

- [Registry tool details: drain and recovery](#registry-tool-details-drain-and-recovery)
- [Distributed drain tools](#distributed-drain-tools)
- [Artifact and recovery tools](#artifact-and-recovery-tools)

Drain and recovery tools from [tool-surface-registry.md](tool-surface-registry.md).

## Registry tool details: drain and recovery

### Distributed drain tools

`orbit.drain.probe` is the read-only preflight for the distributed drain, served
by the workspace owner. It reports the owner machine, binary version,
distributed-drain protocol schema, the capabilities this session holds, the
diagnostic caller machine, the owner-resolved ship configuration, and both
review switches (`review.timing` and the after-landing auto-task).

Declaring
`caller_version`, `caller_schema` or `caller_before_pr` also reports the first
refusal an admission would raise, in the order admission applies it. It creates
no request receipt, reservation, claim or task transition, and it is never a
health check for admission itself.

`orbit.task.pull` is distributed-drain admission, served by the workspace owner.
It selects the first ready, valid, conflict-free backlog task in the owner's
order and, in one transaction, reserves its footprint, records an execution
claim for the calling machine, moves it to `in-progress` and stores the request
receipt. It answers `idle` (a receipt with no claim) when nothing is admissible.

The calling machine is the session's, never a field of the input. A claim grants
execution of that one attempt only; completion still needs owner approval.

`orbit.drain.receipt.lookup` performs read-only reconciliation of one
distributed-drain admission request on the workspace owner. It returns the
original receipt and the current claim phase (`found`), a non-reusable tombstone
(`expired`), or `not_found`. It creates no receipt, binds no run, and grants no
execution authority: a receipt is historical evidence, and `not_found` is not
proof that an earlier request cannot still arrive, so it never licenses a
replacement request under a new ID.

`orbit.drain.claim.bind` binds an executor's local leaf run to its execution
claim on the owner, moving the claim from `claimed` to `running`. It is
idempotent: repeating the same run returns the recorded outcome, and a different
run is refused, so one claim never has two leaves. The owner fences the claim
against the session's own machine; a claim admitted to another machine, or
already settled or revoked, is refused as stale.

`orbit.drain.claim.settle` settles an execution claim on the owner. A
pull-request handoff is accepted only after the owner reads the pull request
from the provider and resolves its candidate and base in the owner's own
checkout, and only with digest-pinned validation evidence for each command the
owner requires; when the owner's required command list is empty, no validation
evidence is needed, and the handoff is accepted with no validation logs.

A nonempty required-command list admits the same empty-logs acceptance when the
owner confirms its copy of the task still carries `skip-validation` and judges
the candidate light delivery for that tag — every path it changes since its
synchronized base matches `workflow.light_delivery_paths`. That judgement waives
only the validation logs: the owner pull-request and candidate checks still
apply.

alongside the settlement, a follower also reports attribution-only metadata for
the bound leaf run (`crew`, `crew_model`, `branch`, `worktree_path`,
`reasoning_effort`, and completed `invocations` with tokens, cost, duration and
dispatch identity); older followers may omit any of these fields.

A NoDiff handoff reads no pull request and publishes no branch: the owner
verifies the sha-pinned NoDiff verifier checkpoint (this task/run's report, its
base, and a `verified_no_diff`, `verified_already_landed`,
`verified_already_resolved`, or `skipped_no_diff_expected` decision) against the
owner's own checkout:
- the candidate must equal its synchronized base with no footprint widening,
  that base must still be contained in the owner's live base, and the clean-tree
  verifier rechecks it at that revision;
- and only with digest-pinned validation evidence for each command the owner
  requires.

Two cases need none: a `no-diff-expected` skip checkpoint, which carries no
validation (the owner's copy of the task must still carry the tag), and an empty
required command list, which accepts a verified checkpoint with no validation
logs except that `verified_already_resolved` still requires a passing replay log
for each selector — as does a report-backed `verified_no_diff` or
`verified_already_landed` checkpoint that carries
`already_resolved_evidence.selectors`.

A `no-diff-expected` skip checkpoint carrying
`already_resolved_evidence.selectors` is refused. An accepted handoff moves the
task to `review`, which awaits owner approval — it does not merge. A failure
records its evidence and blocks the task. A release (a cancelled drain giving
back work it will not finish) returns the task to the backlog with its reason as
a comment.

Each settlement releases only this claim's reservation, and retries replay the
recorded outcome.

`orbit.drain.claims` lists the workspace's execution claims for inspection and
deliberate recovery: phase, age, reservation expiry, execution machine, bound
run, last recorded event, unresolved merge intent, and landing invalidation.

Two optional inputs select claims and leave each claim's rendering unchanged,
and they combine:

- `task_id`: only that task's claims.
- `state`: `active` for unsettled claims, `settled`, or `all`.

With no input the tool returns every claim the workspace has ever recorded,
settled ones included. That answer grows without bound and can exceed a
brokered caller's response limit, so a recovery read passes `state: active` or
the `task_id` it is checking. An unknown `state` or a malformed `task_id` is
refused as invalid input, never read as `all`.

Age, an expired reservation, and an absent local run are diagnostics, not proof
that a worker died — nothing here reclaims, rebinds, or repairs a claim.

`orbit.drain.claim.effort` reports, after the fact, the reasoning effort,
implementing model, crew and completed `invocations` a claimed leaf ran with
when its settlement carried none, so the owner's agent scorecards, ranking,
cost and token metrics cover the settled attempt.

- It is accepted only from the machine that ran the claim, for the leaf run
  bound to it, once the claim is settled. A claim that settled before the owner
  kept settlement records is accepted only when the task's history names it as
  pulled.
- It is attribution only: it changes no claim, task, run or settlement outcome.
- A value the claim already holds is never overwritten: the same value replays,
  and a different one is refused as `effort_conflict`, `model_conflict` or
  `invocations_conflict`, recording none.

`orbit.drain.claim.observe` reports that a claimed leaf is still running on this
machine and, with `memory_stalled_since`, that it is stalled on its own memory
limit. The host's sweep clock sends it; nobody needs to call it.

- It is accepted only from the machine running the claim's bound leaf, while the
  claim is claimed or running.
- It is diagnostic only: it changes no claim, task, run or reservation, and
  never renews a reservation. Attention stops relying on it after 15 minutes.
- A report without `memory_stalled_since` clears an earlier stall.

### Artifact and recovery tools

- `orbit.task.artifact` action `put` (`orbit.task.artifact.put`) stores up to
  1 MiB from a source file confined inside the workspace after symlink
  resolution (write evidence under `.orbit/tmp/`). Paths beginning with
  `review-` in any ASCII case are reserved for the review gate's system writer;
  the only agent-writable exception is the schema-checked `review-report.json`.
  Use a nonreserved name such as `examination-checks.json` for ordinary
  supporting evidence.
- `orbit.task.artifact` action `get` (`orbit.task.artifact.get`) reads one
  stored artifact by owning task ID and path (list first with `orbit.task.show`
  `field: "artifacts"`), bounded to 1,048,576 bytes. It returns `media_type`,
  `size`, and one byte field: UTF-8 text in `content`, or non-text bytes in
  `content_base64`.
- A supported raster image (PNG, JPEG, GIF, WebP) matching its declared type
  also gets an `image` content block over MCP. Shell tool JSON carries the
  bytes in `content_base64`; SVG, HTML and mismatched payloads stay opaque
  base64.
- `orbit.task.artifact` action `get` never writes a file: a write-target field
  (`dest_path`, `out`, `output_path` and similar) is refused as an unknown field.
  To save the bytes to a file, use the CLI with `--out`:
  `orbit task artifact get <id> <path> --out <file>`.
- `orbit.task.recover` dispatches recovery operations by `action`. Required
  fields per action (besides `action`, plus `workspace` when unbound or id-less):

  | Action | Required fields |
  |---|---|
  | `recover_claim` | `claim_id`, `expected_phase`, `status`, `reason`, `request_key` |
  | `requeue` | `id`, `reason` |
  | `resume_delivery` | `id`, `run_id`, `diagnosis` |
  | `repilot` | `id` |
  | `retry_handoff` | `handoff_id`, `expected_candidate_commit`, `expected_base_commit`, `expected_latest_attempt`, `expected_latest_state`, `reason`, `request_key` |
  | `revoke_handoff` | `handoff_id`, `expected_candidate_commit`, `expected_base_commit`, `reason`, `request_key` |
  | `review_reset` | `id`, `lineage_key`, `reason` |
  | `reconcile_review` | `mode`, `id` |

- `orbit.task.recover` action `repilot` (`orbit.task.repilot`) explicitly
  requests one new pilot assessment for a `proposed` or `backlog` task (operator
  authority on the owner, or a trusted live resident cycle holding `dispatch`
  for its mandate's own workspace via the broker):
  - foreign workspaces are refused with `resident_scope_refused`, cycles without
    `dispatch` with `resident_right_refused`, stale cycles with
    `resident_cycle_stale`, and other managed runs or unbrokered callers stay
    operator-only and are refused;
  - refuses pending/running pilots, live delivery, human crews and replica
    checkouts; never promotes or dispatches.
  - When the latest assessment holds promotion, the pilot re-checks holding
    findings and keeps fields untouched by the task's changes, falling back to a
    full assessment if the repository moved at its footprint, scope changed
    beyond a bounded edit, or the prior assessment is too old or was a re-check;
    `full` forces a full assessment.
  - A task tagged `no-pilot` is refused with `task_pilot_no_diff_task` unless the
    operator sets `force`. Tasks tagged `no-diff-expected` or its alias
    `no-diff-needed` are only skipped by the `task_pilot` routine, not
    explicit manual, dashboard, MCP, decision or edit pilot requests.
- `orbit.task.recover` action `resume_delivery`
  continues a stopped delivery through an authenticated cycle with the `recover`
  right, or for an operator holding the override with no cycle (see below). The
  supplied `run_id` selects the route, not the task's state. For a
  resident-cycle call, Orbit checks under the task lock for a quota hold
  recorded for that exact run.
  - If one exists, only quota continuation is tried, and its refusals are final:
    a hold that belongs to another task, a run whose checkpoints no longer match
    the hold, GitHub core quota that cannot be verified for the held account, or
    a hold that fails authentication. Source repair is not tried then. Without a
    hold for that run, resident source-repair admission runs.
  - A standalone operator call always uses source-repair admission, even when
    the exact run has a quota hold, and may be refused with source-repair
    diagnostics. Review status does not pick a route. It qualifies a task for
    source repair and, for a resident call with an exact quota hold, quota
    continuation. The two routes:
  - Source repair starts a recovery leaf for a blocked task's preserved
    delivery, or for a task in `review` whose stopped published pull request
    conflicts with its base on the recorded head. The leaf continues the
    preserved candidate on the current base and may edit it; it submits the
    candidate to the normal PR pipeline with review as the completion target.
    - Fresh validation and review run where their gates apply, subject to normal
      light-delivery exemptions. A blocked task requires before-PR or
      before-landing review policy; a review task whose pull request conflicts
      is admitted under any policy, including `review.timing = off`. Handoff
      remains at review, and landing requires separate `merge`
      authority. Limit: one resident recovery per task per rolling 24 hours,
      across mandates.
  - An operator holding the override runs the source-repair route outside a
    cycle with `orbit tool run orbit.task.recover` with `action: "resume_delivery"` (`id`, the exact held
    or failed `run_id`, `diagnosis`), for a blocked task or a task in `review`.
    The pull request need not conflict, the 24-hour resident limit does not
    apply, and review policy is not restricted.
    - The leaf's reservation records the operator and the diagnosis as the
      audited reason, and counts against the pull request's repair budget. A
      caller without the override is refused with a reason naming this command.
      To continue a quota-held completion from its existing checkpoints after
      the quota resets, use `orbit job resume <run_id>`.
    - That continues the held completion; an operator call to
      `orbit.task.recover` action `resume_delivery` requests a separate source-repair leaf and
      does not continue those completion checkpoints.
  - Resident quota continuation applies only to a task already in `review` whose
    delivery run is held on a GitHub core quota, once the quota has verifiably
    reset and the original account has capacity. Pass the exact held `run_id`.
    Orbit continues that run with the reviewed publication unchanged and
    completes it at `done`; no source edits, fresh validation or review, or
    `land` call follows.
    - It refuses a security task, an open decision (including a `block_triage`
      request), a run whose checkpoints changed, and a run that already has a
      resumed run.
  - The once-per-cycle limit covers both routes. The attempt is ledgered
    before admission, so a refused call also uses the cycle's one attempt;
    confirm the run before calling.
- `orbit.task.recover` action `retry_handoff` (`orbit.task.retry_handoff`)
  retries a stopped or uncertain authorized handoff on its explicit owner
  workspace (operator only; managed runs refused).
  - It compares the exact accepted candidate/base and latest attempt/state,
    requires a reason and durable `request_key` (replaying identical input
    returns the original landing run), and runs the normal landing job, which
    reconciles external intent and rechecks all merge gates.
  - See [distributed-drain-recovery.md](setup/distributed-drain-recovery.md) and
    [tool-surface-capability-operations.md](tool-surface-capability-operations.md) for
    `reconcile_review`, `review_reset`, `requeue`, `recover_claim` and
    `revoke_handoff`.

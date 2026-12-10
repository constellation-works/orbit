---
id: RB-39-owner-landing
type: runbook
summary: Let the owner land follower deliveries, and settle handed-off or stopped deliveries whose pull requests were updated or merged outside Orbit.
reader: "an operator who wants the owner to land followers' pull requests, or whose handed-off pull request changed outside Orbit"
question: "how does the owner land follower deliveries, and what happens when someone updates or merges one by hand?"
tags: [operations, distributed-drain, multi-host, delivery]
paths: ["crates/orbit-core/src/unit/distributed/**"]
related_features: [distributed-drain]
related_artifacts: [ORB-13663]
last_validated: 2026-11-29
---

# Let the Owner Land Follower Deliveries

Use this runbook to let the owner land what followers hand off, or when a handed-off or stopped delivery was updated or merged outside Orbit. Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) first; the deliveries come from a [follower's pull drain](./RB-37-follower-drain.md#8-start-the-followers-pull-drain), and [Claim inspection and manual recovery](./RB-38-claim-recovery.md) covers claims that stop before handoff.

## Let the owner land follower deliveries

To land follower deliveries the way `orbit run auto --complete` lands the
owner's own tasks, set this on the **owner** checkout, then restart its
long-lived processes so they read it:

```toml
[workflow]
distributed_completion = "done"
```

Followers pick it up on their next probe. A request built from the old
contract is refused with `ship_contract_mismatch` and retried with the new
one. From then on:

- Each accepted handoff is authorized in the same transaction that moves the
  task to `review`, and `task_landing_pipeline` starts at once. The task
  reaches `done` when the landing job has verified the merge.
- A provider transport failure (a TLS or request timeout, a reset
  connection, an HTTP 5xx) that interrupts the landing before it records a
  merge intent or requests a check rerun or branch update is retried by the
  same landing job against the same handoff: at most three passes, 20s and
  then 60s apart, within the job's check-wait budget. This includes the
  required-check evidence read for a blocked pull request; recovery still
  requires fresh check evidence for the accepted head. A credential,
  permission or rate-limit refusal is not retried. For pull requests, a
  landing job that still cannot observe the forge records its attempt `stopped`
  with typed `waiting_gate: forge_observation_unavailable` evidence and holds
  the run (`delivery_forge_observation_unavailable`) with the candidate in
  review instead of failing; the owner waiting-gate sweep re-observes the
  forge and opens the next attempt automatically within its retry budget (or
  an operator can use **Retry landing** / `orbit task retry-handoff`).
  Exhausted GitHub quota holds the same way, without in-run retries: a
  rate-limited read (core or GraphQL), or a merge the host's quota guard
  refused before sending it. A refused merge never reached GitHub, so its
  intent resolves as unmerged before the hold. The waiting-gate sweep keeps
  the gate closed while the host's quota record still shows `core` or
  `graphql` exhausted; the next attempt rechecks the accepted head and every
  gate before its one merge. If the owner's task store stays locked past its
  deadline while the hold's stop is written, no stopped attempt or typed
  waiting gate exists. The run still holds with the candidate in review and
  nothing merged, but its diagnostic says no stop or waiting gate was recorded
  and does not promise the sweep's re-observation. The attempt stays
  `dispatched` behind a terminal job, which the owner's landing outbox reopens
  as the next attempt without the waiting-gate probe or retry backoff; use
  **Retry landing** or `orbit task retry-handoff` to retry sooner. Other
  failures record the attempt `stopped` with the error, so the dashboard and
  `orbit.drain.claims` show the stop instead of an attempt left `dispatched`
  behind a finished job. A failure after the merge request was sent is never
  resent: the attempt keeps its unresolved merge intent, and the next attempt
  (**Retry landing**) reconciles that intent against the pull request before
  anything else.
- A section-gap draft (its live body is the body a recorded section gap
  created it with, or, for a PR published before that record existed,
  carries Orbit's missing-required-section note) returns for the same automatic repair described below. The
  `landing_stopped` reason names the missing headings and asks the repair to
  fill them or attach their evidence, then resume `pr_open`, which refreshes
  the body and marks the PR ready. If the automatic repair is already spent,
  the preserved candidate returns to the backlog under the same bounded
  requeue policy. A draft without section-gap evidence still stops in review; its reason asks the operator
  to mark the PR ready on the forge and retry landing.
- When a pull request's hosted check fails, the landing classifies each
  failed job from its failed-step log (the CI sweep's log read and error
  signature) before it stops anything:
  - **inherited**: the same signature fails on the candidate's base commit,
    or the landing branch has moved past that base and the same job passes
    on its tip. The landing updates the pull request's branch from the
    landing branch and waits for the checks on the new head. No agent
    runs. A failure that survives the update while the base stays red records
    `landing_waiting_for_base` in task history, with the reason, head and
    landing deadline, and the landing keeps polling. When the same jobs pass
    on a newer base commit, it updates again and rechecks, up to three
    cumulative updates for that handoff across polls, restarts and retries.
    Each update records `pr_base_update_reserved` before the provider call.
    If the same check still fails on a head that already contains a base tip
    where the same job passes, the failure is the candidate's: the landing
    stops for the one automatic repair, and the stop evidence carries the
    failed job, its signature and a log excerpt. A repair that is already
    spent returns the task to the backlog instead (below). A base that stays
    red waits until the landing deadline, then stops in `review` without a
    repair, saying the base never recovered. `orbit run auto --auto-fix` uses
    this same classification for that unmoved red base: it spends no repair
    attempt, waits out its completion deadline, and stops with a base-red
    reason. It does the same when the base has moved and the tip's same job
    has not concluded; a concluded tip job, or a tip that lists no such job,
    is not that hold. The owner merges that head only
    when it is a clean merge of the accepted candidate with a commit already
    on the landing branch.
    When the owner checkout has `origin`, adopting a newly observed updated
    head requires a successful fresh fetch of the landing branch, even if
    the initial fetch failed and the head and base are cached. A failed
    fetch stops adoption without spending rerun, update or repair budgets.
  - **transient**: the log shows the network or the runner giving out. The
    landing reruns the failed jobs within
    `workflow.ci_infrastructure_retry.max_attempts` (default 3) with exponential
    backoff from `workflow.ci_infrastructure_retry.backoff_seconds` (default 60).
    Reservations survive restarts. Exhaustion records a transient-class hold
    with its attempt count; candidate failures never use this path.
  - **base-suspect**: the failure's log cites repository files (`path:line`
    locations that name files at the head) that all lie outside the
    candidate's changed paths, and no same-signature failure on the base
    explains it. An earlier passing base run alone cannot attribute the
    failure to the candidate: an advisory database or toolchain can change
    without a base commit change. A successful same-check push run on the
    accepted base or a descendant through the landing tip, including a run
    that predates the candidate failure, authorizes one
    `gh run rerun <id> --failed` for the original `pull_request` run on its
    unchanged head. GitHub retains the original event's `GITHUB_SHA` and
    `GITHUB_REF` on a rerun
    ([GitHub documentation](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs)).
    Orbit CI's candidate-build jobs explicitly check out
    `github.event.pull_request.head.sha`; they do not build a merge with the
    current base. The change-scope job checks out the event's merge ref only
    to classify paths through the GitHub API, and builds no candidate code.
    Therefore this retry is not a fresh current-base merge check. A pass on
    the rerun clears the failure. If it fails with the same signature while
    the base has that successful same-check result, the landing classifies it
    as **candidate** and returns the task to the backlog for repair; it needs no further
    base run. A same-signature base failure stays
    **inherited**. The lookup examines up to 100 recent base-branch push runs,
    retaining the latest run per workflow and commit; evidence outside that
    window does not authorize the claimed landing's repair. This attribution
    policy belongs to `handoff_land` and independent completion recovery.
    `orbit run auto --auto-fix` instead admits a source repair on the first
    completion poll unless the failure is held as a known-red base. It does
    not require an unchanged-head repeat or eligible-set authorization first.
    With `auto_fix=false`, completion recovery keeps the non-mutating hold
    until a verified manual repeat answers the first failure. Surviving
    `ci_base_suspect` records are deduplicated by head, check and signature,
    even when the base tip changes. Every merge path separately checks the
    latest required results on the head being merged: neither flaky nor
    base-suspect attribution can clear a red check. A later passing run on
    that head, including a repaired head, must clear it before merge. A
    skipped or neutral required result passes only when no run of that check
    failed on the head.
    When the unchanged-head rerun's evidence cannot be read or
    authenticated for `max_base_ci_cycles` consecutive polls, a same-check
    base pass sends a flaky failure to candidate repair (or requeue once
    spent). For a candidate set with no cause evidence (no aggregate, no changed-file
    citation, and no transient, inherited, unknown or inconclusive job), an eligible
    set on a head with no prior rerun first gets one classification rerun on the
    unchanged head. `ci_check_rerun_reserved` spends the shared once-per-head budget
    before sending; a repeat candidate failure returns the task to the backlog.
    Other candidate failures keep their requeue route,
    and inherited failures keep their base update/wait route. Other failure
    classes stop in review naming the read failure, not `waiting_for_base`.
    Without decisive evidence, `handoff_land` holds the candidate in review
    as `delivery_base_checks_pending` after `max_base_ci_cycles` (default 3)
    observation cycles or the existing `max_wait_seconds` deadline (default
    3600 seconds), whichever comes first.
    A cycle is one landing poll that rechecks the same failed job against the
    accepted base ancestry.
    When those cycles end (the cycle limit, not the deadline), the landing
    reads the base once more: if the same check passed on a base-branch push run at a commit containing the
    candidate's base, with no same-check failure there or on the landing tip,
    the base is proven green. The failure is then reclassified **candidate**,
    recorded as `ci_base_suspect_reclassified` with the base run id, base SHA
    and check, and the task returns to the backlog for its repair run instead
    of holding. A missing pass, a red tip or an unreadable base keeps the hold.
    A hold at the `max_wait_seconds` deadline never reclassifies, even when a
    same-check base pass exists; only the cycle-limit read above can.
    Its hold evidence names the check, signature and missing rerun or base
    result for operator review. A log that cites no repository file, or cites
    a file the candidate changed, is classified as before.
  - **candidate**: anything else. The landing returns the task to the backlog
    with the candidate and the failed step's signature and log excerpt for
    its next repair run.

  For a repairable conflict or other repairable stop, the one automatic repair is a new claim on the same task, admitted to a
  pull. While the stopped claim is `repair_pending`, the task is
  `in-progress`. The repair is reserved for the executor that delivered
  the candidate, because it already holds the candidate's objects. Its next
  `orbit run auto --pull` pass takes the repair before any backlog task. No
  other follower ever takes it. If that executor stops pulling (its
  admissions stopped, its host offline, its window over), the owner's own
  `orbit run auto` drain takes the repair 30 minutes after the landing
  stopped:
  - Until then, each pass of the owner drain lists the task in its last
    pass's waiting tasks (`orbit run show <drain>`, the dashboard Drain
    card) with reason `repair_reserved`. The detail names the original
    executor and the time the owner takes over.
  - After that, the pass starts one repair-only pull drain against the owner
    itself, a one-pass `workspace_pull_pipeline` child of the drain marked
    `owner_repair_pull`. It reports the task as `repair_owner_fallback`,
    naming that pull run. The owner admits the pull's request under its
    local identity. It offers only pending repairs, never a backlog task.
    The owner wave admits the backlog.
  - The repair takes one of the drain's free slots. It passes the same
    crew screen as the drain's `--allow-crew` list, and the same OS,
    browser-kit and capacity screens as any pull. The repair pull inherits
    the owner drain's total workspace leaf ceiling, so unrelated active
    leaves count once against that ceiling. The owner reserves the due
    repairs' free slots separately from its backlog wave, and each pull
    allocation atomically checks shared occupancy before admitting work.
    The superseded claim
    settles `revoked` in the same commit, and the repair leaf runs on the
    owner as a claimed leaf.
  - An owner drain whose admissions are stopped, or that is held by a
    scheduled shutdown or has no free slot, starts no repair pull. Its pass
    says what the repair waits for.
  - A repair pull that ends without taking the repair, for example because
    its crew is not runnable here, has its own last pass, which says why.
    The owner drain starts another one 10 minutes after that pull ended.
  - To hand a repair back to its original executor before the owner takes
    it, restart that executor's pull drain.

  A **candidate** failure does not leave the task in `review`, regardless of
  whether an automatic repair has been spent. The owner ends the claim, keeps its
  candidate with the stop's reason, and returns the task to the backlog
  with history event `landing_repair_requeued`. That landing run is held as
  `delivery_landing_repair_requeue`, so it is not a failed run and it is not
  resumed. The task's next run resumes
  that candidate and repairs it with the failed check and its
  signature in its prompt rather than implementing afresh. It opens its own
  pull request, which closes the old one. A task returns to the backlog at
  most twice this way. The next such stop blocks it (history event
  `landing_repair_exhausted`), with a comment that carries that stop and
  every counted earlier stop. The candidate is still kept for the run after
  an operator unblocks the task, and that run starts with a fresh budget.

  A failed required check that no failed job answers, such as a provider
  app's aggregate beside passing analysis jobs, is classified too, so a job
  failure beside it never hides it. Its evidence is its own failure
  annotations, read as `--auto-fix` reads them (see
  [a failed check that no workflow produced](../config/07-crew-recovery.md#a-failed-check-that-no-workflow-produced)). It is
  **candidate** only when every annotated source file is one the candidate
  changed from its base. Annotations on other files, or annotations that
  cannot be read or validated, are **inconclusive**. A failed optional check
  that no job answers keeps its previous handling.
  An unclassified set (no readable job decided, including a failed required
  check whose log could not be read), an inconclusive set, and a transient
  set that has already used its one rerun (`failed again after its one
  rerun`) hold the landing run as `delivery_check_evidence_inconclusive`.
  The candidate stays in review.

  After a rerun or branch update, a stale failure for a job already acted
  on waits while replacement jobs register. That wait does not hide a
  separately failed required aggregate: it is classified on the next poll,
  even when every workflow job now passes.

  Transient, flaky and unattributed classification reruns share one durable rerun
  budget per head across owner completion and claimed landing. Inspect `ci_check_rerun_reserved`
  first: it stores the complete exact failed-job authorization before sending
  `gh run rerun <run> --failed`. Its note is one line naming the checks, PR, run
  and attempt; the complete plan, provider authentication included, is the
  entry's `decision` (`kind: ci_rerun_reserved`) in `orbit task show --json`
  history. Entries written before that carry the plan as a JSON note instead. A later `ci_check_rerun` means the request
  received a definite accepted reply. An absent reply record is ambiguous,
  not permission to resend. Restart and concurrent observations consume the
  same reservation without another request, repair charge or worker.

  The complete failed set must contain only independently eligible roots and
  authenticated dependency-only waiters. A genuine candidate sibling keeps
  its repair route and vetoes the workflow-wide retry. Unreadable/truncated
  jobs, steps or logs, pending/unknown outcomes, foreign events/identities,
  policy/source/lease changes or ambiguous dependencies hold explicitly.
  No check name or error-message match proves a dependency. Dependency-only
  records hold only when no other job failed. In owner completion, look for
  `pr_auto_fix_ci_rerun_hold` on the task: the hold expires after 15 minutes
  on one head (`pr_auto_fix_ci_rerun_hold_expired`) and the failure goes to
  the ordinary repair path.

  For a dependency-only waiter, the trusted workflow declares
  `ORBIT_DEPENDENCY_PRODUCER`, `ORBIT_DEPENDENCY_PRODUCER_SHA`,
  `ORBIT_DEPENDENCY_JOB_NAME`, `ORBIT_DEPENDENCY_STEP` and
  `ORBIT_DEPENDENCY_EXECUTION: isolated-source-v1`. The last binding promises
  that source acquisition precedes candidate commands, the workspace-owned
  invocation excludes ambient imports, shell hooks, tool search and configuration,
  and the actual producer bytes are re-established after the last candidate
  operation. Earlier steps share the workspace and could overwrite the checkout;
  the launch must verify runtime bytes, since blob parity alone cannot detect it.
  The adapter verifies the source promise against the record's `execution_contract`
  and immutable workflow bytes, not by interpreting a language or trusting a label
  alone. Inspect the actual invocation and its executable regressions when adopting
  it. This workspace uses an absolute isolated Python step shell, a cleared
  allowlisted environment, fixed system tool paths, fresh gh configuration and a
  raw `/usr/bin/git` byte check against the isolated base checkout before launch,
  anchored through hash-verified commit/tree objects from the immutable trusted base,
  excluding mutable refs, clean filters and replacement-object indirection. It executes those
  verified bytes without reopening the helper path.
  It executes the producer in a complete separate event-base checkout. An overwritten
  helper fails closed without evidence. The v1
  `orbit-dependency-evidence:` record binds the
  repository, workflow execution and producer revisions, run/attempt,
  waiter job/failed step and failed dependency identities. The adapter checks
  these against provider identities, the current required integration/policy,
  unchanged trusted workflow/producer blobs and the current event merge.
  Sparse or candidate-source producer checkouts, timeout/API/own failures,
  legacy/spoofed records and unresolved/cyclic dependency graphs give no
  dependency-only authority. Step-only dependency evidence and multiple
  workflows requiring a first retry hold in this initial bounded contract.
  Source-policy or merge-ref drift can therefore require operator inspection;
  it never relaxes a required check. The contract assumes intact runner/OS
  binaries, system libraries, Actions runtime and filesystem. It does not protect
  against same-user file tampering, process-loader injection such as `LD_PRELOAD`,
  privileged runner compromise or forged logs from a compromised runner. Those
  require a separate trusted execution boundary, outside this recovery authority.

  A passing retry answers only the checks that actually pass. Reviewed-head,
  review, merge and every current required-check gate remain in force. Only
  the reserved root's same-signature next attempt of the same PR/head,
  workflow and run earns candidate attribution. An unrelated identity or
  signature cannot inherit it or receive another first retry. Older PR heads
  without the producer need separately authorized operator recovery; these
  records cannot authorize them retroactively.
  Reruns and repairs are spent once. Inherited handoff updates are bounded
  to three per handoff. A
  failure past that budget, or one the landing cannot classify (its jobs or
  log are unreadable), stops the landing with the task in `review` and the
  classification in the stop evidence (`orbit task show <task-id>`).
  A completed job's failed-step log read is kept in the host's
  `<data root>/state/ci_job_log_cache/`, keyed by repository, run, job and
  run attempt, so later polls, landing passes and PR watchers reuse it
  instead of downloading it again. A rerun is a new attempt with new jobs,
  so it is read fresh. Only a readable answer from a job GitHub reports
  completed is kept; a failed, throttled or incomplete read is not. The
  cache holds at most 128 answers of at most 256 KiB each (32 MiB), drops
  the oldest beyond that, and ages entries out after 7 days; deleting the
  directory only costs the next reads.
  When GitHub rate-limits a job or log read for the host's account (an
  HTTP 403 or 429 naming the account, or a secondary rate limit), the
  landing classifies nothing around the gap: it records a
  `read_deferred` landing wait with the not-before (the later of
  `Retry-After` and `X-RateLimit-Reset`, or a 1–5 minute backoff when
  GitHub names neither), sleeps until then and reads again, up to three
  waits per landing pass. A not-before at or past the landing deadline, or
  a read still throttled after those waits, holds the landing as
  `delivery_forge_observation_unavailable` with the reset in the reason;
  `orbit job resume` continues it once the forge answers. Nothing is rerun,
  updated or repaired either way. The review-left PR watch records such a
  failure as `deferred` with the reset instead of `inconclusive`.
  Owner PR refusals also retain a versioned JSON diagnostic in the existing
  landing-attempt evidence string (`kind: owner_landing_refusal`,
  `schema_version: 1`), alongside its safe human-readable `reason.value`.
  The task status note, the handoff revocation reason, the repair leaf's
  stop text and a blocked repair comment carry that human `reason.value`,
  not the diagnostic object. Read the object from the stopped attempt, whose
  attempt number and owner run bind it to the accepted handoff; retrying the
  same handoff preserves that first attempt's evidence. Older plain-string
  evidence remains valid and is still shown as recorded.

  The diagnostic records the accepted base/candidate, latest typed PR identity,
  review and rollup, owner-owed contexts, final observed classification, and
  whether the required-check read was collected, failed to read/parse, or
  disagreed about the head. Its allowlisted required-check projection includes
  the provider's `isRequired` observations, **not** a separately versioned
  branch-policy snapshot. Missing, null, unreadable, unknown and collected-empty
  observations must not be interpreted as passing checks.

  Capture adds no provider requests. Only the latest status observation is
  retained; `status_observations` counts the observations it replaces. Each
  collection retains at most 32 entries with original count and truncation,
  and observation strings are redacted before a 512-character limit with
  original character count and truncation. The human reason has a separate
  4,096-character limit, retaining its beginning and final disposition when
  truncated. Arbitrary payloads, URL fields and transcript archives are excluded.
  Workflow prerequisites and emission proof are explicitly `not_collected` by
  this diagnostic, even if separate recovery work obtained its own evidence.
  A later workflow/job timestamp therefore cannot prove what the initial API
  returned or that a required check would eventually appear. These observations
  grant no wait, repair or merge authority and do not change existing deadlines.

- An older published head can also lack a currently required context while
  every reported check succeeded. With captured landing authority (or the
  owner's `auto_fix` completion authority), recovery can update the branch
  once when authenticated PR-run, integration, effective-rule revision and
  complete workflow source evidence proves the old event cannot emit those
  exact contexts and the freshly fetched descendant base does emit them.
  The adapter supports literal PR synchronize triggers, literal branch lists,
  unconditional jobs on supported literal hosted runners and its bounded
  single-axis literal matrix names. It also
  recognizes the adapter's finite live-PR-state REST projection and its exact
  open-state dependent condition, or the fixed fail-soft read that emits
  `unknown` on failure with an exact open-or-unknown dependent condition.
  Fallbacks that infer state from the event payload are unsupported.
  A job may also be narrowed by the exact `Change scope` job of `ci.yml`, and
  a job in that gate's full (non-docs) form may additionally need one to four
  distinct sibling jobs that are each in the same form with no further needs.
  Other needs/conditions, path filters,
  reusable jobs and dynamic evidence refuse this recovery. A check name or an unrelated successful push is insufficient.
  Every currently required and owner-owed check must actually succeed on the
  new head before the normal conditional merge.

  This uses the same cumulative base-update reservation as inherited failures.
  Absent-emission and auto-fix recovery get one update per repository/PR; only
  inherited handoff recovery may reserve further distinct heads and base tips,
  up to three updates per handoff, each recorded before mutation.
  The owner rechecks current handoff authorization and pinned native/review
  evidence in the owner claim/task transaction and again before the provider update; revoked
  or unreadable authority cannot reserve an update.
  Polls, sibling executions and restarts cannot reset it or extend its original
  absolute deadline. An ambiguous provider reply is observed against the
  remote head and exact clean merge tree; it never authorizes a repeated write.
  Expiry stops further provider actions and waiting; an exact existing merge
  can still settle through verified readback and the normal native gates.
  Pending checks retain their ordinary bounded wait, and missing emission
  never dispatches a source-repair agent.
- Claims admitted before the change keep their `review` contract and still
  need **Approve handoff**.
- Setting the key back to `review` (or removing it) stops unlanded handoffs
  authorized by the owner policy, once the relevant owner runtime has read
  the new setting (restart long-lived owner processes as above). The landing
  job refuses those handoffs with `owner completion policy withdrawn`. It
  does not stop a handoff an operator already approved, which keeps its
  separate operator authorization. Restore the key, or revoke the handoff
  and recover the claim.

Do not merge follower pull requests on the provider by hand. That skips the
owner's validation gate, and the owner still has to settle the claim.

The owner clock sweep resumes stopped waiting gates without an operator once a
fresh observation shows the base checks green or the PR's required checks passed
and mergeability ready. The stop's typed `waiting_gate` field distinguishes these
from candidate failures, conflicts and review refusals; opaque diagnostic text
does not authorize retries. The sweep uses the same guarded retry reservation
as **Retry landing**, preserves the accepted handoff, and records each retry in
`landing_retry_reserved` history. Automatic retries open at most attempts 2–4,
waiting at least 60, 120 and 240 seconds after each stop. Explicit retries count
toward this automatic ceiling and remain available after it is exhausted. See
[stopped owner landing retries](../config/05-workflow-validation.md#delivery-refusals-are-held). Older
stops without typed waiting evidence continue to require explicit recovery.

An authorized, stopped accepted handoff whose exact head is already merged
can use **Retry landing** on the owner. The public retry also accepts a
provider base-only update when fresh Git/provider evidence proves a two-parent
clean merge of the immutable accepted candidate with a descendant landing base.
It preserves the accepted candidate/base, native and review certificates,
foreign leaf binding and original stopped attempt. An already-merged update
requires its reported merge on the freshly fetched landing branch and the
exact clean delivery tree; readback settles it without a second merge. Initial
handoff acceptance remains strict, and the retry accepts no replacement-head
or provider-evidence JSON from the caller.

A source edit, foreign merge, failed fetch or unavailable proof cannot use
that exception. If deliberate operator recovery is needed, revoke the handoff
and use **Recover claim** to `blocked` (or `orbit task recover-claim`) on the owner before moving the task through
`in-progress` to `review`. The task keeps its original `job_run_id` and
`job_run_machine`. Changed source needs fresh review and validation; the old
certificate is never copied to a new head.

Reconcile that head instead, as an operator on the owner (the owner checkout
must hold the merged head and merge commit; `git fetch origin` there first):

```bash
orbit task reconcile-review inspect <task-id>
orbit task reconcile-review submit <task-id> --request <key>
orbit task reconcile-review status <task-id>
```

`inspect` shows the binding (run, host, claim, handoff, pull request, merged
head and base) and the `contract` a new key would freeze. It refuses with the
next step while a claim is live, the pull request is open or names another
repository or landing branch, there is no command to validate with, or
`workflow.purpose_crews.review` is unset or does not resolve.

The contract's `required_commands` are the accepted handoff's captured list
(`commands_source: accepted_handoff`). An accepted handoff always captures one,
so an empty list means that acceptance explicitly required no check; the
reconciliation then adopts the owner's `workflow.required_validation_commands`
at submission as its own contract (`commands_source:
owner_configuration_at_submission`, with `accepted_commands: []`) rather than
claiming the delivery was held to it. `review_crew` is `workflow.purpose_crews.review`
at submission; a pool contributes one member, preferring one that did not
implement the task, with `review_crew_source` naming the pool's layer.

`submit` freezes that contract into the record and admits one run of
`task_review_reconciliation_pipeline`: it runs every contract command at the
merged head (and each failure again at the base), has the contract's reviewer
inspect exactly that head read-only, and settles the reconciliation. Editing
the owner's configuration afterwards changes nothing for that record: every
attempt, including one admitted after a stopped run, uses the frozen contract.
If the frozen crew no longer resolves, the attempt fails and resubmitting the
key refuses until the crew is restored; a new key adopts the current
configuration. Resubmitting the same `--request` key replays a live or settled
reconciliation without running anything again; a new key starts a new
reconciliation. The
record lives in the owner's review store, separate from review-gate
certificates, and never changes the original run's identity or the merged pull
request. Agents cannot submit or dispose one.

The default text output includes this information; `--format json` returns the
full tool document. `status` prints one line per reconciliation with its id,
outcome, current run (when present), and exact next step. `submit` and
`accept-baseline` print that same summary for the resulting record, including
when a request is replayed. Use the printed id with `--reconciliation`.

`status` names the outcome and the exact next step:

- `accepted`: complete the task from review.
- `refused`: the reviewer left open findings (they are filed as one follow-up
  task), a command fails only at the merged head, or the delivery changed while
  the run ran. Fix forward through the follow-up, or submit a new key for the
  current head.
- `awaiting_disposition`: every failing command also fails at the base. Once a
  commit on the landing branch remediates it, record the decision. The command
  reruns that same required check at the named commit in a detached checkout;
  it records the output and refuses the disposition unless the check passes:
  `orbit task reconcile-review accept-baseline <task-id> --reconciliation <id> --command '<command>' --remediation <commit> --reason '<why>'`.
  The outcome becomes `accepted_with_disposition`; validation stays incomplete
  in the record.

  The remediation must contain the delivery as it landed. `submit` binds the
  commit the provider reports the pull request landed as (`binding.pull_request.landed`:
  its merge commit, squash commit or last rebased commit), and the disposition
  refuses, before running anything, a remediation that is not a descendant of
  it. A fix that reached the landing branch before the pull request merged
  passes the check without the delivery's code, so it would hide any failure
  the delivery added to the same command. Land the fix on top of the landed
  commit and name that new commit. Only the landed commit counts, not the pull
  request's head, which a squash landing does not keep. The disposition also
  refuses when the provider's answer (head, landed commit, task, claim or
  handoff) changes before or while the check runs; inspect and submit a new
  request key. A legacy all-pass `accepted` record can still authorize
  completion after the reconciliation consumer confirms its existing checks
  for task meaning, execution, handoff, pull request, merged head and binding
  integrity; schema 3 or earlier does not disqualify that outcome. The legacy
  restriction applies to baseline dispositions: a record written before the
  landed commit was bound (schema 3 or earlier) keeps its original validation
  and failed evidence, but cannot record a disposition or authorize
  `accepted_with_disposition`. Submit a new request key to reconcile the same
  head with an authenticated landed binding before recording a baseline
  disposition. Validation remains incomplete after a disposition, and the
  remediation must still contain the landed delivery and pass the required
  command.

On the dashboard, **approve** on a review task that has a handed-off claim
sends **Approve handoff** for the exact candidate. A plain status write would
be refused with `active execution claim requires a claim-scoped mutation`, which names the task and the claiming run.

**Stopping or cancelling a follower drain** ([ORB-13663], [ORB-13892]). All
three are safe; none strands a claim, and none fails a task that never ran.

- `orbit run auto --stop` (or the dashboard's auto **Stop**) closes the
  window. The drain keeps running until every admission settles, and the stop
  also runs a settle-only pass of its own. Its output lists the claimed
  leaves still running (`remaining_children` in `--json`).
- `orbit run cancel <drain-run> --confirm` (or the dashboard's **cancel** on
  the run, answering **Cancel** when asked whether to stop the leaves) is
  graceful. It returns at once with `cancelling: waiting for N leaves` and
  lists them (`waiting_leaves` in `--json`). The drain stops requesting work;
  its next pass releases every claim it had not launched back to the owner's
  `backlog`, with a comment naming the drain and your `--reason`. Launched
  leaves keep running and deliver their own handoff or failure; once every
  settlement has reached the owner, the drain ends `cancelled`. Meanwhile
  `orbit run show <drain-run>` prints a `Cancelling:` line and the
  `Claimed leaves:` it waits for (`.run.drain_cancel` and `.claimed_leaves`
  in `--json`), and the dashboard's run page shows the same.
- `orbit run cancel <drain-run> --confirm --force` (the dashboard's **OK** to
  stopping the leaves) does not wait. It stops the drain, records each running
  leaf's claim as released, stops the leaf's process group, and every claim —
  running or not — goes back to the owner's `backlog` with a comment naming
  the drain and the reason. The stopped leaves are listed as `forced_runs`.
  The release holds even with `--block`, which only decides how the stopped
  leaves' own local task couplings are left.
  A leaf that had already recorded its handoff is left to finish and deliver
  it. `--force` on a drain that already ended still stops the leaves it left
  running. It touches only what that drain carries: the leaves it admitted
  and, while it was live, those an ended drain for the same owner left
  behind. Never a leaf another live drain admitted.
- If the pull drain worker cannot be confirmed stopped, `--force` fails
  naming the drain and the signal outcome before finalizing the drain,
  stopping leaves, or releasing carried claims. This includes workers in
  another PID namespace or with an unverifiable identity. Stop the drain
  on its host and retry once its exit can be confirmed. A worker confirmed
  already exited permits forced leaf cancellation and claim release.
- A leaf `--force` cannot stop and see gone keeps its claim on the owner.
  Its worker might run in another PID namespace, or have an identity that
  cannot be verified. The cancel lists it under `unstopped_leaves` (the
  dashboard flags it) and exits 1. When the leaf is refused before the stop,
  nothing is released and the leaf delivers its own outcome when it ends. A
  stop that was signalled but not confirmed holds the recorded release
  (`release_held` in `pull_settlements`): it reaches the owner only once the
  leaf is seen to stop, so a second executor never starts the task beside a
  first that is still running. Stop that leaf by hand on its host.
- The MCP stop control uses `orbit_workflow` (or `orbit.workflow`) with
  `action: "auto"`, `mode: "stop"` and `force: true`. It stops admissions,
  then force-cancels each live drain as above (a local drain's task runs
  included). It fails, naming the leaves, when any leaf could not be
  confirmed stopped.
- A drain that is still queued, or whose worker is gone, is cancelled at once;
  its unlaunched claims go back to `backlog` and its live leaves settle
  themselves.
- Cancel prints a `Pull settlements` section, one line per admission, and
  `--json` carries the same list as `pull_settlements`.
- Prefer `--stop` when you only want no new work: it ends nothing. The
  dashboard's cancel prompt for a drain run says this too.

A graceful cancel waits as long as a leaf runs and its settlement is owed. If
the owner stays unreachable the drain keeps showing `cancelling` (each pass
reports the transport error); `--force` ends it, and anything undelivered stays
recorded for the retry below.

For the owner's local drain (`orbit run auto`), cancel still detaches the task
runs it started, which finish on their own; `--force` cancels them too. Each
one takes the default outcome of a direct cancel: its task returns to `backlog`
with its candidate preserved and the cancellation reason recorded, or moves to
`review` when its delivery already landed (a local fast-forward, or a merged
pull request on its delivery branch). Use `orbit run cancel <drain-run> --confirm
--force --block` to keep those tasks blocked instead, landed or not. The MCP
forced-stop control applies the same default outcomes. A pull drain's released
claims return to the owner's backlog through claim release, not the review
outcome. Stops are confirmed before each child is finalized. An unconfirmed stop is reported
under `unstopped_children` with the child run ID and reason; the CLI exits 1
and the dashboard flags the incomplete cancellation. The parent and children
that were successfully stopped remain reported as cancelled and `forced_runs`
respectively. The MCP forced-stop control also fails if a detached child
cannot be confirmed stopped.

The dashboard reports the same `pull_settlements` list after **Stop** and
after **cancel**: a one-line summary counting each outcome, with any
settlement that has not reached its owner called out (`owner_unreachable` and
`pending_delivery` say to run Stop again once the owner is reachable;
`launch_uncertain` says it needs manual recovery, below). When no window is admitting, the auto
card offers **Send pending results** only on a replica checkout and runs the same settle-only pass.
An owner checkout with no live window shows no stop or settle control.

Leaf delivery can still fail — the owner was unreachable when the leaf ended,
or when `--force` released it. The settlement stays recorded on the follower
as `settling` and is retried without a new drain. A live drain retries on
each pass, and a leaf's worker retries briefly (15s, 60s, 240s). After both
have ended, the OS clock sweep (`orbit clock tick`, every minute by default
after `orbit routine init --install-clock`; use `orbit clock enable` to resume
an installed paused clock) retries it: each tick opens the host's replica
checkouts too, only to deliver what their drains recorded. A tick never ends
unlaunched work, and it delivers a leaf's failure once the leaf's dead worker
is reconciled. On a host without the clock, flush it with
`orbit run auto --stop` in the replica checkout once the owner is reachable
(safe to repeat, and it needs no active drain), or by starting the next
drain. `orbit run cancel <drain-run> --confirm` on a drain that already ended
does the same flush. When the drain and its leaves died together, as when a
host OOM killed the user systemd manager and the clock with it, the
follower's `orbit run history` or `orbit run show` is enough: it marks each
run whose worker is gone `interrupted`, then settles what they left that no
live drain carries, a dead leaf's failure and the release of each claim the
drain never launched. It contacts no owner while a drain or leaf is alive. `orbit doctor` reports a
`pull-settlements` warning while any recorded settlement is undelivered: how many
wait, how long the oldest has, and `orbit run auto --stop` as the fix. The row
is `ok` once they are delivered, and on a workspace that never pulled. Every line
that leaves work for the operator says what to do next, and `launch_uncertain`
still needs the deliberate recovery below.

**Settlements an older binary stranded.** A binary before [ORB-13663] left a
cancelled drain's finished leaves `settling` and its failed leaves
`launched` with no settlement, and their owner claims `running`. After
upgrading the follower, run `orbit run auto --stop` in its replica checkout.
Delivered handoffs move their tasks to `review` on the owner, and the
failures move theirs to `blocked`. Inspect first: `orbit doctor` counts the
recorded-but-undelivered (`settling`) settlements. It does not see a failed leaf
that recorded no settlement (`launched`), so for a complete read-only list of
everything still holding a slot, query the database:

```bash
sqlite3 -readonly ~/.orbit/orbit.db "SELECT leaf_run_id,
  json_extract(record_json,'$.phase'),
  json_extract(record_json,'$.receipt.claim.task_id')
  FROM local_pull_admissions
  WHERE json_extract(record_json,'$.phase') NOT IN ('settled','idle','refused')"
```

If the owner revokes those claims in the meantime, the next pass cannot
deliver their settlements. The owner refuses each one as `stale_claim`. The
pass then looks up the claim on the owner, sees it has ended, and closes the
record locally (`closed_obsolete`). Its `refusal` records why. Those tasks still need an owner-side
status decision: set a task to `done` if its pull request merged, otherwise
move it back to `backlog`.

**A settlement the owner refuses while it still holds the claim**
([ORB-13979]) — for example, an owner that refuses a footprint widening onto
a path it protects — is an answer,
not a lost delivery, and repeats until an operator changes the owner. The
follower records the refusal on the admission (`settlement_refusal`), logs it
once, and keeps the record `settling` with its outcome unchanged; nothing is
lost. It is not a failed pass, so it does not degrade the drain, but the
drain requests no new claim while a non-delivery refusal is held (pass output
`refusal: settlement_refused: …` and `settlement_refused_holding: <count>`).
A delivery refusal, such as a changed pull request head, holds only its own
settlement; the pass can still claim other work. `settlement_refused` counts
both kinds. Drain
passes, the clock sweep and the leaf's worker deliver it again only after a
backoff that starts at one minute and doubles to at most 15 minutes, instead
of on every pass. `orbit run show <drain-run>` lists each one on a
`Settlement refused:` line (`.refused_settlements` in JSON) with the owner's
reason, the refusal count, the next attempt and the remedy, and a leaf's
`orbit run show` carries it on its `Claim:` line (`.pull_claim.settlement_refusal`).
Fix the condition the reason names on the owner. The next due attempt then
settles the recorded outcome and the drain resumes requesting. To retry at
once, run `orbit run auto --stop` in the replica checkout: an operator's
settle-only pass ignores the backoff, though it also closes the drain's
window.

To give the claim up instead, revoke or recover it from the owner's dashboard
(**Recover claim**, choosing `blocked`, `backlog` or another valid status) or with `orbit task recover-claim`. The next delivery on the
follower, whether a drain iteration or `orbit run auto --stop`, looks the
claim up, sees it has ended, and closes the record `closed_obsolete`, which
frees the slot. A claim whose bind the owner refuses before the leaf ever
launched closes the same way: the leaf is failed and never starts.

Handoff **approval** and **revocation** are owner-operator mutations (agent
capability cannot approve). Approval is reached from the owner's dashboard —
`POST /api/distributed/handoffs/<handoff-id>/approve`, governed as
`handoff.approve`. Revocation is reached the same way (`.../revoke`, governed
as `handoff.revoke`) and also as `orbit task revoke-handoff <handoff-id> --candidate <commit> --base <commit> --reason <reason> --request <key>`
(the operator tool `orbit.task.recover` action `revoke_handoff`). Never substitute `--complete` on a
follower or `orbit job resume`:

- Approval records one immutable candidate-scoped authorization and one
  landing-start request, and it does not merge. It carries the exact candidate
  and base commits you were shown, so a stale page is refused with
  `stale_claim` rather than approving whatever the owner now holds. Retries of
  the same request ID replay that decision instead of creating a second grant.
- Revocation invalidates pending landing permission and leaves the task in
  `review`; it requires a reason. Unresolved merge intent still has to be
  reconciled first — the dashboard refuses with `uncertain_merge_intent`, and
  so does the store.
- Pull eligibility and `agent` access never grant merge rights. A replica
  refuses all three actions with `replica_checkout`; route them to the owner.

## Operator updates and external merges of handed-off PRs

Follower acceptance records its `github-pr` reference in the same journal
commit that moves the owner's task to `review`. Retrying the handoff keeps
one reference; landing need not start for the dashboard to show the PR link
and **Fix PR** control. Existing repair-readiness checks still apply: a
foreign delivery without an owner-local delivery leaf shows the control
disabled. Recording its reference does not grant cross-host repair authority.

For older review tasks whose landing history names a PR but whose task has
no `github-pr` reference, run this on the owner checkout after upgrading:

```bash
orbit doctor --fix-missing-pr-refs
```

The repair uses the owner's accepted follower handoffs, preserves unrelated
references and all lifecycle, claim, reservation and landing state, and is
safe to repeat. It skips tasks that already have a PR reference and tasks
without an accepted PR handoff. Multiple distinct accepted PRs are ambiguous:
the command refuses that task rather than guessing from free-text history.
Inspect its accepted handoffs before resolving that ambiguity. Refresh the
task detail after repair to see its PR link and CI controls. No handoff
revocation, claim recovery or landing retry is needed for this repair.

A landing, `orbit.task.recover` action `retry_handoff` and auto-fix base-update admission
accept a pull request head that is the accepted candidate plus a
first-parent chain of base merges, such as a second **Update branch** an
operator ran on top of Orbit's own. Every extra commit must have exactly
two parents, the previous head first and a commit the freshly fetched
landing branch contains second, and exactly the clean merge tree of those
two. A head with any other change is foreign and needs `reconcile_review`.

A landing that is still waiting sees an operator merge on its next poll and
completes from it; its `landing_completed` history note carries
`"external_merge": true`. The external-merge settlement pass (clock tick or
`orbit task settle-merged`) also settles a stopped handoff that still
holds completion authority, with no revoke or recover step. It verifies the
accepted candidate and base, the whole update chain and the merged tree
against the fetched landing branch, fetching `refs/pull/<number>/head` when
the provider deleted the source branch. Then one claim-journal commit marks
the attempt merged, completes its landing request, ends the claim as landed
and moves the task to `done`, recording `external_merge_settled` with the
pull request, merge commit and verified head. Live owner jobs, unresolved
merge intents, unapproved handoffs and changed heads keep their existing
fences, and operator-revoked handoffs keep their existing settlement route.

## External merges of stopped native deliveries

The clock tick or owner drain admission pass can also settle a blocked or
stalled native delivery. Orbit matches a merged PR's number and URL, head
branch and target branch against the stopped completion run's publication
checkpoints. For an eligible non-backlog native delivery, the merged head
may be the exact published head, the authenticated final candidate of an
accepted complete review, or a verified clean base refresh of either
starting point: every commit added after that head is a clean merge of
commits already on the target branch, and the merge commit's tree is that
head merged onto the target. A preserved backlog owner publication settles
only at its exact published head, pull request and landing branch. A merged
head carrying any other commit does not settle. This works when the REST
quota is exhausted and the forge can still list merged PRs. The task
history records the PR, merge time and merge commit under
`external_merge_settled`. A closed, unmerged PR leaves the task where it was.

A hand-resolved base conflict changes the merge tree and does not qualify as a
clean base refresh. Automatic settlement and guarded desktop completion refuse
it; `reconcile-review` is for accepted foreign handoffs and refuses a local
run. An operator can close the local task explicitly after independently
verifying the stopped run, PR number, repository and branches, published head,
exact merged head and merge commit, and fresh review and validation for that
merged head. Record those identities and evidence on the task, recheck that the
forge still reports the same merged head and commit, then move a blocked task
through `in-progress` and `review` to `done` using the operator task update.
This is operator attestation, not automated reconciliation; do not use it for
an unreviewed, moved or misbound head. Ordinary completion gates still apply.

This differs from F2026-11-575: there, source-repair admission refuses a
retained publication earlier because validation-fix provenance is missing;
the merged local case above concerns settlement after a hand-resolved merge.

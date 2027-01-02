---
type: context
summary: "Reference for the edge cases of task-pilot holds, recovery failures, provider usage reads, completion retries and pull-request auto-fix, for someone changing Orbit or debugging one."
created_date: 2026-12-10
reader: "a contributor changing Orbit's crew-recovery code, or an operator debugging an odd case"
question: "what exactly does Orbit do in crew-recovery edge cases?"
---

# Crew recovery details

This page says exactly what Orbit does in each edge case of task-pilot holds, failures during recovery, provider usage reads, completion retries and pull-request auto-fix. Each part stands alone.

See [Provider failure holds and recovery](07-crew-recovery.md), [Final recovery](26-final-recovery.md) and [Pull-request repair](27-pr-repair.md) for the rules and settings each part builds on. An owner is the host that holds a workspace's tasks; a follower is another host that pulls tasks as claimed leaves.

**On this page**

- [The task-pilot routine's hold](#the-task-pilot-routines-hold)
- [Failures during recovery count too](#failures-during-recovery-count-too)
- [How each provider's usage is read](#how-each-providers-usage-is-read)
- [Completion and final recovery](#completion-and-final-recovery)
- [Auto-fix details](#auto-fix-details)

## The task-pilot routine's hold

### Which failures the routine reads

The routine reads recent runs on this host. It does not write a new hold record.

- It reads the failures `orbit run readiness --json` projects as `provider_auth_failures`.
- It also reads `provider_capacity` from held runs and older failed runs.
- The window is one hour of finish time, falling back to start time, then creation time.
  A recently finished failure stays in that window even when its pipeline was created
  more than an hour ago.
- Clearing successes use the same finish-time window.

### Which crews the pilot would draw

The pilot draws from the inspection-capable members of the first of these that applies,
after the usage-limit narrowing:

1. `workflow.purpose_crews.task_pilot`, when it has one;
2. `workflow.low_complexity_crews`, or the next tier up when none can inspect;
3. `workflow.default_crew`.

### Which crews a failure covers

- **Unavailability** covers every crew of that provider account on this host, because a
  failed login is the account's. That is the crew the failure names as its `account`,
  else the provider's crews without `env`.
- **Capacity** covers the crew the run ran as. When the failing step did not run as that
  crew, it covers every crew of the failing step's provider.

### Which crew a pipeline's failure counts against

The routine and the readiness auth-failure card share crew attribution.

| Job | Crew it counts against |
|---|---|
| `task_pilot_pipeline` | Its recorded task-pilot draw. For a run admitted before purpose pools, its `workflow.low_complexity_crews` draw |
| `blocked_task_recovery_pipeline` | Its `workflow.purpose_crews.final_recovery` draw |
| `finding_verification_pipeline`, recorded before that job was removed | Its prepared verifier partitions, including escalations |
| Other jobs | `resolved_crew` |

- These pipelines' `resolved_crew` names the tasks' crews, and does not identify the
  agents they dispatched.
- A missing draw counts as no known crew.
- A verifier failure counts for the partition whose recorded error the failure message
  carries.
- A verifier success counts only partitions with a recorded result.

A pilot's provider failure is recorded on the run itself. A failed pilot fan-out prefers a
provider-classified worker message over an ordinary failure message. That keeps the
provider marker even when an earlier worker failed on the work.

### When the routine's hold clears

The backoff is the first backoff in [the table](07-crew-recovery.md#the-four-kinds-of-provider-failure),
measured from the latest uncleared failure's finish time. It does not double.

Unavailability clears before the backoff ends on either of these:

- a successful run of that provider account on this host that started after the failure;
- a pull-drain auth probe that records `recovered_at` for that account on this host.

A success that started before the failure does not clear it, even when it finishes after
it. `provider_auth_failures` uses the same rule.

Capacity clears when such a success is of the held crew. When the hold covers the
provider, a success of any of the provider's crews clears it. A probe does not clear
capacity.

## Failures during recovery count too

Readiness and host purpose-draw holds also read trusted `provider.invocation.observed`
audit events. The CLI runner records the actual provider, crew account and invocation
interval, independently of the ordinary step and final-recovery decision.

So an authentication failure during step or final recovery holds that account in these
cases too:

- the primary error is unrelated;
- the parent later succeeds or ends held;
- the parent is still running.

The primary diagnostic remains intact.

- Each projection reads at most 200 recent invocation outcomes, in addition to its
  existing run pages. For standing `provider_auth_failures` groups, readiness also
  checks crew-indexed `provider_invocation_observed` events and then pages backward
  through up to 20 additional 200-event windows so a busy stream does not mask a newer
  matching recovery. It also performs a bounded per-run lookup (up to 200
  `provider_invocation_observed` events per run) for candidate successful runs on
  still-open host and provider pairs so crowded history cannot mask a run's recorded
  observation and trigger owner-config fallback. A run that reaches that per-run cap
  is treated as potentially observed and skipped for fallback inference. Host-hold
  projection still reads only the initial 200-event page.
- Unavailability and capacity keep the same backoffs and probe rules.
- Only a successful invocation or run of the same provider account on the same host
  clears it, and only one that started strictly after the failing invocation ended.
  Readiness matches hosts by machine ID when recorded. A run with no trusted
  `provider.invocation.observed` event for the provider still clears the account the
  owner configures for its crew, and, on the readiness card when the owner defines
  that crew without `env`, the crew's own account name. Once the run records an
  observation for the provider, only a matching successful observation clears the
  account.
- A successful primary invocation does not stand in for its recovery provider.
- Historical invocation ledgers, and free-text recovery decisions without trusted outcome
  events, remain unknown. Orbit does not infer authentication from agent prose or an exit
  code alone.

## How each provider's usage is read

A missing rollout, another thread's rollout or an unrecognized reading records nothing.
Other providers report no usage window.

### Codex

Orbit reads the last `token_count` with `rate_limits` in the run's own thread rollout,
reading at most the last 1 MiB. The rollout is
`$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*-<thread_id>.jsonl`, with `CODEX_HOME` from
`[execution.env]`, else `~/.codex`. The `primary` and `secondary` windows are
account-wide.

### Claude

Orbit reads the last stdout `rate_limit_event`. Orbit runs `claude --output-format
stream-json --verbose --include-partial-messages`, and the runner drops its redundant
`content_block_*` events before capture.

- Each `unifiedWindows` entry (`five_hour`, `seven_day`, …) is recorded, plus the
  currently limiting window if absent there.
- A non-empty `unifiedWindows` snapshot in which every entry (and any top-level
  limiting window absent from it) parses cleanly replaces that account's earlier
  `event` readings, removing windows it no longer reports, except `seven_day_opus` and
  `seven_day_sonnet`: those may be named only as the limiting window, so a snapshot
  without one keeps it. An event with only the limiting window, or with an unreadable
  entry, removes nothing.
- `seven_day_opus` and `seven_day_sonnet` carry their model.
- An overage window is recorded with `gating` off.

### Muse

Orbit reads the last stdout record with `payload.kind = "run_usage"` and an allowance
object. That is a `status` record in Muse Code 1.4.12, or `run.usage` in Muse Code
1.4.13.

- Each recognized `allowance.window` or `allowance.weekly` yields an account-wide
  reading. It needs a nonnegative numeric `used_percent` and a valid integer
  `resets_at_ms`.
- The reading is timestamped at run completion.
- Labels are preserved, and window lengths remain unknown.

### Grok

Orbit handles Grok's usage-limit errors, including a 402 response reporting an
exhausted Grok Build balance. When the error gives no reset time, the default
hold backoff applies. Orbit does not read the CLI login or poll the account.
Per-run token and cost data remain available. To set a spending limit, use
[`provider_limit_budgets`](20-provider-limits.md#budgets-for-providers-that-report-no-usage).

### Antigravity

The sweep and post-run quota checks use `agy usage --json` (agy 1.5.22 or later)
with a five-second host timeout. The resolved launcher can use its existing login,
including the macOS login keychain. If the command is unavailable or the account
needs sign-in, Orbit keeps previous readings. It never retries through print mode,
which can prompt for an authorization code when silent sign-in fails.

Verified with agy 1.5.30: the native command's top-level `command.name =
"usage"` / `command.data.groups[].buckets[]` reports `remaining_fraction`, `window` (`5h`
or `weekly`) and RFC 3339 `reset_time`. Orbit records percent used, 300 or 10080
minutes, and a valid reported reset. The reset is optional: when it is omitted,
`null` or an empty string, an otherwise valid bucket is still recorded without a reset
instant. A nonempty reset must be a valid RFC 3339 string; a malformed string or any
other value makes that bucket unreadable. It keeps the bucket ID as the window label.

**Scopes.**

- Shared buckets are scoped to Gemini.
- When the reading carries a separate Argon bucket, shared buckets are scoped to Flash,
  Pro, Neon, Carbon and Hydrogen instead, and Argon has its own scope.
- Third-party buckets are split into Claude and GPT scopes.

**Which earlier readings a new one removes.** The known buckets are `gemini-weekly`,
`gemini-5h`, `3p-weekly`, `3p-5h` and `gemini-argon-wtu-weekly`. A disabled bucket is
not counted.

- A reading in which every known, enabled bucket was readable removes earlier `event`
  windows and scopes of the account that it no longer reports. That happens in the same
  transaction, so they stop showing and gating without waiting for their old reset. An
  omitted, null or empty `reset_time` does not make an otherwise valid bucket unreadable.
- A reading with an unreadable known bucket upserts its readable windows and removes
  nothing. An enabled bucket is unreadable when a required field, or a supplied
  `reset_time`, does not parse into a reading.
- After such a reading, the unreadable bucket's earlier row, and any earlier scope it no
  longer reports, stay until a reading reads every known bucket.
- A complete reading clears an older account-wide `error` when at least one gating
  window is below 100% and no gating window in the reading is exhausted or at/above
  100%. It clears an older model-scoped `error` when a newer below-100% gating window
  covers that model and no exhausted window in the reading covers it. Other `error`
  observations keep their own expiry.
- A reading that parses to no windows removes nothing.

**What it never does.** It never reads assistant `response` text or treats token
accounting as quota. A five-second deadline and a 64 KiB output bound keep it advisory.
Unavailable commands, failed reads and unknown shapes record nothing and never fail the
run. Older versions without structured quota data can use
[`provider_limit_budgets`](20-provider-limits.md#budgets-for-providers-that-report-no-usage).

## Completion and final recovery

### Resume a published candidate

When the resumed phase revisits a published candidate, Orbit authenticates the exact host
commit, branch, preparation and synchronization checkpoints.

- An interruption after a replay rebase can continue before the new head is pushed. The
  old push and PR outputs still describe the previous publication.
- The setup pin remains immutable. Ancestry alone cannot authorize a changed HEAD.
- Missing or inconsistent provenance refuses the candidate.
- Resuming the phase reruns candidate validation, configured review and handoff evidence.
  The existing pull request is reused.
- Republication is leased to the exact previously published head, including when the
  repeated sync has no rebase left to perform. A changed or deleted remote branch refuses
  that push.

### A transient read failure during completion

A transient read-only PR or repository observation failure gets one host-authenticated
completion retry, within the original completion deadline.

1. The host first checks the unchanged publication, validation receipts and captured
   review certificate.
2. The retried completion reads PR state again.
3. It checks the published head and base before merging.

A host-certified managed rebase completed before publication is eligible, when its
successful sync receipt matches the published candidate. Ambiguous, altered or later
recovery remains governed. No source step or publication is replayed. The recovery
rationale records `transient-observation`.

Review provenance changes, and the retired capture-only after-landing timing, do not add
review obligations. New validation captures bind non-review inputs separately, so
review-only config drift can be checked against the candidate's captured obligations.
Older captures still require their original full policy digest to match.

### GitHub rate limits during completion

GitHub's rate limit on the automation account's reads is shared by every pipeline on the
host. Completion's workflow-prerequisite reads are the repository, pull request, branch
policy, checks, statuses and workflow runs it reads before landing, and the run, jobs and
pinned workflow file it reads after them.

When those reads are rate-limited:

1. Completion reads the reset from GitHub's `rate_limit` endpoint, which spends no quota.
2. It waits for the reset and reads again.
3. It waits at most three times for each read pass: the snapshot, then the evidence read
   around it.
4. Each wait ends before the completion deadline. That deadline is never extended, and is
   the only bound on the whole step.

- A snapshot that spends its three waits ends the step with GitHub's diagnostic. The
  evidence read around it never reads the snapshot again with a fresh count.
- A wait only precedes a repeated read. A reserved workflow rerun is never sent again by
  a retried observation.

**When the reset falls past the deadline,** the delivery step fails with GitHub's
diagnostic. Final recovery requeues the unchanged publication without an agent, recording
`provider-rate-limit`. The next run's completion waits for the reset within its own
budget. The task is not blocked and no decision request opens. The requeue still counts
toward final recovery's requeue bound. A claimed leaf's failure still goes to its
recovery agent.

### Read caches that save quota

The host's process keeps two small caches, so a completion poll can skip some repeat
reads.

- A worktree's repository identity is reused for ten minutes. Inconclusive snapshot
  evidence drops it early, so the next read fetches it again.
- A workflow file's contents at a full commit SHA never change, so they are reused while
  cached. The cache is shared by every worktree in the process and holds at most 256
  entries. It is emptied when a new read finds it full, and does not outlive the process.

A read the cache no longer holds, or that another process makes, spends quota again. Count
those reads when troubleshooting a rate limit.

While required check runs are still queued or in progress on a pinned head, completion and
landing polls also switch to two small reads instead of repeating full PR status or
`actions/runs` and `/jobs` listings: the PR's state, head and branches, then
`GET commits/{sha}/check-runs?filter=latest&per_page=100` (paginating only when `total_count`
exceeds the page). A PR that merged, closed, changed branches or moved to another head skips the
check-runs read and gets the full PR status on that iteration. Every check run must carry the expected `head_sha`; a stale answer is rejected, and once checks conclude, any required check fails, any check run fails when the polled names are a snapshot of the checks pending at the start, or a stale head is observed, Orbit ends the cheap poll and reads the full PR status on that iteration. Required-checks and jobs reads are conditional on what that fresh status shows: they are collected only when the resulting merge or failure-classification path needs that policy or job evidence. A refreshed rollup that still reports only pending checks refines to `Pending` before any required-check read and recovers without jobs reads, so the poll waits again.

**A red base.** While a required failure is the base's own, completion proves it once from
the workflow runs, jobs and logs of the head and the base. A later poll reads the pull
request and its GraphQL status rollup (without falling back to the multi-call REST rollup),
the base tip through Git, and the tip's runs of the failed checks. When one check failed,
that is one `core` read, filtered by `check_name`. When several failed, it is one `core`
read for each hundred check runs on the tip. It only waits while the head and its checks
(when GraphQL serves them), the merge state, the review decision, the base tip and the
tip's runs of the failed checks are all unchanged. It reads all the evidence again on any
change, when one of those cannot be read (including a head-moved rollup or a truncated
check-runs answer), when the tip passes every failed check, and every ten minutes. A merge,
a base refresh and a repair always rest on evidence that the same poll read.

**Sleeping longer.** Completion, landing and the review watch start at their poll interval
and double it, up to 120 seconds, while consecutive polls see no change. A change starts
again at the interval. A longer configured interval is kept.

### A changed review obligation

A changed review obligation refuses completion reuse and records `policy-changed`. A
review obligation is the timing, reviewer pool, budget, baseline commands or host
evidence.

- The existing bounded requeue preserves the branch and PR for a successor delivery with
  fresh validation.
- Any fresh independent review follows that delivery's selected review policy, which may
  be off.
- Changed candidate or base bindings, mutation or rewrite provenance, and missing or stale
  evidence keep their refusals, recorded as `candidate-changed`.
- Conflicts, red checks and permission failures keep their existing recovery path.
- A lost mutation reply never grants this read-only retry.

### A historical completion-repair grant

A historical supported completion-repair grant is a separate case. It may have renewed a
deadline without reaching a repair agent.

Fresh operator source repair can acknowledge that stopped lineage when these prove no
source or mutation effects: the host's unique grant record, the complete parent chain, the
receipt origin, the step audits, and the unchanged publication. Plain descendants must
keep the granted deadline and marker.

This admission creates a repair-only attempt, under current validation and review policy.
It preserves the old records, and inherits no completion, merge or automatic-fix
authority. See
[repairing a kept inline publication](../runbooks/RB-28-source-repair-published-pr.md#repair-a-kept-inline-publication-after-completion-expired).

## Auto-fix details

### How the watcher reads checks

On an open blocked PR, the watcher reads authenticated required-check policy for the
pinned current head.

- Queued or running required checks keep waiting within the original completion deadline,
  even beside a failed required or optional check.
- Repair admission waits until all reported required checks conclude. It includes every
  required failure from the latest policy read.
- A required check that current branch policy names, and that a freshly pushed head has
  not reported yet, also waits. It is never treated as passed.
- An unclassified or optional pending check grants no wait.
- Review gates and stale evidence stop the watcher.

### A failure goes to repair at once

Untouched-file or flaky attribution does not delay auto-fix. Unless the
[known-red-base path](#a-failure-the-base-already-has) applies, a source failure goes to
repair on its first completion poll. It needs no unchanged-head rerun or eligible-set
authorization. Suspicion alone never records `pr_auto_fix_base_red`.

### What a merge needs

Every mergeable head is checked against its latest head-bound required-check results
before merge.

- A red required result stays blocking, whatever its attribution. Only a passing rerun of
  that run, or a pass on the repaired head, clears it.
- Skipped or neutral reruns do not clear a required check that failed on that head.
  Neither does a skip when the head's check history is unreadable.
- A pass from a separate workflow run on the same head does not clear a failed required
  check either. GitHub does not report which pull request and base that run tested, so the
  refusal names both runs. Push a new commit to run the check again.
- A required check that concluded skipped or neutral without ever failing on the head,
  such as on a docs-only change, is satisfied, as branch protection reads it.

### A failure the base already has

A failed required check whose job log shows a code failure is compared with the current
base before a repair is admitted.

1. Orbit reads the latest push run of the same workflow on the exact base tip.
2. When that run lists no such job, ended it cancelled, skipped or neutral, as a
   docs-only or change-scoped commit does, or still has the job running,
   Orbit reads back along the base branch's first-parent history. It reads at most eight
   commits where the same job is not running, including the starting commit and any
   decisive success or failure. It can pass at most seven silent commits — omitted,
   cancelled, skipped or neutral — before a decisive result; after eight silent commits,
   it stops before reading another commit. A commit whose same job is still running is
   passed without counting toward those eight. The whole history read is capped at 20
   commits, including commits with a running job.
3. It stops at the newest commit whose same job ran to success or failure. A same job
   that ended without that verdict (`timed_out`, `startup_failure`, or any other
   non-verdict conclusion), a commit listing the job more than once, or an unreadable
   listing or history ends the search: no older commit supplies evidence instead.
4. It judges the failure there. A passing result on the tip counts directly. A passing
   result on an older commit counts only when that commit contains every base commit
   recorded red for this head. Behind a newer still-running job, a passing result counts
   only as proof the base was repaired: it must contain every recorded red commit and
   the fork point's red commit when known, at least one of those must be known, and the
   head must not contain the green commit already. A red result behind a still-running
   job is no evidence yet.
5. The head's fork point is read back the same way below, except that a fork-point result
   behind a still-running job is rejected: it proves neither that the failure is the
   candidate's nor that it was inherited.

**The base passes.** When every failed required job succeeds on the base and the PR is
behind, completion can refresh it with a clean merge of the diagnosed base commit. See
[Refresh a pull request onto its base](#refresh-a-pull-request-onto-its-base).

**The failure is the candidate's.** A green base alone does not prove that the base fixed
a failure. A same-job pass at the head's fork point identifies that failure as
candidate-owned. After the normal hold check clears, completion skips refresh and admits
ordinary repair.

**The base fails the same way.** A matching failure on the base is known red. The watcher
records it and waits within the completion deadline, spending no repair attempt. A
distinct candidate failure keeps the ordinary repair path and three-attempt budget.

### A wait while the base may be fixed

A failure the base already failed the same way at the head's fork point also waits,
without spending a repair attempt, while the moved tip cannot prove it fixed it. That is
when its same job is still running, skipped, cancelled or not listed and no earlier
commit proves the repair, or when its jobs cannot be read.

- Each poll evaluates the hold again.
- It is released only when the same job succeeds for every held check. That is judged on
  the tip, or on the newest earlier first-parent commit that ran it. The read covers at
  most eight commits where the job is not running, including the starting commit and any
  decisive result (at most seven silent commits precede a decisive result; after eight
  silent commits, the search stops before reading another commit), and at most 20 commits
  in all with those still running it.
- While a newer commit is still running the job, a green result behind it counts only when
  its commit contains every base commit recorded red for this head and the fork point's
  red commit when known, at least one of those red commits is known, and the head does not
  contain that commit already. A red result behind a still-running job is no evidence yet.
  A base that moves faster than its checks finish therefore ends the hold too.
- The refresh then runs when the head is behind. It merges the current tip, and the pull
  request's own required checks on the new head decide the merge.
- A green commit behind the tip must contain every base commit recorded red for this head,
  also when nothing is running.
- A newest finished result that is red keeps the hold. So does a base job that timed out,
  never started or cannot be read.
- When only an older commit finishes, an unchanged tip can hide it from the cheap poll. The
  full read every ten minutes finds it.
- Once a head is recorded that way (`pr_auto_fix_base_red`), a later poll that cannot read
  the base evidence again keeps waiting instead of repairing.
- The record names the failures the base was found with. While the head still fails one of
  them with the same diagnostic, the hold stands until the base passes that check on its
  tip, or on a commit that contains every base commit recorded red for this head. An older
  commit that passed before the base broke does not end it, not even the head's own fork
  point. When the base does pass, the head is refreshed rather than repaired.

### Refresh a pull request onto its base

If preflight finds that the base moved, completion stops before preparing the local merge.
The published head stays unchanged. The two kinds of head take separate paths.

| Head | Refresh |
|---|---|
| Reviewed: a before-PR review certified it | Merged locally in its candidate checkout, validated on the exact base, and returned for independent re-review before publication |
| Unreviewed | The diagnosed base is merged locally in its candidate checkout. Required candidate validation runs on that merge. Completion publishes the validated commit with a lease on the failed head |

- For an unreviewed head, the base can move after preflight. A validated merge may then
  already exist in the candidate checkout when the final publication check stops before
  the push. The published head remains unchanged.
- Each refreshed head is one merge commit. Its first parent is the candidate head, and its
  second parent is the diagnosed base commit.
- The refresh does not resolve a conflict. On either path, a conflict takes ordinary
  conflict recovery, which rebases onto the current base.
- If the diagnosed base is already an ancestor of the failed head, no merge is created.
  Completion takes the ordinary failed-check repair path.

### What a base refresh records

A base refresh records `pr_auto_fix_base_refresh` in task history before mutation. It
retains these in `auto-fix/<run>/landed-<failed-head>.json`: the failed and passing job
identities, the base commit each passing job ran on, and the exact base tip.

- Refresh validates the exact remote head ref and checks that the PR is still open while
  observing the asynchronously updated head. A forge read error ends that observation.
- Its owner-side reservation bounds base refreshes independently of the repair-attempt
  budget.
- Completion prepares one merge of the diagnosed base commit onto the failed head, and
  runs required candidate validation on that merge.
- A failed validation, or a base advance observed before publication, leaves the
  published head unchanged.
- For an unreviewed head, completion pushes the validated commit with a lease on the
  failed head. A reviewed head needs independent review of the merge before publication.

Old fork-point failure logs are unnecessary. The base's latest push jobs, read back from
the tip past commits that skipped the job, supply the evidence.

### When some checks are the candidate's and some the base's

When the head's fork point, read back the same way, passed the same job, the failure is
the candidate's, unless an earlier poll recorded the base failing with the head's
diagnostic. That check does not by itself end the comparison.

- When every failed required check is candidate-owned that way, completion spends no base
  refresh and admits one ordinary repair. That holds even when the pull request's one base
  update is already reserved.
- The same repair path holds when one check is candidate-owned and another is green on
  the base without a successful fork-point job, as long as no required check is known-red
  on the base.
- A known-red sibling wins over a candidate-owned check. The base fails that sibling with
  the same diagnostic, completion records `pr_auto_fix_base_red`, and no repair attempt is
  admitted.
- Other matching current-base failures also record `pr_auto_fix_base_red`.
- Ordinary agent repairs keep their existing admission history.
- Missing refresh or known-red evidence leaves the inherited-failure wait and the ordinary
  diagnosis path in place.

### Refresh after a failed unchanged-head rerun

A no-edit repair's unchanged-head rerun that fails again gets one base-inherited refresh
of the pull request. The refresh applies when all of these hold:

- every failed required check passed on a newer base commit, where the head's fork point
  conclusively failed the same job;
- no failed required check also fails on the base the same way;
- no failed log cites a path the candidate changed;
- the base tip is not already in the head.

The fork point's result is the newest success or failure of that job on its first-parent
history, read back under the same bounds as the base tip. Each read examines at most eight
commits where the same job is not running, including the fork point and any decisive
result, so it can pass at most seven silent commits before a decisive result. Missing,
cancelled, skipped or neutral jobs are silent; a still-running job does not count toward
eight. After eight silent commits, the search stops before reading another commit. It
examines at most 20 commits total. A completed job without a verdict (`timed_out`,
`startup_failure`, or another non-verdict conclusion), a job listed more than once, or an
unreadable listing or history stops the search with no result. A result behind a newer
still-running job at the fork point is rejected.

A success at the fork point marks that failed check as candidate-owned and adds no
refresh evidence. A base success at the tip counts directly; an older success counts only
when its commit contains every red commit recorded for this head. A success behind a
still-running base job counts only as proof the base was repaired: its commit must contain
every recorded red commit and the fork point's red commit when known, at least one of
those red commits must be known, and the head must not already contain the green commit.
A red result behind a still-running base job is no evidence. The refresh is held when a
base pass does not meet its applicable containment rule or when the comparison has no
conclusive base evidence.

**The write.**

1. The run reserves the pull request's base update before the write. It records
   `pr_base_update_reserved` with `evidence.cause: "base_inherited_refresh"`, and
   `pr_refresh` rows.
2. That evidence holds the rerun failure, fork point, landed base and per-check evidence.
3. The write merges the base tip into the head as one conflict-free merge commit. It never
   rebases or force-pushes.
4. Completion adopts the refreshed head only when it carries base commits alone, then waits
   for the required checks on it.

A head is refreshed at most once. A refreshed head that fails again takes the ordinary
check path. An applied refresh and a deferred throttled read are pending automatic
recovery, not holds. A rerun already spent in CI history holds without a refresh.

A hold's reason names why no refresh ran or why it was refused:

- the failure is not base-inherited;
- the base tip is already in the head;
- the write conflicts with the base: the conflicting paths are named and the head is
  unchanged;
- the forge refused it, or returned a result that is not a base-only merge;
- a reservation exists whose head did not move;
- the pull request's base update is spent;
- the pull request, base or evidence cannot be read.

### When a check repair is admitted

When a check repair is admitted, every watched task records `pr_auto_fix_head_failure`.
It holds the PR, the failed head, and each failed workflow check with its failed step and
normalized error signature. It also marks a failure outside its candidate: every failed
check has a diagnostic of its own, and none cites a file the candidate changed. Only such a
repair leads [other pull requests that fail the same way](27-pr-repair.md#failures-several-pull-requests-share).

- A repair that cannot clear the head holds the run. The task stays in `review` with its
  locks.
- If a `ci-failure-sweep` repair with that exact signature then waits on a selector the
  task's recovery added, admission reports the circular wait. It raises one owner decision
  on a human-crew task.

### A conflict after a check repair

A conflict is rebased onto the current base by PR conflict recovery. If a published check
repair then conflicts, recovery follows the contiguous auto-fix pushes the host recorded
for that PR, from this run or its authenticated retry ancestors.

- The stopped rebase's branch and original head must both match that repaired head.
- Its target base remains pinned.
- Missing, unrelated or disconnected push records cannot authorize a different head.

### An unreadable job log

Workflow rerun requests consider the latest run of each workflow on the exact head and
wait for any queued or running workflows on that head to settle.

When a required job's log is unreadable, auto-fix can rerun failed jobs once on the
unchanged head. That includes a truncated log with no complete failing command.

- The provider must authenticate one workflow and its full failed-job set.
- This uses the shared unchanged-head rerun budget and the original completion deadline.
- A second unreadable failure keeps the original stop.
- A readable result follows its usual classification.

### Rerun-planner refusals

CI rerun-planner refusals are kept on the owning task in
`ci-rerun/<execution>/diagnostics.json`. They include the observed PR, head, run and job
identities, the planner stage, and a redacted reason header capped at 1 KiB. These are
observations, not authenticated mutation authority.

- The single replaceable artifact keeps the first refusal and the latest 15 transitions,
  with an omitted-transition count. Identical consecutive reads add no history.
- A later successful planner read clears the current refusal.
- A changed head clears it before any completion hold. Earlier heads remain historical
  observations.
- Completion keeps its typed outcome beside this journal. It includes a current refusal
  in the stop diagnostic, including when the original completion budget expires.
- A diagnostic write failure is reported in a warning, and never grants recovery
  permission.

### A rerun-planner hold

A rerun-planner hold in owner-local `auto_fix=true` completion is bounded.

1. The owning task records `pr_auto_fix_ci_rerun_hold`, with the head and reason, when a
   hold begins on a head.
2. After 15 minutes on that head, or on the completion's last poll, the hold expires.
   `pr_auto_fix_ci_rerun_hold_expired` is recorded.
3. The failed checks take the ordinary repair path. Its known-red-base and evidence gates
   still admit a repair or stop with a reason.

A dependency-only record holds only when no other job failed. A failed sibling the logs
cannot tie to a changed file, such as a guardrail check, is still a candidate failure and
goes to repair.

### Final recovery after `complete_pr`

Final recovery after `complete_pr` re-reads required checks on the current head. It
receives each failed check's name and diagnostic evidence in `required_check_failures`,
independently of the earlier step error.

The exception is an untouched-path failure whose base evidence is still incomplete:

- no passing same-check base run exists yet; or
- the base run passes, but no same-signature `pull_request` rerun of the unchanged head
  is recorded.

That wait withholds `required_check_failures` for every check. The attempt requeues the
published candidate instead of diagnosing it. Pending, unreadable or changing checks
refuse a partial diagnosis, without renewing the completion watch deadline.

### A failed check that no workflow produced

A failed required check run that no workflow produced is repaired only from its own failure
annotations. An example is a provider app's aggregate result, such as a code-scanning
check beside passing analysis jobs.

The watcher reads the annotations from the forge, for the check run and app identity that
the head-bound required-check read reported. It requires a complete, unchanged answer
bound to the repository, pull request, head and base branch.

- Each failure annotation must name a relative source file that exists at that head,
  through an exact-head blob link, with a line and a message.
- A passing analysis job does not satisfy the aggregate. A failed workflow job beside it
  does not hide it. Every failed required check needs its own evidence.
- The answer is kept under `auto-fix/<run>/check-annotations-<failed-head>.json` before
  the repair is admitted, from the same attempt budget.

These stop the watcher without spending an attempt:

- duplicate, foreign, stale, truncated or changed provider answers;
- a missing identity;
- an aggregate without failure annotations;
- annotations on workflow configuration, on a path outside the checkout, or showing a
  runner or network failure.

### A failed check that waits on another job

When a failed required check is a dependency waiter, auto-fix uses the authenticated
workflow and job evidence to include bounded excerpts from the failed dependencies in the
repair input. If a dependency log or the complete proof is unavailable, the repair keeps
the waiter excerpt. It explains the gap using the run and job IDs from the provider.

### A job log too long to keep whole

A job log that exceeds the display or full-command retention limit can still supply
bounded failure regions.

- Recovery requires a fully scanned source, a complete command and region selection, and
  exactly one provider-reported failed step.
- Retained job and step columns must agree throughout.
- Raw job logs require a unique completed failed command.
- Missing provenance, conflicting labels and partial selections stop recovery without
  spending an attempt.

### What a check repair may change

An admitted required-check repair may change the source files needed to fix its evidenced
failure, outside the original task description or selectors. That includes a defect
already on the shared base. Ordinary step recovery keeps its candidate-scope boundary.

1. The repair writes the run- and head-bound scope record named in its recovery input. It
   explains the cause and each changed path.
2. The host checks that record against its admission and actual edits before committing.
3. It keeps a pre-commit copy under `auto-fix/<run>/scope-<failed-head>.json`, and the
   committed record under `auto-fix/<run>/<repair-head>.json`.
4. It widens task selectors with recovery provenance.

**Refused.** Missing or stale records, unexplained files, protected metadata, environment
files, symlinks and CI workflow edits are refused. Explanations are agent evidence for
review. They cannot grant a repair admission or bypass validation. Required commands, test
assertions and branch rules must not be weakened.

### When recovery selectors are released

Before a local drain or follower pull admits more work, the owner reconciles recovery-only
selectors against stopped local PR deliveries and their observed candidates.

- A selector is released only after an explicit candidate discard, or a verified candidate
  or publication that no longer changes that path.
- Original selectors stay.
- These keep their protection: live runs, unsettled claims, kept claim candidates,
  still-published repairs, uncommitted repairs that were not discarded, and unreadable or
  incomplete outcomes.
- Read-only readiness reports the last durable declaration. It does not perform this
  cleanup.
- Each cleanup records its released selectors and candidate observations in task history.

### Recover an absent protected check without an agent

An absent protected check can be recovered without an agent when all of these hold:

- the forge supplies complete effective classic and ruleset policy, including integration
  identity;
- it supplies an exact PR, head and base, and the latest workflow attempt;
- the source directly links the missing job to a failed API-read prerequisite;
- the failed step shows an explicit GitHub HTTP 502, 503 or 504.

Credential or permission diagnostics veto recovery.

**The workflow graph.** The complete latest provider job and step table is bound to the
immutable workflow and its bounded dependency graph. `--failed` repeats failed jobs and
every transitive dependent, even a previously successful `if: always()` job.

- Recovery requires one uniquely diagnosed failed read job. Additional failed jobs or
  unknown conclusions hold.
- Every source step of a previously executed selected job must be certified safe to
  repeat. That includes earlier and later steps, and action pre and post effects.
- Unknown provider steps, incomplete source or matrix coverage, and unsupported repeated
  actions hold.

**Jobs that never ran.** Previously skipped selected jobs with zero steps may perform
their first execution of the unchanged protected CI job. That includes analysis, local
setup, immutable actions and check-result publication.

- This requires an effective protected context bound to that source job, or its literal
  matrix family, and the captured GitHub Actions app.
- Its explicit token permissions may grant reads and check, status or security-result
  publication, never unrelated writes.
- Deployment environments, foreign credentials or secrets, and unsupported actions hold.
- Unrelated fresh release, issue or deployment jobs have no such authority.
- Fresh unprotected jobs qualify only when their commands are supported reads.

**What binds the authority.** Source equality at the event base and head, the original
actor, the PR, ref and head, the provider run, attempt and suite, and the app bind this
authority. Job names or action pins alone grant nothing. The complete effect scope is
revalidated before mutation.

#### Which read commands qualify

- A literal `gh api repos/…` REST read may use the default GET, or one explicit
  `--method GET`, `--method=GET`, `-X GET` or `-XGET`.
- Live PR-state workflows use `gh api --method GET 'repos/…' --jq '…' >>
  "$GITHUB_OUTPUT"`, with a fixed merged/open/closed projection producing one bounded
  `state` output. Its endpoint may interpolate only the provider's numeric PR expression.
- The historical `set -euo pipefail` / `state="$(gh api … | jq -er …)"` / local output
  and log template also qualifies unchanged.
- In that template, repository and numeric PR bindings are trusted, and jq selects one of
  the same three scalars. The only writes are isolated runner output and stdout.

These are finite command templates, not a general shell parser or a workflow-specific
exception.

#### Where the reads may run

- Repeated reads require GitHub-hosted Ubuntu using the default shell, `bash` or `sh`. The
  historical template requires `bash`.
- Containers, services, actions, working-directory and
  shell-startup/executable/host/config/output overrides hold.
- Token bindings must use the repository GitHub token. `GH_REPO` must use
  `${{ github.repository }}`, and `PR_NUMBER` must use the provider's numeric PR.

These hold without reservation or rerun: other options (including fields and input
bodies), GraphQL, API writes, comments or echoed commands, arbitrary jq, pipelines outside
the historical template, and ambiguous shell composition.

#### Which workflows the adapter reads

- The adapter accepts literal job names and a bounded single-axis literal matrix: at most
  100 jobs and 256 KiB of workflow source.
- A global cycle check visits each node once and each edge twice, including unrelated
  dependencies, so converging paths cannot multiply work.
- Cyclic, unresolved, dynamic or ambiguous dependencies hold.
- The workflow blob must match both the event base and the exact PR head. That proves the
  merge-ref workflow uses that graph.
- Changed definitions, incomplete pages, source, jobs or logs, and additional
  administrative rules hold.

### The infrastructure rerun reservation

Before rerunning failed jobs, the owner reserves one infrastructure rerun per repository
and PR. The reservation covers all heads, resumes and sibling executions, and is taken
under the primary task's write lock.

- Its original policy, workflow source, identities and log are kept in history and in
  `auto-fix/<run>/infrastructure-<workflow-run>-original.json`. Replies and observations
  are kept beside it.
- This budget is separate from the three agent repairs, and draws no crew.
- A lost reply spends the reservation. Later polls and resumed executions observe the
  current attempt and status, without repeating the mutation.
- A second failure, a superseded attempt, changed policy or identity, or an absent
  protected result holds the PR in review.

Reads, the mutation and waiting share one absolute completion deadline.

- Before each prerequisite policy, API, source, remote or log read, including log
  fallbacks, the adapter refuses an expired budget. It clamps the subprocess timeout to
  the remaining milliseconds.
- Expiry during a read prevents the next request, and any new rerun or merge.
- Pre-mutation revalidation uses that same deadline.

### What stops the watcher

These stop the watcher with the reason:

- approvals, permissions and admin rules;
- unknown status;
- unreadable evidence outside the retries above;
- other infrastructure failures;
- optional checks failing alone.

A runner or network failure in a failed job's log holds as
`delivery_runner_or_network` without launching a repair agent. Other
non-repairable stops leave the leaf stopped in `review` with the reason.

Closed or merged PRs, and heads superseded by a newer push, get no repair.

### The attempt ledger

Each admitted attempt is written to the primary task's history before any agent starts.
The entry holds the PR, head, blocker, attempt number, crew and the draw's source.

- That record removes duplicates across polls, restarts and owner and follower overlap.
  One run repairs a PR head at most once per blocker.
- A later run that finds the same head still blocked, after the earlier attempt's run
  ended, is admitted as a new attempt. That is when the earlier one published nothing, or
  the head still fails. An attempt whose run may still be live keeps refusing.
- The ledger caps each PR at three repairs across all heads and runs.
- Source-repair reservations for the same PR draw from that budget too. Each one leaves
  the watcher one fewer attempt.
- An entry whose note is missing or malformed is never counted as absent. Admission,
  publication, hand-back, the inherited-failure refresh and merge quota recovery each
  refuse, and the refusal names the entry's event and time.

When the budget runs out, the watcher stops with `auto_fix_budget_exhausted`. Its message
reports the combined spend (`N repairs are spent`), the source-repair reservation count
and the watcher attempts. The attempt list can be empty when reservations used up the
budget.

### A resumed job's repairs

A resumed job inherits repair admissions, and contiguous publication edges, only from its
durable, same-job retry ancestors.

- It can keep watching a published repair.
- It can validate and lease-push an admitted local repair left committed before
  interruption.
- Unrelated runs confer no authority. PR, branch, exact-head and review guards still
  apply.
- A later base conflict leases against that authenticated current head, keeping the
  original publication checkpoint as provenance.
- The refreshed candidate passes captured validation before publication, or before
  returning for independent re-review. Concurrent remote movement is refused.
- Resume spends no new repair attempt merely to finish an inherited repair, and grants no
  merge authority.

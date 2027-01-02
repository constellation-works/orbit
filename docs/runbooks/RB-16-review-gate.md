---
id: RB-16-review-gate
type: runbook
summary: Find out why the review gate blocked, held or requeued a task, decide how to move it on, and look up how the gate reaches each outcome.
reader: "an operator whose task the review gate has blocked, held or requeued"
question: "why did review stop this task, and how do I move it on?"
tags: [operations, review-gate, delivery]
paths: ["crates/orbit-core/src/app/review/**", "crates/orbit-core/src/app/run/resume/source_repair/**", "crates/orbit-core/assets/jobs/task_pr_pipeline.yaml", "crates/orbit-core/assets/jobs/task_claimed_pr_pipeline.yaml", "crates/orbit-engine/src/executor/automation/vcs/delivery/failure/handoff.rs", "crates/orbit-engine/src/executor/automation/vcs/delivery/failure/ownership.rs"]
related_features: [review-gate]
related_artifacts: ["ORB-13989", "ORB-13992", "ORB-14194", "ORB-14849", "ORB-22808"]
last_validated: 2026-12-29
created_date: 2026-10-04
---

# Operate the Review Gate

Inspect the task to find why the review gate stopped it and how to move it on. Use this when a task is `blocked` with a `review_gate_escalation` or `review_timeout_requeue_exhausted` event, was requeued after a reviewer timeout, is `in-progress` awaiting named external evidence, sits in `review` with an open PR a before-landing review did not approve, or you need to read what a review did to a delivery.

```bash
orbit task show <task-id>                 # status, the escalation note, comments
```

**On this page**

- [Find what the gate did](#find-what-the-gate-did)
- [Decide what to do next](#decide-what-to-do-next)
- [Verify the delivery](#verify-the-delivery)
- [How the gate decides](#how-the-gate-decides)
- [Before-landing review](#before-landing-review)
- [Timeouts, interruptions and repairs](#timeouts-interruptions-and-repairs)
- [Evidence holds](#evidence-holds)
- [Baseline claims and known red](#baseline-claims-and-known-red)
- [Host sandbox tests](#host-sandbox-tests)
- [Terms](#terms)
- [Related references](#related-references)

<a id="2-inspect"></a>

## Find what the gate did

Placeholders: `<task-id>` is the blocked task, `<run-id>` the delivery run in its status note, `<branch>` the [candidate](#terms) branch the handoff names, and `<base>` its pinned base.

```bash
orbit task show <task-id>                 # status, the escalation note, comments
orbit task show <task-id> --json | jq .review   # verdict, commits, findings, budget
orbit run show <run-id>                   # which step failed
git log --format='%h %an %s' <base>..<branch>   # the implementation and reviewer commits
```

The `review` field is absent, so `jq` prints `null`, until the task has review evidence.

### Read the settlement comment

[Settlement](#terms) posts one comment per task. For example (excerpt):

```text
before-PR review settled attempt `rvw-…`: verdict **accept_with_fixes** (assurance: …).

Findings:
- `F1` [high, fixed] Missing bounds check on the reader
  - Changed: added the length check and a test (src/reader.rs, tests/reader.rs)
- `F2` [low, disposed: intended behaviour] Log level

Accepted with the reviewer's fixes as a separate commit; … Full certificate: `review-gate.json`.
- Reviewer: crew `reviewers` (…)
- Implementation: `<sha12>` on base `<sha12>` (1 commit(s), unchanged by review)
- Reviewer commit: `<sha12>` `fix: … [<task>]` by orbit[<model>] <reviewer@orbit.invalid> (default address)
- Validation on final candidate: … record(s) […], complete: …
- Reviewer runtime: …s of … min
```

The lead line keeps its form. Evidence lines appear only when they carry information:

- the reviewer commit;
- the final candidate, when it differs from the implementation;
- widened selectors;
- [owner](#terms)-required checks, when any are configured;
- failed diagnostics, retained checks and an escalation.

Commits are shortened to 12 characters. The full [certificate](#terms) is the `review-gate.json` artifact, and the typed settlement on the task history carries the full commit ids.

### Read the full evidence

The full evidence is in the task artifacts `review-manifest.json`, `review-report.json`, and `review-gate.json`:

```bash
orbit tool run orbit.task.artifact --input '{"action":"get","id":"<task-id>","path":"review-gate.json"}'
```

Caller-supplied artifacts on task updates, including updates that start a task, cannot write the reserved `review-*` namespace. The exception is a schema-valid `review-report.json`. The gate's system writer owns certificates and other review records. Paths are canonicalized before admission, and a rejected start artifact leaves the task and its artifact batch unchanged.

<a id="3-decide-a-blocked-review"></a>

## Decide what to do next

Identify the failed step from `orbit run show`, then act on the row that matches.

| What you see | What it means | What to do |
| --- | --- | --- |
| A `landing_review*` or `landing_push` step failed | A before-landing review did not approve. The PR is open and unmerged, and the task is in `review`. | [A before-landing review did not approve](#a-before-landing-review-did-not-approve) |
| `review` timed out | The reviewer ran out of wall clock. | [The reviewer timed out](#the-reviewer-timed-out) |
| `review_gate_settle` refused with `review_gate_blocked` | The reviewer left an open finding (`reject`) or could not finish (`incomplete`). | [The reviewer rejected or could not finish](#the-reviewer-rejected-or-could-not-finish) |
| `review_validate` failed | The reviewer's fixes broke a required command. | [The reviewer's fixes failed validation](#the-reviewers-fixes-failed-validation) |
| A `[BLOCKED]` pull request whose candidate is sound | The environment or infrastructure failed, not the work. | [Resume a sound candidate](#resume-a-sound-candidate) |
| `review_gate_admit` held with `review_budget_exhausted` | The candidate's one review, or its minutes, are spent. | [The review budget is spent](#the-review-budget-is-spent) |
| A claimed reviewer reported `incomplete` because its manifest or report call was refused | The coordinator route refused the call. | [A claimed reviewer's call was refused](#a-claimed-reviewers-call-was-refused) |
| The task is `in-progress` with `review_awaiting_evidence` | The review holds for named external evidence. | [Evidence holds](#evidence-holds) |
| The task is in `backlog` under `baseline_red_hold` | The pinned base fails a required check. | [Red base holds](#red-base-holds) |
| Final recovery archived or requeued the task | The failure handoff did not run. | [Final recovery already settled the task](#final-recovery-already-settled-the-task) |
| A follower's pull request merged at a head other than its reviewed candidate | The merged head cannot be re-gated. | [A follower's pull request merged at another head](#a-followers-pull-request-merged-at-another-head) |

### A before-landing review did not approve

A `landing_review*` or `landing_push` step failed. The PR is open and unmerged and the task is in `review`.

1. Read the findings comment and the run record for the reason and preserved repair.
2. If the reason is `push_lease_lost`, the PR branch moved after the review settled. Inspect who pushed before deciding.
3. Decide:
   - To keep the change, fix it on the PR branch and land it with an operator decision. Or re-queue the task for a fresh run: a new [lineage](#terms) reviews the new candidate, and the requeue closes this PR.
   - To drop it, reject the task. Orbit closes the PR then.

`review_repair_after_merge` means the pull request was merged at the head the review settled on while the repair was still unpublished. The run record names the preserved ref. The merged pull request does not contain the repair, so:

1. Fetch the preserved ref.
2. Cherry-pick the named range onto the base.
3. Open a follow-up pull request.

What the handoff did with the reviewer's commit is in [What happens to the reviewer's commit](#what-happens-to-the-reviewers-commit).

### The reviewer timed out

1. Read the retained partial report and timeout handoff. The first timeout requeues automatically.
2. If `review_timeout_requeue_exhausted` blocked the task, repair the candidate or record an operator decision before continuing.

Requeueing the same implementation tree does not renew its automatic timeout allowance, even when the reviewer left different partial repairs each time. See [How the timeout allowance counts](#how-the-timeout-allowance-counts).

### The reviewer rejected or could not finish

`review_gate_settle` refused with `review_gate_blocked`: the reviewer left an open finding (`reject`) or could not finish (`incomplete`).

1. Read the open findings and the `Escalation:` line in the comment.
2. Fix or re-scope the task.
3. Re-queue it for a fresh run. A fresh run starts a new review lineage with a full budget.

```bash
orbit task update <task-id> --status backlog
```

### The reviewer's fixes failed validation

`review_validate` failed: the reviewer's fixes broke a required command. The handoff pushed both commits, and the failure text names the command.

A reviewer path outside the task's selectors does not fail the step. It widens the selectors, recorded as a `context_files_widened` entry in task history.

1. If a widened path is not in intent, record that on the task.
2. Then re-queue it.

### Resume a sound candidate

A `[BLOCKED]` pull request whose candidate is sound failed on the environment or infrastructure, not the work. Resume it rather than re-implement it.

1. Wait until the task's run has stopped.
2. Requeue the task:

   ```bash
   orbit task requeue <task-id> --reason '<why it can continue>'
   ```

The next run adopts the same branch, head and pull request, then validates it afresh and lands it. Review follows the successor run's own captured `review.timing`, as [Which review a requeued candidate gets](#which-review-a-requeued-candidate-gets) describes:

- `off` skips independent review (`review_before_landing_off`).
- `before_landing` (for example `--review before-landing` on the successor run) reviews the published candidate in its before-landing review.
- The supported legacy `before_pr` (or `--review before-pr`) gates it before push.

Requeue authentication preserves the publication independently of that timing; it does not select review for the successor.

A changed task specification is refused, with `--discard-candidate` as the exit. That flag closes the task's undelivered Orbit pull requests and reruns from scratch. See [Requeue a blocked task onto its published candidate](./RB-27-requeue-published-candidate.md#requeue-a-failure-handoff-task-onto-its-published-candidate).

### The review budget is spent

`review_gate_admit` held with `review_budget_exhausted`: the candidate already had its one review (`review_candidate_reviewed`), or its reviewer spent `review.minutes` (`review_minutes_exhausted`).

Both admission and the early minutes preflight end the run [`held`](#terms), outside failure counts, without retry, recovery or a failure handoff. The task status, ledger and operator recovery text are preserved; no new review is reserved.

1. Renew it only with a recorded decision:

   ```bash
   orbit task review-reset <task-id> --lineage '<exact-lineage-key>' --reason '<decision>'
   ```

2. Then resume the held local run.

#### A claimed leaf's budget is spent

A **[claimed leaf](#terms)** keeps that ledger on the executing host until settlement copies it to the owner. A claim is one attempt and keys its own lineage, so its budget is not reset and the leaf is not resumed. The gate's refusal names `orbit task requeue` instead of a reset.

When final recovery escalates a `review_budget_exhausted` lineage, the escalation's open decision request holds the owner's requeue command in its `operator_detail`. That text names the owner host.

1. Read it with `orbit task show <task-id> --json` under `open_decisions[]`. The task comment records the escalation header (`outcome=escalated`) and one line with the summary and next step (or `decision: <id>` only when no human action is set). The full diagnosis lives at `decision.outcome.escalation.diagnosis` on the `final_recovery_decided` history entry and in the decision request's `operator_detail` (with the route).
2. Run the command on the owner, not on a replica. A replica does not hold the task, and it refuses control-plane writes. The command has this form:

   ```bash
   ORBIT_OPERATOR=1 orbit --root <owner-global> --workspace <owner-workspace> task requeue <task-id> --reason ...
   ```

The operator runs it as written, from their own shell in any working directory. Orbit ignores `ORBIT_OPERATOR` inside an agent or managed run. `--root` is the owner's Orbit data directory and `--workspace` is the registered workspace id; `--root` alone does not select a checkout.

The task's next claim continues the candidate the failed claim kept. When that claim kept no candidate, it implements the task afresh. Either way it runs under a new admission with a review budget of its own. `orbit job resume` of the held leaf stays refused.

### A claimed reviewer's call was refused

On a distributed drain follower, the reviewer's `orbit.task.artifact` action `get`/`put` reaches the owner only through the run's coordinator. The coordinator is the step runner outside the sandbox. It carries those two calls and a claimed worker's other owner calls, and nothing else. The refusal names the cause:

| Refusal | Cause |
| --- | --- |
| `review_attempt_stale` | The reviewer ran past its attempt, or the attempt was settled. |
| `review_manifest_stale` | The owner holds another attempt's manifest. |
| `stale_claim` | The owner released, failed, revoked or superseded the claim. |
| `claimed_review_bridge_refused` | Another activity, path or field. |
| `claimed_owner_bridge_refused` | A `review-*` call naming another task, refused before any review scope. |
| `owner_route_unavailable` "could not reach this run's coordinator" | No usable response. The run skips recovery and preserves release evidence while the owner holds the task for an operator decision. |

1. Preserve the exact call, and inspect the task, run, claim and review ledger before recovery.
2. Do not replay a stale, expired, settled or cancelled attempt.
3. A transport loss has an unknown outcome and must use existing idempotent or reconciliation behavior. It does not authorize a new claim or report.
4. Only after normal terminal settlement, no live owner and cause diagnosis may existing task authorization start a fresh attempt.

An `owner_route_unavailable` naming a missing `ORBIT_PLUGIN_BROKER` is a launch or binary capability failure. Confirm the installed executable hash and launch configuration.

Never add SSH credentials to the sandbox or attach a report by hand. If report PUT is refused, the gate fails closed on its missing or invalid artifact. See [claimed-review artifacts](./RB-03-claimed-review-artifacts.md).

### Final recovery already settled the task

If the run's final recovery already settled the task (for example archived or requeued it), the failure handoff did not run. Read that decision on the task before acting.

### A follower's pull request merged at another head

A follower delivery whose pull request already merged at a head other than its reviewed candidate cannot be re-gated: the merged head is immutable. Reconcile it with `orbit task reconcile-review`, as described in the [distributed drain runbook](./RB-39-owner-landing.md#operator-updates-and-external-merges-of-handed-off-prs). A reconciliation is a separate owner record, not a review-gate certificate.

<a id="4-verify"></a>

## Verify the delivery

After the delivery run, read `review-gate.json` through the public artifact tool and verify its `verdict`, `validation_complete` and `final_candidate`:

```bash
orbit tool run orbit.task.artifact --input \
  '{"action":"get","id":"<task-id>","path":"review-gate.json"}'
orbit run show <leaf-run-id> --step handoff --json --no-reconcile
```

The gate artifact is authoritative; the report verdict alone is not. The handoff output must show acceptance for the same final candidate. For `accept_with_fixes`, inspect the accepted handoff/PR body for the `## Review fixes` section and verify it names the reviewer commit.

<a id="1-what-the-gate-does"></a>

## How the gate decides

The rest of this page is background: what the gate does at each timing, and why it reaches each outcome.

### Review timings

Review has three timings.

| Timing | How it is selected | What it does |
| --- | --- | --- |
| Before-PR review (deprecated) | `review.timing = "before_pr"` | Holds PR creation for the reviewer. |
| Before-landing review | `review.timing = "before_landing"`, recommended when a pre-landing review is wanted | Opens the PR first and reviews it while hosted CI runs. |
| After-landing review | The `delivery-code-review` auto-task | Reviews a delivery after it lands. |

There is one review layer before landing, so `review.timing` selects at most one of the first two. Both share `review.minutes` and one reviewer pool, `workflow.purpose_crews.pre_landing_review` (else `workflow.purpose_crews.review`, which after-landing review tasks always use).

Neither runs on a workspace that ships locally: readiness holds that backlog as `local_route_before_pr` or `local_route_before_landing`, and `orbit doctor` fails its `review` check.

`review.timing = "off"` is the workspace default.

### Move off before-PR review

Staged deprecation [ORB-20099]: `before_pr` (and `before-pr`, `--review before-pr`) is deprecated but still honoured.

- It gives a bounded warning naming the deciding key or request and its source: the config file on load, or `global`, `workspace` or `run-option` at submission.
- The effective value and provenance stay truthful, and deprecation alone never fails `orbit doctor`.
- Already-admitted runs, claims, resumes, interrupted or held evidence, and certificates keep their captured before-PR behavior byte-for-byte.
- New setups use `off` or `before_landing`, and new requests use `--review before-landing`.

Migrate only with an explicit command. It preserves minutes, crews, validation, host evidence and unrelated settings. Add `--global` only for the global layer.

```bash
orbit config set review.timing before_landing
```

Ordinary writes, alias normalization, default refresh and doctor retired-key repair never perform that migration. Removal of accepted `before_pr` input and internal handlers is a later separately scoped decision; ORB-20087 consumed this deprecation without waiting for it.

### Selective before-landing review was removed

Selective before-landing review [ORB-20087] was removed [ORB-22808]: no candidate is selected by risk or path, and the `[review.selective_before_landing]` keys are ordinary unknown settings. Delete the table. Review before landing with `review.timing = "before_landing"` or `review.before_landing_hosts`.

### One reviewer per candidate

One fresh reviewer, from `workflow.purpose_crews.pre_landing_review` (or `workflow.purpose_crews.review` while that is unset), examines the implementation commit, fixes what it finds, and returns a verdict.

A reviewer's findings never send the candidate back to its implementer. The one exception is an owner evidence run whose CodeQL analysis reports results on a held candidate, which queues that candidate for repair ([CodeQL results on a held candidate](#codeql-results-on-a-held-candidate)).

If PR completion rebases a conflicting reviewed head, the pipeline may admit up to two fresh re-reviews in the same lineage. A conflict after the last of them leaves the task in review as `review_gate_stale`.

Whether a candidate duplicates or is superseded by other work is the owner's decision after landing. The reviewer reviews only its own candidate and never reads another task's record to decide it.

### Verdicts and what each does to the delivery

| Verdict | Candidate branch | Delivery |
| --- | --- | --- |
| `accept` | the implementation commit(s) only | the PR opens on that head |
| `accept_with_fixes` | the implementation, then one `<type>: <summary> [<task>]` commit authored by `orbit[<model>] <reviewer@orbit.invalid>` (default address; `commit.reviewer_email` overrides it, see [workflow identities](../config/12-delivery.md#identities)) | owner validation reruns on the reviewer commit and its paths widen the task's selectors; the PR opens with a "Review fixes" section |
| `reject` or other substantive `incomplete` | whatever was committed, kept | the task is blocked, no PR is opened, and final recovery gets one look |
| Abandoned review | the implementation is pushed; nothing was reviewed | see [Abandoned reviews](#abandoned-reviews) |
| Reviewer wall-clock timeout | the implementation and any partial reviewer repairs are pushed; the partial report is retained | the first timeout on a task's implementation tree requeues it to `backlog` with `review_timeout_incomplete`; another timeout on that tree blocks it with `review_timeout_requeue_exhausted`; no PR opens |
| Known red: every failed required check carries a `baseline` claim settlement confirms, each failing only tests the pinned base fails too, and nothing else is open | the reviewed candidate | settles `accept` (`accept_with_fixes` over a repair) and delivery proceeds; the records stay `failed` and the certificate's `known_red` names the command, base, final candidate, run and tests |
| Red base: every failed required check carries a `baseline` claim settlement confirms, and nothing else is open | the reviewed candidate is kept unpublished | the step fails typed `[baseline_red]` and the run ends `held`; the task goes to `backlog` under `baseline_red_hold` until the base passes, and the next run resumes the candidate for a fresh review |
| Evidence-only `incomplete` | the reviewed candidate is kept; see [Where an evidence-held candidate is kept](#where-an-evidence-held-candidate-is-kept) | the run ends `held`, with no retry, step recovery, final recovery, or failure handoff; the task stays `in-progress` with `review_awaiting_evidence` (for a claimed leaf, its settlement releases the claim with the hold) |

A legacy `changes_required` verdict is read as `reject`, not as an evidence hold.

The implementation commit is never amended. A failed revalidation of the reviewer commit is reported as `reject` too, even though the certificate records `accept_with_fixes`.

#### Abandoned reviews

An abandoned review is one where the reviewer exited cleanly but its only report is the initial placeholder: `incomplete`, with no escalation, finding or validation record, never revised.

The implementation is pushed; nothing was reviewed. Settlement releases the attempt and refuses with `review_abandoned:`, so the candidate's one review is not spent. The task is blocked with a comment saying so. Resuming the run or requeueing it admits a reviewer again within the remaining minutes. No PR opens.

#### Where an evidence-held candidate is kept

An evidence-only `incomplete` keeps the reviewed candidate.

- A claimed leaf pushes it to `orbit-evidence/<branch>` on `origin`, falling back to `refs/orbit/candidates/<task>/<run>` if that push fails.
- If both pushes fail, the hold names the local tip and carry diagnostic for resume on its source host.

### How a failure reaches the handoff

The failure handoff decides on the step's typed `error_code`, never on the refusal's wording.

| Cause | `error_code` |
| --- | --- |
| A settled non-approving verdict | `review_gate_blocked` |
| An abandoned review | `review_abandoned` |
| A reviewer timeout | `review_timeout_incomplete` |
| An admission refusal for still-missing evidence | `review_awaiting_evidence` |
| Any other review-gate refusal | `pipeline_step_failed` |

Before these codes, the first four reached the handoff as `pipeline_step_failed`. Each refusal message still leads with the same `code:` for readers.

### Which base the gate reads

The gate parses the job input's `base_sync` into `BaseSyncMode` before reading its base: `local` uses the local branch; `remote` uses `origin/<base>`.

- Whitespace is trimmed, and missing or empty values default to remote.
- Unknown values are refused even when `base_sha` is supplied.
- Claimed validation retains the admission's ship-mode fallback when `base_sync` is absent. An invalid explicit value errors rather than silently selecting a local red-base hold.

The job input and stored records still carry the strings `local` and `remote`.

### Which implementer summary the review reads

The review manifest carries each task's implementer summary.

- For a claimed leaf, admission takes the current run's checkpointed `implement_one` summary, using the same summary precedence as the claimed handoff.
- The owner's task summary is persisted when it accepts the handoff. Until then it may be empty or describe an earlier attempt.
- If the current implementer returned no summary, the manifest keeps the owner's existing summary.
- Owner-run reviews continue to read the durable task summary.

### When the PR head lags after a push

After a replacement push, GitHub's PR metadata (`headRefOid`) and the remote PR head ref (`refs/pull/<number>/head`) can briefly report the previous published head. Completion retries only that recorded SHA, checking each read with `git ls-remote origin refs/pull/<number>/head`.

- A PR head ref already at the new candidate lets stale metadata settle.
- A PR head ref still at the recorded previous head, or briefly absent, also settles, but only while `git ls-remote origin refs/heads/<task branch>` independently names the new candidate.
- A ref seen at the candidate that later regresses is refused.

It makes at most three re-reads at the configured poll interval, capped at 60 seconds and one quarter of the completion wait budget. `merge.stale_head_observations` records the lag on successful delivery.

These still refuse with `delivery_evidence_stale` (or `review_gate_stale` when only the review pin applies), leaving the task in review:

- an unrelated SHA or a moved remote ref;
- an absent remote ref whose task branch is missing or names another commit;
- an absent or different task branch ref;
- an unknown, empty or candidate-equal previous head;
- a failed `ls-remote`;
- an exhausted bound, including a PR head ref still at the previous head or absent.

Completion must observe the exact candidate in PR metadata before sending the unchanged SHA-conditioned merge request. Waiting never extends the review certificate to another head.

### Tasks tagged `skip-review`

A task filed with `skip-review`, or given it by an operator, gets no review at any timing while its candidate stays within `workflow.light_delivery_paths` ([light delivery](../config/04-workflow-tags.md#light-delivery-skip-review-and-skip-validation)).

- Every path the candidate changes since its pinned base must match, and every task it delivers must carry the tag.
- A candidate that includes a `security-state-review` task still requires an approval of its exact head.

When the skip applies, `review_gate_admit` and `landing_review_gate_admit` return `applies: false` with reason `skip_review_light_delivery`. Settle then records `gate: not_required`, and the PR opens and merges gated only by the required hosted checks. The `delivery-code-review` auto-task also excludes the landing (assurance `light_delivery`). The budget preflight runs before any candidate exists, so it keeps its normal decision.

Read the decision in the task's history:

- `light_delivery_applied` names the candidate.
- `light_delivery_ignored` names the first path outside the list, or the delivered tasks without the tag. An ignored tag means normal review: the gate admits a reviewer as for any other task.

A claimed leaf skips review against the owner's captured list. The owner judges the handed-off candidate again when it accepts, approves or lands it, and it records that decision in history.

An agent cannot add the tag to an existing task, including its own during its run, and a tool update that names an agent model when the server process has no agent environment. To review a tagged task anyway, remove the tag before it is dispatched: `orbit task update <id> --tag ...`, listing the other tags without it. `--tag` replaces the task's tags.

## Before-landing review

With `review.timing = "before_landing"` captured, the [verdict table](#verdicts-and-what-each-does-to-the-delivery) applies to the `landing_review*` steps after `pr_open`, with these differences:

| Outcome | Pull request | Task |
| --- | --- | --- |
| `accept` | completion merges the reviewed head | `done` with `--complete`, else `review` |
| `accept_with_fixes` | owner validation reruns on the reviewer commit, which `landing_push` pushes onto the published head under a lease; hosted CI restarts and completion merges that head | `done` with `--complete`, else `review` |
| `review_repair_after_merge` | merged (merge or squash) at the published head the review settled on, whether or not its head branch still exists; `landing_push` pushes the unpublished repair commits to a preserved ref (below the table) | the task is `blocked`; the handoff comment points to `orbit run show <run-id> --json`, whose failure records name the merged pull request, repair commits, preserved ref and recovery commands |
| `reject`, any `incomplete` (evidence-only included), reviewer timeout, failed revalidation, `push_lease_lost` | open and unmerged; see [What happens to the reviewer's commit](#what-happens-to-the-reviewers-commit) | stays `review`; a one-line comment points to the run record for the reason, and the failure handoff decision is `landing_review_failure` |

For `review_repair_after_merge`, the preserved ref is `refs/heads/orbit-evidence/<branch>` on origin, or `refs/orbit/candidates/<task>/<run>` if that push fails.

### What happens to the reviewer's commit

When a before-landing review does not approve, only a fix the review settled was pushed, with one exception: an `incomplete` review's reviewer commit is pushed unvalidated.

| Case | What happens to the reviewer's work | Handoff record |
| --- | --- | --- |
| `incomplete` | The reviewer commit is pushed unvalidated to the PR branch under a lease on the published head. | `reviewer_push` |
| `reject`, a reviewer timeout or a failed revalidation | The PR branch and head stay at the published head. Any reviewer commit is kept on `refs/orbit/candidates/<task>/<run>` on origin. | `reviewer_preservation`, decision `preserved` |
| That push fails | The handoff saves the diff against the published head as the task artifact `landing-review-fix-<run>.patch`. | decision `preserve_failed` |
| An uncommitted repair the handoff could not commit | It is saved as `landing-review-uncommitted-<run>.patch`. | decision `commit_refused` |
| The `incomplete` push itself is refused, such as `push_lease_lost` on a moved branch | The PR branch is left unchanged. The commit goes to `refs/orbit/candidates/<task>/<run>`, or its diff to the task artifact. | `reviewer_push` decision `push_failed` |

When the `incomplete` push is refused, the run record names the refusal and where the work was saved.

A patch is attached when diff capture succeeds with a nonempty diff. Without one, the `pr_failure_handoff` record in `orbit run show <run-id> --json` (`output.reviewer_preservation`) gives the refusal: `error` names the push or commit failure, and `diff_error` is set when the uncommitted diff could not be read. The task comment points to the run record for those details.

### Restore a repair from a patch artifact

Treat either patch artifact as sanitized evidence, not as a complete patch to apply blindly.

- The `landing-review-uncommitted-<run>.patch` capture and the committed `landing-review-fix-<run>.patch` fallback both omit protected paths, including protected descendants of a file or directory the repair replaced.
- Both redact sensitive text. A redaction marker can replace an ordinary source value, so applying a hunk may write the marker in place of the original value.
- Omitted paths leave part of the repair out.

Before restoring edits:

1. Inspect the original repair in the run's recorded `worktree.workspace_path` (`orbit run show <run-id> --json`).
2. Compare the complete changed paths and each hunk.
3. Reconstruct the intended edits from that source.

If the worktree is no longer available, inspect the preserved candidate ref when one was recorded, or retrieve the source from the originating host. Do not restore values from redaction markers.

### How the run ends

A refusal that leaves the PR open for a recorded decision (`reject`, any `incomplete`, or an [abandoned review](#an-abandoned-before-landing-review)) ends the run `held` with code `review_decision_pending`, not `failed`. Nothing went wrong, and the gate and auto parents waiting on it pass it as held.

A reviewer timeout, failed revalidation, `push_lease_lost` or `review_repair_after_merge` still ends the run `failed`. The last of those also blocks the task; the others leave it in `review`.

### Which review a requeued candidate gets

When the handoff's `reviewer_push` records the reviewer commit as a fast-forward of the published head on the PR branch, an operator requeue of the task, or the decision answer that requeues it, resumes the same PR at that reviewer head. Its required checks must have passed there.

The requeue authenticates only that prior push: that the reviewer commit is the receipt-attested fast-forward of the published head. It does not authenticate that the successor will review it. The next run validates the adopted head afresh.

Whether that head is reviewed again is decided by the successor's own captured review timing, not by the requeue. The prior publication is authenticated independently of that timing:

- `review.timing = "off"` (the workspace default) skips independent review except for a candidate that includes a `security-state-review` task, which gets before-landing review. `landing_review_gate_admit` reports `applies: false` (`review_before_landing_off`) and the `landing_review` step is skipped, so the adopted reviewer head lands without an independent review of its own.
- `review.timing = "before_landing"` (for example `--review before-landing` on the successor run, the recommended layer) reviews the published candidate in the before-landing review of its open pull request.
- The supported legacy `review.timing = "before_pr"` (or an admitted `--review before-pr` request) gates the adopted candidate at `review_gate_admit`, before push, and the landing step reports `reviewed_before_pr`. The requeue does not skip that gate.

To obtain independent review on the successor, select a review layer for that run.

A requeue is refused when:

- the local or remote branch, or the PR head, is anywhere else than the head the handoff authenticates;
- the receipt names another published head, branch or run; or
- the task specification changed.

### Requeue a preserved reviewer commit

When the handoff instead records `reviewer_preservation` with decision `preserved`, the reviewer commit `R` was not pushed. It is a commit above the published head `P` on the run's branch and on `refs/orbit/candidates/<task>/<run>` on origin. The remote branch and the PR head stay at `P`.

An operator requeue, or the decision answer that requeues the task, resumes the same PR at `P` and carries `R` as the candidate. Its `resumes` answer reports `head_sha` (`P`), `candidate_head_sha` (`R`) and `candidate_ref` separately.

The PR identity and required-check rules apply unchanged at `P`: the PR must be open and unmerged at `P`, and every required check must have passed on `P`. The requeue refuses unless the attestation names this run and task, the published head `P`, the expected ref and a commit that descends from `P`.

When the review settled a fix and its owner revalidation or `landing_push` then failed, `R` must also be the head that settlement names. A failed revalidation certified nothing, so the requeue authenticates the settlement only.

The successor adopts `R` and publishes it under a lease on `P`. Its review follows its own captured timing, as [described above](#which-review-a-requeued-candidate-gets).

Only the `preserved` decision is resumable. For `preserve_failed` and `commit_refused`, the requeue does not carry the repair forward. The handoff's task artifact named in [the table above](#what-happens-to-the-reviewers-commit), when it was saved, holds the diff for an operator to review and apply by hand.

### An abandoned before-landing review

A reviewer that exits cleanly with only its initial placeholder report is released, not settled. The refusal leads with `review_abandoned:`, and the failure handoff takes the same `landing_review_failure` path. The candidate's one review stays unspent, so `review-reset` is not needed.

A reviewer that wrote a reason, a validation record, or a second report revision settled a genuine `incomplete`, which counts. The settlement comment names the PR the task carries and the status the store holds when it is posted.

### Rebases, claimed leaves and held pull requests

No outcome closes the PR or requeues the task. A later DIRTY rebase of the reviewed head routes through the `re_review*` steps as before.

A claimed leaf runs the same review after its `pr_open` and hands off the settled verdict as before-landing evidence. The owner refuses a handoff without it or for another head.

For a claimed leaf whose only gaps are named external checks, settlement ends the run `held` and releases its claim with the evidence hold. The owner's task stays `in-progress` pending evidence because handoff has not promoted it to review. The published PR remains open and unmerged.

The release names that PR (`held_pull_request`), and the owner keeps it with the held candidate. The run that resumes the candidate after the evidence arrives publishes on its own branch. Its `pr_open` closes the earlier PR as superseded (`superseded_pull_request` in that step's output; `close_failed` leaves it for you to close).

When that resume's landing admission decides `evidence_received` (the hold named only owed evidence, and it matches the unchanged candidate), `landing_review` does not start a reviewer. Settlement reuses the held certificate, as a before-PR resume does.

- A fresh `admitted` or `resumed` decision still starts the reviewer.
- Missing or mismatched evidence leaves the hold in place.
- Other non-approving claimed reviews still block the task on the owner with its PR open.

### Sandboxed reviewers on a claimed leaf

A claimed leaf's reviewer runs inside the agent sandbox, where nested-sandbox tests skip or fail and a loaded host turns timing-sensitive tests red. Its own run of a required gate would judge that sandbox, not the candidate.

Before the leaf published, its `validate` step (`claim_validate`) ran the owner's `workflow.required_validation_commands` on the claim host, natively and outside any agent sandbox. The before-landing review decides those gates from that step's results instead [ORB-15630]:

1. `landing_review_gate_admit` reads the run's `validate` output (`host_validation_step`). It keeps each result for a required or baseline command whose `tested_head` is the admitted head. The manifest and the admission output list them as `host_validation`. The reviewer does not rerun or judge those commands, though it may run focused tests for a finding or a repair.
2. Settlement replaces the reviewer's record of each listed command with the host's result: a required record with the host's outcome and a `Host gate:` note naming the run, the step and the reviewer's own outcome. It drops any `host_sandbox_test` or `native_os` evidence the reviewer named for a command the host passed.
   - A host pass counts as the required pass. A review whose only blockers were those gates, with no open finding and no other pending evidence, settles `accept` (`accept_with_fixes` over a repair).
   - A host failure that `claim_validate` verified known red counts as known red, the record staying failed (`known_red` in the certificate, with `evidence_artifact` `review-gate.json`). It counts only without a reviewer repair, since known red binds to the commit it was verified on.
   - Any other host failure is the candidate's: the review settles `reject`, escalated `host_gate_failed:` with the command, exit status, run and step.
3. The certificate's `host_validation` lists the results that decided the review. A reviewer repair is still revalidated by `landing_review_validate` before `landing_push`, and a failure there is the review's reject.

#### Linux CodeQL on a macOS claim host

On a claim host of a known OS other than Linux (macOS), a before-landing review does not hold for a Linux CodeQL check whose `[[review.host_evidence]]` rule names the pull request's hosted check that runs it (`hosted_check`, such as `CodeQL / Analyze (rust)`) [ORB-15677].

That requirement is listed as `owner_owed_evidence` in the manifest, the admission output and the certificate, not as `owed_external_evidence`.

- Linux CodeQL the reviewer names in `external_evidence` with the same command leaves the named evidence.
- Any record of the check that did not fail becomes `excluded` and `not_run`, with a note naming the owner and the hosted check.
- A failed CodeQL record still blocks, and a record of a check that still holds the review is never excluded.

The owner enforces what it is owed in two places:

- Handoff acceptance refuses a certificate (`review_certificate_mismatch`) whose `owner_owed_evidence` names a check that its captured rules do not declare as a Linux `codeql` rule with that same command, artifact and `hosted_check`, or that is not a before-landing review.
- `handoff_land` merges the pull request only once every owed hosted check reports an explicit success on the pinned head. [How the owner lands a pull request owed hosted checks](#how-the-owner-lands-a-pull-request-owed-hosted-checks) gives the rules.

Any other Linux CodeQL keeps the hold, as it does on a before-PR review: a rule without `hosted_check` (a custom query, or a workspace with no hosted CodeQL), and Linux CodeQL the reviewer names that no such rule covers. The owner fulfils it on Linux ([CodeQL runbook](RB-04-codeql-local.md#owner-fulfilment)) before the held candidate lands. A before-PR review always keeps the hold, since no hosted CI runs before the pull request opens.

```bash
orbit tool run orbit.task.artifact --input '{"action":"get","id":"<task-id>","path":"review-gate.json"}' \
  | jq '.content | fromjson | {verdict, host_validation, owner_owed_evidence, known_red}'
```

### How the owner lands a pull request owed hosted checks

`handoff_land` merges the pull request only once every owed hosted check reports an explicit success on the pinned head, matched by its own name or as `<workflow> / <job>`.

- A CheckRun `SUCCESS` or a StatusContext `SUCCESS` is that success.
- A completed `SKIPPED` or `NEUTRAL` conclusion is not. The owner keeps waiting, the same as when a check is absent or still running, within `max_wait_seconds`.

A failed check is classified first:

| Failure class | What `handoff_land` does |
| --- | --- |
| Inherited from the base | Stops before reserving or sending a branch update for an approved held handoff (see below). Otherwise gets up to three base updates per handoff while waiting within its deadline, recording each wait and update. |
| Logged transient | Uses the configured bounded infrastructure reruns ([below](#infrastructure-reruns)). |
| Caused by the candidate | Returns the task to the backlog with its candidate for repair ([distributed drain runbook](RB-39-owner-landing.md)). |
| Base-suspect: a new failure whose log cites only files the candidate did not change | Waits for a successful same-check push run on the accepted base ancestry, then requests one rerun of the original run ([below](#base-suspect-failures)). |
| No cause evidence | Gets one eligible classification rerun on the unchanged head ([below](#failures-with-no-cause-evidence)). |

For an inherited failure on an approved held handoff, recovery stops before reserving or sending a branch update, because updating would create an unapproved version; store base-update admission also refuses to reserve one. Other handoffs keep the bounded update and wait route: while the base stays red, landing waits within its deadline for a newer passing base and updates again, up to three updates per handoff, recording each wait and update in task history.

#### Base-suspect failures

A base-suspect failure waits for a successful same-check push run on the accepted base ancestry, then requests one `gh run rerun <id> --failed` for the original `pull_request` run on its unchanged head. A qualifying base run may predate the candidate failure; it authorizes the rerun but does not attribute the failure.

GitHub retains the original event's `GITHUB_SHA` and `GITHUB_REF` on a rerun ([GitHub documentation](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs)). Orbit CI's candidate-build jobs check out `github.event.pull_request.head.sha`; they do not build a merge with the current base.

- A passing rerun clears the failure.
- The same signature failing again, with a successful same-check run on the accepted base ancestry, enters candidate recovery.
- When that rerun's evidence stays unreadable for `max_base_ci_cycles` polls, a same-check base pass sends a flaky failure to candidate recovery.

#### Failures with no cause evidence

A candidate set with no cause evidence (no aggregate, no changed-file citation, and no transient, inherited, unknown or inconclusive job) on a head with no prior rerun first gets one eligible classification rerun on the unchanged head.

- `ci_check_rerun_reserved` spends the shared once-per-head budget before sending.
- A repeated candidate failure returns the task to the backlog for repair.
- Other candidate failures take the same route. Inherited failures keep their base update/wait route, except an approved held handoff, which stops before reserving or sending a branch update.
- Other failure classes with unreadable rerun evidence stop naming the read failure.

#### Infrastructure reruns

Logged infrastructure/transient failures use `workflow.ci_infrastructure_retry.max_attempts` (default 3 total reruns) and `workflow.ci_infrastructure_retry.backoff_seconds` (default 60, doubled between retries).

- The reservation and budget survive watcher or completion restarts and unrecorded or unknown replies. With no recorded send outcome, later polls only observe the reservation.
- After a recorded first `ci_check_rerun_send_failed`, a later poll may retry the request once after 60 seconds. The error can be a refusal made before any request was sent.
- Orbit reauthenticates the unchanged plan and confirms the same workflow run attempt is still completed before sending. The retry uses the original reservation and spends no additional rerun budget.
- Orbit claims that retry as `ci_check_rerun_second_send` in task history before sending. A crash after the claim, or a failed history write, can leave no `attempt: 2` entry. The claim still exhausts the reservation, so nothing more is sent.
- If the retry's outcome stays unknown, inspect the workflow run on GitHub, start the failed jobs again if needed, then retry the landing.
- If a fresh authenticated read shows a higher run attempt, Orbit only observes it. A second recorded send failure (`attempt: 2`) exhausts the reservation. See the [owner landing rerun record](./RB-39-owner-landing.md#rerun-budgets-log-cache-rate-limits-and-refusal-diagnostics) for the history fields and evidence.
- The send retry is recovery of one failed request for the reserved run attempt. It does not create or count as a later provider run attempt. When a later run attempt itself fails as infrastructure, `max_attempts` and `backoff_seconds` still govern whether Orbit requests another rerun.
- Candidate siblings prevent this recovery.
- Exhaustion appends `ci_infrastructure_retry_exhausted`. `orbit task show` history shows it as `classification=transient` and `attempts=<n>`, and the task stays in review.
- The existing completion deadline still bounds the wait.
- Rate-limited log reads follow the recorded read-deferral path without spending an attempt.

Owner-local review deliveries use the same planner from their existing review watcher, then resume check observation; merge authorization is unchanged.

Conclusion-only cancellations/timeouts, a failure whose log is only a ci-await timeout, and flaky failures still get one rerun.

#### When the evidence stays incomplete

If the evidence remains incomplete, `handoff_land` holds in review (`delivery_base_checks_pending`) and names the missing evidence. It holds after `max_base_ci_cycles` observation cycles (default 3) or `max_wait_seconds` (default 3600 seconds), whichever comes first.

At the cycle limit, a base-suspect failure is reclassified as `candidate` (`ci_base_suspect_reclassified`) and requeued instead of held when there is a same-check pass on a base-branch push run at a commit containing the candidate's base, with no same-check failure there or on the landing tip. A hold at the `max_wait_seconds` deadline never reclassifies.

Branch protection may still treat a skipped or neutral rerun of the failed required check as satisfied; this gate does not. The candidate stays in review. A local candidate owed a hosted check stops too.

#### Auto-fix completion

Auto-fix completion uses a separate repair-admission policy: a source failure gets a repair on its first completion poll unless the known-red-base path applies. Untouched-file suspicion, a missing unchanged-head repeat, and eligible-set authorization do not delay that repair.

The merge gate still requires the latest required results on the head being merged to pass, even when GitHub reports it as mergeable.

- A flaky or base-suspect classification never clears a red required check. Only a passing rerun of the failed workflow run, or a pass on the repaired or new head, clears it. A pass from a separate workflow run on the same head does not clear it; the merge gate refuses and names both runs, and a new commit runs the check again.
- A skipped or neutral required result counts as passed only when the head's complete check history shows no failed run of that check, such as a docs-only change whose required job never ran. Orbit matches the job name, workflow identity and app identity; an unresolved identity holds the result, while a failure from a different workflow or app does not.
- Remaining suspicion records are written once per head, check and signature across base-tip changes.

## Timeouts, interruptions and repairs

### How the timeout allowance counts

The timeout bound permits one automatic requeue per task and implementation tree, recorded in task history without a time window.

The implementation tree is the tree of the candidate head after stepping back over the gate's own `<type>: partial reviewer repairs preserved [<task>]` commits. So the reviewer's partial work, which changes the candidate tree on every timeout, never renews the allowance.

A fresh run starts a new review lineage with its captured minute budget; resuming the same lineage uses its remaining budget.

- A new commit containing the same tree does not renew the requeue allowance.
- Changing the tree then restoring it does not erase its earlier requeue.
- An implementer change to the tree has its own allowance.

### When an owner run stops during review

When an owner run stops during review, cancellation or orphan reconciliation keeps the reviewer's uncommitted edits at `refs/orbit/candidates/<task>/<run>-review`, without moving the candidate branch or changing its index. The run's `interrupted_review` record identifies the run, reviewer step and attempt, and a task comment names the repair ref.

Checkpoint resume clears that run-local preservation record in the new run; the ancestor's record and ref remain reachable. If the resumed reviewer makes further edits and stops again, the new run keeps its own repair and comment. Repeated stops of the same review leave its preservation evidence unchanged.

### Final recovery's one repair

Final recovery may repair a rejected candidate once. If it appends a commit, the engine records the exact HEAD advance around that invocation and resumes at commit or an earlier requested step.

Required validation and the applicable review run again for the new candidate; the rejected attempt cannot approve it. On the final-recovery route the commit guard accepts only the recorded repair HEAD in the same worktree, descended from the pinned base. Any later unrecorded HEAD change still fails with `worktree_head_changed`.

### A reviewer's own repair commit

There is a second, independent route that needs no final-recovery repair receipt. A before-landing reviewer may commit its own repair in the same worktree and settle with that commit as its final candidate. The commit step admits that HEAD, when it descends from the pinned base, only from trusted settlement evidence:

- the typed settlement in the task's history, which the gate writes with the verdict and which an ordinary task comment cannot create
- a legacy comment settlement from before that typed record, and only when the comment's stored author is `system` (the host stamp on a system write)

The comment's sentences are display text. An implementer, reviewer, or other caller can post the same format through the public task update, and that comment does not admit HEAD: the step still fails with `worktree_head_changed` before it stages anything.

A clean tree whose HEAD matches trusted evidence is accepted as already committed. A resumed implementation that edits on top of that HEAD has its changes committed as one workflow-authored commit on top of it.

The match is exact. These still fail closed:

- an extra commit above the recorded final commit;
- a HEAD no trusted settlement recorded;
- a recorded HEAD that does not descend from the pin.

Legacy settlements that abbreviate the commit id only authorize the commit their hexadecimal prefix resolves to; a symbolic revision such as `HEAD` proves nothing. Settlements from a before-PR review never grant this permission, so a before-PR verdict still needs its own delivery route.

Admission is not approval. Neither route accepts the candidate for landing: the admitted HEAD re-enters the pipeline at the commit step and still needs fresh required validation and a fresh review verdict for its tree, exactly like any other newly committed candidate.

### File repairs made before review

For file repairs made before review, final recovery's resume uses the host's guarded recovery commit path before rewinding delivery. The agent's Git metadata stays read-only.

Adoption refuses protected or non-regular paths, a no-diff route, source or branch drift, and file edits on a head already admitted to or settled by review. Such a refusal escalates without retrying validation and preserves the files for inspection; it does not authorize a commit on a reviewed head.

## Evidence holds

### When a review holds for evidence

An evidence hold applies only when every remaining requirement is a named unavailable external check and the report contains no open defect or failed required check.

- A reviewer names a check its host cannot run as that external check rather than returning a bare `incomplete`.
- A failed check is never held for owner evidence.
- `review-evidence-hold.json` pins the attempt, candidate, task meaning, and each required artifact.

### Attach evidence as an operator

A result or log an agent attached never counts ([review gate design §4](../design/review-gate/2_design.md)). Attach from an operator shell: no agent identity, outside any managed run.

1. Attach a passing `ReviewExternalEvidence` result at each named path with `orbit task artifact put`.
2. Attach its nonempty log artifact the same way.

Each result must match the kind, exact command and candidate tree, and the host OS when the requirement names one. Attempt, commit, display name and artifact path changes do not expire a result on the same tree. Unrelated, different-tree, failed or incomplete evidence leaves the hold in place.

### A reviewer whose host denied a required check

A reviewer that returns a failed envelope because its host denied a required check is judged the same way. When its report is a valid `incomplete` for the admitted attempt whose only gap is the external check it names, the reviewer step's output carries `reviewer_declared_failure` and settlement decides the hold. Any other report leaves the reviewer step failed with its declared error code.

### Evidence after a checkpoint resume

After a checkpoint resume, the hold names the resumed run that settled the review, while the task keeps its original checkpoint-owner binding. Evidence receipt accepts that binding only through the same-job resume chain; an unrelated run binding makes the hold stale. Passing evidence requeues the task and records `review_evidence_received` without rebinding its owner.

### Which attachments count as an operator's

The native attachment command preserves the already authenticated local operator context through the screened task write. Both the result and log must have `writer: operator` in the artifact manifest; `created_by: human:…` alone is attribution, not evidence authority.

Agent model declarations, managed-run envelopes, MCP agent sessions and claimed workers cannot gain that stamp by omitting a model, using a human label, inheriting a terminal or setting an operator override.

### Resubmit an older attachment that has no writer stamp

If an older native attachment has no writer stamp, leave the held receipts and incomplete certificate intact.

1. Deploy the repaired binary.
2. As a genuine operator, resubmit the exact result and log from files under the checkout's `.orbit/tmp/`:

   ```bash
   orbit task artifact put <task-id> <source-file> --path <artifact-name>
   ```

3. Check both manifest entries and the `review_evidence_received` history event.

One trusted member alone leaves the hold in place; the pair queues review once.

Do not edit manifests, copy a certificate, or force the task's status to substitute for receipt validation.

Resubmission preserves the evidence bytes: ignored helpers and `DEFERRED` cleanup paths remain unverified, even when other checks in the log passed.

### Which holds Orbit fulfils itself

Only `codeql` and Linux `host_sandbox_test` requirements are fulfilled automatically. The owner never processes a `hosted_ci` or `native_os` requirement, so the hold waits for an [operator's attachment](#attach-evidence-as-an-operator). A reviewer therefore runs every command it can run itself, and names a `hosted_ci` or `native_os` check only when the command truly needs that route.

A hold whose every requirement is kind `codeql` or a `linux` `host_sandbox_test` is fulfilled by a Linux owner without an operator.

- The owner runs each named command at the held commit and attaches the result and its log.
- A failed or incomplete run attaches only the log, with a typed reason.
- Each attempt is audited as `review.evidence_fulfilment`.

See [owner fulfilment](RB-04-codeql-local.md#owner-fulfilment) for CodeQL and [Linux owner fulfilment runs](#linux-owner-fulfilment-runs) for host sandbox tests.

### Hosted checks owed by an owner's before-landing review

One exception covers an owner's before-landing review. Its only gaps may be `hosted_ci` jobs that are required checks of the pull request, still pending or passed on the reviewed head. Settlement then owes them to those checks instead of stopping.

- The review settles as an accept, and the certificate names each one in `owner_owed_evidence`.
- Landing merges that head once every required check has passed. A failed one records `required_checks_failed`.
- There is no second review and no rebase.

Do not requeue such a task while its checks are still running ([review gate §3.2](../design/review-gate/2_design.md#32-before-landing-review-of-the-open-pr-orb-14849)).

### Throwaway Git repositories in reviewer checks

The reviewer's no-Git-write rule protects the real candidate: its index, refs, branches, remotes and Git metadata.

A repository test or guard script that initialises and commits in its own throwaway Git repository under the reviewer's scratch directory (`.orbit/tmp/`), such as `scripts/rust-style/test-check-source-style-diff.py`, is allowed. The reviewer runs it rather than refusing it or naming it as `hosted_ci` evidence. A Git command aimed at the candidate itself stays refused, and a runner refusal is recorded `denied`.

### CodeQL results on a held candidate

A CodeQL run that reports results (`findings_reported`) is no evidence, but the hold cannot wait it out: no later run of the same tree will pass.

When every refusal of the run is that one, the owner attaches `review-evidence-findings.json` (each result's rule, message, file, line and data flow) and queues the task in `backlog` with `review_evidence_findings`.

The next delivery run resumes the held candidate for its implementer: its `resume_candidate` step reports `resumed_repaired` with trigger `review` and the findings as the repair's output. The repaired candidate then gets a fresh review, which needs CodeQL on its new tree again. A claimed leaf's implementer reads the findings in the task's comments.

### When the evidence arrives

Receipt of all matching evidence returns the current evidence-only hold to `backlog` with `review_evidence_received`. It does not approve the candidate or resume the terminal held run: the next run rebuilds the candidate and the gate decides whether a reviewer runs.

The next run resumes the held candidate by one of two routes:

- **Owner-local run.** Candidate resume recognizes the evidence receipt and reports `resumed_held`: the kept candidate is reapplied onto the current base and, when it applies cleanly, the implementer is skipped (see the orchestrate skill's preserved-candidate reference).
- **Follower claim.** The claim carries a reference to the kept candidate that is never marked held, so a clean replay is `resumed_repaired` with a `continuation` repair (`crates/orbit-engine/src/executor/automation/vcs/candidate/resume/lookup.rs`, `crates/orbit-engine/src/executor/automation/vcs/candidate/resume/apply.rs`). The leaf reapplies the candidate and still runs `implement_bundle` in continuation mode on the kept candidate, so the implementer can report validation deferrals again (`crates/orbit-core/assets/jobs/task_claimed_pr_pipeline.yaml`). An expected implementer start on a follower is therefore not loss of the kept work.

Neither route decides whether the reviewer runs. Skipping the reviewer needs an `evidence_received` admission, which reuses the held certificate (named in `resumed_hold_attempt`) only when every condition holds: the task has one evidence hold whose held certificate is the same attempt with the same task-meaning digest as the task now, every held requirement was owed by that certificate and the hold is evidence-only, the certificate has no repair commits, the candidate tree equals the held tree and the base tree equals the certificate's base tree, and passing evidence has arrived for the held tree ([Owed evidence from host-evidence rules](#owed-evidence-from-host-evidence-rules); [design](../design/review-gate/2_design.md#4-what-the-validation-records-establish-orb-11528-orb-11545)). Otherwise a fresh `admitted` or `resumed` decision starts the reviewer.

Fresh admission includes verified result/log pairs in `satisfied_external_evidence`. Settlement re-reads them on the final tree and satisfies repeated unavailable checks without another hold. A repair that changes the tree needs new evidence.

A candidate rebased onto a moved base, by that resume or by completion before landing, keeps the evidence only while its whole patch over the base is unchanged (`git patch-id --stable`).

- When it is unchanged, the manifest and certificate record `evidence_carried` (`from_tree`, `to_tree`, `patch_id`).
- Otherwise the admission output's `evidence_carry` is `rerequested` with the reason (`patch_changed`, `source_unavailable`), and the review holds again for evidence on the new tree.

An operator status decision or changed task meaning prevents automatic receipt from overriding that decision.

Held runs are settled outcomes for pipeline waits, pass the parent's success guard (reported as `held_count`), and are excluded from reliability's success/failure denominator.

## Baseline claims and known red

### How a baseline claim is checked

A required check can fail on the candidate only because the base it was pinned to already fails it. The reviewer then records a `baseline` claim on that failed record: the base commit, the outcome there, and the failures both share, with `sources` outside the candidate's scope.

Settlement reruns the check on the host, on the final candidate and on the base. It shares the base result cache with required validation, and the runs land in the `review-baseline.json` task artifact.

Only a `workflow.required_validation_commands` or `review.baseline_commands` entry captured when the run was admitted is rerun, never the reviewer's own command text. A claim on a command written with leading `NAME=value` assignments, such as `CI_TEST_BASE=<sha> make ci-test-affected`, is a claim on the registered command it prefixes; any other command is refused.

A failure of one of those commands cannot be filed as a `diagnostic` instead: the review settles `incomplete` naming the command.

A claim holds the task only when:

- the base fails with the same exit status;
- every claimed failure appears in the base output; and
- the candidate adds no failing test or lint location.

A candidate that fails beyond the base keeps its verdict (`reject`, escalated `baseline_exceeded`).

### When the host refutes the claim

When the host's run refutes the claim, its run on the final candidate decides the check:

- The candidate passes, and the review has no open finding and no pending external evidence. The reviewer's failure was its own environment's. The record counts as passed, with a note naming the host's run, and the certificate's `host_overrides` records the command, the reviewer's outcome and the run.
- A review whose claims all resolve that way settles `accept` (`accept_with_fixes` over a reviewer repair) on the host's evidence. A pass whose validation summary shows no counted test ran is not evidence and is refused.
- The candidate fails and the base passes a comparable run. The failure is the candidate's own, so the review settles `reject` with a `baseline_refuted` escalation naming the command.

A host pass never overrides an open finding.

### When a claim cannot be settled

Any other claim the host contradicts or cannot check, including a pass under an open finding, settles `incomplete` with a `baseline_claim_refused` escalation.

A command that selects its own tests, such as `make ci-test-affected`, reports its selection and executed-test count, and the base rerun is handed the candidate's selection. A base run that tests another selection, or passes without executing a counted test, is not comparable. The claim is neither refuted nor confirmed, and the review settles `incomplete` with a `baseline_not_comparable` escalation (see [when a base run counts](../development/validation-evidence.md#when-a-base-run-counts)).

When the candidate's failures are all tests, the base replays only those (`base_replay: "failing_tests"` in `review-baseline.json`), or a full result already cached for that base is read (`cached_failure_set`).

Each claim's host runs get `review.minutes` of wall clock, with the last quarter reserved for the base. A candidate rerun stopped at the reserve settles `incomplete` with a `baseline_cut` escalation naming the cut and the failures the base shares. Raise `review.minutes` when the host's affected run needs longer.

If a signal or the output-capture limit stops the candidate instead, the claim stays inconclusive and settles `incomplete` with the supervisor's cause. Its partial failures are never replayed on the base or accepted as known red.

### Known red

A confirmed claim whose candidate failures are all failed tests the base fails too is known red, by the rule required validation applies ([configuration](../config/30-validation-holds.md#a-red-base-is-held-not-blocked)). The candidate run must have:

- completed without a timeout or supervisor stop;
- printed no sandbox deferral notice; and
- named at least one failure.

The candidate introduced none of them, so the task is not held. With every failed required check confirmed this way or overridden, no open finding and no pending external evidence, the review settles `accept` (`accept_with_fixes` over a repair) before the PR or before landing.

The record keeps its `failed` outcome, with a note naming the host's run. The certificate's `known_red` names the command, record id, pinned base, final candidate, run and tests, and coverage counts the record only through that entry.

`review-baseline.json` records the check's `decision` as `known_red`, and each task gets a `known_red_validation` history event, which `pr_open` lists under `## Known-red validation`. Settlement replay restores missing history decisions without duplicating ones already recorded.

A claimed leaf carries reviewer-baseline decisions in its certificate and writes no local task history; the owner records those decisions atomically when it accepts the handoff. Host-gated known reds continue to come from the claim's validation logs.

A build or lint error, a run that names no failure, a timeout, a deferred sandbox path, or a held check elsewhere in the review still holds it as [below](#red-base-holds).

### Red base holds

The certificate's `baseline_red` names the holds. When the base ref moves to a commit where the command passes, admission lifts the hold. The next delivery resumes the preserved candidate (`resumed_carried`) without the implementer and admits a fresh review. A claimed leaf's resume runs the implementer again.

## Host sandbox tests

Orbit's own sandbox tests cannot run inside an agent lane, whose sandbox refuses a nested one. Inside the lane they print a `DEFERRED: …` notice and pass without executing their confined path. The reviewer copies each notice into the record's `deferred`, and such a pass never counts as running that path: settlement reads it as `not_run` (`validation_incomplete`).

### Name each deferred test as a requirement

When a broader run defers some of its tests, name each one as a `host_sandbox_test` requirement:

| Broader run | Requirement command |
| --- | --- |
| `cargo test -p <crate> --test <target> <module>` | `cargo test -p <crate> --test <target> <test>`: the same package and target, and the full test path the notice prints as the filter |
| A single-package library run (`cargo test -p <crate> --lib`) or package-wide run (`cargo test -p <crate>` with no target selector) that defers a library unit test | `cargo test -p <crate> --lib <test>`: the same package and that exact filter |

A leading repository-owned scheduling wrapper (`scripts/build-budget.py --` or `./scripts/build-budget.py --`) before `cargo test` is unwrapped.

These stay uncovered:

- unknown wrappers;
- build-changing flags (`--release`, `--features`, `--profile`, `--target`);
- multi-package library or package-wide runs;
- other target selectors (`--bins`, `--all-targets`, `--lib --test`).

A `--test` requirement does not cover a library or package-wide run, and a `--lib` requirement does not cover a `--test` run.

A recognized consolidated scenario row is the exception: it never enters the library pair, even when a package-wide run defers it, and routes to the `unreconciled_scenario_deferral` escalation ([Consolidated scenario rows](#consolidated-scenario-rows)) instead. When a Cargo library deferral pair cannot be safely reconciled, the certificate escalation names the unresolved record and gives a runnable native command or fresh-review route.

#### Opaque required commands

An opaque required command such as `CI_TEST_BASE=<sha> make ci-test-affected` has no supported Cargo scope. Its `unreconciled_opaque_deferral` escalation names the record, exact command and uncovered notices. Attaching focused test results alone cannot establish what that command ran.

Run the exact command natively outside the sandbox without deferrals, and admit a fresh review with the result. When the reviewer chose that command, a fresh review with supported Cargo validation records and matching host evidence is the alternative.

When the command is one the admitted host contract captured in `workflow.required_validation_commands`, host validation still needs that exact command established, which focused Cargo records cannot do. So the escalation and the operator stop give only the native rerun, and settlement still rejects a missing or uncovered required command.

The multi-package integration case ([Owner landing replay](#owner-landing-replay)) is separate and remains subject to its ownership check.

#### Records and artifacts for each requirement

Record each requirement as its own `required`, `not_run` record too. A host result for each requirement then establishes the broader record.

- A notice no requirement names exactly leaves the record `not_run`, and the review blocks instead of holding.
- A prose label such as `sandbox boundary` is not a test path, so no requirement can cover its notice.
- Give each requirement its own `.json` `artifact`. When two requirements share an artifact or its derived `.log.json` path, the whole set is refused as evidence: no hold forms and no host run starts.
- A `review-*` name is reserved.

A reviewer's own captured log is never a host result ([design](../design/review-gate/2_design.md#4-what-the-validation-records-establish-orb-11528-orb-11545)).

### Consolidated scenario rows

A consolidated scenario row (a row of a `scenario_table!`) runs inside one libtest, so its deferral notice names the row, not a test path, and a Cargo filter on the row runs no test. Settlement never synthesizes a requirement for such a row.

Its `unreconciled_scenario_deferral` escalation names the libtest that runs it (`cargo test -p <crate> --test <target> <module>::<table>`) and the marker the native run must print, `qa-scenario-pass: <row>`. That run validates the row alone: a parent test pass without the marker, a repeated deferral, or a row with no single home in the candidate settles nothing.

The home is read from the candidate's own tree (ignoring comments and literals). It counts only when:

- the row's module chain is declared with plain `mod` lines (not `#[path]`);
- its file is not mounted by `#[path]`; and
- no other libtest in the candidate runs the same row.

`#[path]` modules in the same target do not suppress plain-`mod` homes, though rows inside `#[path]`-mounted files have no single home. Otherwise the escalation names the uncovered command and the fresh-review route.

### Settlement names a Bubblewrap deferral itself

One exception: when the reviewer accepted with no open findings, settlement itself reads a `DEFERRED: agent lane sandbox cannot nest Bubblewrap:` notice in a required record. It synthesizes the Linux `host_sandbox_test` requirement for the test it names, from the record's cargo scope or a reviewer-named Linux requirement for that test in the same package and target. So the review holds for the host run instead of blocking as `validation_incomplete` [ORB-24656].

The legacy `DEFERRED: bubblewrap unavailable:` spelling is recognized only in older recorded evidence. Reviewers should still name each deferred test as above; settlement's synthesis is the backstop, and a Bubblewrap notice it cannot name a command for still blocks.

### When the deferred test is not owed

Settlement owes that synthesized run only when the candidate can reach the deferred test [ORB-25096].

A candidate cannot reach it when it changes only Markdown and Rust sources under a `tests` directory outside `tests/support`, none of which names the test or mentions `sandbox`, `bwrap` or `bubblewrap` (in its path or its content before or after the change). Then:

- the notice is cleared with a `not owed` note;
- a reviewer-named Linux run covering only that notice leaves the named evidence (its `not_run` record becomes `excluded`); and
- the review settles on its other records.

A host whose kernel refuses user namespaces would never produce the run, so such a delivery no longer ends in an evidence hold that final recovery escalates to an operator.

The review does not count on a later pull request run to execute the test; CI scope decides that:

- A docs-only pull request runs no test job.
- One confined to `crates/` normally runs tests for the affected and always-run crates. It runs every test for a member manifest (`crates/<crate>/Cargo.toml`), a `crates/` path no member owns, or a selection covering the whole workspace.
- Any other pull request runs every test unless a `FILE_READERS`-declared reader selects affected crates (`scripts/ci-change-scope.sh`, via `scripts/ci/ci-test-affected.py pull_request_scope`).

The run stays owed, and the review holds for real execution evidence as before, for:

- any other changed path: production code, a manifest, a build script, configuration, a script or an asset;
- a workspace `[[review.host_evidence]]` rule that owes the same check;
- any changed Rust source under `tests/support`. Shared test support can affect the deferred sandbox test even when its source does not mention the test or sandbox.

### A sandbox refused the test runner

A test runner may instead exit nonzero because nested Seatbelt application or a required child-process spawn was refused by the review sandbox.

1. Record that affected check as `required` and `denied`, with the exact command, affected tests, denial and evidence for the sandbox cause in `note`.
2. Name the focused check as `host_sandbox_test` evidence.
3. Return `incomplete` when that is the only gap.

Settlement holds for evidence or accepts after the host runs it; the sandbox refusal alone is not a candidate defect.

A bare spawn `No such file or directory` or a passing base is insufficient to establish the sandbox cause. Genuine assertion failures, unresolved mixed failures and unconfirmed spawn failures keep their failed outcomes.

### Reviewers choose focused checks

Reviewers choose focused checks for the changed behavior under the workspace policy. They do not introduce `cargo test --workspace`, `make ci` or another blanket suite as an additional review gate. The captured owner's `required_validation_commands` remain authoritative, and any result already listed in `host_validation` is decided by that host result.

### Implementer deferrals

The same holds earlier, for the implementer [ORB-15287]. An affected-test gate that exits 0 with only deferral notices of sandboxes the lane refuses does not fail the implementation step.

The implementer names only the validation summary the gate wrote, `{"deferred_sandbox_validation": {"summary": ".orbit/tmp/<file>.json"}}`, and Orbit derives the record from it [ORB-15516]: the gate's command, exit code, executed tests, base and notices from the summary, and each probe by running it in the implementer's lane.

Every notice must be one of these kinds, and the lane must refuse the probe of each kind present; the implement step refuses anything else before commit:

Follow the [Sanctioned sandbox deferral contract](../../crates/orbit-core/assets/skills/orbit/references/task-execution-handoff-cases.md#sanctioned-sandbox-deferral) for the implementer's eligibility, summary-only handoff, probe, replay and exclusion rules.

| Host | Notices | Probe Orbit runs | Probe result |
|---|---|---|---|
| Linux | `DEFERRED: agent lane sandbox cannot nest Bubblewrap:` | `bwrap --unshare-user --ro-bind / / -- /bin/true` | positive exit status, with output carrying one of `No permissions to create a new namespace` (0.11), `No permissions to create new namespace` (0.9), `Creating new namespace failed: Operation not permitted` or `Creating new namespace failed: Permission denied` |
| macOS [ORB-15409] | `SKIP: sandbox-exec cannot apply a profile:` | `/usr/bin/sandbox-exec -p '(version 1) (allow default)' /usr/bin/true` | exit 71, `sandbox_apply: Operation not permitted` |
| macOS, claimed leaf only [ORB-15587] | `DEFERRED: ps denied:` | `/bin/ps -o pid= -p 1` | nonzero, `Operation not permitted` (not `sandbox_apply`) |

The Linux probe justifies a deferral only when it executed with a positive exit status and its output carries one of the Bubblewrap namespace refusals listed above. A probe recorded as `-1` (one that could not run) justifies nothing, and a permission error outside those spellings, such as a bare `Permission denied`, is not a deferral.

A gate whose notices are of several kinds, as a macOS claimed leaf's broad gate prints Seatbelt and ps-denied ones together, gets one record naming every kind's probe [ORB-15692]; a missing or unrefused probe for any kind refuses it.

#### How the owner replays a deferred gate

The gate must be one of the owner's `workflow.required_validation_commands` or `review.baseline_commands`. The owner's `candidate_validate` (and a claim's `claim_validate`, on the claim host before publication) then runs the gate after the required commands, outside the agent sandbox.

- A pass that still prints a `DEFERRED:` or `SKIP: sandbox-exec cannot apply a profile:` line is a `validation_environment` failure.
- A run that reports no executed tests is refused.

So the path runs natively before delivery or the candidate is held. A passing replay is pinned as the gate's evidence, whether the record defers one kind or several.

These are not deferrable ([development guide](../development/deferred-sandbox-validation.md#what-you-may-never-defer)):

- real failures;
- any other `SKIP:` or `skipping` notice;
- empty gates;
- notices of a kind whose probe the lane does not refuse;
- `DEFERRED: ps denied:` notices from an owner-run or non-macOS implementer;
- the other required commands.

### Host runs of a reviewer's sandbox-gated test

A reviewer whose sandbox cannot run a sandbox-gated test names it as `host_sandbox_test` evidence for an OS and reports `incomplete` when that is the only gap. A claimed leaf's host, or an owner host settling a before-landing review, runs it outside the agent sandbox when it settles ([design](../design/review-gate/2_design.md#4-what-the-validation-records-establish-orb-11528-orb-11545)).

The certificate's `host_evidence` lists each attempt with its typed `reason`. The run's output and validation environment are in the log artifact beside the named result (`<artifact>.log.json`):

```bash
orbit tool run orbit.task.artifact --input '{"action":"get","id":"<task-id>","path":"review-gate.json"}' \
  | jq '.content | fromjson | .host_evidence'
orbit tool run orbit.task.artifact --input '{"action":"get","id":"<task-id>","path":"<artifact>.log.json"}'
```

### Owner landing replay

Owner landing settlement uses this immediate replay because the published task is already in `review`; the fulfilment tick selects only `in-progress` holds.

Replay still requires an otherwise complete evidence-only report:

- Each requirement needs its own required unavailable record.
- Every broader record's deferral must match an exact test filter in the same package and target: `--test <target>` for integration runs, or `--lib` / no target selector for library runs, optionally prefixed with `scripts/build-budget.py --`.
- An unknown wrapper, a build-changing flag, a mismatched package or target, or a notice naming a different test cannot establish that match.

A multi-package integration record such as `cargo test -p orbit-cli -p orbit-engine --test engine` is also covered when the candidate tree proves exactly one selected workspace package owns that integration target, and each named requirement selects that package, target, and exact deferred test.

Orbit reads the candidate's explicit workspace members and test targets. Unsupported or unreadable workspace layouts, missing packages, duplicate selections, or ambiguous target ownership remain uncovered. Multi-package library and package-wide records remain unsupported. Each named requirement still needs its own unavailable required record and passing, authenticated evidence on the candidate tree. Failed or missing evidence cannot settle it.

These shapes still block; settlement does not infer missing records or erase uncovered deferrals. Open findings, failed required checks and an explicit owner `reject` also block without running anything. A refused command, OS mismatch, self-skipped or zero-test host run never becomes passing evidence.

When immediate replay cannot establish the checks, the owner landing review keeps the PR open and follows the [recorded-decision route](#how-the-run-ends). It does not create an `in-progress` hold or approve the candidate through fulfilment.

### A review that also asks the owner to decide

An incomplete review that also asks the owner to decide something else puts that ask on its own line of `escalation`, starting with `Owner decision:`. Attaching a report refuses the words, in any case, when no line starts with them. Settlement reads them anywhere in the stored text, so a report written before this rule still holds. The question keeps the review from being evidence-only, so settlement does not run the host tests, does not accept the candidate, and does not move the task to `review_awaiting_evidence`.

It still records, on `review-evidence-hold.json`, each admitted Linux `host_sandbox_test` that has its own required `not_run` or `denied` record and whose filter is not a scenario row. A failed required check or an open finding records nothing. The step blocks.

A Linux owner fulfils that hold while the task stays `blocked` and the block-triage decision for this block episode is still open. The task returns to the backlog only after a non-dismiss answer of that episode is recorded and every held result has arrived.

- Either may finish first. Evidence that arrives while the decision is open leaves the task blocked, and an answer that arrives while the evidence is missing does too.
- A dismiss leaves the task blocked.
- A sandbox-gap sentence without `Owner decision:` stays an evidence-only hold and requeues when the evidence arrives, with no decision required.

### Owed evidence from host-evidence rules

A workspace `[[review.host_evidence]]` rule makes this deterministic for a claimed leaf.

- A Rust change on a macOS leaf owes the Linux CodeQL run. Before landing, the owner and the pull request's hosted CI owe it instead; see [Sandboxed reviewers on a claimed leaf](#sandboxed-reviewers-on-a-claimed-leaf).
- A sandbox-gated test on a host of the rule's OS owes a run outside the agent sandbox.

Orbit adds each owed requirement whatever the reviewer reported: `owed_external_evidence` in the manifest and `owed_evidence` in the certificate list them. A verdict whose only gaps are owed checks holds rather than blocking.

A claimed before-landing reviewer on a known non-Linux host may also name Linux `host_sandbox_test` requirements without a workspace rule. Settlement records these in `owed_evidence`, adding their required `not_run` records when omitted, so Linux-only gaps hold for the owner. Failed required checks and open findings still block.

A reviewer's claimed pass of an owed check also holds, with an `owed_evidence` escalation. Once the evidence arrives and the task returns to `backlog` with `review_evidence_received`, the next run resumes the held candidate by the same two routes as [above](#when-the-evidence-arrives): an owner-local run reports `resumed_held` and skips the implementer, while a follower claim reports `resumed_repaired` with a `continuation` repair and runs `implement_bundle` on the kept candidate. Its admission decides `evidence_received` only when every held-certificate condition holds — same attempt, same task meaning, evidence-only hold naming only owed checks, no repair commits, same candidate and base trees, passing evidence on the held tree — and settlement then reuses the held certificate without a reviewer, with the certificate's `resumed_hold_attempt` naming it ([design](../design/review-gate/2_design.md#4-what-the-validation-records-establish-orb-11528-orb-11545)). Any other outcome admits fresh and starts the reviewer.

```bash
orbit tool run orbit.task.artifact --input '{"action":"get","id":"<task-id>","path":"review-gate.json"}' \
  | jq '.content | fromjson | {owed_evidence, resumed_hold_attempt}'
```

### Linux owner fulfilment runs

A `linux` requirement that is still held (the review ran locally, or the claimed leaf's host could not run it) is fulfilled by a Linux owner whose host can create Bubblewrap namespaces. The owner's clock sweep dispatches `review_evidence_fulfilment_pipeline` for it, one run at a time. It stands down on a follower, a worker, another platform or a host without namespaces.

The run admits only these commands, written in `[A-Za-z0-9._/:@+=-]` and spaces:

- an exact owner-required validation command;
- `cargo test -p <crate> --test <target> [<filter>]`;
- `cargo test -p <crate> --lib [<filter>]`.

A single `--` immediately before the one filter is also admitted and normalized to the same host command; a bare `--`, further arguments and test-harness options remain refused. A command outside that allowlist refuses the whole hold before anything runs.

An admitted host sandbox test runs through `/bin/sh -c` at the held commit, in a detached worktree with the validation environment. Admission allows only the characters `[A-Za-z0-9._/:@+=-]` and spaces. The built-in branch runs only the two `cargo test` forms above, so the shell resolves their `cargo` on the validation `PATH`. A separate owner-required branch admits an exact owner-required validation command as a whole, whatever program it names: a bare name, such as `cargo check --workspace`, resolves on the validation `PATH`; a relative slash-qualified path, such as `./check` or `scripts/check`, runs relative to the checkout without a `PATH` lookup; and an absolute path, such as `/usr/bin/make`, runs at that path, not relative to the checkout, also without a `PATH` lookup. The shell applies allowed syntax such as the assignment in `MODE=ci ./check`, which runs `./check` relative to the checkout. It runs outside any sandbox because the namespaces it tests cannot nest. The detached worktree is removed afterwards. CodeQL is different: [owner fulfilment](RB-04-codeql-local.md#owner-fulfilment) executes `scripts/codeql-rust-local.sh` directly, without a shell.

With `workflow.validation_env.build_output_env` configured, build output goes to a host target keyed by the detached source path, under a lease, and stays until managed worktree GC reclaims it ([compiler cache](RB-05-compiler-cache.md#where-host-validation-builds), [worktree reclaim](RB-24-worktree-reclaim.md#host-validation-output)). Without bindings no output path is injected, so the build lives under the detached worktree and goes with it.

A test that executed and passed attaches the result as `system` and requeues review. Anything else attaches only the log.

Inspect a fulfilment run:

```bash
# Every attempt, with its run id, candidate, commands, exit codes and reason.
orbit audit list --tool review.evidence_fulfilment --json
# The step's output: fulfilled, reason, detail, retryable, requeued.
orbit run show <run-id>
# The command line run, its output, tests passed and validation environment.
orbit tool run orbit.task.artifact --input '{"action":"get","id":"<task-id>","path":"<artifact>.log.json"}'
```

The run also comments its outcome on the task.

| Reason | Cause |
| --- | --- |
| `shell_metacharacter` | The command has a character outside the allowlist. Never ran. |
| `command_not_allowed` | The command is neither `cargo test` nor an owner-required command. Never ran. |
| `argument_not_allowed` | An option or extra argument outside the `cargo test` form. Never ran. |
| `sandbox_unavailable` | The output reports the sandbox could not apply. |
| `self_skipped` | The test passed but printed `SKIP:`, `DEFERRED:` or `skipping`. |
| `no_tests_ran` | No libtest summary reports a passed test. |
| `test_failed` | The test ran and failed. |
| `tool_missing` | `cargo` is missing from the validation PATH. |
| `command_failed` | The worktree or the command could not be started. |
| `timed_out` | The run exceeded its time limit. |

What to do about each:

- `sandbox_unavailable` means the host itself cannot apply the sandbox: run the test there by hand, outside any sandbox.
- `self_skipped` and `no_tests_ran` mean the command proved nothing: correct the requirement's command or filter.
- A refused command (`shell_metacharacter`, `command_not_allowed`, `argument_not_allowed`) never ran. The hold then waits for an operator's result, as for any other evidence.

A `macos` requirement that no claimed leaf fulfilled always waits for an operator's result.

## Terms

| Term | Meaning |
| --- | --- |
| Candidate | The commit or commits a delivery run proposes to land: the implementation, plus any reviewer commit. |
| Certificate | The `review-gate.json` artifact the gate writes when it settles a review. It is authoritative over the report's own verdict. |
| Settlement | The gate's step that reads the reviewer's report, checks its evidence, and records the verdict. |
| Lineage | One chain of review for a task's candidate. A fresh run starts a new lineage; resuming the same run continues it and its budget. |
| Claimed leaf | The delivery run a distributed drain follower makes after it claims one of the owner's tasks. The owner keeps the task and lands what the leaf hands off. See the [distributed drain runbook](./RB-37-follower-drain.md). |
| Owner | The host that holds a workspace's tasks and lands their deliveries. In a distributed drain, followers claim work from it. |
| Held run | A run that ends `held` rather than `failed`: nothing went wrong, and it waits for evidence, a base or a decision. |

<a id="5-related-references"></a>

## Related references

- [Review gate design](../design/review-gate/2_design.md) — verdicts, the two-commit shape, revalidation, budgets, and coverage.
- [Review configuration](../config/11-review.md#review-and-operation--automatic-review) and [purpose crew pools](../config/16-crew-purposes.md#purpose-crew-pools).
- [Claimed-review artifacts](./RB-03-claimed-review-artifacts.md) — the follower reviewer's coordinator route, its smoke procedure and rollout record.
- [Recover stuck job runs](./RB-18-stuck-job-runs.md) — runs that never reached the gate's failure handoff.

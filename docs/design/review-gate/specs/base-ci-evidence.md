---
type: design
summary: "What a criterion owed to base CI must name, what proves it on the merge commit, and how settlement checks it; parts 1 and 2 built, part 3 not approved"
last_validated: 2026-12-23
title: Spec — Base CI evidence
owner: claude
status: Accepted
feature: review-gate
tags: [review-gate, spec, delivery]
related_features: [review-gate, distributed-drain, vcs-domain]
related_artifacts: [ORB-39797, ORB-39796, ORB-39798, ORB-39577, ORB-40093, ORB-37981, ORB-35424]
created_date: 2026-12-21
updated_date: 2026-12-23
---

# Spec: Base CI evidence

A handoff may leave a criterion `partial` and owe the rest to `base_ci`. Such a criterion
settles only when the handoff says exactly which proof it owes, and Orbit reads that proof
on the commit the delivery merged as, just before it completes the task. Anything else
keeps the task open and says what is missing.

**Approval.** The operator approved slices 1 and 2 of the [build split](#build-split) on
2026-12-22 and [decision 5](#owner-decisions) on 2026-12-23, each recorded on [ORB-39797].
Slice 3 is not approved. It returns to the operator once five new reports correctly owe
`base_ci`.

Slices 1 and 2 are built. Slice 3 is not. Statements about current behavior outside those
slices were checked at `d2eb8cf88a` and again at `679c3d5db1`.

## Why This Exists

`base_ci` is one of four kinds in `PostHandoffEvidence`
(`crates/orbit-types/src/workflow/unmet_criteria.rs`). No step observes it, so a task that
owes it can never settle by itself.

Two separate gaps kept [ORB-39577] open after its pull request merged:

1. Its report said `base_ci` without saying which test or platform.
2. Its owner landing had stopped, and settlement of a stopped handoff then observed no
   evidence of any kind. The right kind would have held too.

### What the records show

Measured on 2026-12-21 from the owner's task events and GitHub.

| Question | Result |
|---|---|
| Tasks that ever reported a shortfall | 177 |
| Tasks that owed `base_ci` | 12 |
| Of those, ones the pull request's own checks could prove | 8 |
| Of those, ones delivered without a pull request, so no kind fits | 1 |
| Of those, ones about the merged commit itself (suite compared with its parent) | 3 |
| Of those, ones needing a named test on the merge commit | 0 |
| Last 100 `ci.yml` push runs on `agent-main` | 57 passed, 43 cancelled |
| Last 100 `ci-macos.yml` push runs | 37 passed, 62 cancelled, 1 failed |
| Of 100 merge commits, those where both workflows passed | 31 |
| Time from creation to end of a passing `ci.yml` push run | median 11 min, longest 22 min |

The split of the 12 is a reading of each report's reason text.

Two things follow. Most `base_ci` reports chose the wrong kind, so better guidance at
handoff removes more held tasks than a new reader does. And a push run waiting its turn is
replaced by the next push ([branch concurrency](../../../development/hosted-ci.md#branch-concurrency-and-parent-checks)),
so most merge commits never get a complete base CI result unless someone starts one.

## What a Handoff States

A new report that owes `base_ci` must carry a `base_ci` object. There are two scopes.

```json
{"criterion": 4, "status": "partial", "reason": "...", "owed_to": "base_ci",
 "base_ci": {"scope": "all"}}

{"criterion": 2, "status": "partial", "reason": "...", "owed_to": "base_ci",
 "base_ci": {"scope": "tests", "platform": "linux",
             "tests": ["orbit-web::http_api friction_writes::shared_reads_over_an_unimported_partition_report_incomplete_coverage"]}}
```

The implement step refuses the output, so the implementer corrects it, when:

- `owed_to` is `base_ci` and the object is missing, or the object appears with another kind;
- `tests` is empty or an entry is not an exact nextest identity (`is_nextest_identity`);
- `platform` is anything but `linux`, because no macOS workflow publishes per-test results;
- a named test's path does not appear in the task's acceptance criteria. This stops an
  implementer from choosing a proof narrower than the criterion.

The owner repeats these checks when it accepts a claimed handoff.

**Choosing the kind.** The implementer instruction says: use `required_checks` when the
pull request's CI will prove the criterion. That covers a suite that also fails locally on
the unmodified base, and a platform the worker does not have. Use `base_ci` only when the
criterion is about the merged commit itself.

**Older reports.** A stored report that owes `base_ci` without the object stays readable
and never settles by itself, even when all of base CI is green. Orbit does not read its
reason text to guess a scope. See [Operator Path](#operator-path).

## What Counts as Proof

Let `M` be the merge commit of the delivery, after settlement has authenticated the merged
head by its existing rules. If the head cannot be authenticated, settlement refuses with
`unverified_merged_head` and base CI is never read.

**Trusted run.** A GitHub Actions run counts only when all of these hold:

- its repository and head repository are the workspace's own repository;
- its `head_sha` is exactly `M`, which also fixes the workflow file it ran;
- its event is `push` on the delivery's landing branch, or `workflow_dispatch`.

**One result per workflow.** Group the trusted runs by workflow file. A run's newest
attempt decides that run. A cancelled run gives no result. The remaining runs of a workflow
must agree: one failure means failed, one unfinished run means waiting. A pass followed by
a failing rerun is therefore a failure, and so is a green push run beside a red manual run.

| Scope | Proven when |
|---|---|
| `all` | No workflow has a failed or unfinished result on `M`. Every workflow that ran on `M` and can be started by hand has a passing one. Every check the landing branch requires has an explicit `success` job in one of those runs. At least one workflow must have passed. |
| `tests` | The `ci.yml` result on `M` is passing, and the shard reports of that run list every named test as passed. |

The `tests` reader is the existing `bubblewrap_coverage.rs` reader with a different source:
the trusted `ci.yml` run on `M` in place of the pull request run. The reports already list
every passing Linux test, not only Bubblewrap ones. Run 50659533985 lists 5,634 distinct tests on
`5ecc0d3ee2`, including the one [ORB-39577] needed.

"Can be started by hand" means the workflow file at `M` declares `workflow_dispatch`. In Orbit
that covers `ci.yml` and, when they ran, `codeql.yml`, the Mac checks (`ci-macos.yml` and
`desktop-macos.yml`) and `windows-check.yml` (which ends green even when the compile fails). It leaves out `msrv.yml` and `ci-cache-seed.yml`: when
their push run was cancelled, nobody can get a new result reliably, because a rerun joins the
same queue and can be replaced again. Their missing result is shown but does not hold the
criterion. A failure in either still does.

**Never proof:** a pull request run, a run on any other commit including a later tip, a
skipped or neutral job, a test missing from the reports, an incomplete page of results, an
expired report, or an answer Orbit could not read.

`ci.yml` can also pass on a push while skipping its tests, when the merged tree already
passed in full on the pull request. Those skipped jobs do not count, so `M` then needs a
manual run, which always runs everything.

## How Settlement Checks It

There is no new poller, store or event. The owner's existing merged-delivery pass and
`orbit task settle-merged <id>` do the reading.

1. **Select.** Existing candidate rules apply. Live runs, live or ambiguous claims,
   dispatched landings and unresolved merge intents refuse as they do now.
2. **Authenticate** the merge and its head.
3. **Read.** Read only the kinds the current report still owes, immediately before the
   write. A `base_ci` result is never saved for reuse, so a later failing rerun is seen.
4. **Write.** Under the task lock or in the claim commit, repeat every hold and fence, then
   weigh the report as it stands in that same write (`UnmetCriteriaReport::settle_with`).
   Settle only if nothing remains.

Step 4 is what makes races safe. Evidence is a fact about `M`, and the report is read inside
the write, so a changed report is weighed as changed. An unclaimed task that moved since the
read refuses on `updated_at`. A claimed one refuses on its handoff ID.

One gap remains: a rerun that starts between steps 3 and 4 is not seen. A failure after the
task is done does not reopen it, and the red-CI sweep handles it as it would any other.

### Stopped handoffs

| Handoff | Built (slice 2) | Slice 3 |
|---|---|---|
| Owner landing stopped, completion authority intact | Observes the kinds the report owes: `merged`, `required_checks`, `bubblewrap_tests` | Adds `base_ci` |
| Completion authority revoked by an operator | Observes nothing | No change |

`ClaimMutation::SettleExternalMerge` carries an `observed` list. The store weighs the task's
report against it in the commit that ends the claim, and refuses a non-empty list for
revoked authority. `required_checks` and `bubblewrap_tests` come from
the existing merged-head check reader, which already applies the review, decision and check gates. It is
called only when the report owes one of those kinds, so a stopped handoff with no shortfall
settles exactly as before. Where that function refuses because a check is missing or failed,
the refusal names the criterion and the check. Slice 3 adds the matching `owed` state.
Settlement is all or nothing: while any criterion holds, none is recorded met.

Two rules of the claim path stay in force:

- **The claim's own review contract.** `check_external_merge_settlement` keeps calling
  `check_handoff_landing` for unrevoked authority. The review test inside
  the existing merged-head check reader is not enough by itself: it looks up the run in the owner's store,
  and a run from another machine may not be there.
- **Operator approval.** An operator who approved the handoff already accepted its shortfall, so
  `CompleteLanding` holds nothing for it. External settlement follows `CompleteLanding`,
  through the same `owner_policy_unmet_hold` function. Post-deploy criteria and every other
  fence still hold. Approval accepts only a shortfall that can be read: settlement of a stopped
  handoff refuses an unreadable report, in core and in the store.

A stopped landing may never have reached the owner's `completion.hold` rules. A shortfall that
settlement would discharge, by evidence or by an approval, therefore meets those rules on the
accepted diff first. This is stricter than an approved owner landing, which skips them. A
stopped handoff without a shortfall is not checked, as before.

Nothing here restores authority, releases a live claim, merges again or forces a close.
Post-deploy criteria, unapplied mutation proposals, completion holds and open decisions hold
independently, as they do today.

### What is recorded

**On settlement:** the existing `unmet_criteria_met_by_pipeline` entry. Its evidence text names
the workflow, run, attempt, event and `M`, and the entry records the actor. For `base_ci` it is
written only together with the move to `done`.

**While held:** the existing `merge_settlement_refused` entry gains two optional lists.

- `proven`: criteria whose evidence was seen, with run IDs. Informational; settlement reads
  the evidence again.
- `owed`: criteria still open, each with one state from the table below.

| State | Meaning | Checked again by the pass |
|---|---|---|
| `waiting` | No push run listed yet, or one is unfinished | Yes |
| `unreadable` | GitHub did not answer completely | Yes |
| `no_run` | A workflow that must pass has only cancelled runs on `M` | No |
| `failed` | A deciding result failed | No |
| `test_missing` | A named test is not among the passes | No |
| `no_report` | The run published no test reports, or they expired | No |
| `scope_missing` | Older report without a scope | No |

The pass keeps a task while an owed state is `waiting` or `unreadable`, for at most two hours
after the first such entry for `M`. That is about five times the longest passing run
measured. After that, or in any other state, only `settle-merged` reads again. Each held task
costs one run listing per pass; job and report reads happen only once the run has passed.

**Readers and size.** The attention item for a refused settlement and the task page show the
newest entry to the operator or lieutenant who must act. An identical answer is not written
twice, so a task normally gains one to three entries of under 1 KB each.

## Operator Path

`orbit task settle-merged <id>` always reads fresh, whatever the time limit. When it refuses,
it prints the trusted runs it found with their results, the state of each criterion and the
next command.

- **`no_run`:** start each workflow it names on the exact commit, as
  [hosted CI](../../../development/hosted-ci.md#get-a-completed-result-for-a-chosen-agent-main-sha)
  describes, then retry. Reports expire after 14 days.
- **`scope_missing`:** Orbit shows the evidence and says that the report does not name what it
  needs. The operator accepts the shortfall through the existing commands: approval for an
  unclaimed `review` task, or `orbit task recover-claim` for a stopped handoff.

No new acceptance command is added.

## Expected Outcomes

| Case | Report | Outcome |
|---|---|---|
| Orbit #15595 as recorded | `base_ci`, no scope | Held, `scope_missing`. Shows `ci.yml` passed and `macOS Platform` failed on `5ecc0d3ee2`. |
| #15595 with the Linux test named | `tests` | Settles on run 50659533985, attempt 1. |
| #15595 asking for all of base CI | `all` | Held, `failed`: macOS Platform run 50659533466. |
| #15595 with the kind its reason described | `required_checks` | Settles: a stopped handoff observes its checks. |
| #15595, test named, then a failing rerun before the write | `tests` | Held, `failed`. |
| #15596, #15598 | No shortfall | No change. No base CI read. |
| #15603, #15604 | `partial`, no `owed_to` | Held as today. No base CI read. |
| Any of those four, had it owed `base_ci` | Either scope | Held, `no_run`: `ci.yml` and `ci-macos.yml` were cancelled on all four merge commits. |
| `ci.yml` and `ci-macos.yml` then started by hand and green, `msrv.yml` still cancelled | `all` | Settles. The missing `msrv.yml` result is recorded. |
| Stopped handoff an operator had approved | Any | Settles once its merge and other fences pass, as `CompleteLanding` does. |
| Claim whose contract required review, with no accepted review | Any | Refused, as today. |
| Formation #787 | Required check skipped | Held. A skipped job is not a success. |
| Satellites #204 | Merged from a head Orbit did not publish | Refused, `unverified_merged_head`. Base CI is not read. Belongs to [ORB-39798]. |
| Report replaced after the read | Any | Weighed as it is at the write, or refused because the task or handoff changed. |

## Persisted Formats

| Record | Change | Effect on an older binary |
|---|---|---|
| `UnmetCriterion` | Optional `base_ci` object | Refuses the unknown field, so the report is unreadable and the task holds |
| `TaskHandoff` | Same object, nested | The protocol fingerprint changes, so owner and follower must run matching builds, as they must today |
| `ObservedEvidence` | Optional `base_ci` result | Older readers treat the evidence as absent and hold |
| `SettleExternalMerge` | Optional `observed` list | Omitted when empty |
| `merge_settlement_refused` | Optional `proven` and `owed` lists | Ignored |

No migration. Stored reports are not rewritten.

## Build Split

Each slice is useful alone and lands in this order.

| Slice | Contents | Depends on |
|---|---|---|
| 1. State the proof (built) | The `base_ci` object and its handoff checks, the kind-choice guidance, `scope_missing` with evidence shown by `settle-merged` | Nothing |
| 2. Stopped handoffs observe evidence (built) | `observed` on the settlement mutation, the store's check, the `merged`, `required_checks` and `bubblewrap_tests` kinds, the operator-approval rule | Slice 1; [ORB-40093] changed the same paths and has landed |
| 3. Observe `base_ci` (not approved) | The trusted-run reader, both scopes, the `owed` states and the two-hour limit | Slices 1 and 2, five correct reports and the owner's approval |

Slice 1 tests the refusals and an older report. Slice 2 runs the stopped-handoff cases
through the store, including an approved handoff and a claim from another machine whose contract
required review. Slice 3 runs the outcome table through the forge fake, including a rerun
that fails and a report that changes between read and write. Each slice updates the
[unmet-criteria reference](../../../config/11-review.md#unmet-criteria-hold) and
[RB-33](../../../runbooks/RB-33-settle-merged-delivery-prs.md).

## Owner Decisions

Decisions 1 and 5 are made. Decision 5 was approved separately, because it changes who can
complete a task. Decisions 2, 3 and 4 only matter for slice 3 and stay open until it returns to
the operator.

1. **When to build slice 3.** *Decided: build slices 1 and 2, and
   return to slice 3 only after five new reports correctly owe `base_ci`.* Only 3 of 12 past
   reports were about the merged commit, so slice 1 may leave slice 3 little to do. The cost
   of waiting is that those few tasks still need an operator.
2. **What "all of base CI" means.** *Recommended: nothing failed, and every workflow that ran and
   can be started by hand passed.* For Orbit that is mainly the Linux and macOS suites. Requiring every
   workflow would leave some commits that can never pass. Counting only required checks would
   have called `5ecc0d3ee2` green while a macOS test failed.
3. **Who starts a missing run.** *Recommended: the operator.* Orbit could start one for each
   `no_run`, but that spends runner time on about two of every three merge commits that owe
   `all`.
4. **Whether a named test may settle a task while another base workflow is red.**
   *Recommended: yes.* The task promised that test. The red workflow has its own repair task.
5. **Whether operator approval also covers a stopped handoff's shortfall.** *Decided: yes*, as
   it already does when Orbit completes the landing itself. The approval was for that candidate,
   and settlement still authenticates the merged head against it.

## Alternatives Rejected

- **Read the scope from the reason text of older reports.** It would let prose decide what
  counts as proof.
- **Accept a green pull request run for `base_ci`.** The merged tree can differ from the
  tested one. Criteria the pull request can prove should owe `required_checks`.
- **Accept the next green base tip.** It would settle far more tasks, but a later commit can
  hide or repair what this delivery broke.
- **Add a fifth kind for named tests.** Two kinds for one commit and one reader. A scope on
  `base_ci` keeps one owner for the rule.
- **Add a dedicated poller or evidence table.** The merged-delivery pass already visits these
  tasks, and saved proof could go stale after a failing rerun.
- **Save a proven criterion as met while others hold.** The same staleness problem.

## Concerns & Honest Limitations

- Trust in a run rests on review of the workflow files in `M`, as it does for required checks.
- `tests` works only where `ci.yml` publishes the shard reports, which today means Orbit
  itself. Elsewhere it ends in `no_report`.
- A delivery merged without a pull request has no merge commit on the forge to check, so it
  keeps holding on `base_ci`.
- The two-hour limit and the count of five reports are starting values, not measured optima.
- The three per-commit comparison criteria ask whether the merge added failures relative to
  its parent. `all` asks for more, that nothing failed, so such a task stays held when the
  parent was already red.
- `unmet` criteria are out of scope and stay with [ORB-37981].

## Task References

- [ORB-35424] — added the `bubblewrap_tests` kind and its hosted reader.
- [ORB-37981] — covers `unmet` criteria at settlement.
- [ORB-39577] — delivered #15595 and exposed both gaps.
- [ORB-39796] — explains the owner's hold when an operator closes a merged follower task.
- [ORB-39797] — asked for these evidence rules.
- [ORB-39798] — covers a pull request merged after manual repair.
- [ORB-40093] — linked manually opened pull requests to tasks and changed settlement.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
title: Performance admission — Design
owner: codex
created_date: 2026-12-04
updated_date: 2026-12-04
status: Draft
feature: performance-admission
doc_role: design
type: design
summary: Workspace approval checks for optimization work and elapsed-time limits for post-implementation measurement.
tags: [performance-admission]
related_artifacts: [ORB-32041]
---

# Performance admission — Design

This design covers admission of optimization work and the measurement of a finished candidate. Orbit supplies generic approval and budget checks. The Orbit workspace defines which work they govern and uses its existing performance protocol to evaluate results.

## 1. From observation to implementation

1. **Discuss.** The performance sweep files a proposed finding with the user-visible cost, source revision, load, sample count and suspected mechanism. Compare plausible fixes and the cost of doing nothing. A cheap diagnostic or an existing profile can inform the discussion. Any study requiring a worker and a full fixture needs its own approved plan.
2. **Certify.** The feature lead records the chosen scope, correctness invariants, deterministic checks, baseline, fixture identity or selection rule, and the intended measurement. Mark timing as a hard acceptance criterion or informational. Record the comparison, sampling plan, budget and stopping conditions. A small change can use a decision or section within an existing design. The operator approves that exact scope and evidence plan, recorded privately through the decision channel. The accepted document resides on the integration branch per [STD-06](../../standards/STD-06-design-docs-and-feature-tracking/STD-06.md).
3. **Implement.** A linked implementation task carries the feature slug and the appropriate existing task type. Use a bug for a regression, a feature for an optimization and a chore for harness engineering. Run correctness and deterministic cost checks, including output parity where appropriate. Preserve a reproducible candidate SHA for the next step.
4. **Measure.** A separate measurement activity accepts the candidate and baseline SHAs, approved fixture identity and control. Keep the candidate available while a required measurement is pending. A hard target needs a passing paired verdict to complete. Informational timing may end inconclusive with the deterministic criteria evaluated separately.

## 2. Admission contract

The workspace policy selects product optimization and performance-harness work by purpose. Persist the governed purpose when the sweep files the finding or a reviewer classifies existing work. Implementation and measurement descendants inherit it. Keep the current performance and perf-review tags for discovery. Editing a display tag or changing task type cannot clear the recorded requirement. Ordinary functional regression checks continue through their existing workflow.

The task binds a repository, design path and section, accepted Git revision, operator decision ID and reviewed scope. The decision identifies the artifact content and authorized work. For a draft PR, the decision pins the reviewed head and covered paths. When it lands, compare their blobs at the integration revision, allowing only the certification metadata change from Draft to Accepted and its date. Record both revisions. Any change to the reviewed design text requires another review. Scope covers the intended behavior, comparator, measurement plan and allowed budget. Changes to any of these require a new decision. Unrelated commits elsewhere in the repository do not invalidate the binding.

| Entry | Required owner check |
| --- | --- |
| Promotion | Before writing backlog status for governed execution work, resolve the accepted design and matching authorized decision. Findings and design tasks can still be discussed without authorizing an implementation. |
| Owner drain | Revalidate the binding and existing holds when reserving the task. A queued row may have become stale since promotion. |
| Follower claim | The owner runs the same check before granting the claim. A replica's cached approval cannot grant admission. |
| Direct ship | Use the same owner admission check before creating a worker or worktree. |
| Resume or retry | Recheck holds and certification against the candidate and scope being resumed. A retained candidate does not renew a measurement budget. |

Perform expensive Git or remote reads outside the write lock. At the owner transition, compare the checked identities and policy revision to current state. A concurrent scope edit, revoked approval, unresolved reference or unavailable authority defers the operation. Readiness and the dashboard should name the missing document, decision, hold release or measurement input and point to its record. An existing operator hold needs its own release. Enabling this policy cannot release it.

For measurement, atomically reserve the host's existing performance lane before allocating a worker; return the existing `perf_lane_busy` reason with the holder when occupied. Release the reservation on completion, cancellation or failed launch. Recover orphaned reservations through the existing owner/claim fencing. A waiting task occupies no worker. Once implementation and measurement are separately classified, reserve this lane for activities that actually build fixture pairs or take measurements.

## 3. Bounded measurement

The proposed normal allowance is **30 minutes of wall time for the whole measurement**, including subprocesses, retries and cleanup. The caps below are initial workspace policy values.

| Phase | Maximum | Required evidence |
| --- | ---: | --- |
| Preflight | 2 min | Verify candidate, comparator, fixture digest, host capabilities, available space and timings from comparable prior setups. Reject a known over-budget restore before starting a worker. |
| Build or reuse | 8 min | Record release build identities for base, candidate and byte-identical control. Reuse matching artifacts when provenance is verifiable. |
| Fixture and parity | 10 min | Record restore, pristine copy, resets, prepare and parity. A failed or missing observation stops sampling. |
| Sampling | 10 min | Run the certified sample count and arm order, charging all resets and cleanup to the allowance. Retain the raw observations, control spread and verdict. |

The lane wait precedes measurement. A bounded owner preflight may inspect existing receipts before reservation. Charge its elapsed time once to the same measurement identity when work proceeds. The runner sets the effective deadline to the earliest phase, total or activity limit and reserves time to terminate children and release scratch. Record elapsed time with a monotonic clock while running. Persist the owner-issued measurement identity, cumulative spend and expiry before starting work. This identity binds the task, implementation, comparator, fixture and protocol revision. Record the host, phase and attempt-ID in each receipt. A resumed worker can receive only the residual allowance; an uncertain clock or lost accounting stops the attempt. Use idempotent terminal receipts and reject stale worker writes. A restart, repeated claim or retry cannot obtain another 30 minutes for the same measurement.

On an exceeded estimate, exhausted budget, invalid parity or excessive control spread, stop and report **inconclusive** with the phase, elapsed time, known fixture size, evidence paths and next decision. Preserve required provenance and the candidate, terminate the owned process group and reclaim disposable roots. An interrupted cleanup remains visible to reclamation and must not permit overlapping use of the same root. A valid comparable sample that misses its certified hard target is a measured failure. Keep [RB-13](../../runbooks/RB-13-perf-timing-protocol.md) parity, negative controls, masks and sample counts intact. An exceptional study needs a separate operator decision specifying capacity, host, ceiling, storage, cleanup owner and an approved schedule. It runs outside the implementation shift.

## 4. Existing work

The operator archived the four product optimizations below. Reopening any one requires the operator to certify a design for that optimization under §1. Certification of this admission policy alone cannot reopen it.

| Task | Disposition under the proposed policy |
| --- | --- |
| ORB-31419, effective config | Archived. A future design could resolve config layers once per request while preserving JSON output and making edits visible on the next read. |
| ORB-31417, residents API | Archived. A future design should first verify that the measured revision includes the earlier fix, then compare bounded metadata selection and batched history reads using read counts and response parity. |
| ORB-31171, grouped task board | Archived. Retain the earlier artifacts and historical fixture dependency as evidence. A future design should distinguish a present-day optimization from attribution of the historical regression and identify recoverable source before reconstruction. |
| ORB-31173, doctor | Archived. Retain the earlier evidence and fixture dependency. A future design should evaluate reclaim and freshness separately, using representative populated worktrees and stable doctor rows. |
| ORB-31442, historical fixture | Keep proposed with the retained patch and current doctor parity. The historical comparison needs the selected archive locator and digest, or a decision to change the question. |
| ORB-31603, reset harness | Design a cheaper reset first. Confirm fixture ownership, locator, digest and absence of an active writer. Prove output and filesystem equivalence on disposable scratch, including a negative control, before a budgeted full-scale comparison. |
| ORB-31402, preparation diagnostics | Preserve its candidate. After hold release, validate capture of the failed prepare output on Linux with xattr-capable rsync and a small fixture. This diagnostic repair needs no full-size timing run. |

## 5. Proposed build tasks after certification

| Proposed title | Dependency and acceptance |
| --- | --- |
| Bind governed task scope to an accepted design and operator decision | First slice. Persist purpose and approval identity; demonstrate approved, stale, revoked and unresolved cases. Older tasks retain their recorded holds and enter explicit classification before their next governed execution. |
| Enforce certification at promotion, claim, ship and resume | Depends on the binding. Exercise every entry in §2, including concurrent edits and follower retries. Publish an actionable reason through existing readiness projections. |
| Run post-implementation measurement with a durable time budget | Depends on admission. Verify pinned inputs, serial reservation, timeout, cancellation, restart accounting, subprocess cleanup and separate treatment of hard and informational results. |
| Adopt the policy in the performance sweep and RB-13 | Depends on both enforcement slices. Exercise finding → certified implementation → pinned measurement and a known-slow preflight. Activate workspace policy through a separate operator change. Verify that adoption leaves the four archived optimizations outside admission. Review the three fixture, harness and diagnostics records individually against their prerequisites in §4. |

## 6. Concerns & Honest Limitations

A 30-minute bound controls shift occupancy; it cannot make a 69-minute restore representative at smaller scale. Short budgets can leave a real improvement without a timing verdict. The exceptional-study route makes that cost an explicit decision. Legacy tasks with ambiguous purpose need owner classification. A missing historical fixture can prevent attribution indefinitely even when current behavior is well measured.

## Task References

- ORB-32041 — certification of this design.
- ORB-31419 and ORB-31417 — config and residents optimizations.
- ORB-31171 and ORB-31173 — grouped board and doctor optimizations.
- ORB-31442, ORB-31603 and ORB-31402 — fixture, reset cost and preparation diagnostics.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

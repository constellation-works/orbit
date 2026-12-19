---
title: Performance admission — Design
owner: codex
created_date: 2026-12-04
updated_date: 2026-12-19
status: Deprecated
feature: performance-admission
doc_role: design
type: design
summary: Workspace approval checks for optimization work and elapsed-time limits for post-implementation measurement.
tags: [performance-admission]
related_artifacts: [ORB-32041]
---

# Performance admission — Design

**Not pursued · 2026-12-05.** The operator accepted this design and subsequently chose [STD-15@1](https://github.com/constellation-works/constellation/blob/d6a18724e17bdacf3c6124b6dfd7aa95850a7f26/docs/standards/STD-15-performance-work/STD-15.md) to govern performance work. The mechanisms and 30-minute example below describe the certified proposal. Each repository sets its own budget.

## 1. From observation to implementation

1. **Discuss (R1).** The sweep files a proposed finding with the operation, metric, workload and deployed revision. The reviewer classifies it as a regression, an optimization or harness work. An unknown cause stays visible while the owner compares possible solutions and the cost of doing nothing.
2. **Certify (R2).** For an optimization or a change to the measurement method, the owner binds the selected approach and evidence plan to an accepted [STD-06 design](../../../standards/STD-06-design-docs-and-feature-tracking/STD-06.md) and a private operator decision. A repair restoring a previously certified mechanism and target can reuse that binding with [STD-04 regression evidence](../../../standards/STD-04-testing-and-verification/STD-04.md). A change to either returns to design review.
3. **Implement (R3).** A linked bug, feature or harness chore carries the feature slug. Its task record identifies the boundary test, deterministic proxy result or documented reason a proxy is unsuitable, and the candidate SHA. The measurement activity consumes this evidence.
4. **Measure (R4).** Orbit joins the task evidence to the RB-13 comparison receipt. If timing is a hard criterion, completion requires the certified target to pass. If timing is informational, record its verdict separately from the deterministic criteria.

## 2. Admission contract

[Baseline R1–R2][scope] define the governed work and its approval evidence. Orbit persists the task purpose at classification and passes it to implementation and measurement descendants. Existing performance and perf-review tags aid discovery. Editing a tag or task type cannot clear the binding. An incidental effect on speed leaves ordinary correctness work in its existing workflow; a quantitative performance claim in its report still needs R4 evidence.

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

Orbit proposes **30 minutes total** as its workspace setting for [baseline R5–R6][cost]. The owner records the fixture’s digest, representative population, expected restore and reset costs, peak scratch requirement, available disk and cleanup owner in the measurement plan. RB-13 supplies the comparator and unchanged-build control for [R3–R4][evidence]. Its receipt binds the host and build configuration, metric, sample plan and raw observations to the base and candidate SHAs.

| Phase | Maximum | Required evidence |
| --- | ---: | --- |
| Preflight | 2 min | Match pinned inputs to the approved plan. Use prior setup receipts and available disk to refuse a known over-budget restore or scratch allocation before starting a worker. |
| Build or reuse | 8 min | Record release build identities for base, candidate and byte-identical control. Reuse matching artifacts when provenance is verifiable. |
| Fixture and parity | 10 min | Record restore, pristine copy, resets, prepare and parity. A failed or missing observation stops sampling. |
| Sampling | 10 min | Run the certified sample count and arm order, charging all resets and cleanup to the allowance. Retain the raw observations, control spread and verdict. |

The lane wait precedes measurement. A bounded owner preflight may inspect existing receipts before reservation. Charge its elapsed time once to the same measurement identity when work proceeds. The runner sets the effective deadline to the earliest phase, total or activity limit and reserves time to terminate children and release scratch. Record elapsed time with a monotonic clock while running. Persist the owner-issued measurement identity, cumulative spend and expiry before starting work. This identity binds the task, implementation, comparator, fixture and protocol revision. Record the host, phase and attempt-ID in each receipt. A resumed worker can receive only the residual allowance; an uncertain clock or lost accounting stops the attempt. Use idempotent terminal receipts and reject stale worker writes. A restart, repeated claim or retry cannot obtain another 30 minutes for the same measurement.

On an exceeded estimate, exhausted budget, invalid parity or excessive control spread, stop and report **inconclusive** with the phase, elapsed time, known fixture size, evidence paths and next decision. Preserve required provenance and the candidate, terminate the owned process group and reclaim disposable roots. An interrupted cleanup remains visible to reclamation and must not permit overlapping use of the same root. A valid comparable sample that misses its certified hard target is a measured failure. Keep [RB-13](../../../runbooks/RB-13-perf-timing-protocol.md) parity, negative controls, masks and sample counts intact. An exceptional study needs a separate operator decision specifying capacity, host, ceiling, storage, cleanup owner and an approved schedule. It runs outside the implementation shift.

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

## 5. Archived build slices

| Archived slice | Original dependency and acceptance |
| --- | --- |
| Bind governed task scope to an accepted design and operator decision ([ORB-32052], archived) | First slice. Persist purpose and approval identity; demonstrate approved, stale, revoked and unresolved cases. Older tasks retain their recorded holds and enter explicit classification before their next governed execution. |
| Enforce certification at promotion, claim, ship and resume ([ORB-32053], archived) | Depends on the binding. Exercise every entry in §2, including concurrent edits and follower retries. Publish an actionable reason through existing readiness projections. |
| Run post-implementation measurement with a durable time budget ([ORB-32054], archived) | Depends on admission. Verify pinned inputs, serial reservation, timeout, cancellation, restart accounting, subprocess cleanup and separate treatment of hard and informational results. |
| Adopt the policy in the performance sweep and RB-13 ([ORB-32055], archived) | Depends on both enforcement slices. Verify the rule mapping against the reviewed baseline revision. Exercise a new optimization, a reproduced regression that reuses its certified contract, and preflight refusal for either time or scratch space. Activate workspace policy through a separate operator change. Verify that adoption leaves the four archived optimizations outside admission. Review the three fixture, harness and diagnostics records individually against their prerequisites in §4. |

## 6. Concerns & Honest Limitations

A 30-minute bound controls shift occupancy; it cannot make a 69-minute restore representative at smaller scale. Short budgets can leave a real improvement without a timing verdict. The exceptional-study route makes that cost an explicit decision. Legacy tasks with ambiguous purpose need owner classification. A missing historical fixture can prevent attribution indefinitely even when current behavior is well measured.

## Task References

- ORB-32041 — designed and obtained certification of this proposal.
- [ORB-32052] — would bind approved scope (archived).
- [ORB-32053] — would enforce admission (archived).
- [ORB-32054] — would bound measurement (archived).
- [ORB-32055] — would integrate the policy into the sweep and RB-13 (archived).
- ORB-31419 and ORB-31417 — proposed config and residents optimizations.
- ORB-31171 and ORB-31173 — proposed grouped board and doctor optimizations.
- ORB-31442, ORB-31603 and ORB-31402 — address the fixture, reset cost and preparation diagnostics.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

[baseline]: https://github.com/constellation-works/constellation/blob/4512a52cfc6c0c54dbac07d51f42bb27331a0269/operations/reports/2026-12-04-performance-standard-proposal.md
[review]: https://github.com/constellation-works/constellation/pull/67
[scope]: https://github.com/constellation-works/constellation/blob/4512a52cfc6c0c54dbac07d51f42bb27331a0269/operations/reports/2026-12-04-performance-standard-proposal.md#decide-what-work-is-warranted
[evidence]: https://github.com/constellation-works/constellation/blob/4512a52cfc6c0c54dbac07d51f42bb27331a0269/operations/reports/2026-12-04-performance-standard-proposal.md#establish-what-the-change-achieved
[cost]: https://github.com/constellation-works/constellation/blob/4512a52cfc6c0c54dbac07d51f42bb27331a0269/operations/reports/2026-12-04-performance-standard-proposal.md#bound-the-cost-of-obtaining-evidence

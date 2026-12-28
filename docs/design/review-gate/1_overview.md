---
title: Review Gate — Overview
id: DS-27
owner: codex
created_date: 2026-09-21
updated_date: 2026-12-23
last_validated: 2026-11-27
status: Implemented
stage: shipped
next: "Remove the legacy selective fields after 2026-12-08"
feature: review-gate
doc_role: overview
type: design
summary: Independent automatic review with captured timing and exact-tree coverage; shipped staged before-PR deprecation preserves existing runs and evidence; selective before-landing rules were removed.
tags: [review-gate, review-policy, automation, delivery]
paths: ["crates/orbit-config/src/operation/**", "crates/orbit-core/src/app/review/**", "crates/orbit-store/src/repository/review/**", "crates/orbit-automation/src/review/**", "crates/orbit-engine/src/executor/automation/vcs/review_gate.rs", "crates/orbit-engine/src/executor/automation/vcs/review/**"]
related_features: [automation-triggers, activity-job, auditability]
related_artifacts: [ORB-11333, ORB-11528, ORB-11545, ORB-13989, ORB-13992, ORB-14849, ORB-20087, ORB-20099, ORB-22808]
---

# Review Gate — Overview

**Shipped.** [ORB-11333] implements an automatic code review that is
independent of who implemented the work. Before-PR review admits a fresh,
separately configured reviewer that checks the implementation commit, fixes
what it finds as one second commit (`<type>: <summary> [<task id>]`) under its own
identity, and comments every finding with what changed for it [ORB-13989].
The verdict is `accept` (no fixes), `accept_with_fixes` (owner validation
reruns on the reviewer commit before the PR opens, and the PR body gains a
"Review fixes" section), `reject` (the task blocks with both commits
preserved; there is no second review round), or `incomplete` (the review
could not finish or required evidence is unavailable). An evidence-only gap
can hold the candidate for the owner to supply the named checks. Passed
certificates cover landings that reproduce the reviewed tree, plus clean rebases when a
reviewed head merges onto a moved base; that coverage excludes them from redundant after-landing
review while QA stays independent.
Neither review timing nor a reviewer verdict grants merge permission.

**Shipped prerequisite:** [Design §1.1](./2_design.md#11-staged-deprecation-of-before-pr-review-orb-20099-shipped)
deprecates before-PR mode with warnings and explicit migration to
before-landing, preserving legacy inputs, captured runs, budgets and review
evidence. Removal of legacy handlers is separate later work.

**Removed [ORB-22808]:** [Design §3.3](./2_design.md#33-selective-before-landing-review-orb-20087)
records the selective risk-threshold and path rules [ORB-20087] that shipped
default off and were never enabled. They were removed on 2026-11-08: the
`review.selective_before_landing` keys were deprecated and ignored until 2026-12-08 and are now ordinary
unknown settings. The legacy admission, handoff and capability fields stay
readable as stored records. A stored claim that captured only that policy is not a
review requirement. The fields are never produced, so the distributed protocol
fingerprint is unchanged.

Review runs at three timings [ORB-13992] [ORB-14849]: `review.timing =
"before_pr"` in `config.toml` holds PR creation for the reviewer;
`review.timing = "before_landing"` opens the PR first and reviews it while
hosted CI runs, landing only the head that review settled; and the
`delivery-code-review` auto-task's own `enabled` flag reviews landed
deliveries in batches. Both config timings share `review.minutes`, the limit
for one candidate's review, and there is one review layer before landing:
`review.timing` names at most one. The reviewer is drawn from the single crew
or weighted pool in `workflow.purpose_crews.pre_landing_review`, or in
`workflow.purpose_crews.review` while that is unset; the `[operation]` table
once also carried operation-mode presets and grants, removed on 2026-09-21
(see [orbit-core decisions](../orbit-core/4_decisions.md)).

With its own `review.timing` not `before_landing`, an owner can use
`review.before_landing_hosts` to enable before-landing review for claimed
deliveries from listed machines while leaving its own deliveries and unlisted
hosts unaffected. The host selector cannot be combined with `review.timing =
"before_pr"`; there is one review layer before landing.

## 1. Motivation

An implementer reviewing its own work is not review. Orbit already knows the
exact candidate a delivery run produced, the tasks it claims to satisfy, and
the validation it ran, so the missing piece is a separate invocation that is
given that evidence and is accountable for a verdict — before the PR exists,
where a defect is still cheap, or after landing, where debt can be batched.

The second motivation is not paying for the same review twice. A landing that
reproduces an already-reviewed tree is covered by that certificate, as is a
reviewed head that merges cleanly onto a moved base (`rebased_clean` coverage);
other landings stay ordinary review obligations.

## 2. Core Concepts

- **Before-PR timing:** `review.timing = "before_pr"`, captured once per
  delivery run or drain in its immutable input and never re-read.
- **Before-landing timing:** `review.timing = "before_landing"`, captured the
  same way; the reviewer reviews the published PR head, a fix is pushed under
  a lease on that head, and any outcome but an approve leaves the PR open in review.
- **After-landing switch:** the `delivery-code-review` auto-task's `enabled`
  flag; it never affects delivery admission.
- **Reviewer:** a fresh invocation with its own instruction, tool allowlist
  and wall clock, resolved from `workflow.purpose_crews.pre_landing_review`
  (else `workflow.purpose_crews.review`). It never
  becomes the implementer and never merges.
- **One review per candidate:** each candidate in a delivery run lineage
  (workspace, task set, base branch, and the run with its resumes) gets one
  review, bounded by `review.minutes` of reviewer wall clock.
- **Two-commit shape:** the implementation commit, never amended, then at
  most one reviewer commit carrying every fix; owner validation reruns on
  the reviewer commit before publication, and its paths widen the task's
  selectors.
- **Certificate:** the durable record binding verdict, reviewer identity,
  base/reviewed/final candidate, commits, findings with what each fix
  changed, validation and consumed
  budget. Indexed by final candidate tree when passed.
- **Delivery coverage:** exact-tree exclusion of an already-reviewed landing
  from after-landing review, or a `rebased_clean` exclusion when the reviewed
  head merged cleanly onto a base that moved; never a rewrite of pending
  debt.

Scope covers admission, the reviewer invocation, settlement, budgets,
managed completion under a gate, and coverage. It excludes granting merge
authority, changing task lifecycle, and reviewing the reviewer's own fixes
a second time.

## 3. At a Glance

| Concern | File | Task |
| --- | --- | --- |
| Shipped contract: gate, evidence rules, budgets, coverage, surfaces, rollback | [Design](./2_design.md) | [ORB-11333] |
| Shipped before-PR deprecation, explicit migration and preservation contract | [Design §1.1](./2_design.md#11-staged-deprecation-of-before-pr-review-orb-20099-shipped) | [ORB-20099] (shipped prerequisite) |
| Verdicts, the two-commit shape, the findings comment, and revalidation | [Design §3.1](./2_design.md#31-verdicts-the-two-commit-shape-and-revalidation-orb-13989) | [ORB-13989] |
| Before-landing review of the open PR, and its claimed-leaf placement | [Design §3.2](./2_design.md#32-before-landing-review-of-the-open-pr-orb-14849) | [ORB-14849] |
| Selective risk/path rules (removed; history and legacy fields) | [Design §3.3](./2_design.md#33-selective-before-landing-review-orb-20087) | [ORB-20087], [ORB-22808] (removed) |
| Operating a blocked review | [Review gate runbook](../../runbooks/RB-16-review-gate.md) | [ORB-13989] |
| What a validation record establishes | [Design §4](./2_design.md#4-what-the-validation-records-establish-orb-11528-orb-11545) | [ORB-11528], [ORB-11545] |
| After-landing scheduling and coverage consumers | [Delivery automation operations](../automation-triggers/references/operations.md) | [ORB-11331] |
| `[operation]` key reference | [configuration reference](../../config/11-review.md#review-and-operation--automatic-review) | [ORB-11333] |

## Task References

- [ORB-11333] — implements independent review policy, the before-PR gate, lineage budgets, and delivery coverage.
- [ORB-13992] — splits review into the config.toml timing and the delivery-code-review auto-task flag, and makes `review.minutes` the wall-clock limit of one review per candidate.
- [ORB-11528] — adds validation-record roles to the certificate contract.
- [ORB-11545] — tightens what a superseded validation record may claim.
- [ORB-11331] — owns the delivery automation consumers that spend certificates.
- [ORB-13989] — the reviewer fixes its findings as a second commit and comments them; retires the rework loop and the repair-cycle budget.
- [ORB-14849] — adds before-landing review of the open PR beside hosted CI.
- [ORB-20087] — shipped configurable risk/path selection of before-landing review, default off; symbol triggers deferred.
- [ORB-20099] — shipped staged before-PR deprecation preserving runs and evidence; [ORB-20087] depends on it.
- [ORB-22808] — removed selective before-landing review; deprecated its four keys until 2026-12-08 and kept its wire and persisted fields as ignored legacy fields.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

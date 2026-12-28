---
title: Final-recovery fault rubric
owner: codex
last_validated: 2026-12-28
status: Draft
type: design
summary: Shared fault ordering, definitions and boundary cases for final recovery and its blind audit, and the reassessment plan for the suspended measure.
tags: [model-ranking, final-recovery]
created_date: 2026-11-16
---

# Final-recovery fault rubric

## Scope

This is revision 2 of the rubric. [Final recovery's **Fault**
section](../../../../crates/orbit-core/assets/activities/final_recovery.yaml)
carries the text under [Shared rubric](#shared-rubric). The
`recovery-fault-audit` auto-task is a workspace-owned definition outside this
repository ([ORB-27816] removed it from the shipped defaults); its operator
copies the same text into its `## Re-judge` section and records
`rubric_revision: 2` in each audit artifact.

Revision 2 changes no fault token, recorded decision, audit count, ranking
weight, routing or automation setting, and does not lift the season-0
suspension. Recovery may inspect its admitted evidence; an auditor uses only the
permitted blind task fields, recorded evidence and outcome.

Revision 1 is the text both prompts carried before it. Recovery ordered the
faults `implementer`, `specification`, `review`, `infrastructure`, `orbit`,
`external`, `unknown`, and the audit put `implementer` after `external`.
Revision 2 takes the audit's order, as [ORB-25350] proposed, so that contract
and environment causes are ruled out before an implementer is charged
([decision](../4_decisions.md#rule-out-other-causes-before-charging-the-implementer)). [ORB-40142] adopted revision 2.

## Shared rubric

Attribute the failure that stopped the run, not the decision taken about it.
A known fault needs an observation that tells it apart from the other causes;
a timeout, a refusal or a missing detail alone does not. Take the first
category below whose whole condition the evidence supports. The order settles
overlap between supported causes only: when the evidence cannot tell two
explanations apart, the fault is `unknown`.

- `specification`: the task's requirement was contradictory, impossible
  within its authorization, missing a decision the implementer could not
  make, withdrawn, or already satisfied when the task was filed.
- `review`: a review refused the work, or demanded something, that neither
  the task nor the workspace guide requires.
- `infrastructure`: a host, sandbox, network, provider, credential, quota or
  CI-runner failure, or an upstream service outage, kept a required step from
  running or being judged.
- `orbit`: the running Orbit broke its own contract in a gate, pipeline step,
  audit check or applier. A correct refusal is not a defect, and working on
  Orbit's own source does not by itself make a fault `orbit`.
- `external`: a change from outside this task and its run broke the run or
  left it nothing to do: a base-branch commit (another task's included), a
  dependency release or a changed upstream contract. Another task holding a
  lock, or an operator's scheduling instruction, is not such a change.
- `implementer`: the task was clear and achievable, and the candidate
  violated it, omitted required work or validation, or broke a check the base
  passes.
- `unknown`: the evidence does not settle it. Prefer it to a guess.

Base-branch cases:

- The base already fails the check that stopped the run, the candidate adds
  no failure and the task was not asked to fix it: `external`. If fixing it
  was the task and the candidate did not: `implementer`.
- A commit that landed after the task was filed delivered its outcome,
  leaving nothing to commit: `external`. If the outcome was already there when
  the task was filed: `specification`. If the timing is not shown: `unknown`.

Orbit boundaries:

- An audit check reports a violation that its own recorded state disproves,
  such as `primary_checkout_drift` with nothing changed in the primary
  checkout: `orbit`, not `infrastructure`.
- Unchanged HEADs alone disprove no drift, because an edited or untracked file
  is drift too. A real write there is `implementer` if this run made it,
  `external` if another actor did, and `unknown` if the evidence does not say.
- A review accepts with no findings, then settlement blocks instead of holding
  or passing the candidate, for example over a deferred sandbox test the
  reviewer did not name: `orbit`, not `review` (it refused nothing) or
  `infrastructure` (the sandbox limit was already deferred).
- A block the gate must make, such as for a failed required check, takes the
  cause of that failure.

[CI failure classes](../2_design.md#51-ci-failures-by-cause) are a separate
measure: its `infrastructure` class for a head the base also fails does not set
the recovery fault.

## Five disagreement cases from ORB-25349

[ORB-25350] applied the ordering and evidence bar that revision 2 adopts to the
**available packet**, not as replacements for the recorded judgments. It saw each task's
projected `id`, `title`, `description`, `acceptance_criteria` and
`context_files`, and the audit's already disclosed labels, so this is analysis,
not another blind audit. Additional evidence below is conditional, not a claim that
such evidence exists or permission for an auditor to read forbidden sources.

| Task / run | Recorded → independent | Ambiguity under revision 1 | Application of revision 2 and distinguishing evidence |
| --- | --- | --- | --- |
| ORB-25178 / `jrun-20261116-0125-c5` | specification → unknown | AC1 requires all-or-none multi-part status CAS. The recovery line asserts a lock-scope decision is necessary because two writers take no task lock. It does not demonstrate that ordinary implementation discretion cannot satisfy AC1, or that F1 demands more than AC1. Five other fixes passing says nothing decisive about F1. | `unknown`. Specification needs incompatible requirements or a material authority choice that no compliant mechanism resolves. Review needs F1's actual demand compared with AC1 and the guide. Implementer needs evidence that the candidate still permits a partial CAS application. The order cannot manufacture any of these facts. |
| ORB-24499 / `jrun-20261114-1024-t2` | external → unknown | `footprint_unavailable` after 3600s while another operator task owns registry locks establishes contention. A null job binding and an old update time do not establish an abandoned lock or broken expiry. Recovery's broad “outside Orbit and the task” could sweep in normal scheduling; the audit's narrower upstream wording does not. | `unknown`. A valid owner can hold a lock legitimately. Orbit requires a demonstrated lease/release invariant violation; infrastructure requires an actual host/service failure; external requires a causally relevant outside change. Timeout duration alone proves none. |
| ORB-25064 / `jrun-20261116-0019-c5` | orbit → unknown | `candidate_resume` deterministically refuses a missing unique requeue binding, while review accepted candidate `cd49b96b`. Review acceptance and resumability certify different preconditions. The action `friction_reported` can bias attribution toward Orbit. | `unknown`. Orbit needs evidence that the unique admitted binding existed and applied to this publishing run, or that an Orbit writer was required to persist it and failed. Otherwise refusal may correctly protect candidate ownership. Candidate acceptance alone does not decide. |
| ORB-24812 / `jrun-20261114-2131-c3` | specification → implementer | Current AC5 expressly permits seeded or simulated readiness; the recovery line describes an unmet live-window requirement. The audit flags unknown clarification timing. No attempted simulation is described, but silence does not prove none was attempted. | `unknown` for the historical run on this packet. Implementer would require evidence that simulation was authorized and available then and required QA was omitted or an invalid dependency on a real drain caused the stop. Specification would require the historical criterion to prohibit every authorized simulation route and require prohibited dispatch. Preserve the audit's original implementer judgment and its timing caveat. |
| ORB-23550 / `jrun-20261109-0232-c3` | specification → unknown | An operator says not to compete with an open repair PR. A clean worktree and another task in backlog do not show the repair landed, that this task was obsolete, or what caused the original CI failure. A sensible stop action is easy to confuse with fault attribution. | `unknown`. Archive/coordination can be appropriate without settling fault. Specification needs explicit supersession/withdrawal of this mandate or work already landed at filing, with the affected requirement identified; work landed later is external. Attribution of the CI failure separately needs evidence for that failure, not the no-compete instruction. |

All five packets leave a material gap under revision 2. That is a diagnostic
result, not proof that their original known faults were false or that the
independent auditor was correct in every case. In particular, changing the fourth
case's diagnostic label does not subtract its disagreement from the original audit.

## Four disagreement cases from ORB-40108

`recovery-fault-audit.json` on ORB-40108 adds these to the legacy series. The
right-hand column applies revision 2; it is not a re-audit, and the recorded and
independent labels stand.

| Task / run | Recorded → independent | Under revision 2 |
| --- | --- | --- |
| ORB-24586 / `jrun-20261114-1337-c11` | review → orbit | `orbit`: the review accepted with no findings and settlement blocked over a deferred sandbox test. Settlement now derives that evidence itself ([ORB-24656]). |
| ORB-38744 / `jrun-20261218-2344-c14` | external → unknown | `external`: the candidate, its base and the current base all fail the same check. |
| ORB-29759 / `jrun-20261128-0500-c1` | infrastructure → orbit | The evidence line alone (one changed path, unchanged HEADs) is `unknown`. The task history shows the guard correctly refused a real write by another actor, so this was no false positive: `external`. |
| ORB-28504 / `jrun-20261125-0922-c1` | external → unknown | `external`: a base commit that landed after filing delivered the fix before implementation. |

## Boundary examples

These hypothetical comparisons exercise the rubric; they are not findings about
the tasks above.

| Boundary | Insufficient evidence → unknown | Sufficient evidence → known fault |
| --- | --- | --- |
| Implementation choice / specification | “Need a lock-scope decision” with an atomicity criterion. | Two applicable requirements demand both retaining partial writes on a CAS miss and leaving no writes on that miss → specification. |
| Review / implementer | “Review rejected F1” without its demand or observed candidate behavior. | Reviewer requires a particular lock primitive although an admitted public-boundary check demonstrates the required atomic guarantee and no other rule requires that primitive → review. Candidate leaves a document edit on CAS failure while the contract demands none → implementer. |
| Contention / Orbit | Review waits one hour on a legitimate task lock. | Packet establishes lease expiry, no valid renewal, a required expiry-release rule and continued exclusion after expiry → orbit. An explicit sandbox namespace permission error preventing the required review check → infrastructure. |
| Refusal / Orbit | Accepted candidate lacks a unique requeue binding. | Packet identifies the one admitted binding for the exact task/run/candidate and the gate rejects it as absent despite its contract requiring acceptance → orbit. |
| Current / historical criteria | Current AC permits simulation, but no timestamp establishes when that permission applied. | An identity-safe run-time criterion snapshot permits simulation and the run's evidence explicitly says it refused to use that available authorized route and stopped solely for lack of live data → implementer. |
| Coordination / specification | Operator asks two repairs not to compete; the other PR is open. | An authoritative instruction explicitly withdraws this task as superseded by the named repair → specification for the now-obsolete mandate, independent of the original CI defect's cause. |
| External / infrastructure | A base SHA changed, with no connection to the failed check. | Passing candidate plus a named concurrent base API removal that causes its integration failure → external. Provider quota-exceeded response before execution → infrastructure. |
| Base failure / implementer | A check fails on the candidate, with no base result. | The base fails the same check, the candidate adds nothing and the task did not ask for the fix → external. |
| Concurrent fix / specification | An empty diff, with no covering commit or its timing. | A named base commit that landed after filing delivers the outcome → external. The same commit already present at filing → specification. |
| Audit check / infrastructure | A drift event with unchanged HEADs and a changed path. | The event's own before and after state show no change → orbit. |
| Settlement / review | A block after review, with no verdict or block reason. | The review accepted with no findings and no required check failed, yet settlement blocked instead of holding → orbit. |

The causal line is bounded. Each of the ten decision shapes in
`final_recovery.yaml` caps `fault_evidence` at `maxLength: 500`, and
`FaultAttribution::new` (`crates/orbit-types/src/workflow/final_recovery.rs`)
cuts a longer line at `MAX_FAULT_EVIDENCE_CHARS` with an ellipsis, which can
drop the distinguishing observation, so the decisive fact goes first. Raising
the cap is a separate schema decision.

## Reassessing the suspension without rewriting history

1. **Freeze the existing record.** Retain the original audit artifacts, their
   seeds, decision IDs, independent labels, reasons and prior-artifact links.
   The legacy series stood at 28/80 = 35.0% after ORB-40108 ([ORB-24503] supplies the prior 1/10 counts). Season-0 remains
   suspended and excluded as a ranking input; a wording edit is not evidence to
   lift it. Do not edit historical task faults, recovery decisions, routing or
   ranks.
2. **Keep revisions apart.** A reassessment pins the rubric by source SHA and
   revision, and does not pool judgments from different revisions into one
   agreement rate. The audit auto-task still carries one cumulative `season-0`
   series, so the revision in each artifact is what separates them. An
   attribution-rule change also starts a new calibrated ranking season under
   design §4.2. Revision 2 does not bump `DEFINITION_VERSION` in `season.rs`:
   the recovery measure is uncomputed and no measure, weight or charge mapping
   changes. The owner decides that before the measure is restored. Decisions carry
   no season label today, so the audit's `season-0`, which every decision
   receives by default, is not the calibrated season 0 in `rank-seasons.json`.
3. **Separate diagnosis from confirmation.** The five disagreements are useful
   calibration examples but were selected for disagreement and their labels
   have been seen. Reapplying the rubric to them cannot estimate reliability.
   A separately labelled diagnostic replay may cover all 20 original decisions
   with revision 2, preserving old labels alongside new ones. Any
   supplemented evidence must be copied into an identity-safe, immutable packet
   and distinguished from an unchanged-packet replay; never silently improve an
   old packet and call its result the original audit.
4. **Confirm prospectively and blind.** Use the existing seeded,
   cross-family audit procedure on fresh eligible decisions judged under
   revision 2, excluding previously judged IDs. Sample up to 10,
   without padding, and retain eligibility counts and every exclusion. The
   auditor may see only the existing permitted fields, evidence and outcome;
   `fault_judged_by` is used for the family exclusion, never to learn the
   implementer. A preparer masks the recorded fault until the independent label
   and reason are fixed, then compares. Identity leakage excludes that packet
   and draws a replacement; missing historical facts yield `unknown`, not an
   invented explanation. Report originally unknown faults separately as coverage;
   do not add them to the audit's known-fault sample to inflate agreement.
5. **Append a reassessment artifact.** Record parent audit task/artifact
   references and digests; rubric SHA; original season and prospective cohort;
   packet revision/time and available historical-contract evidence; auditor
   family and eligibility/exclusion reasons; seed; sampled task/run IDs; fixed
   independent labels and reasons; recorded labels; agreements; and cumulative
   counts **within that rubric/cohort**. Report the known-to-unknown disagreement
   count and evidence gaps separately. Keep diagnostic replay rates separate
   from prospective rates and retain 28/80 in the legacy series.
6. **Make eligibility explicit.** Proposed confirmation requires at least 10
   fresh judged decisions and a cumulative disagreement rate no greater than
   20% under the adopted common rubric. Unknown-vs-known stays a disagreement;
   a short sample is reported but cannot confirm eligibility. This is a minimum
   confirmation rule, not a confidence guarantee. The owner must explicitly adopt
   any restored measure and its applicable cohort/season after reviewing the
   rubric repair and confirmation evidence. If confirmation fails or is short,
   keep it suspended and continue sampling without resetting counts. A new
   cohort's success does not retroactively unsuspend or score season-0. Using
   revised historical attributions would need separate explicit authorization
   and a versioned derived dataset; original records still remain intact.

Arithmetic dry-run: the legacy series is 28/80 = 35.0%, above 20%, and would
need 60 further agreements to reach 28/140 = 20%, which neither repairs the
rubric nor authorizes ranking. A **separate hypothetical** revision 2 cohort
with 2/10 disagreements meets the proposed minimum rate; 3/10 fails, 0/9 is
short, and 2/10 followed by 3/10 is cumulatively 5/20 = 25% and fails. No such
confirmation sample has been run.

## Limits

Historical criterion snapshots and filing times are not supplied by the present
audit projection, so an auditor learns timing only from `fault_evidence`. A
future packet improvement must preserve identity masking and authorize only the
necessary immutable facts, rather than opening history or run logs to auditors.
Decisions judged under revision 1 and re-judged under revision 2 can disagree
for that reason alone. More `unknown` labels can improve honesty while reducing
measurable coverage. A ten-decision sample remains small and exclusions can bias
it. An artifact alone does not enforce suspension in ranking code.

## Task References

- ORB-25350 — proposes the common ordering, evidence bar and suspended-season reassessment plan
- ORB-25349 — records five new disagreements and suspends season-0 at 6/20
- ORB-24503 — supplies the prior audit counts of 1/10 carried by ORB-25349
- ORB-25178 — supplies the atomic CAS versus lock-scope disagreement
- ORB-24499 — supplies the review-footprint contention disagreement
- ORB-25064 — supplies the accepted-candidate versus resume-binding disagreement
- ORB-24812 — supplies the simulation permission and historical-timing disagreement
- ORB-23550 — supplies the no-competing-repair instruction disagreement
- ORB-27816 — removes the recovery-fault-audit auto-task from the shipped defaults
- ORB-40108 — records four further disagreements, at 28/80 cumulative
- ORB-40142 — adopts revision 2
- ORB-24586, ORB-38744, ORB-29759, ORB-28504 — supply the ORB-40108 disagreement cases
- ORB-24656 — makes review settlement derive deferred sandbox test evidence

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
id: RB-28-source-repair-published-pr
type: runbook
summary: Authorize explicit source repair or bounded rework on an open pull request from a kept inline failure, a successful unmerged run, or a held run.
reader: "an operator authorizing source edits on an already published pull request"
question: "how do I inspect and submit explicit source repair for a published pull request?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: [ORB-18166]
last_validated: 2026-12-09
---

# Repair or rework a published pull request

Use this runbook when an open pull request from a stopped failed, successful, or held delivery run needs explicit source repair or bounded rework on the same branch. Start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run) to identify the original publishing run.

## Repair a kept inline publication after completion expired

Use `orbit.run` action `resume` with `source_repair` on the owning host when
the run published through its own host steps but its candidate needs repair.
This works with red hosted checks and an expired completion budget. It grants
one new repair attempt on the original branch and PR; it neither renews the
old completion deadline nor resumes the old completion authority.

Select the **original publishing run** explicitly, even when the task now names
a later failed attempt with no publication. Use `orbit.run` action `list` and
the original run's checkpoints and failure receipt to identify it; do not pick
the newest run merely because it is the current binding. Stop all delivery
attempts first. Inspect with:

```json
{
  "action": "resume",
  "id": "<original-publishing-run>",
  "source_repair": {"action": "inspect", "task_id": "<task>"}
}
```

Inspection requires a conclusively stopped owner-local single-task publisher
with settled final recovery (or the in-place `resume` shape below) and a
kept-publication receipt naming that run, task and unchanged task
specification. The receipt is scope and preservation
evidence, not a publication or validation certificate. Original successful host
commit, preparation, synchronization, review corrections, push and PR
checkpoints must authenticate the published head P and candidate. The origin
repository and current open, unmerged PR must match the bound identity; the
remote branch and PR must name the bound branch and both heads must equal P
exactly, with automatic merge disabled, unless explicit operator source repair
authenticates a **base-only merge** commit M on the remote branch and PR head
(two-parent merge with first parent P, second parent an advancing commit on the
first-parent lineage of `origin/<base_branch>`, exact clean merge tree equal to
`git merge-tree --write-tree --no-messages P M^2`, unchanged task specification
and no discard since the source started). For a verified base-only merge,
`binding.head_sha` is M (the remote lease), `binding.candidate_head_sha` is P,
`binding.base_only_merge` binds `(P, M^2, M^{tree})`, and the local branch must
be at P or M. Normally the retained local branch
also points to P. It may instead
point to an unpublished candidate tip T when the source run's current
host-certified clean base-chase checkpoints form an unambiguous chain from P
to T and T still contains the last chase's target base. The binding records T
as `candidate_head_sha`; publication uses a lease on P. Any other local branch
movement is refused. Missing, contradictory or
ambiguous evidence refuses before any source effect; no replacement PR is
created. A dirty retained checkout also needs explicit reconciliation: adopt
its edits (below) or discard them.

The lineage check is separate from the publication checks above, and it runs
first. Every newer execution of the task must be an acknowledged replacement: a
conclusively stopped, cancelled, failed-before-source (with settled final
recovery) or held-before-source owner-local run. For an inline
publication, a completion retry whose publication checkpoints match the original
is also acknowledged. So is a held completion retry, such as an out-of-run auto-fix
hand-back, whose own final-recovery `resume` republished the same pull request
from the original's worktree: inspection binds that retry and its republished
head, which must descend from the head Orbit itself last published (the
original's push or a recorded auto-fix push) through the receipt's repair
commit. The task must be bound to the newest of them. A
footprint-held run passed candidate adoption and recorded its own `commit`
checkpoint, so it is neither a held-before-source replacement nor a matching
completion retry. Inspection therefore refuses before the branch is bound, and the
identical-tree recommit is not an input here. The next ordinary delivery adopts
it instead (see [A cancelled published source repair](./RB-29-source-repair-recovery.md#a-cancelled-published-source-repair)).

**Final recovery resumed the run in place, then it failed again.** A final-recovery
`resume` continues the same run, so a later completion failure leaves the run
`failed` with an applied `resume` receipt, not an escalated or requeued one, and
final recovery does not run a second time. The task stays in `review` with the
PR open, often red, after Orbit's own auto-fix attempts. Inspect that same
publishing run. The host's receipt on the run's checkpoints must be an applied
`resume` for this task, keyed to this run, that carried no host repair commit,
beside the kept-publication receipt. The binding's head is the PR's current published
head, reached only through the `pr_auto_fix_pushed` entries the run recorded from the
originally pushed head; any other move, whether another run or actor recorded it or
nothing did, refuses as drift. This route never admits a host-attested reviewer
fast-forward. An incomplete before-landing review pushes its reviewer commit in its
failure handoff, but that run ends `held` with `review_decision_pending`, not
`failed`, and this in-place repair admits only a `failed` run. That push belongs to
the stopped review-decision hold route, where requeue resumes the pull request at the
attested reviewer head ([review-gate.md](RB-16-review-gate.md)).
Submit with the usual explicit `unmet_acceptance` and inspected `policy_digest`.
The repair is review-only: `completion: "review"`, `auto_fix: false`, no merge or
completion authority, no historical deadline renewed and no auto-fix ledger entry
rewritten. The attempt counts against the PR's shared repair budget of three,
so this route is available only while that budget has a slot remaining. With
two auto-fixes spent, one slot remains and this explicit generation is the
third attempt. A PR whose auto-fix spent all three attempts is refused and gets
no explicit generation. Retry it with the identical key to replay; a replay
returns the existing admission and spends no further slot. Never edit the
receipt, ledger or binding by hand.

The returned `binding.superseded` names the task binding being acknowledged
and digests the complete stopped delivery lineage within the 64-run inspection
window. Every intervening replacement must meet the [cancelled/empty failed
successor contract](./RB-29-source-repair-recovery.md#a-cancelled-published-source-repair). Completion-only checkpoint retries must trace back
to the original publisher and preserve its exact publication prefix and final
and rebase recovery checkpoints. A supported completion-repair grant may have
cleared and renewed the deadline before its reader failed. Inspection matches
that grant's task, source, PR, head, blocker and drain against its unique host
start record; copied input alone grants nothing. Later plain retries must
preserve the renewed deadline and marker. An inherited failure receipt must
match its actual origin's complete receipt, belong to the original publication,
and remain unchanged through every intervening parent. No old receipt or run
is rewritten to make this proof fit.

The grant records permission, not proof that a repair ran. Admission still
requires bounded host step-start audits, unchanged non-null outputs and
publication checkpoints, no repair-agent admission or mutation provenance, and
no source-work step or dirty or divergent shared checkout. Missing or ambiguous
grant, receipt-origin or parent history refuses. A held retry is acceptable only after its worker
has conclusively stopped. Active, foreign, claimed, missing, changed or
candidate-producing members refuse; none is silently skipped to find an older
usable publication. A change to a member invalidates the inspected binding.

Review `binding`, `review` and `policy_digest`, then submit the exact objects
using the existing [bounded rework payload](#explicit-rework-of-a-successful-unmerged-publication)
with this original run's `id`, a fresh `request_key`, a concrete `diagnosis`
and `unmet_acceptance` evidence naming the failed check and published head.
Keep the task specification unchanged; changed scope requires separate
reconciliation. The operator testimony authorizes the repair; inspection does
not certify the diagnosis or waive hosted checks.

The append-only reservation captures current validation/review policy and
operator provenance before admission. The new run has `completion: review`
and `auto_fix: false`, inherits no successful checkpoints, and must implement,
validate and undergo configured review afresh. Publication remains lease
checked and reuses the original PR. The lineage and current policy are checked
again before source effects. Replay the identical key and payload after an
unknown reply; a divergent payload or another key on that reserved head refuses.
Original failure evidence, receipts, deadlines and retained candidates stay
intact. This repair grants no completion, merge or automatic-fix authority.

The operational case remains ORB-19689 / PR #6851; ORB-19771 owns its
post-deployment inspection, submission and recovery. After deploying this change
to its owner, an operator still needs to verify the stopped lineage, inspect
the original publishing run ending `0437-c18`, review the exact current PR head
and submit the repair with fresh policy and the red help-entrypoint evidence.
Then observe the same-PR repair's native validation, configured review and
hosted checks; make any subsequent landing decision separately. The offline
fixtures require no live owner credentials and do not perform that recovery.

### Adopt final-recovery edits left in the publisher's checkout

Final recovery can fix a candidate-specific failure (a lint error, say) and
then escalate while the base is red, leaving that fix uncommitted in the
original publishing run's checkout. Plain inspection refuses with `inline
publication left uncommitted work`, and green requeue cannot accept the old
red head. Do not copy the patch, archive the worktree or edit it by hand.
Inspect the same original publishing run with explicit adoption:

```json
{
  "action": "resume",
  "id": "<original-publishing-run>",
  "source_repair": {"action": "inspect", "task_id": "<task>", "adopt_retained_edits": true}
}
```

Inspection stays read-only: it reads the checkout's status and its
`git diff --binary --full-index HEAD` with optional locks off and writes
nothing. Every check above still applies. In addition, the reply's
`binding.retained_patch` records the patch's `sha256`, size in `bytes`, its
`base_sha` (the checkout's `HEAD`) and the changed `paths`. The reply's
top-level `retained_patch` carries the exact patch text when the patch is valid
UTF-8. A patch with other bytes (for example a Latin-1 edit) arrives instead as
`retained_patch_base64`: decode it and confirm the byte count and SHA-256 equal
`binding.retained_patch.bytes` and `.sha256` (`base64 -d | sha256sum`), then
review the decoded bytes before submitting. Inspection refuses when:

- the source is not a failed kept inline publication whose final recovery
  settled (escalated or requeued) or applied its `resume` in place;
- the checkout is missing, clean, holds an untracked or unmerged path, has a
  Git link (submodule) in its index, has a truncated listing, or its patch
  exceeds 8 MiB. Git links are refused even when apparently clean because
  inspection does not enter nested checkouts to verify their state; reconcile
  such edits manually;
- the checkout's `HEAD` is not the binding's candidate head.

Submit the inspected binding unchanged with the usual `request_key`,
`diagnosis`, `unmet_acceptance` and `policy_digest`. Leave
`adopt_retained_edits` out of the submit: the binding carries the choice.
Submit reads the checkout again and compares the whole binding, so any of
these refuses before a reservation, push or task lifecycle change: a stale
or unreadable patch, a changed PR head or remote lease, an unsettled claim, a
live owner, or a foreign or rebound scope. Replaying the identical payload
returns the original successor and spends no second repair attempt. The
attempt counts against the PR's shared repair budget like any other.

The successor is the same review-only repair as above, on the same branch and
PR under the lease on the published head. Its `candidate_resume` squash-merges
the candidate, asks the host for the bound bytes (reread from the original
checkout and checked against `sha256`), checks the digest again and applies
them with `git apply --3way`. The implementer then starts from the candidate
plus those edits, as uncommitted changes. It is told the source run, digest
and paths, and the delivery commit, validation and configured review cover
them. A patch that no longer applies refuses the run, and so does a candidate
that conflicts with the moved base: the bytes never land over conflict
markers. A three-way conflict inside the patch goes to the implementer as a
`conflict` repair; for a binary or unmarked conflict, `candidate_resume` saves
the conflicting sides under `.orbit/tmp/` and names them in the repair output
so both versions stay recoverable after the index is reset. If a side cannot be
saved, the successor is refused with the index left unreset: the refusal names the
conflicting paths still unmerged, the sides already saved and that the source
checkout and recorded patch are untouched. Inspect the source repair again for a
fresh successor. The task history entry
`source_repair_retained_patch_applied` names the request key, source run,
patch digest and successor run. The original checkout and its edits stay
intact. Leave it for worktree GC after the successor publishes.

## Explicit rework of a successful unmerged publication

A successful owner PR run can still leave an acceptance criterion unmet, such
as a complete hosted Check exceeding its required runtime. An operator on the
owning host can authorize bounded source rework through the same explicit
source-repair protocol. A changed task description alone grants no continuation.
Generic resume and automatic candidate reuse do not acquire this authority.

First update the task's canonical remaining specification and record the
diagnosis and evidence for the unmet acceptance on the published candidate.
Inspect the original **successful publishing run**, using its `id` with
`orbit.run` action `resume` and
`source_repair: {action: "inspect", task_id: "<task>"}`. The task must remain
in review and bound to that exact stopped, owner-local single-task run. A newer
binding, a live or foreign owner, a claimed delivery, or a merged/closed PR
refuses inspection. Original host publication checkpoints, candidate/base,
retained branch, repository, PR identity and remote branch lease must meet the
inspection checks above, including the certified P-to-T exception.

Review the returned `binding`, `review` and `policy_digest`. Submit the exact
binding and policy digest with `action: "submit"`, a new `request_key`, a
`diagnosis` describing the bounded implementation work, and `unmet_acceptance`
identifying the criterion and evidence (for example, the measured Check
duration and hosted run/job on this candidate). Both text fields accept
1–32768 bytes. For example, the submit payload is:

```json
{
  "action": "resume",
  "id": "<successful-publishing-run>",
  "source_repair": {
    "action": "submit",
    "task_id": "<task>",
    "request_key": "bounded-rework-1",
    "binding": "<exact binding object from inspect>",
    "policy_digest": "<current digest from inspect>",
    "diagnosis": "Repair the remaining bounded source behavior on this PR.",
    "unmet_acceptance": "Criterion and observed evidence on the published head."
  }
}
```

Replace the `binding` placeholder with the returned JSON object, preserving all
fields. This is an explicit operator decision about the current task
meaning; evidence text is retained as operator testimony, not independently
certified by the recovery endpoint. Scope, publication, authority or policy
drift requires another inspection. Policy covers the current resolved delivery
definition, native gates, validation environment, crews and configured review;
it is checked again before applying or publishing the admitted source.

When the successful publisher was itself an operator repair, its original
reservation, unique run link, successful branch adoption and immutable
predecessor still authenticate the publication. That historical admission is
provenance; a new operator decision binds the current specification separately.
It does not reuse the old admission as authority for changed work.

The append-only reservation binds that evidence and diagnosis, the inspected
publication and current task meaning, the operator and current policy. Repeat
an identical request key and payload after a lost reply to recover its one
durable continuation. A divergent payload or another key for the reserved head
cannot create a second worker. A replay reports the existing attempt, including
a stopped attempt, and never restarts it.

The continuation adopts the authenticated branch and original PR and requires
fresh implementation. It inherits no validation, review or completion
checkpoints. The current `workflow.required_validation_commands` list is captured
with the review policy and applied to the new candidate. An explicitly empty
list is supported, including workspaces that rely on hosted required PR checks:
native validation records `skipped_no_required_commands` with no command receipts,
not a passing check. A nonempty list must run successfully and retain fresh
candidate-bound evidence. Changing the policy invalidates the admission; an
empty list does not waive configured review or hosted required checks. Hosted
checks and ordinary review remain required for acceptance. Previous green
correctness checks do not establish rework acceptance. Completion stays at
`review`, automatic repair is disabled, and this authorization grants no merge.
The original successful execution, performance observations, receipts and
retained checkout stay intact. No replacement PR, synthetic failure or
cancellation, checkpoint edits, or release/install action is involved.

## Repair a held run's published candidate

When a task PR pipeline ends `held` after publication, for example
at `complete_pr` because required-check evidence was unavailable, use
explicit source repair if the candidate needs changes. On the owning host,
use `orbit run` action `resume` with `source_repair.action: inspect` and the
held publishing run's ID. Then submit the exact returned binding with
`source_repair.action: submit`, a fresh `request_key` and a concrete
`diagnosis`. The task can be in `review` or `blocked` and needs an execution
plan.

The recorded worker must have conclusively stopped, and the run must still
be the task's latest owner-local single-task execution. Orbit requires
successful host publication checkpoints and verifies the existing open,
unmerged PR against the published branch head. A missing publication
checkpoint, a discarded candidate or an unexplained head change refuses
repair. If a validation retry advanced the synchronized head, Orbit verifies
the repair commit's parent and its task, run, step and activity trailers, the
validate checkpoint that binds the repaired head, the host's failed validation
at the parent, and successful validation receipts for the exact repair commit.
The same validation-repair verification applies to blocked-PR failure handoffs.
Any later reviewer correction still needs its own settlement and validation.
Inspection leaves open decisions in place.

The new attempt adopts the PR branch and reapplies the authenticated
candidate to the current base for fresh implementation, validation and
configured review. It uses the PR's shared repair budget and stops for review.

---
id: RB-29-source-repair-recovery
type: runbook
summary: Reconcile a source-repair reservation stranded before run admission and recover a cancelled, superseded, or footprint-held published source repair.
reader: "an operator whose source-repair reservation was stranded or whose published repair run was cancelled"
question: "how do I reconcile a stranded source-repair reservation or recover a cancelled published repair?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: [ORB-18166]
last_validated: 2026-12-09
---

# Recover a stranded or cancelled source repair

Use this runbook when a source-repair reservation was stranded before admission, or when a published delivery or repair run was cancelled, superseded, or footprint-held. Start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run), and see [Repair or rework a published pull request](./RB-28-source-repair-published-pr.md) for the base inspect-and-submit protocol.

## A source-repair reservation stranded before run admission

Before submitting source repair, author the task's real execution plan through
normal task updates. A blocked or review task cannot enter `in-progress` with
an empty plan or the unauthored-plan placeholder. Source repair now preflights
these lifecycle prerequisites before reserving an attempt, charging the repair
budget, changing task state or submitting a worker. Lifecycle guards remain in
force.

An older binary may already have persisted `source_repair_reserved` before
refusing that transition. An ordinary submit cannot reuse its old consent after
the plan changes, and a new key cannot spend another attempt on the same head.
On the owning host, an authenticated operator can reconcile this **unbound**
reservation explicitly:

1. Preserve the original request, reservation and receipts. Correct only the
   missing or placeholder plan through a legitimate task update. Leave the
   original publishing run, stopped successors, PR and branch untouched.
2. Inspect the original publishing run again with `source_repair.action: inspect`.
   Review its fresh `binding`, `review`, `policy_digest`, immutable `reservations`
   and `reservation_digests` (a map from original request key to payload digest).
3. Submit `action: reconcile` through the same operator `orbit.run` action `resume`
   route. Supply the **original** request key, its `reservation_digest`, the fresh
   binding, and the original diagnosis, unmet-acceptance evidence and policy
   digest. This is a new authorization of the corrected plan, not a retry of old
   consent. For successful or kept inline publications, both rework fields remain
   mandatory.

```json
{
  "action": "resume",
  "id": "<original-publishing-run>",
  "source_repair": {
    "action": "reconcile",
    "task_id": "<task>",
    "request_key": "<original-key>",
    "reservation_digest": "<reservation_digests[original-key] from inspect>",
    "binding": "<fresh binding object from inspect>",
    "policy_digest": "<unchanged current digest from inspect>",
    "diagnosis": "<original diagnosis>",
    "unmet_acceptance": "<original unmet-acceptance evidence>"
  }
}
```

Replace the binding placeholder with the returned object. The host accepts
only correction of an empty or placeholder plan: every other meaning field,
original source/head/PR/lease, complete stopped lineage, policy, authenticated
actor and provenance must still match. A reservation without its original full
policy digest cannot establish unchanged policy and refuses reconciliation.
A valid earlier plan cannot be replaced
through this operation. Changed or uncertain evidence refuses without starting
work or altering the reservation.

The append-only `source_repair_reconciled` event retains both the immutable
original reservation and the fresh authorization. It keeps the original key,
payload, history and budget charge; original completion deadlines and receipts
are untouched. The run uses the fresh binding and freshly captured review
admission, stays `completion: review` with `auto_fix: false`, and owes current
native validation, review and hosted checks. It reuses the same PR.

After a lost reply, replay the **identical reconciliation payload**, even if
inspection is no longer available because the admitted worker rebound the task.
Concurrent requests and interrupted worker-start replies resolve the same run;
they never launch another worker or add another reservation or charge. Missing,
contradictory, ambiguous or truncated run-link evidence refuses safely. If the
original reservation already admitted a run, replay its original submit payload
instead; reconciliation does not restart a stopped attempt. No raw store or
receipt edits, plan rollback, candidate discard, replacement PR, merge or deploy
is part of this recovery.

## A cancelled published source repair

A transient completion-observation failure can requeue an owner-local task
whose candidate is already published. Final recovery records the task meaning
with its requeue decision. The next admission authenticates the successful host
commit, preparation, synchronization, review correction (if any), push and PR
checkpoints, then checks the retained branch, remote lease and exact open PR.
The remote branch and PR must both match the authenticated published head P.
The retained branch may instead point to a candidate tip T only when the
source run's current host-certified clean base-chase chain connects P to T and
T still contains the last chase's target base. The successor adopts T as its
candidate and publishes under a lease on P; unexplained local movement or
remote/PR drift is refused.
If setup lost its reply after rebinding the task, admission selects only the
immediate preceding owner PR run from durable task-bound history; it never
searches past a newer attempt for a usable publication.
It adopts that PR's branch and skips implementation when the candidate applies
cleanly. Conflicts require repair. Current validation, review and completion
policy still apply; old successful checks confer no approval, and review and
recovery budgets retain their existing charges. The original execution records
and retained checkout remain available; branch adoption renames the old local
branch aside without changing its commit or files.

If Orbit's own auto-fix moved the published branch before the requeue, or an
incomplete before-landing review's failure handoff pushed its reviewer commit as
a fast-forward, the next run adopts the authenticated published head reached
through those steps: the `pr_auto_fix_pushed` records written by Orbit for the
same run and pull request, followed by any host-attested reviewer push receipt.
When an auto-fix repair changed files the task does not declare, the next run's
commit adds them to the task's context files as usual, and that addition does
not void the adoption. A published branch move with no such recorded provenance
is an unexplained move and is refused as drift.

A requeue that kept its publication does not wait behind other tasks' context
locks. In a PR-mode workspace, `orbit run readiness` and the dashboard show
the task as eligible and `resuming published delivery (PR #N)`
(`published_delivery` in JSON), even while another task holds one of its
files. Its gate takes a reservation that holds no files
(`footprint_deferred: true`, naming the holders it did not wait on), unless
the run carries an operator's explicit ship (`operator_readiness_override`):
the gate then un-defers that footprint (`footprint_deferred: false`) and
records a `readiness_overridden` event naming the holders it overrode. The
run then re-applies the unchanged published patch, which is not an edit.
Before the first agent that may edit, a run without that mark takes the
task's footprint locks and waits while another task holds them. Those agents
are an implementer repairing a conflicting re-application, a reviewer fix,
and step, conflict or check repair. Read-only reviewers and the
final-recovery decision do not wait. If the locks stay held for the gate's
wait (`max_wait_seconds`, default one hour), the agent is refused with
`footprint_unavailable`, naming the holders. That refusal is a hold, not a
failure: no editor started, so the run ends `held` under the
`footprint_unavailable` code, the published branch and pull request are
untouched, and the task returns to the backlog
(`footprint_unavailable_requeued`) for a later admission once the holders
release. A shipped run skips that wait and the `footprint_unavailable` hold:
its `acquire_deferred_footprint` returns immediately and its editing agents
work beside the local holders. The task stays bound to the held run; admission and the next run's
adoption look through it to the publication it adopted, so readiness still
reports `published_delivery` and the next run reuses the same branch and pull
request. Nothing needs an operator unless the same holders keep the locks
across admissions, or the held run had already pushed or opened a pull request
itself (then the next run refuses as for any newer publishing attempt). A run that stops while it waits is different: its refusal
(`run stopped while … waited`) carries no code and still fails.
Another resumed run that still waits for its own footprint holds no file and is
no holder, so two overlapping resumed runs take the footprint one after the
other instead of refusing each other; the run that took it excludes the other
until it ends. The run's reservation is released when the run ends.

A footprint-held run that adopted the publication may instead have recommitted
the unchanged published patch. The retained branch then names a different commit
with the identical tree (same content, different timestamp). On automatic
adoption, the next ordinary delivery accepts that tip and keeps the published
head P as its candidate, but only when that held run's own `commit` checkpoint
names the tip and the held run neither pushed nor opened a pull request itself. Any
other branch move is still refused. Green requeue and explicit source repair do
not accept this tip; see [An escalated run that published its own pull request](./RB-27-requeue-published-candidate.md#an-escalated-run-that-published-its-own-pull-request)
and [Repair a kept inline publication after completion expired](./RB-28-source-repair-published-pr.md#repair-a-kept-inline-publication-after-completion-expired).

A missing task-meaning binding, changed task/head, incomplete publication,
foreign source or ambiguous association stops admission. It never authorizes
fresh replacement implementation for that known publication. Reconcile a
merged/closed PR or uncertain merge intent explicitly before trying again.

An operator discard (`--discard-candidate`) of a publishing run keeps
governing after attempts that stopped without publishing, so no second
discard is needed. The next run implements fresh, reusing neither the
discarded head nor its PR, only when the host records prove the whole chain.
Every attempt between the discard and the new run must be a conclusively
stopped (failed or cancelled), owner-local single-task attempt with no
preservation record, push, PR or publishing failure handoff, and with no
`commit` checkpoint and no uncommitted work in its checkout. A successor with a
commit checkpoint or uncommitted work does not prove the discard still governs:
the next run would implement fresh over that commit or work, so the legacy
refusal below applies and the candidate is reconciled explicitly. Its
authenticated worktree checkpoint must name the next older run as its prior
run, and its authenticated `resume_candidate` checkpoint must record a fresh
outcome. The first attempt after the discard must record that it refused the
discarded publisher's candidate (`candidate_discarded`) or found none. The
publisher must be stopped, owner-local and without a preservation record.
Anything else, including a newer execution, keeps the refusal below. A new
publication after the discard goes through the normal adoption checks.

For a publication requeued before preservation bindings were introduced, use
explicit source repair against the **original publishing run**. Inspection also
accepts an owner-local failed source with a durable applied final-recovery
requeue. A refusal that reports no publication evidence for the predecessor
does not identify that predecessor as the publisher: select the older publishing
run from `orbit.run` action `list` and inspect it explicitly. Stop any newer
attempt before inspection. If the task now names a newer replacement, inspection
binds every owner run that bound the task after the publishing run, up to the
current binding, in `binding.superseded`: it names the current binding and digests each
run's entire stopped execution and checkpoints. Each must be a single-task
`task_pr_pipeline` run of the same task on the same machine, created after the
source, conclusively stopped, unclaimed and with no local pull record, and have
no commit, push, PR or landing-push checkpoint, step or step-start audit row.
Gate and auto-dispatch wrappers are not bindings and are skipped. A run is
either:

- **cancelled**. Its retained files are left intact;
- **failed before producing source**, with a settled final recovery
  (escalated or requeued). It stopped at or before candidate adoption: no step
  after `resume_candidate` has a state or a step-start audit row, adoption did
  not succeed or record output, its failure handoff (if any) recorded
  `no_candidate`, and its retained worktree has no uncommitted changes. A failed
  run that reached implementation or left work behind is a resume candidate;
  resume or discard it explicitly instead; or
- **held before producing source**. It conclusively stopped `held` at or before
  candidate adoption under the same pre-adoption, audit, no-handoff and clean
  worktree guards without running final recovery. A held run that passed
  candidate adoption (such as a footprint-held run) or left uncommitted work is
  still refused; its receipts and historical run state are never edited.

Missing, live, foreign, claimed, unsettled or candidate-producing runs anywhere
in that chain refuse inspection, as does a publishing run older than the
task's 64 most recent runs.
Review the returned original head, branch, PR and successor binding, then submit
that exact binding with a new request key and a diagnosis. A change to any run
in the chain invalidates it. Do not reconstruct checkpoints, fabricate a
cancellation, clear the newer run link, or restart the replacement. A lost
submission reply is reconciled by replaying the identical request key and
payload.

A stopped, escalated owner publication can also be inspected when its terminal
hook recorded a blocked-publication receipt. The retained head must be the
original host candidate or one preservation commit on an authenticated parent.
A before-PR reviewer correction qualifies only with successful host settlement
bound to the synchronized implementation and base, plus successful host
validation of that exact reviewer head and branch before publication. A push
alone provides no validation. Inspection checks the original PR, branch and
remote lease; submission requires fresh validation and configured review and
grants no merge approval. Source receipts stay unchanged. Completion-preservation
receipts are a distinct contract and cannot substitute for blocked-publication
evidence; a direct final-recovery requeue suppresses the terminal hook. A kept
inline publication uses green requeue or fresh explicit repair, as
[An escalated run that published its own pull request](./RB-27-requeue-published-candidate.md#an-escalated-run-that-published-its-own-pull-request)
describes.

A generic resume whose own final-recovery repair was refused at the commit
boundary, and whose terminal hook then pushed that repair and opened or kept
the PR, is recovered the same way: inspect the **stopped resumed run**, not its
checkpoint owner. Inspection requires the task to remain bound to the owner
and authenticates the resumed run's applied `resume` receipt for this task.
The published head must be the receipt's exact repair, made from the owner's
latest authenticated host candidate in the same worktree. The resumed run must
not have passed its own commit boundary. Every run from it back to the owner
must be a stopped run of the same job. The returned
`binding.checkpoint_owner` names the owner and digests its run, steps,
checkpoints and definition. Submit that binding as usual. A changed owner
invalidates it before admission, and the admitted run refuses before source
effects. The new run adopts the same branch and PR and revalidates the
candidate from scratch. Source and owner receipts stay unchanged.

An operator source-repair admission authorizes one attempt. Generic resume
cannot restart that attempt. If a repair publishes a new head on the original
PR and is then cancelled with its task still in review, inspect the cancelled
repair run through `orbit.run` action `resume` with
`source_repair: {action: "inspect", task_id: "<task>"}` and the run's `id`.
Submit that fresh binding with a new `request_key` and a diagnosis of the
remaining work to authorize another attempt.

After a confirmed source-repair replacement push, publication can wait for PR
metadata that still names exactly the push receipt's previous head. Each read
must retain the admitted owner, task scope, PR identity and merge intent, and
an independent origin branch read must name the candidate, including when
metadata catches up. Only a successful, matching, leased replacement push from
this run supplies the previous head; unknown outcomes and foreign heads refuse.
The bound is three re-reads with five-second waits (15 seconds reserved wait),
shared across repeated calls in that run. Git/provider operation deadlines
remain separate. Once a candidate is observed, regression to its previous head
refuses. Settling performs reads only: it cannot push again or create a PR.

The task history's `source_repair_publication_observed` entries retain waiting
and converged observations with cumulative `settling` counters, reserved delay,
independent `remote_branch` evidence and the authenticated push hash. Delay is
recorded before waiting, so interruption cannot replenish the budget. Automation
replays the typed `source_repair_publication` decision on each history entry;
only older entries without a decision replay the diagnostic JSON note. Editing
the note on a typed entry does not change its reservation. Original pipeline
receipts are unchanged. A later exact candidate read can reconcile an
exhausted wait without repeating the push.

If publication refuses the PR identity after pushing, inspect the task history's
`source_repair_publication_refused` entries. Each entry retains a versioned JSON
record with named `mismatches` (`field`, `expected`, `observed`), the admitted
source/task digests and binding hash, the checked-out `published_head`, and the
PR read's operation, selector and timestamps. `successful_push` quotes only a
matching successful step/checkpoint from this run; null means that provenance
could not be confirmed. It never infers publication from caller input.
Entries are retained per refused read, even when the ordinary handoff comment
for that run and phase already exists.

Missing fields are distinguished from present values and unreadable responses.
Merge absence requires explicit null `mergeCommit` and `mergedAt` GraphQL
metadata; a REST provisional `merge_commit_sha` supplies no merge evidence.
Evidence retains only selected identity fields, redacts secrets and URL
credentials/query payloads, and bounds each string to 512 UTF-8 bytes (long
values carry a prefix, byte count and truncation marker). Arbitrary provider
objects and error streams are not copied. The refusal names the failing fields
and still forbids creating or replacing the PR. A diagnostic record does not
authorize retry, replacement, merge or a change in completion policy; reconcile
it against the reservation and exact publication before further operator action.

Inspection and submission corroborate the authenticated publication against the
task's PR references, regardless of their order. Historical references are
preserved. The current PR number must be recorded on that task; when its
reference includes a URL, it must match the authenticated repository and PR.
A reference giving that number a different URL, or that URL a different number,
refuses recovery even alongside a matching reference.
Key-only references remain supported because repository authority comes from
the host checkpoints, origin and provider. The association is checked again
before applying the admitted source.

Inspection selects the final authenticated host publication, including a
reviewer's correction before PR creation or before landing. A correction must
extend the head its successful review settlement identifies, and successful
host validation must name that exact corrected head. A before-landing push must
also retain the original publication's lease and PR binding. Missing, failed or
inconsistent review, validation or publication evidence refuses recovery; a
local or remote head change alone never authorizes it.

Inspection authenticates the repair's successful `resume_candidate` branch
adoption against its immutable operator admission, durable reservation and run
link. Its temporary setup branch may differ from the original PR branch. The
task must still belong to that exact stopped owner-local run, and the retained
branch, published lease, repository and open PR must agree. Missing or changed
adoption or admission evidence refuses recovery. An old request only returns
its existing run; it never restarts a cancelled worker. Requests for an already
reserved published head are refused, and cancelled attempts keep their charge
against the shared per-PR repair budget.

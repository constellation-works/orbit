---
id: RB-38-claim-recovery
type: runbook
summary: Recover a stuck or interrupted distributed drain claim: list claims on the owner, resolve a refused claimed-run resume, a dead leaf and its pull request, or an interrupted review.
reader: "an operator whose follower claim is stuck, whose leaf died, or whose claimed run refuses to resume"
question: "how do I inspect a claim and recover it by hand?"
tags: [operations, distributed-drain, multi-host, recovery]
paths: ["crates/orbit-core/src/unit/distributed/**", "crates/orbit-web/src/api/distributed.rs"]
related_features: [distributed-drain]
related_artifacts: []
last_validated: 2026-11-29
---

# Inspect and Recover Distributed Drain Claims

Use this runbook when a follower's claim is stuck, its leaf died, or a claimed run refuses to resume. Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) first; the claims come from a [follower's pull drain](./RB-37-follower-drain.md#8-start-the-followers-pull-drain).

## Claim inspection and manual recovery

List claims on the owner. This tool is off the MCP surface and requires
operator capability:

```bash
ORBIT_OPERATOR=1 orbit tool run orbit.drain.claims --input '{}'
```

It reports phase, age, reservation expiry, execution machine, bound run, last
event, unresolved merge intent, and landing invalidation. **Nothing in this
listing reclaims, rebinds, or repairs a claim.**

A claimed leaf's run lives in the follower's store, so the owner's
`orbit run history` never lists it. The owner keeps the failure or release
settlement each leaf sent: its kind, evidence class (`provider_unavailable`,
`baseline_red`, `forge_unavailable`, `evidence_hold`, `final_recovery`,
`failure`, or `summary` for an untyped one), typed failure class, crew and the
model it resolved to (`crew_model`, absent from a follower that predates it;
when the settlement names no crew, the crew comes from its follower's late
effort report when that report names one [ORB-24206]),
the leaf's worktree `branch` and absolute `worktree_path` on the follower (also
absent from a follower that predates them; the task detail panel shows them),
the leaf's `reasoning_effort` when its follower reported it (a wire name, or
`null` for the provider default; absent when unknown or from an older
follower), failed step and bounded reason. A typed handoff keeps the same record for the
agent scorecards, but this listing leaves it out. Settled claims carry no in-flight attempt, so this
listing needs no operator capability; the `run-failure-patterns` auto-task
reads it:

```bash
orbit run settlements --since 7d --no-reconcile --json
```

Claims settled before the owner kept settlements read `unrecorded` unless
their release kept a typed class; the task's history note carries the reason.

Each settlement's `accounting` (`outcome`, `counts_as_failure`, `reason`) is how
the scan counts it, derived from the typed kind, class,
`review_decision_pending` flag and the leaf's recorded step code and blocker evidence, never from the
reason text [ORB-21840].
`policy_decision_hold` (a failed `candidate` with a recorded `task_blocked_by_agent` root and valid `unresolved_policy_decision` evidence),
`review_decision_hold` (a failed `candidate` settlement awaiting a recorded
landing decision), `evidence_hold`, `operator_cancel`, `upgrade_paused` (a
`transient` settlement whose leaf recorded `upgrade_quiesce`), `delivery_hold` (an
`environment` settlement whose leaf recorded `delivery_stale_branch`), `provider_limit_hold`
(a `provider` release with `provider_unavailable` evidence and a recorded `provider_limit`
root code), and `baseline_red` (a `release` with `failure_class: baseline_red` and
`evidence: baseline_red`; the base is red and the owner holds the task until it passes)
are held, not failed;
`failure` and legacy `unrecorded` count. Baseline-red evidence on any other settlement,
such as a failed one or one with a missing or mismatched kind or class, is malformed and
counts as a `failure`. The pending flag on any other settlement stays a `failure` with reason
`review_decision_pending_without_candidate_failure`. Accounting is read-only:
the claim stays failed and the task blocked.

Each settlement also carries `run_evidence`, the leaf's own run record that the
owner's run history never holds: its `job_id`, `build` and failing step
(`root_cause`: `step`, `code`, bounded `message`). A follower sends them with the
settlement, captured from the run record before its first settlement is
recorded, never from a later executable, and the owner keeps them in an
immutable row beside the claim. `provenance` is `settlement` for that, `hydrated`
for evidence an operator read afterwards (below), or null when the claim holds
none. `build_state` and `root_cause_state` are `recorded` or `unrecorded`. With
`provenance` null both are `unrecorded` because the owner holds no record, so
they say nothing about the run, and the owner never fills them from its own or
any current build or by reading the settlement's text. In a held record, an
`unrecorded` field means the run record held none. An older follower sends none.
The owner records a report only when its `run_id` is the run the claim bound, the
bound run's machine is the machine the claim executed on, and its `job_id` is
nonblank; any other report is dropped without refusing the settlement. The owner
does not compare the job with an expected job, because a claim binds a machine
and a run, not a job.
Hydration checks more: it accepts only a terminal claimed-leaf job (below). The
managed scan reads all of this from the owner's store with
`--no-reconcile` and needs no operator capability.

A claim with `provenance` null (settled before a follower sent its run record, or
from a follower that sent none) holds no evidence until an operator on the owner
hydrates it from the follower:

```bash
orbit run settlements-hydrate --follower-workspace <workspace> [--claim <id>] [--task <id>] [--machine <id|name>] [--since 7d] [--limit 25] [--after <claim-id>] [--recheck] [--json]
```

This is operator-only (an agent, a managed scan or a worker bound to a claim is
refused), bounded (default 25 claims, at most 100; `remaining` counts the rest)
and runs from the owner. It reads each claim's leaf run, and once per drain the
admitting drain, from the claim's follower through this machine's registered,
authenticated route to that host (`orbit.run` action `observe`), and keeps the answer
as `hydrated` evidence only if the whole tuple matches: the run is the claim's
bound run, executed on the claim's machine, is a terminal claimed-leaf job
delivering exactly the claim's task, and its admitting drain ran on that machine
and pulls from this owner's workspace and machine. It changes no claim, task or
run, and starts, cancels and retries nothing. Each claim reports one outcome:
`hydrated`; `replayed` (the same fact is already held, shown with `--recheck`);
`conflict` (different evidence is held and stands, nothing is overwritten);
`mismatch` (the record is not this claim's leaf); `absent` (the follower answered
that it holds no such run, so the evidence is genuinely not available, which for a
claim that predates the evidence keeps `provenance` null); `unreachable` (the follower
could not be asked, so the question stays open and a later run can answer it); or
`no_leaf_run` (the claim never bound one). A claim that already holds evidence is
skipped without `--recheck`. When the selection is larger than the limit,
`remaining` counts the claims after the page and `next_after_claim_id` names
its last claim; repeat with `--after <that claim-id>` and the same filters to
visit every selected claim, unsuccessful outcomes included, and likewise
under `--recheck`. A continuation claim outside the selection is refused.
The follower opens the required authenticated operator route
`orbit.run` action `observe` and reads the stored records. That open,
including the workspace discovery that precedes the read, does not reconcile
stale runs and does not change run, task, or reservation state. A nonterminal
leaf is `mismatch`; run hydration after the leaf has ended so the stored
record is terminal. A follower that predates this route cannot serve the read
(unknown tool), so hydration reports `unreachable` and the question stays open
for a later run, never `absent`. Ordinary `orbit run show` and
`orbit.run` action `show` still reconcile when they open. Hydration still
accepts only a terminal matching tuple as hydrated evidence.

The owner's dashboard shows the same state, plus the accepted handoff, inside
the task detail it belongs to — there is no distributed tab, and the panel
appears only for a task this workspace holds a claim for:

```bash
orbit web serve --operator
```

`GET /api/distributed/claims` is the read. It accepts `task=<task-id>` and
`state=active|settled|all`; state defaults to `active`, and settled claims are
compact summaries unless `detail=true`. The task detail panel sends its task
filter with `state=all&detail=true`, so it fetches only that task's claims and still
shows their settled history. A replica answers that the owner
machine holds claim state rather than showing an empty list. Read-only
inspection needs no operator authority; the three actions below do, and the
server re-resolves that for every call regardless of what the page rendered.

Also inspect the task, lock surface, and recorded run:

```bash
orbit task show <task-id>
orbit task locks list
orbit run show <run-id>
orbit run events <run-id>
```

`job_run_machine` on the task names where the bound run lives; a host pointer is
not remote reachability. Inspect that run on the execution host.

### Interrupted claimed-run resume refusal

A claimed leaf cannot use generic resume, whether its claim is still live or
has settled. `orbit job resume` creates a new run, which cannot inherit the
claim/run binding, and a worker refuses a claimed leaf definition that no
claim binds:

```bash
orbit job resume <run-id>
```

Expect a validation error naming deliberate recovery, not a new attempt.
Resuming an older local run after another host has bound the task is the same
refusal: the error names that host's run and machine, and it does not reuse
the old checkpoints. Continue the binding on that machine, or admit a new
attempt only after an authorized rebind.

A claim is one delivery attempt, and its review ledger is keyed by the claim.
Claimed before-landing and before-PR review ledgers stay on the follower until
settlement copies them to the owner. When final recovery escalates an
exhausted lineage, the open decision request's `human_action` names one owner
command; read it with `orbit task show <task> --json` under `open_decisions[]`:

```bash
ORBIT_OPERATOR=1 orbit --root <owner-global> --workspace <owner-workspace> task requeue <task-id> --reason '<decision>'
```

`--root` is the owner's Orbit data directory and `--workspace` is the
registered workspace. Both are required: `--root` alone does not select a
checkout, so the command is written to work from any directory. Run it on the
owner; a replica refuses it. The requeue returns the task to the backlog. Its
next claim is a new owner admission with its own leaf run, worker binding and
review budget, and it continues the candidate the failed claim kept, or
implements the task afresh when that claim kept none. See
[the review gate](./RB-16-review-gate.md).

The same requeue applies to any claimed leaf that failed or escalated with a
committed candidate, such as a final recovery that escalated a review finding.
The claim's settlement records that candidate on the owner's task as a
`claim_candidate_kept` history event (`orbit task show <task>`). The event
names the commit, its branch, its durable ref or pull request, the leaf run
and its machine, and the step the leaf stopped at. A leaf that failed before
it committed keeps nothing and records no event. Without
`--discard-candidate`, the requeue reports the candidate it resumes:
`Resumes ... at <head>.` in text, or `resumes` with `source: claim` in JSON.
A subsequent claim continues that candidate, and its `resume_candidate`
output names it as `source_sha`. An owner-local run also continues it when
the task still names a foreign run, or the owner-local leaf that kept it.
If a later owner-local attempt stops without preserving a candidate, the next
owner-local run implements fresh instead. In that case `resumes.owner_local`
is `false`, while `source_run_id`, `machine_id` and `head_sha` identify the
candidate still offered to claimed runs; `next_step` explains both routes.
When the kept candidate was never pushed (`host_local: true`),
only a run on the machine that made it continues the candidate; a run on
another host implements fresh. If the task's description or acceptance
criteria changed since the candidate was kept, the requeue is refused and
nothing changes, just as for a published owner candidate. Requeue with
`--discard-candidate` instead to start over: it discards the candidate,
closes the task's undelivered pull requests, and the next claim implements
fresh.
In-run step retries of the **same** bound run are different: they keep the
claim. Crash recovery before launch may recover the same queued run; it must
not restart a run whose execution became uncertain.

Deliberate recovery is operator-driven:

1. Inspect the claim, run, branch, and any PR or local candidate.
2. Reconcile an uncertain merge intent **before** reassignment. Database
   revocation cannot cancel a request already sent to GitHub.
3. Revoke the old claim, invalidate pending landing authority, release only
   that reservation, and choose the task transition in one authorized recovery.
   On the owner's dashboard, use **Recover claim** and pick the target status:
   `blocked` to diagnose, `backlog` to retry, or another status the task
   lifecycle allows from where the claim holds the task (`review`, `done`,
   `archived`, `rejected`, `someday`). The picker lists only valid targets, and
   `done` only when the task meets the ordinary completion gates. The equivalent
   operator command is
   `orbit task recover-claim <claim-id> --phase <phase> --status blocked --reason <reason> --request <key>`
   (the operator tool is `orbit.task.recover` action `recover_claim`).
   Both require a reason and the phase you were shown, refuse if the claim moved
   on or the target is not allowed (naming the rule), and replay when the same
   request key is resubmitted with the same input.
   Do not admit a second attempt by shipping the task again while the old claim is unfenced.
4. A sleeping worker that returns receives `stale_claim`. Its local compute
   and an in-flight GitHub write cannot be undone; its old candidate cannot
   become authoritative.

Owner-local landing of an already-authorized handoff does not need a drain or
routine. Followers never merge. Review-only work stays in `review` until
explicit completion authority is recorded.

### Dead leaves and their pull requests

A delivery leaf can die after it opened its pull request. The recovery path
depends on where it ran:

- **Claimed leaf (follower).** Its claim's release keeps the candidate and the
  pull request, and the task's next claim continues them on the same branch.
  Generic resume is refused, as above, and no drain adopts the run.
- **Owner-local leaf.** The owner drain's next pass adopts it when it holds
  the leaf's `--complete` and `--auto-fix` grants and the task is still in
  `review`. The pass resumes the interrupted run from its checkpoints, once
  (never a resumed attempt), so completion and auto-fix continue on the same pull
  request and head. A leaf that died before promoting its task leaves it
  interruption-`blocked`, which the blocked-task recovery backstop decides. Every rule and every refusal is listed in
  [stuck job runs](RB-32-unwatched-delivery-prs.md#a-delivery-leaf-that-died-after-opening-its-pull-request).
- **Owner-local leaf that stopped with a blocked pull request.** An
  `--auto-fix` owner drain hands a conflicting or red Orbit pull request whose
  task has no live run back to its newest failed, timed-out or interrupted leaf,
  rewound to completion
  ([out-of-run auto-fix](RB-32-unwatched-delivery-prs.md#a-conflicting-or-red-pull-request-no-run-is-watching)).
  Claimed leaves and tasks of other workspaces are left alone.

When the task cannot be resumed, requeue it. An operator's move to `backlog`,
or a `--discard-candidate` requeue out of `blocked`, closes the task's pull
requests that no live run or claim is delivering. Whichever run publishes the
task's next pull request closes any other open Orbit pull request of the task.
Either way, the task keeps one open pull request
([`[pr]` rules](../config/12-delivery.md#pr--pull-requests)).

### Requeue or salvage an interrupted review

A claimed leaf that is cancelled or interrupted while its reviewer is working
is not failed. Its uncommitted repair is kept, and the leaf's run state
records what was kept under `interrupted_review` (`orbit run show <leaf-run>
--json`). This covers `orbit run cancel <leaf>`, a forced drain cancel, or a
worker the orphan reconciler finalizes.

- The host that stopped the leaf commits the reviewer's edits as one
  reviewer-authored commit, `<type>: partial reviewer repairs preserved [<task>]`. The
  commit carries the `Orbit-Review-Run`, `Orbit-Review-Step` and
  `Orbit-Review-Attempt` trailers, and its parent is the reviewed candidate
  head. It is kept at `refs/orbit/candidates/<task>/<run>-review`. A cancel
  pushes that ref to `origin`. Reconciliation, which also runs when a
  workspace opens, keeps the ref local to that host. The candidate branch, the worktree and
  any pull request are left as they were.
- The release keeps the candidate, its pull request, and the stopped review:
  the step, the attempt and the repair ref. Its comment on the owner's task
  names the ref. The owner adds the verdict and findings from the attempt's
  `review-report.json`. A forced drain cancel records the release before it
  stops the leaf, so that release names the ref the stop is about to write.
- The task returns to the backlog, and its next claim resumes the candidate.
  `resume_candidate` resolves the repair commit, fetching the ref from
  `origin` when it is missing. It applies the repair only when the commit is
  that run's partial repair on that head. The implementer then runs with
  trigger `review` and `repair.interrupted_review`: the findings,
  `repair_applied`, and `repair_refused` when the repair was not applied. A
  published candidate continues its branch and pull request (`reused_branch`).
  The resumed leaf is a new admission. Validation, footprint locks, the build
  budget and the review policy it captured all apply to it as to any leaf.
- An unpublished candidate is durable through its repair ref once the ref
  reached `origin`, because the ref's parent is the head. A forced-cancel
  release, or a reconciled leaf, may name a ref that never reached `origin`.
  A claim on another host then implements fresh, with reason `not_durable`.

To requeue, do nothing: the release already returned the task to the
backlog. Check that the owner comment names the repair ref and that
`git ls-remote origin 'refs/orbit/candidates/<task>/*'` lists it. If the
repair should not be continued, run
`orbit task update <task> --discard-candidate --status backlog` instead. To
judge whether the candidate is worth continuing, follow the orbit-orchestrate
skill's "Salvage an incomplete candidate" procedure. It diagnoses the
preserved worktree read-only, never committing, pushing or editing a pull
request, and then routes the task by cause. Prune `-review`
refs with the other carried refs once the task is done.

An owner's own run stopped mid-review keeps the same commit and ref, and a
task comment names them. Its next run does not apply that repair
automatically. Use the salvage procedure to fold it into the remaining work.

---
id: RB-38-claim-recovery
type: runbook
summary: "Recover a stuck or interrupted distributed drain claim: list claims on the owner, resolve a refused claimed-run resume, a dead leaf and its pull request, or an interrupted review."
reader: "an operator whose follower claim is stuck, whose leaf died, or whose claimed run refuses to resume"
question: "how do I inspect a claim and recover it by hand?"
tags: [operations, distributed-drain, multi-host, recovery]
paths: ["crates/orbit-core/src/unit/distributed/**", "crates/orbit-web/src/api/distributed.rs"]
related_features: [distributed-drain]
related_artifacts: []
last_validated: 2026-11-29
created_date: 2026-12-10
---

# Inspect and Recover Distributed Drain Claims

Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety), then inspect claims from a [follower's pull drain](./RB-37-follower-drain.md#8-start-the-followers-pull-drain). Use this when a claim is stuck, its leaf died, or a claimed run refuses to resume.

```bash
ORBIT_OPERATOR=1 orbit tool run orbit.drain.claims --input '{"state":"active"}'
```

Run this on the owner. The tool is off the MCP surface and requires operator capability. Filter to active claims with `state: "active"`, or to one task with `task_id`; an unfiltered listing also includes settled history and may be large.

It reports phase, age, reservation expiry, execution machine, bound run, last event, unresolved merge intent, and landing invalidation. **Nothing in this listing reclaims, rebinds, or repairs a claim.**

**On this page**

- [Read a claim's state](#read-a-claims-state)
- [Interrupted claimed-run resume refusal](#interrupted-claimed-run-resume-refusal)
- [Dead leaves and their pull requests](#dead-leaves-and-their-pull-requests)
- [Requeue or salvage an interrupted review](#requeue-or-salvage-an-interrupted-review)

<a id="claim-inspection-and-manual-recovery"></a>

## Read a claim's state

A claimed leaf's run lives in the follower's store, so the owner's `orbit run history` never lists it. The owner keeps the settlement each leaf sent, plus the run record the follower captured. The sections below show how to read both.

### Read a leaf's settlement

The owner keeps the failure or release settlement each leaf sent. Settled claims carry no in-flight attempt, so this listing needs no operator capability. The `run-failure-patterns` auto-task reads it:

```bash
orbit run settlements --since 7d --no-reconcile --json
```

Claims settled before the owner kept settlements read `unrecorded` unless their release kept a typed class. The task's history note carries the reason.

A typed handoff keeps the same record for the agent scorecards, but this listing leaves it out.

Each settlement entry in this listing holds these fields (the persisted claim record holds more; see the `branch` row below):

| Field | What it holds |
|---|---|
| kind | The settlement kind. |
| evidence class | One of `provider_unavailable`, `baseline_red`, `forge_unavailable`, `evidence_hold`, `final_recovery`, `failure`, or `summary` for an untyped one. |
| typed failure class | The failure class the leaf recorded. |
| crew | The crew. When the settlement names none, it comes from the follower's late effort report, if that report names one [ORB-24206]. |
| `crew_model` | The model the crew resolved to. Absent from a follower that predates it. |
| `branch`, `worktree_path` | Not returned by this listing. The owner persists these values on the claim's settlement record when the follower reports them (older followers may omit them). |
| `reasoning_effort` | A wire name, or `null` for the provider default. Present only when the follower reported it. Absent when unknown or from an older follower. |
| failed step, reason | The step the leaf stopped at and a bounded reason. |

To inspect the recorded worktree for a task's current linked run, open its dashboard task detail or request `GET /api/tasks/<task-id>` on the owner. The dashboard-only `job_run_worktree` field follows that run; for a remote run, it reads the claim settlement bound to that run and execution machine. It does not search every older settlement. `orbit task show <task-id> --json` returns the task CLI's task-show JSON, which does not include `job_run_worktree`. The `orbit run settlements` listing also omits `branch` and `worktree_path`.

### Count a settlement as held or failed

Each settlement's `accounting` (`outcome`, `counts_as_failure`, `reason`) is how the scan counts it. It derives from the typed kind, class, `review_decision_pending` flag, the leaf's recorded step code and blocker evidence, and owner-recorded task history. It never derives from the reason text [ORB-21840]. Keep `accounting.counts_as_failure` as the typed failure test.

These outcomes are held, not failed:

| Outcome | Settlement shape |
|---|---|
| `policy_decision_hold` | A failed `candidate` with a recorded `task_blocked_by_agent` root and valid `unresolved_policy_decision` evidence. |
| `review_decision_hold` | A failed `candidate` settlement awaiting a recorded landing decision. |
| `upgrade_paused` | A `transient` settlement whose leaf recorded `upgrade_quiesce`. |
| `delivery_hold` | An `environment` settlement whose leaf recorded `delivery_stale_branch` or `no_diff_expected_changed`. |
| `provider_limit_hold` | A `provider` release with `provider_unavailable` evidence and a recorded `provider_limit` root code. |
| `provider_unavailable_hold` | A `provider` release with `provider_unavailable` evidence and no `provider_limit` root code. Incompatible kinds or classes, absent typed evidence, and legacy records without a settlement record stay counted as failures. |
| `git_object_link_hold` | A `transient` release whose leaf recorded `git_object_link_escape`: the executor's Git object store has an external hard link. The claim is released, and the pull drain stops claiming on that host for the rest of its window. |
| `baseline_red` | A `release` with `failure_class: baseline_red` and `evidence: baseline_red`. The base is red, and the owner holds the task until it passes. |
| `complete_no_diff` | A failed `candidate` settlement with `evidence: final_recovery` whose owning task history recorded an owner-verified `final_recovery_completed` transition for the claim's bound leaf run id (`reason: final_recovery_completed`). |

`evidence_hold` and `operator_cancel` are held too. `failure` and legacy `unrecorded` count as failures. Unapplied, refused, escalated, or non-`complete_no_diff` `final_recovery` settlements have no matching `final_recovery_completed` entry and stay counted as `failure`.

Baseline-red evidence on any other settlement counts as a `failure`. That covers a failed settlement, or one with a missing or mismatched kind or class: it is malformed.

The pending flag on any other settlement stays a `failure` with reason `review_decision_pending_without_candidate_failure`. Accounting is read-only and changes no claim or task: for a failed claim, the claim stays failed, and its task stays blocked unless the owner applies a final-recovery decision the settlement carries, including `complete_no_diff`, which leaves the task in `review` (or beyond); `reject`, which leaves it `rejected`; `archive`, which leaves it `archived`; and `requeue` within its bound, which leaves it in `backlog`. For a failed claim, a decision the owner does not apply, or one that escalates instead of applying (such as a refused `complete_no_diff` or an over-bound `requeue`), leaves the task blocked.

### Read the leaf's run evidence

Each settlement also carries `run_evidence`, the leaf's own run record that the owner's run history never holds. It has the `job_id`, `build` and failing step (`root_cause`: `step`, `code`, bounded `message`).

- A follower sends them with the settlement. It captures them from the run record before it records its first settlement, never from a later executable.
- The owner keeps them in an immutable row beside the claim.
- `provenance` is `settlement` for evidence sent with the settlement, `hydrated` for evidence an operator read afterwards ([below](#hydrate-missing-run-evidence)), or null when the claim holds none.
- `build_state` and `root_cause_state` are `recorded` or `unrecorded`. In a held record, `unrecorded` means the run record held none.
- With `provenance` null, both are `unrecorded` because the owner holds no record. They say nothing about the run. The owner never fills them from its own or any current build, or by reading the settlement's text.
- An older follower sends none.

The owner records a report only when all three hold, and drops any other report without refusing the settlement:

1. Its `run_id` is the run the claim bound.
2. The bound run's machine is the machine the claim executed on.
3. Its `job_id` is nonblank.

The owner does not compare the job with an expected job, because a claim binds a machine and a run, not a job. Hydration checks more: it accepts only a terminal claimed-leaf job. The managed scan reads all of this from the owner's store with `--no-reconcile` and needs no operator capability.

### Hydrate missing run evidence

A claim with `provenance` null holds no evidence until an operator on the owner hydrates it from the follower. This happens when it settled before a follower sent its run record, or when the follower sent none.

```bash
orbit run settlements-hydrate --follower-workspace <workspace> [--claim <id>] [--task <id>] [--machine <id|name>] [--since 7d] [--limit 25] [--after <claim-id>] [--recheck] [--json]
```

The command:

- is operator-only. An agent, a managed scan or a worker bound to a claim is refused.
- runs from the owner and is bounded: default 25 claims, at most 100. `remaining` counts the rest.
- changes no claim, task or run, and starts, cancels and retries nothing.
- skips a claim that already holds evidence, unless you pass `--recheck`.

It reads each claim's leaf run from the claim's follower. Once per drain it also reads the admitting drain. It uses this machine's registered, authenticated route to that host (`orbit.run` action `observe`). It keeps the answer as `hydrated` evidence only if the whole tuple matches:

- The run is the claim's bound run, executed on the claim's machine.
- The run is a terminal claimed-leaf job delivering exactly the claim's task.
- Its admitting drain ran on that machine and pulls from this owner's workspace and machine.

Each claim reports one outcome:

| Outcome | Meaning |
|---|---|
| `hydrated` | The evidence is now held. |
| `replayed` | The same fact is already held. Shown with `--recheck`. |
| `conflict` | Different evidence is held and stands. Nothing is overwritten. |
| `mismatch` | The record is not this claim's leaf. A nonterminal leaf is a `mismatch`: hydrate after the leaf has ended, so the stored record is terminal. |
| `absent` | The follower answered that it holds no such run. The evidence is genuinely not available, which for a claim that predates the evidence keeps `provenance` null. |
| `unreachable` | The follower could not be asked. The question stays open and a later run can answer it. |
| `no_leaf_run` | The claim never bound a run. |

When the selection is larger than the limit, `remaining` counts the claims after the page and `next_after_claim_id` names its last claim. Repeat with `--after <that claim-id>` and the same filters to visit every selected claim, unsuccessful outcomes included, and likewise under `--recheck`. A continuation claim outside the selection is refused.

The follower opens the required authenticated operator route `orbit.run` action `observe` and reads the stored records. That open, including the workspace discovery that precedes the read, does not reconcile stale runs. It does not change run, task, or reservation state. Ordinary `orbit run show` and `orbit.run` action `show` still reconcile when they open. Hydration still accepts only a terminal matching tuple as hydrated evidence.

A follower that predates this route cannot serve the read (unknown tool). Hydration then reports `unreachable` and the question stays open for a later run, never `absent`.

### Read the same state in the dashboard

The owner's dashboard shows the same state, plus the accepted handoff, inside the task detail it belongs to. There is no distributed tab, and the panel appears only for a task this workspace holds a claim for:

```bash
orbit web serve --operator
```

`GET /api/distributed/claims` is the read.

- It accepts `task=<task-id>` and `state=active|settled|all`. State defaults to `active`.
- Settled claims are compact summaries unless `detail=true`.
- The task detail panel sends its task filter with `state=all&detail=true`. It fetches only that task's claims and still shows their settled history.
- A replica answers that the owner machine holds claim state rather than showing an empty list.

Read-only inspection needs no operator authority. The three actions below do, and the server re-resolves that for every call regardless of what the page rendered.

### Inspect the task, locks and run

```bash
orbit task show <task-id>
orbit task locks list
orbit run show <run-id>
orbit run events <run-id>
```

`job_run_machine` on the task names where the bound run lives. A host pointer is not remote reachability. Inspect that run on the execution host.

## Interrupted claimed-run resume refusal

A claimed leaf cannot use generic resume, whether its claim is still live or has settled. `orbit job resume` creates a new run, which cannot inherit the claim/run binding. A worker also refuses a claimed leaf definition that no claim binds:

```bash
orbit job resume <run-id>
```

Expect a validation error naming deliberate recovery, not a new attempt.

Resuming an older local run after another host has bound the task is the same refusal. The error names that host's run and machine, and it does not reuse the old checkpoints. Continue the binding on that machine, or admit a new attempt only after an authorized rebind.

### Requeue after final recovery

A claim is one delivery attempt, and its review ledger is keyed by the claim. Claimed before-landing and before-PR review ledgers stay on the follower until settlement copies them to the owner.

When final recovery escalates an exhausted lineage, the open decision request's `operator_detail` names one owner command. Read it with `orbit task show <task> --json` under `open_decisions[]`.

Run the command on the owner; a replica refuses it:

```bash
ORBIT_OPERATOR=1 orbit --root <owner-global> --workspace <owner-workspace> task requeue <task-id> --reason '<decision>'
```

`--root` is the owner's Orbit data directory and `--workspace` is the registered workspace. Both are required: `--root` alone does not select a checkout, so the command is written to work from any directory.

The requeue returns the task to the backlog. Its next claim is a new owner admission with its own leaf run, worker binding and review budget. It continues the candidate the failed claim kept, or implements the task afresh when that claim kept none. See [the review gate](./RB-16-review-gate.md).

### Continue a kept candidate

The same requeue applies to any claimed leaf that failed or escalated with a committed candidate, such as a final recovery that escalated a review finding.

- The claim's settlement records that candidate on the owner's task as a `claim_candidate_kept` history event (`orbit task show <task>`), carrying both the human note and an additive typed `decision` (`kind: claim_candidate_kept`; pre-change entries omit `decision` and remain readable).
- The event names the commit, its branch, its durable ref or pull request, the leaf run and its machine, and the step the leaf stopped at.
- A leaf that failed before it committed keeps nothing and records no event.
- Without `--discard-candidate`, the requeue reports the candidate it resumes: `Resumes ... at <head>.` in text, or `resumes` with `source: claim` in JSON.
- A subsequent claim continues that candidate, and its `resume_candidate` output names it as `source_sha`.
- An owner-local run also continues it when the task still names a foreign run, or the owner-local leaf that kept it.

If a later owner-local attempt stops without preserving a candidate, the next owner-local run implements fresh instead. In that case `resumes.owner_local` is `false`. `source_run_id`, `machine_id` and `head_sha` identify the candidate still offered to claimed runs, and `next_step` explains both routes.

When the kept candidate was never pushed (`host_local: true`), only a run on the machine that made it continues the candidate. A run on another host implements fresh.

If the task's description or acceptance criteria changed since the candidate was kept, the requeue is refused and nothing changes, just as for a published owner candidate. Requeue with `--discard-candidate` instead to start over. It discards the candidate and closes the task's undelivered pull requests, and the next claim implements fresh.

In-run step retries of the **same** bound run are different: they keep the claim. Crash recovery before launch may recover the same queued run. It must not restart a run whose execution became uncertain.

### Recover a claim by hand

Deliberate recovery is operator-driven. Do not admit a second attempt by shipping the task again while the old claim is unfenced.

1. Inspect the claim, run, branch, and any PR or local candidate.
2. Reconcile an uncertain merge intent **before** reassignment. Database revocation cannot cancel a request already sent to GitHub.
3. Revoke the old claim, invalidate pending landing authority, release only that reservation, and choose the task transition in one authorized recovery. Use either route:
   - On the owner's dashboard, use **End this attempt** and pick the target status. The picker lists only valid targets, and `done` only when the task meets the ordinary completion gates.
   - Or run the operator command `orbit task recover-claim <claim-id> --phase <phase> --status blocked --reason <reason> --request <key>`. The operator tool is `orbit.task.recover` action `recover_claim`.
4. A sleeping worker that returns receives `stale_claim`. Its local compute and an in-flight GitHub write cannot be undone. Its old candidate cannot become authoritative.

The target status is `blocked` to diagnose, `backlog` to retry, or another status the task lifecycle allows from where the claim holds the task (`review`, `done`, `archived`, `rejected`, `someday`).

`done` also needs a landing: a landing record, a merged linked pull request, or a commit on the landing branch that names the task. If the task lands nothing, recover the claim to `review`, then run `orbit task update <task-id> --status done --lands-nothing <reason>`.

Both routes require a reason and the phase you were shown. They refuse if the claim moved on or the target is not allowed, naming the rule. They replay when the same request key is resubmitted with the same input.

Owner-local landing of an already-authorized handoff does not need a drain or routine. Followers never merge. Review-only work stays in `review` until explicit completion authority is recorded.

## Dead leaves and their pull requests

A delivery leaf can die after it opened its pull request. The recovery path depends on where it ran:

| Where the leaf ran | What happens |
|---|---|
| Claimed leaf (follower) | Its claim's release keeps the candidate and the pull request. The task's next claim continues them on the same branch. Generic resume is refused, as above, and no drain adopts the run. |
| Owner-local leaf | The owner drain adopts it on its next pass. See [Owner-local leaf](#owner-local-leaf). |
| Owner-local leaf that stopped with a blocked pull request | An `--auto-fix` owner drain hands the pull request back to the leaf. See [Owner-local leaf with a blocked pull request](#owner-local-leaf-with-a-blocked-pull-request). |

### Owner-local leaf

The owner drain's next pass adopts it when it holds the leaf's `--complete` and `--auto-fix` grants and the task is still in `review`.

- The pass resumes the interrupted run from its checkpoints, once (never a resumed attempt). Completion and auto-fix continue on the same pull request and head.
- A leaf that died before promoting its task leaves it interruption-`blocked`, which the blocked-task recovery backstop decides.
- Every rule and every refusal is listed in [stuck job runs](RB-32-unwatched-delivery-prs.md#a-delivery-leaf-that-died-after-opening-its-pull-request).

### Owner-local leaf with a blocked pull request

An `--auto-fix` owner drain hands a conflicting or red Orbit pull request whose task has no live run back to its newest failed, timed-out or interrupted leaf, rewound to completion ([out-of-run auto-fix](RB-32-unwatched-delivery-prs.md#a-conflicting-or-red-pull-request-no-run-is-watching)). Claimed leaves and tasks of other workspaces are left alone.

### When the task cannot be resumed

Requeue it. An operator's move to `backlog`, or a `--discard-candidate` requeue out of `blocked`, closes the task's pull requests that no live run or claim is delivering. Whichever run publishes the task's next pull request closes any other open Orbit pull request of the task. Either way, the task keeps one open pull request ([`[pr]` rules](../config/12-delivery.md#pr--pull-requests)).

## Requeue or salvage an interrupted review

A claimed leaf that is cancelled or interrupted while its reviewer is working is not failed. Its uncommitted repair is kept, and the leaf's run state records what was kept under `interrupted_review` (`orbit run show <leaf-run> --json`). This covers `orbit run cancel <leaf>`, a forced drain cancel, or a worker the orphan reconciler finalizes.

### What the host keeps

The host that stopped the leaf commits the reviewer's edits as one reviewer-authored commit, `<type>: partial reviewer repairs preserved [<task>]`.

- The commit carries the `Orbit-Review-Run`, `Orbit-Review-Step` and `Orbit-Review-Attempt` trailers. Its parent is the reviewed candidate head.
- It is kept at `refs/orbit/candidates/<task>/<run>-review`.
- A cancel pushes that ref to `origin`. Reconciliation, which also runs when a workspace opens, keeps the ref local to that host.
- The candidate branch, the worktree and any pull request are left as they were.

The release keeps the candidate, its pull request, and the stopped review: the step, the attempt and the repair ref. Its comment on the owner's task names the ref. The owner adds the verdict and findings from the attempt's `review-report.json`. A forced drain cancel records the release before it stops the leaf, so that release names the ref the stop is about to write.

### What the next claim does

The task returns to the backlog, and its next claim resumes the candidate.

- `resume_candidate` resolves the repair commit, fetching the ref from `origin` when it is missing. It applies the repair only when the commit is that run's partial repair on that head.
- The implementer then runs with trigger `review` and `repair.interrupted_review`: the findings, `repair_applied`, and `repair_refused` when the repair was not applied.
- A published candidate continues its branch and pull request (`reused_branch`).
- The resumed leaf is a new admission. Validation, footprint locks, the build budget and the review policy it captured all apply to it as to any leaf.

An unpublished candidate is durable through its repair ref once the ref reached `origin`, because the ref's parent is the head. A forced-cancel release, or a reconciled leaf, may name a ref that never reached `origin`. A claim on another host then implements fresh, with reason `not_durable`.

### Requeue or discard the repair

To requeue, do nothing: the release already returned the task to the backlog. Check that the owner comment names the repair ref and that `git ls-remote origin 'refs/orbit/candidates/<task>/*'` lists it.

If the repair should not be continued, run this instead:

```bash
orbit task update <task> --discard-candidate --status backlog
```

To judge whether the candidate is worth continuing, follow the orbit-orchestrate skill's "Salvage an incomplete candidate" procedure. It diagnoses the preserved worktree read-only, never committing, pushing or editing a pull request, and then routes the task by cause. Prune `-review` refs with the other carried refs once the task is done.

An owner's own run stopped mid-review keeps the same commit and ref, and a task comment names them. Its next run does not apply that repair automatically. Use the salvage procedure to fold it into the remaining work.

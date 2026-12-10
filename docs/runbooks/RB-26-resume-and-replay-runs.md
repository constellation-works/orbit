---
id: RB-26-resume-and-replay-runs
type: runbook
summary: Resume an interrupted, failed, timed-out, or eligible held run from checkpoints, handle unchanged published completion observations, or replay from step zero.
reader: "an operator continuing a stopped or forge-observation-held job run"
question: "when can I resume this run from checkpoints, and when must I replay it?"
tags: [operations, jobs, runs, recovery, debugging]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job, auditability]
related_artifacts: [ORB-10070, ORB-17179]
last_validated: 2026-12-09
---

# Resume or replay a stopped run

Use this runbook when a run ended `interrupted`, `failed`, `timeout`, or in a resumable `held` state (`delivery_forge_observation_unavailable`, `delivery_merge_quota_unsent`, `operator_stopped`, or forge push hold), or when its checkpoints must be replayed from step zero. Start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run) to find the leaf run ID.

## Resume from checkpoints

The v2 executor checkpoints every completed top-level step into
`job_run_states.pipeline_state_json` (one row per run, beside `job_runs`) in
`~/.orbit/orbit.db`; there is no separate checkpoint file. Resume accepts runs in `interrupted`, `failed`, or `timeout`, a `held` run whose push the
forge refused ([A delivery held for the forge](./RB-30-environment-and-provider-holds.md#a-delivery-held-for-the-forge)),
a `held` run whose completion could not read the forge
(`delivery_forge_observation_unavailable`), a `held` run whose merge request
the local GitHub quota guard refused before sending it
(`delivery_merge_quota_unsent`), and a `held` run the host manager stopped
(`operator_stopped`). A `held` run an implementer's blocker stopped is
refused too, with its salvage steps ([a task blocked by an implementer's
blocker](./RB-31-operator-decision-holds.md#a-task-blocked-by-an-implementers-blocker)). Any other state errors
with `resume requires an interrupted, failed, or timed-out run`.

```sh
orbit job resume <run_id>
```

For `delivery_merge_quota_unsent`, wait for the recorded reset and available
quota. Resume re-observes the same pull request, reviewed head and current
gates before sending a merge. An early retry or continued exhaustion holds
again.

The command submits a detached worker and returns the new run ID. The worker
continues after the CLI exits. Use `orbit run show <new_run_id>` to inspect it,
or add `--wait` to block until it finishes and receive a nonzero exit status
if the run does not succeed.

Resume the run that did the failed work, not the wrapper around it. A ship or drain
coordinator fails only because a child run failed; resuming it re-checks that same failed
child result and fails again. `orbit run show <coordinator>` prints a `Resume:` line naming
the failed leaf whenever one can be resumed (`orbit job resume <leaf>`); the leaf carries
the worktree and checkpoints, and on success it hands the task to `review` like the
original run would have.

A resume reuses the worktree its checkpoints recorded. When that worktree no longer
exists, the resume is refused before the task or the run lineage changes, since the steps
it would rerun cannot start there. A blocked task whose run published a pull request is
requeued instead (`orbit task requeue`); its next run sets up a fresh worktree on the
published branch.

A **claimed** leaf cannot use this path, whether its claim is still live or
has settled. Resume would mint a different run that cannot inherit the
claim/run binding, so the command refuses and names deliberate recovery.
Inspect the claim on the owner with
`ORBIT_OPERATOR=1 orbit tool run orbit.drain.claims`, reconcile any uncertain
merge, and do not ship the same task again. See
[claimed-run resume refusal](./RB-38-claim-recovery.md#interrupted-claimed-run-resume-refusal).

When final recovery of a claimed leaf escalated an exhausted review budget,
the escalation's open decision request names the owner host and the exact
`orbit task requeue` command in its `human_action` (read it with
`orbit task show <task> --json` under `open_decisions[]`). The command has
`--root` (the owner's Orbit data directory) and `--workspace` (the registered
workspace), so it selects the checkout from any working directory. Run it on
the owner. The task's next claim continues the candidate the failed claim
kept, or implements the task afresh when that claim kept none, under a new
admission with its own review budget.

Resume starts a new linked run with `attempt + 1` and `retry_source_run_id` set.
Checkpointed steps are skipped and their outputs are replayed into the pipeline.

A run submitted from a direct job YAML file keeps that definition. Resume copies
the snapshot stored beside the source run onto the new run, and a later resume
of that new run copies it again. Deleting the original file, or installing a
catalog job with the same name, does not change which definition the resumed
run executes. A catalog-backed run still resolves its job name from the catalog.

```text
$ orbit job resume jrun-20260704-0927-2
$ orbit run events jrun-20260704-0928
│ 2026-07-04T09:28:15Z   -         run.started         cli:demo_sleep_long                                   │
│ 2026-07-04T09:28:15Z   nap_one   step.skipped        step=nap_one reason=resume: step already completed    │
│                                                      in checkpointed run (index 0)                         │
│ 2026-07-04T09:28:15Z   nap_two   step.started        nap_two                                               │
│ 2026-07-04T09:28:17Z   run.finished        success                                                         │
```

For PR workflows, the reused worktree checkpoint keeps the original run as
the task/candidate owner. Delivery and terminal failure handoff accept that
owner only when the active run's durable `retry_source_run_id` chain reaches
the checkpoint owner. Direct ownership still authorizes the original run.
An unrelated run, a broken lineage, or a task re-claimed by a superseding run
fails before Orbit commits, pushes, or updates the task.

A resumed run's own final recovery can commit a repair and resume the commit
step. Its receipt (exact before/after HEAD and worktree) is recorded in the
resumed run's state, not the owner's. The commit step accepts that HEAD only
when the receipt was recorded on a bounded same-job `retry_source_run_id` chain
from the executing run to the checkpoint owner, and the task is still bound to
that owner. Preparation, synchronization, native validation and configured
review then run again on the repaired candidate, on the same branch and PR.
A descendant of the repair, a copied receipt, or a run outside the lineage is
refused with `worktree_head_changed`. A task bound to any other run is refused
before the commit as well.

Resume also refuses before it creates a run when a task the source names is
bound to a different run, or to the same run id on another machine. The error
names that binding (run id and machine). Checkpoints, the worktree, and the
validation input are not reused, and the foreign claim is left as it is.
Continue the binding on the machine it names, or admit a new attempt after an
authorized rebind. `orbit job resume` does not rebind a foreign claim. A task
still bound to the source run, or to the checkpoint batch in its retry
lineage, resumes as before: the new run keeps that batch id in its checkpoints.

When a completion attempt was blocked after promotion, resume restores `review`
only when its reused host promotion checkpoint names the task and its latest
status history proves that this source run or an ancestor blocked it from
`review`. The checkpoint must be in the reused successful prefix; it remains
valid when a later non-completion step fails or the scan reaches the end of the
job. This includes re-review steps after PR completion. The submitted run must
carry `completion: done`, and the task must still belong to that retry lineage
and the same PR. The restoration records `resume_review_restored`, the
source and resumed run IDs, and the blocking run in task history. Repeating the
resume while the task is already in review adds no restoration event.

Early implementation retries still restore `in-progress`. A block the same
lineage wrote through its failure handoff (`pr_failure_handoff`,
`pr_conflict_blocked`, `validation_environment_blocked`,
`review_gate_escalation`) is readmitted the same way, including back to
`review` when the checkpoint rules above hold. An implementer-declared
blocker (`task_blocked_by_agent`) is not in that list: resume refuses it and
leaves the task blocked. Its candidate stays uncommitted in the run's worktree,
so save it before requeueing; see [a task blocked by an implementer's
blocker](./RB-31-operator-decision-holds.md#a-task-blocked-by-an-implementers-blocker).
Missing stage evidence,
an unrelated or superseding attempt, a manual block, and withdrawn or terminal
states cannot gain review through this repair. A merged PR alone is not review
authority: normal candidate, merge and task-completion guards still run after
restoration. Source checkpoints and prior task history remain unchanged.

A lineage has at most one live resume. While any run in the source's retry lineage
(its `retry_source_run_id` ancestors and everything descended from them) is `pending`,
`running`, or `retrying`, another resume of any member is refused on every surface — CLI,
MCP, and dashboard — with `already has a live resume in its retry lineage (<run_id>)`
(HTTP 409 / code `resume_run_in_flight`, with that `run_id` in the payload). All lineage
runs share one worktree, so a second one would edit it concurrently. The refusal is
atomic: concurrent requests, even from different processes, create exactly one run.
Watch or cancel the named run (`orbit run show <run_id>`, `orbit run cancel <run_id> --confirm`);
once it is terminal, resuming is allowed again. A later resume chains from the run you
name, using that run's checkpoints and `attempt + 1`. To continue from further along,
resume the latest attempt instead of the original source. A lineage run stuck as
`running` after its worker died (for example after a host reboot) is reconciled to
`interrupted` before the check, so it does not block recovery.

Resume first uses the run's pinned definition snapshot, when one was recorded. A run
started from a raw YAML path does not need that job registered under `resources/jobs/`,
and can resume after the original YAML file is gone. Only a run without a recorded
definition snapshot needs its job in the catalog (`orbit job list --all`). Referenced
activities still resolve through the current activity catalog.
A run with no successful checkpoints degrades to a full replay.

## An unchanged published completion observation

A transient read-only completion lookup can spend the run's one final-recovery
attempt by retrying completion in the same worker. It keeps the published commit
SHA, PR and successful checkpoints; it does not reimplement, recommit or repush the
candidate, or restart hosted CI. Final recovery must be enabled for the run.

An eligible lookup is one of completion's authenticated reads made before any
mutation: the PR status, required-check and merge-policy reads, and the
base-refresh and missing-prerequisite evidence reads, such as a commit's combined
status. Only a transient failure of the kind `classify` in
`crates/orbit-engine/src/executor/automation/vcs/operations/process.rs`
assigns qualifies: an HTTP 499 or HTTP 5xx answer, a GraphQL timeout, a TLS
handshake timeout, a connection the peer reset or one `gh` could not open,
including a REST call that never reached GraphQL, GitHub's `we couldn't
respond to your request in time` response, or a GraphQL response containing
`something went wrong while executing your query`. Invalid or truncated
evidence, a changed head, base, policy or identity, a credential, permission,
rate-limit, administrative-rule or other permanent refusal, or a permanent HTTP
4xx diagnostic keep their ordinary failure. If the completion budget expires
between reads or while waiting, completion instead returns the typed
`delivery_completion_budget_expired` hold: the task stays in review, and this
read-only final-recovery path is not dispatched. The PR state the hold reports is
the last one completion read, so the PR may have merged since, through auto-merge
(a hold does not cancel it) or another actor; check the forge. A provider
read that itself errors or exhausts its subprocess timeout is not reclassified
as a budget hold, even when the completion deadline has also passed: unless a
completion mutation started, a qualifying failure holds as
`delivery_forge_observation_unavailable` (below), and any other failure remains
a failure. A failed read never counts as passing required checks; the resumed
completion reads them again.

The host first authenticates the successful commit, preparation, synchronization,
push and PR chain, exact clean checkout on the published head and branch,
current task ownership and remote branch lease. A base that advanced after
publication does not refuse reuse: the receipts stay bound to the base they
judged, and the resumed completion applies its own base-freshness and
required-check handling to the published head. Native validation must have
captured the same task meaning, command list, resolved job, effective
validation environment and review policy. Every command needs its complete
successful host-written log and matching artifact hash. When `sync_base`
rewrote the candidate, the list is `workflow.post_sync_check_commands` followed
by the required commands, in that order, and each needs its log; the captured
policy binds the post-sync list too. A workspace with neither list has no log to
check: its `skipped_no_required_commands` capture must still carry the same
effective policy. With no required commands but post-sync checks on a rewritten
candidate, the post-sync receipts are what is checked. A missing capture, deferred result, known-red result or damaged receipt
grants no reuse. A configured review must have an unchanged successful
settlement and matching host certificate.

This continuation is limited to a failed observation before any merge, automatic
merge, post-publication rebase or repair mutation. A `delivery_preparation`
checkpoint from a `pr_prepare` step before the first push does not exclude reuse:
the published head and validation receipts must still match the completion
binding. A `delivery_preparation_refresh` checkpoint at `sync_base_preparation`
does not exclude reuse either when the host issued it in this run as a refresh
of the initial `prepare_branch` preparation: it names that preparation as its
source, matches its task IDs, workspace path and head, and leaves the candidate
head unchanged. The same receipt and binding checks apply to it. Enabling
automatic source repair does not exclude an otherwise unchanged original
publication. The host checks the existing
repair admissions/publications, source-repair, infrastructure and base-update
reservations, including pending or unreadable records. Any such task history
refuses this narrow continuation, even if the tree or head is unchanged. Merge,
auto-merge and local rebase attempts record write-ahead mutation provenance;
unknown replies keep it. Other rebase recovery checkpoints
(including a refresh that does not meet those conditions), reviewer fixes and a
`failure_activity_checkpoint` require governed recovery.
A retry descendant this process still owns is not that case: when the candidate,
policy and validation are unchanged, the same one in-worker observation retry
applies. A finished retry descendant is requeued under current policy, as a
stopped run below, rather than refused only because the record names a parent run.
Refusals identify mutation provenance, the checkpoint step, the failure-activity
checkpoint or the reviewer repair that prevented reuse. Native policy captures
from before this provenance contract cannot authorize reuse.

The retry waits 10 seconds before completion reads the PR again. Current hosted
checks, merge policy, PR identity and merge state are read again by ordinary
completion, which merges only the published head. Unknown mutation replies
retain the existing reconciliation path; they are not classified as read-only
failures. The original completion deadline and final-recovery charge survive
retries and checkpoint resumes, so a run retries once. A second failed
observation ends the run `held` as `delivery_forge_observation_unavailable`
without the failure handoff: the task and PR stay in review, nothing on the
forge changed, and `orbit job resume <run>` reads the forge again and continues
completion from its checkpoints once it answers. The same hold ends a run whose
job has no final recovery, a read after the completion budget expired, and a
read that repair, reservation or source-repair provenance kept from the
authenticated retry. In auto-fix, a transient required-check read in completion's primary observation after a
merge or auto-merge mutation in this run, or recorded merge, auto-merge or unclassified
completion-mutation provenance, instead holds as `delivery_check_evidence_inconclusive`,
allowing the next auto-fix pass to reread PR status and reconcile the mutation. A read-only
PR status, required-check or merge-capability transport failure after a completion rebase
without a merge or auto-merge request also holds as `delivery_forge_observation_unavailable` (still
refusing the unchanged-publication retry). Transport failures at other
observation boundaries after a merge or auto-merge request still fail. The auto-fix base-tip comparison and repair-admission recheck of required checks is the exception: a read that persists through the provider's bounded retries holds as `delivery_check_evidence_inconclusive` with or without mutation provenance; no in-run observation retry follows, and the next auto-fix pass hands it back to completion.
A permanent required-check evidence read failure in auto-fix, including a
credential or permission refusal, also holds as
`delivery_check_evidence_inconclusive` before or after mutation; it admits
neither a repair agent nor a merge. Permanent forge-read refusals at other
boundaries still fail. `gh`'s
`error connecting to api.github.com` and `dial tcp …: connect: network is
unreachable` count as transport failures.

Changed task meaning, policy, candidate, review repairs, publication,
a live foreign owner, lease or a dirty checkout refuses reuse of the in-worker
continuation, blocks the task with the refusal as its diagnosis and preserves
the publication for explicit governed source repair. The agent cannot override
that refusal by requesting the same stale prefix. A foreign execution whose
record is still running cannot acquire that continuation. A finished run is
not refused only because it is no longer the active owner, provided its owner
probe confirms the recorded worker is gone. When the only fault is a transient
completion observation and the published candidate, policy and validation are
unchanged, final recovery requeues that publication under current policy. A
finished record whose owner probes alive or unverifiable keeps the refusal.
That requeue is not a candidate-changed escalation and does not ask an
operator to inspect the publication and admit source repair. It does not
grant merge authority. When that requeue is successfully applied — or the
host parks the requeue for a human instead — the run ends `held` as
`delivery_forge_observation_unavailable`, preserving the recorded recovery
disposition and without the failure handoff; a failed application of the
decision keeps the ordinary failed outcome. A changed or unauthenticated
candidate is never retried: final recovery records its `candidate-changed`
escalation for human inspection, and when the host applies that escalation the
run ends `held` the same way, with the escalation and candidate preserved and
no failure handoff. A changed policy requeues as a policy change; a
non-transient error and every other escalation keep their ordinary failures. Authenticating the tail for a merge continuation still requires this
process to own the live run, with no retry parent. No successful receipt is
rewritten and no replacement PR is created by the continuation.

### Answer the block decision of a held forge observation

A requeue refuses a run held as `delivery_forge_observation_unavailable`,
because the run did not stop as a failed delivery. So when final recovery parks
such a run and blocks its task, the block-triage decision offers no
**Done — requeue** answer. It offers a single **Keep blocked — resume the held
run** answer (`dismiss`), which applies nothing. The decision's human action
names the next step: once the forge answers, run `orbit job resume <run>`. That
command reads the pull request again at its published head and readmits the task
on the same candidate. The task readout's `resume_command` names the same
command. It appears only while that run is the task's newest delivery, is
stopped `held` on the forge observation, is an exact owner-local single-task
execution of the task and has no discard recorded since it started.

A block decision raised before this change can still show a requeue. Answering
it with a requeue, or with a rewrite that keeps the candidate, is refused
without writing anything. The refusal names `orbit job resume <run>` and the
explicit `orbit task requeue <task> --discard-candidate`. Discarding stays an
explicit operator choice. Escalations of other failures keep their
**Done — requeue** answer and its guarded requeue.

## Replay from the beginning

When checkpoint outputs are invalid or the run must start from step zero:

```sh
orbit job replay <run_id>
```

Replay runs in the foreground and exits nonzero unless the new run succeeds.
For `orbit run job` and `orbit job resume`, add `--wait` to wait for the terminal
outcome and exit nonzero unless it succeeds. A run that ends `held` exits nonzero
because delivery is still waiting on evidence or the forge.

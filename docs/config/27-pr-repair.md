---
type: context
summary: "How to configure automatic and manual pull-request repair: --auto-fix drains, the auto-fix crew pool, unwatched PRs and the dashboard Fix PR action."
created_date: 2026-12-10
reader: "an operator enabling pull-request auto-fix on a drain or repairing one pull request from the dashboard"
question: "how do I configure automatic and manual pull-request repair?"
---

# Pull-request repair

Enable automatic pull-request repair by passing `--auto-fix` to `orbit run auto` (or checking **Auto-fix PR blockers** in the dashboard) and setting `workflow.purpose_crews.auto_fix`, or repair one pull request manually with **Fix PR** on its task card. A crew is a named provider and model; see [Crews and crew selection](06-crews.md).

**On this page**

- [Let a drain repair its pull requests](#let-a-drain-repair-its-pull-requests)
- [Repair pull requests no run is watching](#repair-pull-requests-no-run-is-watching)
- [Fix one pull request from the dashboard](#fix-one-pull-request-from-the-dashboard)

<a id="pr-auto-fix-repairs"></a>

## Let a drain repair its pull requests

`orbit run auto --auto-fix` lets the drain repair pull requests when a required check
fails or the branch conflicts with its base: the pull requests its own runs opened, and
eligible earlier Orbit delivery pull requests no run is watching any more (see
[Repair pull requests no run is watching](#repair-pull-requests-no-run-is-watching)).
A drain is a run that takes ready tasks and delivers each in a child run, a delivery
leaf. Completion is the leaf's step that watches its pull request and merges it.

- `--auto-fix` is a per-invocation, default-off flag with no configuration key.
  Without it, nothing changes. The separate keeper key
  `workflow.standing_drain.auto_fix` (default `false`) grants the same repair authority
  to keeper-submitted drains.
- It authorizes repair only. Merging still needs `--complete`: a repaired pull request
  keeps its leaf's own completion, so a leaf without it is never merged by repair.
- The receipt and the persisted run input carry the chosen repair authority.

The dashboard's **Auto-fix PR blockers** checkbox starts the same owner drain with
`auto_fix: true`, covering the same pull requests, including eligible earlier deliveries
no run is watching. It is off by default, and independent of completion and of proposed-task
approval. It requires an operator session and is unavailable on pull replicas. It uses the
same watcher, crew pool and attempt ledger described below.

### Choose the auto-fix crew

The crew comes from the existing pool resolution, in this order:

1. `--allow-crew` restricts which crews the draw may pick, as for every activity in the
   run.
2. `workflow.purpose_crews.auto_fix` is the pool when it has an enabled member. Else
   `workflow.low_complexity_crews` is; see [purpose crew pools](16-crew-purposes.md#purpose-crew-pools).
3. An empty or wholly disabled low pool falls back to `workflow.default_crew`.

The pool is drawn once per run with its weights, disabled crews skipped and [provider usage limits](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit)
honoured, as in
[how an activity draws from a pool](21-crew-details.md#how-an-activity-draws-from-a-pool).
Conflict repairs under `--auto-fix` use this pool too, rather than the failure-recovery
or medium pool.

A pool none of whose crews the run may use stops auto-fix with a diagnostic, rather than
escalating to another pool. Auto-fix never changes a task's complexity or crew.

### How a repair runs

The PR watcher already used by `--complete` does the detecting. The existing recovery
activities, final validation and push do the repair.

- **Checks fail.** The watcher waits until all reported required checks conclude, then
  admits a repair. See [How the watcher reads checks](28-crew-recovery-details.md#how-the-watcher-reads-checks).
- **Another pull request already repairs the same failure.** The watcher waits for that
  repair instead of starting its own. See
  [Failures several pull requests share](#failures-several-pull-requests-share).
- **The branch conflicts.** PR conflict recovery rebases it onto the current base. Without
  `--complete`, the recovery runs only under the conflict repair the run recorded in the
  ledger for that head, and the run still never merges.
- **Budget.** Each pull request gets at most three repairs across all heads and runs. See
  [The attempt ledger](28-crew-recovery-details.md#the-attempt-ledger).
- **Publishing.** The repaired candidate passes required validation and is pushed only
  when the remote branch is still at the head the repair was admitted for. The watcher
  then checks the new head.
- **Record.** Orbit appends a dated `## Repair` entry to the task's execution summary for
  each repair commit: the run, the commit and the changed files. The earlier text stays as
  written. A claimed run's entry reaches the owner with its handoff. The entry lists every
  changed file. The squash message names up to 25 files per repair and counts the rest
  (`and N more`); the [commit-message standard](12-delivery.md#read-the-commit-message-standard)
  gives the rule.
- **Review.** A head the review gate already approved goes back through the pipeline's
  re-review round before it can merge.

What stops the watcher, and the rarer cases, are under [Auto-fix details](28-crew-recovery-details.md#auto-fix-details).

### Failures several pull requests share

A new dependency advisory or a yanked package breaks the same required check on every open
pull request at once. One repair is enough, so the first pull request admitted for it
leads and the others wait.

A pull request waits when all of these hold:

- another open pull request on the same base branch has an admitted repair whose run is
  still live;
- that repair was handed every required check this pull request fails, each with the same
  normalized diagnostic;
- neither pull request changed a file the diagnostic cites.

The wait records a `pr_auto_fix_shared_repair` entry in task history that names the
leading pull request, its task and its run. It starts no agent and spends none of the
three repairs. The required check stays red and the pull request stays unmergeable: the
hold never stands in for a passing check.

The wait ends in one of these ways:

- **The leading repair lands.** The base now holds the fix, so completion refreshes the
  waiting pull request onto it, as for any
  [base refresh](28-crew-recovery-details.md#refresh-a-pull-request-onto-its-base). Its
  required checks then run on the new head. If the head already contains the base, or the
  pull request's base update is spent, it is repaired instead.
- **The leading run ends without landing**, and the check still fails. One waiting pull
  request is admitted its own repair and leads; the rest wait for that one. A leading run
  without `--complete` ends this way once its pull request is mergeable, because nothing
  merged yet.
- **The completion deadline passes.** The run ends held as `delivery_base_checks_pending`.
  A later drain pass skips the task as `shared_repair` while the leading run is live, then
  hands it back.

These failures are never shared, and are handled as if no other pull request existed: one
that cites a file the pull request changed, one whose log names only the failed step, one
that only reports a job it waited on, and one read from check annotations instead of a log.

### A leaf that died after opening its pull request

A delivery leaf whose worker dies after it opened its pull request, and promoted its task
to `review`, does not leave that pull request unwatched. The owner drain's next pass
resumes that leaf from its checkpoints.

- That includes a leaf the host manager stopped: `held` with `operator_stopped`. Orbit
  knows it from the recorded exit or, when a reboot lost that record, from the worker's
  validated stop evidence.
- It resumes once. A resumed attempt that dies again is left to an operator.
- It resumes only when the drain holds the same `--complete` and `--auto-fix` grants the
  leaf was started with.
- Once its worker exits, a leaf held on `base_chase_exhausted` can resume with a fresh
  chase budget even when it is itself a resume. An interrupted retry still needs an operator.

The watcher then repairs the same pull request and head, under the run's retry lineage and
attempt ledger. The resumed run's crew comes from the leaf's own input, not the adopting
drain's `--allow-crew`. See
[adopting a dead leaf's pull request](../runbooks/RB-32-unwatched-delivery-prs.md#a-delivery-leaf-that-died-after-opening-its-pull-request).

## Repair pull requests no run is watching

An `--auto-fix` drain also repairs Orbit pull requests that no run is watching any more.
A task qualifies when its newest delivery leaf ended in one of these ways:

- `failed`, `timeout` or `interrupted`;
- `held`, because the host manager stopped it;
- `success` without `--complete`, which left its pull request in `review` with no run
  watching it (as a dashboard ship or `orbit run ship` does).

A leaf that succeeded without `--complete` is adopted only while the pull request still
carries the head that leaf published, or an Orbit-audited clean base refresh of it. Any
other head is listed as `publication_identity_changed` and left alone.

The task must also wait in `review`, or have been blocked or requeued by that leaf's own
delivery or final recovery. A task left `in-progress` behind a held successor qualifies
only as described in [Failures the base caused](#failures-the-base-caused).

### What each pass does

1. It reads the task's recorded pull request.
2. If the pull request conflicts with its base, or a required check failed on its head,
   it resumes the leaf at the last completion round it reached, with `auto_fix` granted.
   That round pins the head the leaf last published.
3. The watcher there admits the repair against the same attempt ledger and budget.
4. The auto-fix crew takes the task's [footprint locks](22-workflow-concurrency.md#let-tasks-overlap-on-a-file)
   before it edits, so no task whose `context_files` overlap runs at the same time.
5. It pushes to the same branch and leaves completion to merge.

The budget is three repairs per pull request. A repair that published no new head leaves
the head open to the next run's attempt while budget remains.

The resume keeps the leaf's own `completion`. So a repair never merges a pull request
whose leaf lacked `--complete`.

### What is never repaired

- operator holds;
- `no-auto-approve` tasks;
- a leaf started with `--complete`, under a drain without it;
- pull requests not opened by a delivery identity on the task's `orbit/<task>-` branch.

### See what was handed back

- Each hand-back is recorded in task history as `pr_auto_fix_out_of_run`.
- The same head and blocker can be handed back again while budget remains if each
  previous hand-back admitted an attempt. One that admitted none prevents a repeat,
  unless it only waited for [a shared repair](#failures-several-pull-requests-share).
  The repair budget also caps the number of blocker hand-backs per pull request.
- `orbit run readiness` lists live repairs, and the latest drain pass's skipped
  candidates, under `out_of_run_auto_fix`. A skipped one has `state: "skipped"`, with the
  PR, reason, detail and observation time. Blockers are null when a refusal preceded the
  forge read.
- `orbit run show <drain-run> --step adopt_orphans --json` exposes the persisted pass in
  `step_output`, including `auto_fix.skipped`.

See [a conflicting or red pull request no run is watching](../runbooks/RB-32-unwatched-delivery-prs.md#a-conflicting-or-red-pull-request-no-run-is-watching).

### Failures the base caused

A required check can fail on a pull request's head only because the same check failed
on its base branch at the time. The leaf records this as a base-red hold
(`pr_auto_fix_base_red`) or as a base-suspect diagnosis (`ci_base_suspect`). When the
recorded head is still the pull request's head, and every failed check is one the
record names (a base-red hold that names none covers the whole head), the pass handles
the pull request as follows:

- **How the base is judged.** The base counts as green when its required checks pass on
  the current tip. While the tip's checks have not finished, the newest commit whose
  checks did finish decides, among the 20 newest: it must be green and contain every base
  commit recorded red for this head. A commit whose required check was cancelled, skipped
  or never ran says nothing. A newer red commit, or one whose checks cannot be read, keeps
  the wait.
- **The base is still red.** A clean pull request waits: the pass skips the task as
  `base_red` and spends no repair. The same wait applies to a conflicting pull request
  behind a held successor (see below). A conflicting pull request with no held successor
  is repaired through the ledger at once, whatever the base reports, with the ordinary
  repair reason.
- **The base is green and the head already contains its tip.** The failure goes through
  the repair ledger. If the forge confirms containment during a refresh, the next pass
  uses that answer for the same head and tip.
- **The base is green and a clean pull request lacks the tip.** The pass merges the base into
  the branch through the same audited refresh delivery uses, so new checks start. This
  needs no agent and spends no repair. The refresh takes the current tip, and the pull
  request still owes its own required checks before a merge. Each head is refreshed at
  most once per base tip.
  The pass output, task history (`pr_inherited_refresh`) and the drain log record the
  seconds from the failure being recorded to the new checks (`seconds_to_new_checks`).
- **The base is green and the pull request conflicts behind a held successor.** The pass
  repairs it through the ledger as for any conflict, with `reason: inherited_base_cleared`.
  A conflict with no held successor never waits for the base, so its ledger repair keeps
  the ordinary reason.

A failed check that no record names is repaired as usual. A reclassification to a
candidate failure or an admitted repair on this pull request and head supersedes
earlier evidence of an inherited failure.

**Behind a held successor.** Sometimes the task was requeued and its newest delivery
held before it published, which leaves the task `in-progress` with nothing running. The
pass then acts through the newest delivery that opened the pull request, but only for a
failure the base caused, once the base is green. A clean pull request missing the tip is refreshed. A
conflicting one or a red one already containing the tip is repaired, provided the held delivery never took the task. Otherwise it
is skipped as `successor_bound`, because resume never takes over another run's claim.
Every other blocker is skipped as `held_successor`.

### Held deliveries a fresh read can clear

The same pass hands back a `review` task whose newest leaf ended `held`, with its pull
request open, on a delivery hold a fresh forge read can clear:

- `delivery_check_evidence_inconclusive`
- `delivery_runner_or_network`
- `delivery_completion_budget_expired`
- `delivery_evidence_stale`
- `delivery_requirements_unsatisfied`
- `delivery_base_checks_pending`
- `delivery_forge_observation_unavailable`
- `delivery_check_runs_absent`, under the condition below.

**`delivery_check_runs_absent`** is handed back once one of these holds:

- the published head reports a pending or passed required check;
- a head produced by an Orbit-audited clean base refresh of it does;
- the forge positively confirms the base branch configures no required status checks.
  Neither classic branch protection nor rulesets require checks.

Until then, the pass lists `delivery_check_runs_absent` under its code and spends no
hand-back. Missing or unreadable policy counts as unconfirmed.

**What the hand-back does.** The leaf reruns its completion step with a fresh completion
budget and `auto_fix` granted, under every rule above. A conflict or failed required check
is repaired through the ledger. Otherwise the hand-back spends no repair budget, and
records `hold_code` instead of a blocker.

**How often.** Such hand-backs wait 5 minutes after the leaf held. The wait doubles for
each earlier hand-back of the pull request for that code. They stop after 3 per pull
request, head and code. The pass then lists the task under `auto_fix.skipped`, with the
hold code as its `reason`.

- A task that a `completion.hold` rule keeps in review is skipped as `completion_held`.
- A `delivery_repair_dispatched` hold left by an unsuccessful check repair (`pr_auto_fix_check_repair:`) is handed back through the repair ledger while a blocker remains, or to completion once the published head reports green required checks ([details](30-validation-holds.md#delivery_repair_dispatched)).
- A `base_chase_exhausted` hold is reported as skipped under that reason, even when its message carries an `auto_fix_stopped:` diagnostic. The pass never hands it back to completion. Its leaf continues only by orphan adoption (above) or an explicit `orbit job resume <run_id>`.
- An auto-fix stop (`auto_fix_stopped:`) that no code above covers, other than `base_chase_exhausted`, is handed back to completion once required checks are green.
- Other holds keep their own next step.
- The held leaf still counts as `held` in run history.

## Fix one pull request from the dashboard

The dashboard's **Fix PR** action on a `review` task starts the same repair for that one
task, without a drain (`POST /api/tasks/<task>/auto-fix`). It runs the drain pass's checks
and start: the same attempt ledger and budget, footprint locks and
`pr_auto_fix_out_of_run` record.

- It needs an operator session, governed as `auto_drain.auto_fix`.
- It grants repair only. The resumed leaf keeps its own `completion`.
- A leaf started with `--complete` is resumed only when the session also holds completion
  authority (`auto_drain.complete`).

### When the button is enabled

The button shows only when the task records a pull request. It is enabled only when one of
these holds:

- that pull request conflicts with its base;
- a required check failed on its head;
- the task's newest leaf is held on a hold the drain hands back. Fix PR skips the drain's
  backoff, not its ceiling.

Otherwise it is disabled, with the reason in its title. A refused start answers `409` with
code `task_auto_fix_<reason>`, using the drain's reasons plus the single-task ones.
Nothing starts. See the
[runbook](../runbooks/RB-32-unwatched-delivery-prs.md#a-conflicting-or-red-pull-request-no-run-is-watching)
for the reasons.

### Watch a delivery that did not merge

Like a drain pass, Fix PR hands back a delivery that succeeded without `--complete`
and left its pull request in review, as a dashboard ship or `orbit run ship` does. The
difference is the head check: a drain pass adopts such a delivery only while the pull
request still carries the leaf's published head or an Orbit-audited clean base refresh
of it (else `publication_identity_changed`), whereas Fix PR takes the head as it is.

Such a delivery's own run ends at once. So a detached `task_pr_watch_pipeline` watches the
pull request's checks for up to an hour.

- It records one `landing_checks_observed` history entry on the task. Its `state` is
  `passed`, `failed`, `conflicting`, `blocked` or `pending`.
- For `failed`, the entry lists the failed checks, and the owner landing's
  `classification` of them.
- It retries authenticated transient CI failures through the bounded
  [infrastructure policy](28-crew-recovery-details.md#the-infrastructure-rerun-reservation), then resumes observing
  the checks.
- It never merges or repairs.
- The task detail shows the newest entry beside Fix PR.


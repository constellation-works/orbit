# Automation: built-in recovery routines and GitHub evidence sweeps

## Contents

- [Built in: final recovery of blocked tasks](#built-in-final-recovery-of-blocked-tasks)
  - [What a block gets: mechanical steps, a recheck, then a decision card](#what-a-block-gets-mechanical-steps-a-recheck-then-a-decision-card)
- [Built in: re-checking tasks held for a red base](#built-in-re-checking-tasks-held-for-a-red-base)
- [Built in: Linux evidence for held reviews](#built-in-linux-evidence-for-held-reviews)
- [GitHub evidence sweeps](#github-evidence-sweeps)

## Built in: final recovery of blocked tasks

Not a routine; needs no enablement. On the workspace owner, every clock sweep
looks at tasks left `blocked` by a failed, timed-out or interrupted run, a
failed gate or auto run, or a failed claim settlement, and dispatches one
`blocked_task_recovery_pipeline` run per block, at most two at a time. The
`final_recovery` agent proposes `complete_no_diff`, `reject`, `archive`,
`requeue` or `escalate`; Orbit's deterministic applier acts on it.

Each decision is a task comment with the run id. An escalation names the failed
run's worktree and changed paths when it still exists, since unfinished work
stays there. Every task show prints the last one: local and routed
`orbit task show` text (`Final Recovery:`), `orbit.task.show`, and the dashboard
task detail (`final_recovery`, with `run_id`, `decision`, `outcome` and `at`). A
task list does not. `orbit doctor` lists tasks still blocked after one in its
`blocked-task-recovery` row.

It leaves a block alone when anyone other than Orbit's automation has commented,
changed status or attached an artifact since the block, when the block already
has a decision, or when it is older than 72 hours. A field-only edit
(description, plan, selectors) records no actor, so any such edit after the
block also leaves it to a human; `orbit doctor` names those tasks. It never runs
on a follower or inside a claimed worker.

The crew comes from `workflow.purpose_crews.final_recovery`. Setting it to `[]`
opts out, which also turns off final recovery inside the delivery pipelines.

A `requeue` decision can include an `after` condition to keep the task in the
backlog until an observed condition clears: `task: <id>` waits for that blocked
dependency to reach `done`, `base_green` waits for required checks on the base
branch to pass, and `provider: <name>` waits until no provider hold or live
gating usage limit holds that provider (a hold or outage lifts when it ends,
whereas a live usage limit clears on its reset or a below-limit reading).

While it stands, `orbit attention` reports the task as `final_recovery_wait`
with the condition, reason and expiry. `workflow.final_recovery_wait_hours`
sets how long the wait can stand before Orbit turns it into a decision request;
it defaults to `24` hours and accepts `1`–`720`.

### What a block gets: mechanical steps, a recheck, then a decision card

Final recovery is the single decider for a blocked task; there is no separate
triage pass. Before escalating it runs bounded mechanical steps, each at most
once per head or run and recorded in task history:

- `resume_run` resumes the failed run from its checkpoints (once per run);
- `rerun_ci` re-requests the failed required checks of the task's pull request
  (once per head);
- `requeue` moves the task to `backlog`, counting against the bound of 2
  requeues per 24 hours shared by every requeue, resume and CI rerun. Past the
  bound, or when the count cannot be read, it is refused and the task stays
  blocked;
- `complete_no_diff` closes a task whose work is already on the base;
- `friction_reported` links or files the friction record for an Orbit defect
  with no supported recovery and leaves the task blocked.

A refused step escalates with comment `<step> refused: <why>`.

The backstop tick also runs a deterministic, agent-free recheck. It settles a
blocked task whose pull request merged outside Orbit (task follows the merge to
`done`), whose failing required checks were recorded as inherited from the base
and now pass (back to `backlog`), whose infrastructure block cleared, or whose delivery automation attempt was
superseded by a retry or settled receipt (archived), and records why in a `blocked_task_rechecked` history entry.

What that leaves, final recovery escalates or decides:

- **`escalate`** names the diagnosis and the one human action. The task stays
  blocked; its dashboard card shows the summary and that action. The required
  `act` field is `reversible` for an Orbit operation the workspace seat can
  perform under an existing right, or `authority` for an act outside Orbit,
  such as changing credentials, a host or billing.
- **`decide`** opens a decision request for a scope or requirements choice: a
  short summary, two or three options and a recommendation. Each option has a
  summary, a consequence, an optional field rewrite (`description`,
  `acceptance_criteria`) and an optional action (`requeue`, `re_pilot`,
  `change_crew`, `split`, `reject`, `archive`). An option with neither rewrite
  nor action, or with an unknown action, is refused.

A human answers from a dashboard with an operator session, `orbit decision
answer` or the decision channel. In one operation the answer records a comment naming option and note,
applies the rewrite, runs the action, moves the task out of `blocked` and closes
the request. An answer attributed to an agent or other automation is refused.

A proposed task held by pilot warnings gets the same card from pilot-warning
triage (approve, re-pilot or rewrite), started from the dashboard's Triage
action; that triager only proposes and never approves, promotes or edits the
task.

The seeded `blocked-task-triage` routine and its `block_escalated` trigger are
retired. `orbit workspace sync` removes an unedited copy; an existing
`blocked-task-triage-*` routine file loads inert and is reported retired.
`orbit.task.block_triage` (`orbit tool run orbit.task.block_triage`, or MCP with
`--toolset task-triage`) now serves pilot-warning triage only; `subject="block"`
is refused with a message naming final recovery. Old `blocked_task_triaged`
history entries still render.

## Built in: re-checking tasks held for a red base

No enablement either. A task whose required command fails on its base exactly
as on the candidate waits in the backlog under a red-base hold, unless it fails
only tests that also fail on the base: then the candidate proceeds and the run,
task and PR record the known-red tests. A before-PR or before-landing review
settles the same way for a reviewer's red-base claim the host confirms. Every
clock sweep on the owner judges those holds from cached base results only.

When a held base ref has moved to an unchecked tip, or a `base_green`
final-recovery wait needs a fresh cached result, the sweep dispatches one
`baseline_hold_refresh_pipeline` run, at most one per workspace at a time.

For a red-base hold, the pipeline executes the held command on the new tip and
records its verdict. It also refreshes cached base checks for `base_green` waits.

A red-base hold lifts only when its command passes; a final-recovery requeue
resumes admission once the required checks pass. The sweep never runs the
command itself, so a long check never makes later ticks report `lock_busy`.

The same sweep files one `baseline-red-repair` task per red base failure (a
command and the tests it fails on the base) at complexity `medium`, and links
each later task held for the same failures to it, so the red base has an owner
without anyone reading worker logs. Its crew is
`workflow.purpose_crews.baseline_red_repair` when set, else the `medium`
complexity pool. It never runs on a follower or inside a claimed worker.

## Built in: Linux evidence for held reviews

No enablement either. On a Linux owner, every clock sweep looks for tasks held
only for `codeql` or Linux `host_sandbox_test` (CodeQL cannot run on macOS;
Linux agent lanes cannot nest Bubblewrap). Before-landing holds (Linux sandbox
tests, or CodeQL lacking a hosted check) qualify. The hold must be current.

The CodeQL path runs only `scripts/codeql-rust-local.sh` with optional
`--ram <mib>`/`--toolchain <version>` and exactly one query selector; the
host-sandbox path admits only matching `cargo test` forms or an exact
`workflow.required_validation_commands` entry.

Download the script from
<https://raw.githubusercontent.com/constellation-works/orbit/v0.54.0/scripts/codeql-rust-local.sh>
to `scripts/codeql-rust-local.sh` in the workspace and make it executable
(`chmod +x scripts/codeql-rust-local.sh`, committed as mode 100755): the
fulfilment executes that path directly, so a copy without the executable bit
cannot run. Its default extractor toolchain is Rust 1.99.0 plus rust-src,
confirmed for CodeQL 2.27.5.

The script exits 1 with `missing CodeQL configuration` unless the checkout holds
`.github/codeql/codeql-config.yml`, and the fulfilment runs the held commit's
checkout, so commit that file with the script; a copy only on the owner machine
does not count. A minimal compatible file:

```yaml
name: orbit-codeql
paths-ignore:
  - "**/tests/**"
  - ".orbit/**"
  - "**/target/**"
```

Keep `paths-ignore` one top-level block list (a flow list is refused) containing
`.orbit/**` and `**/target/**`.

Per such task the sweep dispatches one `review_evidence_fulfilment_pipeline`
run; unadmitted commands never run. It runs each admitted command at the held
commit and attaches the result for a fresh review. Ordinary unsuccessful runs
attach only logs with a typed reason; the hold stays.

Findings: a run reporting CodeQL findings ends `fulfilled: false`
(`findings_reported`), accepts no result; attaches
`review-evidence-findings.json` with the logs. Every `findings_reported`
refusal requeues the task to repair the kept candidate; mixed refusals attach
findings while the hold stays.
Each run needs `min_free_mib` free (30 GiB by default; override in a workspace
copy of the job) and is audited as `review.evidence_fulfilment`.

It never runs on a follower, inside a claimed worker, or on another platform.
See
[owner fulfilment](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-04-codeql-local.md#fulfil-codeql-evidence-as-the-owner).

The next run queues a fresh review. It settles the held certificate without a
reviewer only for an unchanged candidate and base tree, an evidence-only hold
and no repair commits; a follower claim still runs its implementer first.

## GitHub evidence sweeps

Two optional routines, alternatives to agent-authored recurring reviews. They
collect bounded evidence on the host and deterministically file tasks; they
launch no repair agents and do not ship the tasks they create.

```bash
orbit job show ci_failure_sweep_pipeline
orbit run job ci_failure_sweep_pipeline --input integration_branch=<branch> --input max_tasks=5
orbit job show dependabot_alert_sweep_pipeline
orbit run job dependabot_alert_sweep_pipeline --input max_tasks=10
# Override the configured floor for one run:
orbit run job dependabot_alert_sweep_pipeline --input min_severity=high --input max_tasks=10
```

These commands create and pilot proposed tasks; they are not dry runs. The CI
job promotes only tasks whose pilot applied non-empty canonical selectors and
reported no duplicate, already-landed, conflict or warning finding. Pilot
failures and stale/no-diff findings stay proposed, so an active auto-drain
cannot claim them.

Invoking this named job, or enabling its shipped inert routine, is explicit
promotion authorization; the filing activity and a standalone
`task_pilot_pipeline` run carry none. Set the CI integration branch explicitly
when it differs from GitHub's default branch. CI defaults bound investigation to
six runs and filing to five tasks. The security job defaults to `moderate` and
above for Dependabot/code-scanning findings; the floor is fixed.

`--input min_severity=high` (`low`, `moderate`, `high` or `critical`) overrides
it for that run only. `security_alert_sweep.min_severity` is an ordinary
unknown setting.
Secret-scanning findings are always considered regardless of the floor;
dependency alerts with an open Dependabot PR are skipped by default. Its catalog
exposes per-source collection caps.

The file step records the effective `min_severity`, `min_severity_source`
(`input` or `built-in`; runs recorded before the fixed floor may name
`workspace` or `global`) and `excluded_below_min_severity`.
`orbit run show <RUN_ID>` summarizes the filed count, floor and source, and the
excluded alert count and numbers, also for a successful sweep.

A CodeQL alert whose rule the owner host's installed CodeQL bundle lacks (or any
CodeQL alert when no `codeql` answers on the validation PATH) is filed depending
on one proposed `CodeQL bundle <version> needed on <host>` prerequisite, with an
open drift friction record that attention lists; install the bundle on that host
and mark the prerequisite done to release the repairs. Never copy secret values
into task prose or logs.

A missing GitHub client, authentication or API permission is a capability gap,
not evidence of a clean repository; read the collect/file step outcomes. CI
filing honors operator `covered_by` relations and timed archive/reject
suppression of the same evidenced cause (a fixed 6 hours; see
[recovery](../../orbit-orchestrate/references/recovery-ci-findings.md)). Equal
normalized failing-test signatures consolidate across jobs, retaining every job.

A job whose log has a line starting with an entry of
`workflow.ci_infrastructure_signatures` is listed under `infrastructure`, not
filed; on a pull request it gets a CI rerun rather than a repair agent. The
sweep reruns nothing, so a failed landing-branch run stays red until a rerun or
a newer push.

That rerun is bounded by
[CI infrastructure reruns](configuration-recovery.md#ci-infrastructure-reruns):
`workflow.ci_infrastructure_retry.max_attempts` (default `3`, `0`..`10`; `0`
disables the recovery) caps reruns per pull-request head, and
`workflow.ci_infrastructure_retry.backoff_seconds` (default `60`, `1`..`3600`
seconds) sets the initial delay before doubling waits. Reading the sweep output
or this policy grants no repair or merge authority.

Otherwise filing first reuses a still-open `ci-failure:<key>` owner, then
follows a rejected exact-key task's inbound `Supersedes` relation to its
covering owner, preferring a still-open owner, then the lowest task ID if
several supersede the source. Any inbound relation suppresses the legacy comment
reader, even when its superseder is terminal; a terminal superseder does not
fall through to a legacy comment. Covering-task comments are read only when no
inbound `Supersedes` relation exists.

Filing then tries a high-confidence material match (generated
workflow/job/step labels, or a specific error with the failing command or the
same run and job). That is not fuzzy title similarity: a shared workflow, a
generic npx/cargo exit or the same affected file is not enough, and completion
alone does not suppress a later recurrence.

Completed owners can cover an exact pre-fix observation only after the bounded
structured reassessment in
[workflows-ci-reassessment.md](../../orbit-orchestrate/references/workflows-ci-reassessment.md#completed-ci-repair-reassessment).
Coverage keeps source and validation references on the existing owner and
creates no new pilot candidate. Missing or contradictory proof is explicitly
unresolved. Discovery, filing and dedupe-lookup errors must stay visible and
retryable.

A previous done repair is evidence to inspect, not blanket dedupe: an old failed
release already fixed on the current integration branch stays proposed as
already-landed, while a distinct defect still reproducing at the current
revision stays eligible. Choose these routines independently of how you
dispatch; admission to backlog does not authorize implementation or completion.

---
type: context
summary: "Which crews take over after a provider or a run fails: provider failure holds, final recovery and PR auto-fix, with the keys that set their crews."
created_date: 2026-11-27
reader: "an operator whose task waits after a provider failed, or who sets the crews that recover failed runs"
question: "when a provider or a run fails, which crew takes over, and what can I set?"
---

# Crew routing for failure and recovery

When a provider fails a run, Orbit holds the task off the crews that failed and lets
another crew take it. When the work itself fails, final recovery and PR auto-fix take over,
each with a crew drawn from a pool you can set.

**On this page**

- [What happens when a provider fails a run](#what-happens-when-a-provider-fails-a-run)
- [Run a held task sooner](#run-a-held-task-sooner)
- [When a login fails on this host](#when-a-login-fails-on-this-host)
- [When the task-pilot routine waits for a provider](#when-the-task-pilot-routine-waits-for-a-provider)
- [Provider failures on a pull drain](#provider-failures-on-a-pull-drain)
- [When an account cannot use a model](#when-an-account-cannot-use-a-model)
- [What a usage-limit failure records on this host](#what-a-usage-limit-failure-records-on-this-host)
- [Choose the final-recovery crews](#choose-the-final-recovery-crews)
- [What a final-recovery resume carries](#what-a-final-recovery-resume-carries)
- [When final recovery keeps a task blocked](#when-final-recovery-keeps-a-task-blocked)
- [Let a drain repair its pull requests](#let-a-drain-repair-its-pull-requests)
- [Repair pull requests no run is watching](#repair-pull-requests-no-run-is-watching)
- [Fix one pull request from the dashboard](#fix-one-pull-request-from-the-dashboard)
- [Details](#details)

<a id="provider-failure-holds"></a>

## What happens when a provider fails a run

A local run can fail because of its provider rather than the work. The model was at
capacity, the login failed, the account hit a usage limit, or the provider refused the
content. Orbit then puts a provider failure hold on the task. The task goes back to the
backlog, the crews that failed are kept out for a while, and another crew may take it.

A crew is a named provider and model; see [Crews and crew selection](06-crews.md). A hold
excludes crews from the draw that picks a task's crew.

**How Orbit knows.** The step error carries a typed marker followed by `provider=<name>`.
Only the failing provider CLI's own stderr, terminal error or failure frames set a marker.
The agent's transcript, tool output and Orbit envelopes never do. An agent reporting a
GitHub rate limit is not a provider limit.

### The four kinds of provider failure

| Marker | What happened | Crews excluded | First backoff |
|---|---|---|---|
| `[provider_capacity]` | The selected model was at capacity | The run's crew, or the failing account's crews. See [Which crews a hold excludes](#which-crews-a-hold-excludes) | 15 min |
| `[provider_unavailable]` | The provider is unusable on this host, such as after failed authentication | As for capacity, on this host only | 30 min |
| `[provider_refusal]` | Content policy refused the task | Every crew of the provider, which would refuse the same content again | 24 h |
| `[provider_limit]` | The account hit a usage limit. See [Usage-limit messages Orbit recognizes](#usage-limit-messages-orbit-recognizes) | The failing account's crews on that provider, narrowed by model | Until the reported reset. See [How long a hold lasts](#how-long-a-hold-lasts) |

A refusal is one of these:

- a Codex content-filter `error` or `turn.failed` frame (`This content was flagged for
  possible …`);
- a Claude `result` with `stop_reason: "refusal"`.

### Which crews a hold excludes

A provider account is the provider's default login, which every crew without
[`env`](19-crew-accounts.md#per-crew-credentials-env) shares. A crew that sets `env` is an account
of its own.

**Capacity and unavailability.**

- When the failing step ran with the run crew's provider and account, the hold excludes
  the run's crew and its [family](#a-hold-covers-a-crews-effort-variants), not the
  account's other crews.
- When the failing step's provider or account differs from the run crew's, the hold
  excludes the failing provider's crews that use the failing account. A named account
  selects that crew. The default login selects the provider's crews without `env`.
- When no crews match the failing account, the run's crew is excluded instead.

**Usage limit.** The hold excludes the failing account's crews on that provider,
independently of the rules above. When the limit names a model and at least one of those
crews runs a model containing that name, ignoring case, only those crews are excluded.
Otherwise all of them are.

**Refusal.** A refusal is the provider's content policy, so it still excludes every crew
of the provider, whatever the account.

### Which account failed

When the failing crew sets `env`, the marker carries `account=<crew>` after the provider,
such as `[provider_limit] provider=claude account=opus-credits …`. That crew is its own
account.

A capacity, unavailability or limit failure without `account`, including older markers,
is for the provider's default login. Provider labels are parsed first, so an alias is the
same provider.

A stored hold keeps the crews it named. Its note carries `account` when the hold is a crew
account's.

### A hold covers a crew's effort variants

A hold matches each crew it names by family. The family is the crew and every
[`<crew>@<effort>` reference](17-crew-effort.md#name-the-effort-with-the-crew) to it, which
share its model and account. The rules above still select which crews a hold names, and
its note lists them as selected.

- Naming `opus` also keeps `opus@medium` and `opus@high` out of the draw.
- A capacity or unavailability hold after a run as `opus@medium` keeps `opus` and its
  other effort references out too.
- Crews carried from an earlier hold keep their machine scope and match by family the
  same way.
- A pull drain's crew window matches its exclusions, backoffs and runnable crews by family
  as well.

### How long a hold lasts

- **Capacity, unavailability and refusal.** The first backoff in
  [the table](#the-four-kinds-of-provider-failure) doubles for each other hold the task
  got in the last 24 hours, up to 24 hours.
- **Usage limit with a readable reset.** The hold lasts until the provider's reset,
  clamped to between 5 minutes and 7 days after the failure, unless a newer usage reading
  on this host ends its exclusions sooner.
- **Usage limit with no readable reset.** The hold starts at 30 minutes. It doubles for
  each earlier usage-limit hold on that provider account in the last 24 hours, up to 6
  hours. This is the default hold backoff.
- **Usage limit cleared by a newer reading.** On a host where a newer gating reading below
  100% of the same provider account is stored after the hold was placed (with no live
  exhausted window covering those crews), the usage-limit hold no longer excludes the
  crews that reading covers, without changing the task's status. A reading at 100%, of
  another account, not covering the limited model, or older than the failure changes
  nothing. Capacity, unavailability and refusal holds are unaffected.
- **Earlier holds.** Crews an earlier, still-standing hold excluded stay excluded, each on
  the machines it was excluded on.

The hold ends at its `not_before` time, at any later status change of the task, or — for a
usage-limit hold on a host with a newer covering reading below 100% — once that reading
releases its excluded crews. The next run resumes the committed candidate.

### What the run records

The owner is the host that holds a workspace's tasks. An owner-local run stopped by one
of the four markers ends `held`. Its diagnostic code is
`provider_capacity`, `provider_limit`, `provider_unavailable` or `provider_refusal`.

- `orbit run history` shows the hold.
- Reliability counts it under held rather than failed.
- The gate and auto parents pass their success guards without echoing a failure.
- Incidents retains a provider deferral record.
- A routine fire backed by a held run keeps the `succeeded` fire status. Its underlying
  run still reads `held`.

### What happens to the candidate and the task

The candidate is the change the run produced. Step recovery and final recovery skip
these failures. On the PR pipeline the handoff returns `held_provider_failure`:

1. It commits the candidate on the run's branch.
2. It publishes no branch and opens no `[BLOCKED]` PR.
3. It pushes the candidate to `refs/orbit/candidates/<task>/<run>` on `origin`, so a
   claim on another host can continue it. A task comment says when that push failed.

Run finalization moves the task to `backlog` under a `provider_failure_hold` history
event. Its note carries the class, provider, excluded crews, `not_before` and run.

A `[provider_unavailable]` hold also names the host's `machine`. A failed login is that
host's, so its crews are excluded only there. Crews a still-standing capacity, limit or
refusal hold excluded stay excluded on every machine (`carried_crews`). A hold stored
without a `machine` excludes its crews everywhere, as before.

A claimed leaf on a follower that ends with `[provider_refusal]` releases its claim as a
`provider` failure. The owner records the same hold from its own crews, naming the leaf
run. (A follower is another host that pulls tasks from the owner; a task it takes is a
claimed leaf.)

### Which crew runs the task during the hold

Until `not_before`, the crew is drawn from crews the hold does not exclude, in this order:

1. the task's own crew or pool;
2. the other enabled members of its purpose or type pool, when the assignment came from
   one;
3. its complexity pool;
4. `default_crew`.

`crew_selection.source` names the hold. With no crew left, the local drain defers the
task, and `orbit run readiness --json` reports `reason: "provider_backoff"` with the
release time. A hold that excludes nothing, because the failed run resolved no crew, still
defers until `not_before`.

**On a follower.** A follower's pull is not given a held task it would run as an excluded
crew: its own crew, or the follower's default for a task naming none. The pull receipt's
`deferred_conflicts` names the hold.

An unavailable hold placed on another host excludes from that follower only the crews it
carries from an earlier standing capacity, limit or refusal hold (`carried_crews`). Those
stay excluded on every machine.

**A usage-limit hold on a crew you named.** A crew you named has `crew_source` `explicit`,
or a legacy pin. Its hold follows
[`workflow.provider_limit_explicit_crews`](20-provider-limits.md#what-waits-and-what-is-drawn-again).
Under `wait`, the task waits with `provider_backoff` instead of being redirected. Under
`pool`, it draws as above.

### Usage-limit messages Orbit recognizes

| Provider | Text that marks a usage limit |
|---|---|
| Antigravity | `Individual quota reached … Resets in 1h37m37s` |
| Gemini | `TerminalQuotaError` |
| Codex | `You've hit your usage limit … try again at <time>`, as an `error` and `turn.failed` pair |
| Claude | A `result` with `is_error: true` starting `You've hit your` or `You've reached your`, or a `rate_limit_event` with status `rejected` |
| grok | `Too Many Requests (429)` |
| Grok Build | `API error (status 402 Payment Required): Grok Build usage balance exhausted`. It names no reset time, so it takes the default hold backoff |
| Muse | `Subscription quota exhausted … resets at <RFC 3339 time>`. An absent reset takes the default hold backoff |

The marker then carries `model=<model>`, `window=<window>` and `resets_at=<RFC 3339
time>`. A relative reset is read from the failure time. A Codex `try again at` time is
local to the host.

## Run a held task sooner

- An explicit run-input `crew` ignores the hold.
- Any later status change ends the hold.
- Step-by-step operator steps are in the runbook:
  [a task held after a provider failure](../runbooks/RB-30-environment-and-provider-holds.md#a-task-held-after-a-provider-failure).

## When a login fails on this host

A local run that fails `[provider_unavailable]` also records a host outage. Every crew
sharing the failing provider account gets one row, per provider and crew, in the global
store (`~/.orbit/orbit.db`, table `provider_crew_outages`). The row lasts until the hold's
own backoff ends. A longer outage of the crew already on record is kept.

Until then, this host's local admission draws no task onto any of those crews. That
covers every crew of the account, not only the held one, whatever became of the held task.

- A task whose own crew, complexity pool or default leaves another account's crew draws
  it.
- The rest wait with `provider_backoff`.
- A crew of the same name on another provider is not covered.
- The record is advisory. A failure to record it logs a warning, and the task is still
  held.
- Followers and their pull drains are not affected. Their own crew window handles their
  own logins.

Operator steps: [stuck job runs](../runbooks/RB-30-environment-and-provider-holds.md#a-task-held-after-a-provider-failure).

## When the task-pilot routine waits for a provider

The task pilot is the agent run that reviews new tasks before work starts. The task-pilot
routine honours a host provider failure hold. While a recent login or capacity failure
covers every crew the pilot would draw, the routine withholds the dispatch and does not
start `task_pilot_pipeline`.

- **Login failure.** A `provider_unavailable` failure from the last 30 minutes.
- **Capacity.** A `provider_capacity` failure from the last 15 minutes.
- **Not held for.** `provider_limit` and `provider_refusal` do not withhold the routine.

The withhold reason starts with `provider_hold:`. It names the provider or crew, when the
backoff ends, the failing run, and the crews skipped.

When any drawable crew remains, the routine still dispatches. The draw skips the held
crews and names the hold in the draw's source. The next tick after the hold lifts
dispatches again with no operator action, once the routine's own debounce has passed.

Another host's failure does not hold this one. Step-failure and PR conflict recovery share
that draw, so they skip a held crew the same way. The withhold itself applies only to the
task-pilot routine. How the routine reads failures, and what clears them, is under
[The task-pilot routine's hold](#the-task-pilot-routines-hold).

## Provider failures on a pull drain

A pull drain runs on a follower and takes claimed leaves from the owner.

| Failure | What the follower does |
|---|---|
| Authentication | Releases the claim and excludes every crew of that provider account, aliases included. See [Authentication on a pull drain](#authentication-on-a-pull-drain) |
| Capacity | Excludes only the leaf's crew and its `@<effort>` references for a backoff, since another model may have room. See [Capacity on a pull drain](#capacity-on-a-pull-drain) |
| Usage limit | Releases the claim with failure class `provider` and `provider_limit: true`. See [Usage limits on a pull drain](#usage-limits-on-a-pull-drain) |
| Refusal | Releases the claim as a `provider` failure. The owner records the hold from its own crews, naming the leaf run |

### Authentication on a pull drain

The exclusion covers the leaf's crew alone when it sets
[`env`](19-crew-accounts.md#per-crew-credentials-env). Otherwise it covers every crew of the
provider without `env`. A declared
[`auth_probe`](08-providers.md#re-admit-a-provider-after-an-authentication-failure) can re-admit them
in the same window.

### Capacity on a pull drain

- The backoff is 10 minutes from when the leaf ended.
- It doubles with each further capacity failure of that crew in the window, up to an hour.
- The exclusion carries `until`. The crew is runnable again in the same window once it
  passes.
- While it holds the owner's before-PR or before-landing review crew, the drain requests
  nothing. Its `Requests held:` line names the review's timing and when the backoff lifts.

### Usage limits on a pull drain

The release does not count against the task's release budget, and excludes no crew
itself. The follower's own limit record excludes the provider's crews until the reading
lapses.

## When an account cannot use a model

When Muse's failed implementation terminal says the requested model is inaccessible, the
run fails with the provider's diagnostic. Claimed leaves retain that diagnostic on the
executing follower.

### On the owner

On automatic implementation draws, owner-local admission excludes that model across tasks
on the same host and provider account. Its evidence is its own implementation runs in the
last 12 hours, net of a newer verified success of the model on the same account.

- It reopens a stored pool assignment when needed, and draws from the remaining eligible
  members using the configured weights.
- Explicit run crews and task pins keep their normal routing.
- If no eligible members remain, readiness reports `provider_model_access_hold` and names
  the model.
- The exclusion lapses after 12 hours.
- It clears earlier with an eligible crew, a different host or provider account with
  access, or a newer verified successful invocation of that model in the same context.

### On a pull-drain follower

A later claim of the same task reads the evidence of that follower's own claimed leaves of
the task from the last 12 hours. A newer verified success of the model on the same account
cancels it.

- An automatic snapshot assignment can be re-drawn under any `workflow.crew_selection`.
- The follower excludes every crew on a refused model and account.
- For a `type:` assignment whose model was refused, the follower draws from the named
  type pool. It applies that pool's host eligibility, provider holds, usage limits and run
  allowlist.
- When no eligible crew remains, the leaf fails at crew resolution, before any provider
  runs. The typed `provider_model_access_hold` error names the model.
- An explicit or legacy snapshot crew, and a run-input `crew`, keep their crew.

Evidence stays where it was found. The owner's runs, another follower's leaves and
evidence from another provider account never exclude a model on that follower. The
follower's leaves never exclude one from owner-local admission.

## What a usage-limit failure records on this host

A usage-limit failure records an observation in the global store (`~/.orbit/orbit.db`,
table `provider_limit_observations`). There is one row per provider, model and window,
with the reset, run, crew and provider text.

- A run of a crew that sets [`env`](19-crew-accounts.md#per-crew-credentials-env) records under
  that crew account instead, in table `provider_account_limit_observations`. That table
  has one row per provider, account, model and window. Such rows never replace or gate the
  default login's.
- A newer observation replaces the row. An older one never does.
- Recording is advisory. A failure to record logs a warning, and the run is still typed
  and held.

After every Codex, Claude, Muse, Grok or Antigravity run, successful or not, the host also
records the provider's own reading of each window, with source `event`. A reading holds
the percent used (it can exceed 100), the window length when known, and the reset. How
each provider is read is under [How each provider's usage is read](#how-each-providers-usage-is-read).

<a id="final-recovery-pool"></a>

## Choose the final-recovery crews

Final recovery runs when a task fails after step-failure recovery is exhausted. Its crew
evaluates the failure and attempts a final typed decision and fix.
`workflow.purpose_crews.final_recovery` is the final-recovery
[purpose pool](16-crew-purposes.md#purpose-crew-pools). The `final_recovery` activity draws one
crew from that weighted pool, once per run.

```toml
[workflow.purpose_crews]
final_recovery = ["sol:100", "opus:20"]
```

| Value | Effect |
|---|---|
| Unset | `["sol:100", "opus:20"]`, filtered to crews defined in `[crews.*]`. With neither defined, the pool is empty and final recovery is off, without a validation error |
| Explicit | Standard pool grammar, `crew[@effort]` or `crew[@effort]:weight`. Every named crew must exist in `[crews.*]` |
| `[]` | Disables final recovery |

### Which members the draw skips

1. The activity filters out disabled crews and applies the run's crew allowlist.
2. While another member is left, it skips crews at one of this host's provider limits,
   and crews under a provider failure hold, as the other purpose draws do.
3. When every member is limited or held, it draws from all of them. The draw's source
   names the limit or hold.
4. With usage pressure enabled, the members it keeps weigh by
   [usage pressure](20-provider-limits.md#usage-pressure-draws).

## What a final-recovery resume carries

Final recovery keeps task-write tools closed. A repair that will `resume` may hand back
evidence beside its typed decision, and the resume carries the failure to the next run.

### Hand back evidence with a resume

The repair can return an optional `repair_evidence` object:

- `execution_summary`, up to 65536 characters;
- `task_artifacts`, as `[{path, source_path}]`, up to 32 files, each at most 1 MiB.

Sources must be regular files under the assigned worktree's `.orbit/tmp/`. Names must be
unique and cannot overwrite reserved artifacts, including `review-*`, `validation/` and
`no-diff-handoff/`.

1. The handoff runs only for a decision with its required `fault` and `fault_evidence`.
   A resume without them escalates and writes nothing.
2. The engine writes the evidence only after the resume's step, and any repair commit,
   are admitted.
3. The host validates the entire batch before writing its summary and artifacts to the
   admitted task.

A resume refused at either gate escalates. It leaves the task's prior summary and
artifacts unchanged.

- On a claimed run, the bytes go through the authenticated owner route.
- The handoff accepts no task selector or lifecycle edits.
- Invalid evidence refuses the decision and leaves the candidate for inspection.
- The blocked-task backstop excludes `resume` and does not accept this handoff.

### What the resumed phase receives

A final-recovery `resume` records its rationale and the failed step's refusal and output
before discarding stale checkpoints. The refusal and output are bounded the way final
recovery's own input is: 64 KiB, keeping head and tail. So the resumed agent's turn stays
within provider limits.

- The resumed top-level phase and its nested activities receive this typed
  `final_recovery_resume` input. That holds in claimed pipelines and after a process
  restart.
- `agent_implement` addresses that repair mandate first.
- The saved context is passed unchanged, including any literal template tokens in its
  text.
- Later phases do not inherit it.
- Run-show recovery attempts include the resume rationale in their detail.

How a resume treats a candidate that was already published, and how completion retries
before final recovery, are under [Completion and final recovery](#completion-and-final-recovery).

## When final recovery keeps a task blocked

### How many requeues final recovery may make

A final-recovery `requeue` is bounded to two per task in 24 hours. Past that, the decision
is refused and the task stays blocked. The bound has no configuration key.

Before it escalates, final recovery runs bounded mechanical steps: resume the run, rerun
CI, requeue. A deterministic recheck settles a block whose pull request merged outside
Orbit, whose base check went green, or whose infrastructure cleared.

What remains waits in `blocked` behind a decision card. The card has a summary, two or
three options with consequences, and a recommendation. An operator answers it. The answer
applies the option and moves the task out of `blocked` in one operation.

### Requeue once a condition clears

A final-recovery `requeue` can carry an `after` condition. The task goes to backlog and
spends one retry from the same bound. Admission then waits for one of these:

| Condition | Admission waits for |
|---|---|
| `task: <id>` | That task, named in `blocked_by`, to reach `done` |
| `provider: <name>` | That provider's hold or live usage limit to expire |
| `base_green` | Passing required checks on the base branch |

Completion recovery selects `base_green` itself when a required check failed on both the
candidate and the current base tip. A detached baseline refresh updates the cached check
observation. Attention, admission and the clock tick read that cache.

### See and answer a waiting task

`orbit attention --kind final_recovery_wait` shows each standing wait, with its
condition, reason and expiry.

A wait opens a decision only when the shared retry bound is spent, or when it reaches
`workflow.final_recovery_wait_hours` with its condition still outstanding. That key
defaults to 24 and allows 1–720. The request carries the recent wait history.

A seat with `answer_triage` can answer a final-recovery wait request only when all of
these hold:

- the request has no human action;
- the request and all answers are routine or reversible;
- no answer archives, rejects or lands the task.

The resident may choose only the recommended answer.

### A wait on a published pull request

A published-PR wait review carries a human action, so an operator must answer it. A
resident grant alone cannot settle either option.

| Option | Effect |
|---|---|
| **Keep blocked** (recommended) | Leaves the task blocked and keeps its pull request |
| **Requeue — resume the pull request** | Returns the task to backlog, so its next run resumes that pull request. Refused until every required check on the pull request's recorded head has passed |

To requeue once the base is green:

1. Rerun the pull request's failed required checks.
2. Have the operator answer `done`, or run `orbit task requeue <id>`.

To start over instead, discard the candidate with
`orbit task requeue <id> --discard-candidate`.

### A run that pushed without a pull request

A run that pushed without an authenticated pull request, for example when `pr_open`
failed, gets a different review. It also needs an operator. It offers only **Keep
blocked**. Once the run stops, the operator discards the candidate with
`orbit task requeue <id> --discard-candidate`.

### An interrupted run

When final recovery parks an interrupted run, its decision keeps the task blocked. It
offers no answer that returns the task to `backlog` without a rewrite: a requeue, a crew
change, a re-pilot or a split. None of those can adopt an interrupted source.

When every answer is stripped, `dismiss` (keep blocked) is the only answer. The decision
names `orbit job resume <run>` for after the original worker stops. The resume admission
checks still apply.

### What an escalation records

An escalation records `act = "reversible"` for an Orbit operation within the workspace
seat's rights, or `act = "authority"` for an act outside Orbit. Code records refused
recovery steps and exhausted retry bounds as reversible.

### The retired triage routine

The seeded `blocked_task_triage` routine and its `block_escalated` trigger are retired. A
`blocked-task-triage-*` routine file loads inert, and `orbit workspace sync` retires a
seeded copy. See
[final recovery](../../plugin/skills/orbit-setup/references/automation-built-in.md#built-in-final-recovery-of-blocked-tasks).

<a id="pr-auto-fix-repairs"></a>

## Let a drain repair its pull requests

`orbit run auto --auto-fix` lets the drain repair the pull requests its own runs opened,
when a required check fails or the branch conflicts with its base. A drain is a run that
takes ready tasks and delivers each in a child run, a delivery leaf. Completion is the
leaf's step that watches its pull request and merges it.

- It is a per-invocation flag with no configuration key. Without it, nothing changes.
- It authorizes repair only. Merging still needs `--complete`.
- The receipt and the persisted run input carry the chosen repair authority.

The dashboard's **Auto-fix PR blockers** checkbox starts the same owner drain with
`auto_fix: true`. It is off by default, and independent of completion and of proposed-task
approval. It requires an operator session and is unavailable on pull replicas. It uses the
same watcher, crew pool and attempt ledger described below.

### Choose the auto-fix crew

The crew comes from the existing pool resolution, in this order:

1. `--allow-crew` restricts which crews the draw may pick, as for every activity in the
   run.
2. `workflow.purpose_crews.auto_fix` is the pool when it has an enabled member. Else
   `workflow.low_complexity_crews` is; see [purpose crew pools](16-crew-purposes.md#purpose-crew-pools).
3. An empty or wholly disabled low pool falls back to `workflow.default_crew`.

The pool is drawn once per run with its weights, disabled crews skipped and provider
usage limits honoured, as in
[how an activity draws from a pool](21-crew-details.md#how-an-activity-draws-from-a-pool).
Conflict repairs under `--auto-fix` use this pool too, rather than the failure-recovery
or medium pool.

A pool none of whose crews the run may use stops auto-fix with a diagnostic, rather than
escalating to another pool. Auto-fix never changes a task's complexity or crew.

### How a repair runs

The PR watcher already used by `--complete` does the detecting. The existing recovery
activities, final validation and push do the repair.

- **Checks fail.** The watcher waits until all reported required checks conclude, then
  admits a repair. See [How the watcher reads checks](#how-the-watcher-reads-checks).
- **The branch conflicts.** PR conflict recovery rebases it onto the current base.
- **Budget.** Each pull request gets at most three repairs across all heads and runs. See
  [The attempt ledger](#the-attempt-ledger).
- **Publishing.** The repaired candidate passes required validation and is pushed only
  when the remote branch is still at the head the repair was admitted for. The watcher
  then checks the new head.
- **Review.** A head the review gate already approved goes back through the pipeline's
  re-review round before it can merge.

What stops the watcher, and the rarer cases, are under [Auto-fix details](#auto-fix-details).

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

The watcher then repairs the same pull request and head, under the run's retry lineage and
attempt ledger. The resumed run's crew comes from the leaf's own input, not the adopting
drain's `--allow-crew`. See
[adopting a dead leaf's pull request](../runbooks/RB-32-unwatched-delivery-prs.md#a-delivery-leaf-that-died-after-opening-its-pull-request).

## Repair pull requests no run is watching

An `--auto-fix` drain also repairs Orbit pull requests that no run is watching any more.
A task qualifies when its newest delivery leaf ended in one of these ways:

- `failed`, `timeout` or `interrupted`;
- `held`, because the host manager stopped it.

The task must also wait in `review`, or have been blocked or requeued by that leaf's own
delivery or final recovery.

### What each pass does

1. It reads the task's recorded pull request.
2. If the pull request conflicts with its base, or a required check failed on its head,
   it resumes the leaf at the last completion round it reached, with `auto_fix` granted.
   That round pins the head the leaf last published.
3. The watcher there admits the repair against the same attempt ledger and budget.
4. The auto-fix crew takes the task's [footprint locks](22-workflow-concurrency.md#footprint-lock-modes)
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
- A head and blocker are handed back once. A pull request is handed back at most as many
  times as its budget.
- `orbit run readiness` lists live repairs, and the latest drain pass's skipped
  candidates, under `out_of_run_auto_fix`. A skipped one has `state: "skipped"`, with the
  PR, reason, detail and observation time. Blockers are null when a refusal preceded the
  forge read.
- `orbit run show <drain-run> --step adopt_orphans --json` exposes the persisted pass in
  `step_output`, including `auto_fix.skipped`.

See [a conflicting or red pull request no run is watching](../runbooks/RB-32-unwatched-delivery-prs.md#a-conflicting-or-red-pull-request-no-run-is-watching).

### Held deliveries a fresh read can clear

The same pass hands back a `review` task whose newest leaf ended `held`, with its pull
request open, on a delivery hold a fresh forge read can clear:

- `delivery_check_evidence_inconclusive`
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

Unlike a drain pass, Fix PR also hands back a delivery that succeeded without `--complete`
and left its pull request in review, as a dashboard ship or `orbit run ship` does.

Such a delivery's own run ends at once. So a detached `task_pr_watch_pipeline` watches the
pull request's checks for up to an hour.

- It records one `landing_checks_observed` history entry on the task. Its `state` is
  `passed`, `failed`, `conflicting`, `blocked` or `pending`.
- For `failed`, the entry lists the failed checks, and the owner landing's
  `classification` of them.
- It retries authenticated transient CI failures through the bounded
  [infrastructure policy](#the-infrastructure-rerun-reservation), then resumes observing
  the checks.
- It never merges or repairs.
- The task detail shows the newest entry beside Fix PR.

## Details

The rest of this page is reference. Each part stands alone.

### The task-pilot routine's hold

#### Which failures the routine reads

The routine reads recent runs on this host. It does not write a new hold record.

- It reads the failures `orbit run readiness --json` projects as `provider_auth_failures`.
- It also reads `provider_capacity` from held runs and older failed runs.
- The window is one hour of finish time, falling back to start time, then creation time.
  A recently finished failure stays in that window even when its pipeline was created
  more than an hour ago.
- Clearing successes use the same finish-time window.

#### Which crews the pilot would draw

The pilot draws from the inspection-capable members of the first of these that applies,
after the usage-limit narrowing:

1. `workflow.purpose_crews.task_pilot`, when it has one;
2. `workflow.low_complexity_crews`, or the next tier up when none can inspect;
3. `workflow.default_crew`.

#### Which crews a failure covers

- **Unavailability** covers every crew of that provider account on this host, because a
  failed login is the account's. That is the crew the failure names as its `account`,
  else the provider's crews without `env`.
- **Capacity** covers the crew the run ran as. When the failing step did not run as that
  crew, it covers every crew of the failing step's provider.

#### Which crew a pipeline's failure counts against

The routine and the readiness auth-failure card share crew attribution.

| Job | Crew it counts against |
|---|---|
| `task_pilot_pipeline` | Its recorded task-pilot draw. For a run admitted before purpose pools, its `workflow.low_complexity_crews` draw |
| `blocked_task_recovery_pipeline` | Its `workflow.purpose_crews.final_recovery` draw |
| `finding_verification_pipeline`, recorded before that job was removed | Its prepared verifier partitions, including escalations |
| Other jobs | `resolved_crew` |

- These pipelines' `resolved_crew` names the tasks' crews, and does not identify the
  agents they dispatched.
- A missing draw counts as no known crew.
- A verifier failure counts for the partition whose recorded error the failure message
  carries.
- A verifier success counts only partitions with a recorded result.

A pilot's provider failure is recorded on the run itself. A failed pilot fan-out prefers a
provider-classified worker message over an ordinary failure message. That keeps the
provider marker even when an earlier worker failed on the work.

#### When the routine's hold clears

The backoff is the first backoff in [the table](#the-four-kinds-of-provider-failure),
measured from the latest uncleared failure's finish time. It does not double.

Unavailability clears before the backoff ends on either of these:

- a successful run of that provider account on this host that started after the failure;
- a pull-drain auth probe that records `recovered_at` for that account on this host.

A success that started before the failure does not clear it, even when it finishes after
it. `provider_auth_failures` uses the same rule.

Capacity clears when such a success is of the held crew. When the hold covers the
provider, a success of any of the provider's crews clears it. A probe does not clear
capacity.

### Failures during recovery count too

Readiness and host purpose-draw holds also read trusted `provider.invocation.observed`
audit events. The CLI runner records the actual provider, crew account and invocation
interval, independently of the ordinary step and final-recovery decision.

So an authentication failure during step or final recovery holds that account in these
cases too:

- the primary error is unrelated;
- the parent later succeeds or ends held;
- the parent is still running.

The primary diagnostic remains intact.

- Each projection reads at most 200 recent invocation outcomes, in addition to its
  existing run pages. A busy host can push older evidence past those bounds.
- Unavailability and capacity keep the same backoffs and probe rules.
- Only a successful invocation or run of the same provider account on the same host
  clears it, and only one that started strictly after the failing invocation ended.
- A successful primary invocation does not stand in for its recovery provider.
- Historical invocation ledgers, and free-text recovery decisions without trusted outcome
  events, remain unknown. Orbit does not infer authentication from agent prose or an exit
  code alone.

### How each provider's usage is read

A missing rollout, another thread's rollout or an unrecognized reading records nothing.
Other providers report no usage window.

#### Codex

Orbit reads the last `token_count` with `rate_limits` in the run's own thread rollout,
reading at most the last 1 MiB. The rollout is
`$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*-<thread_id>.jsonl`, with `CODEX_HOME` from
`[execution.env]`, else `~/.codex`. The `primary` and `secondary` windows are
account-wide.

#### Claude

Orbit reads the last stdout `rate_limit_event`. Orbit runs `claude --output-format
stream-json --verbose --include-partial-messages`, and the runner drops its redundant
`content_block_*` events before capture.

- Each `unifiedWindows` entry (`five_hour`, `seven_day`, …) is recorded, plus the
  currently limiting window if absent there.
- `seven_day_opus` and `seven_day_sonnet` carry their model.
- An overage window is recorded with `gating` off.

#### Muse

Orbit reads the last stdout record with `payload.kind = "run_usage"` and an allowance
object. That is a `status` record in Muse Code 1.4.12, or `run.usage` in Muse Code
1.4.13.

- Each recognized `allowance.window` or `allowance.weekly` yields an account-wide
  reading. It needs a nonnegative numeric `used_percent` and a valid integer
  `resets_at_ms`.
- The reading is timestamped at run completion.
- Labels are preserved, and window lengths remain unknown.

#### Grok

After the run, the host reads `https://cli-chat-proxy.grok.com/v1/billing?format=credits`.
It uses the existing first-party CLI login in `$GROK_HOME/auth.json`, else
`$HOME/.grok/auth.json`, with the child's state root.

- Grok CLI 1.0.67 reports `config.creditUsagePercent` and `config.currentPeriod` (`type`,
  `start`, `end`).
- The recognized weekly period yields an account-wide `weekly` reading, with its duration
  in minutes and its end as the reset.
- Headless `usage` and `grok usage` contain invocation and session token and cost totals,
  not quota windows.

The read needs `curl` on the child's `PATH`. It adds no secret to the agent environment,
follows no redirects, and has a three-second request timeout.

These record nothing and never fail the run: missing or ambiguous credentials,
credential or endpoint environment overrides, unavailable transport, and unrecognized
responses. Such accounts can still use
[`provider_limit_budgets`](20-provider-limits.md#budgets-for-providers-that-report-no-usage).

#### Antigravity

After every run, the host invokes the same resolved `agy` launcher with `--print /usage
--output-format json --print-timeout 3s`. It uses the child's environment and working
directory. The query runs host-side, so agy can use its existing login, including the
macOS login keychain, without adding a secret to the worker environment.

Verified with agy 1.4.6 and 1.5.13: the native command's top-level `command.name =
"usage"` / `command.data.groups[].buckets[]` reports `remaining_fraction`, `window` (`5h`
or `weekly`) and RFC 3339 `reset_time`. Orbit records percent used, 300 or 10080
minutes, and the reported reset. It keeps the bucket ID as the window label.

**Scopes.**

- Shared buckets are scoped to Gemini.
- When the reading carries a separate Argon bucket, shared buckets are scoped to Flash,
  Pro, Neon, Carbon and Hydrogen instead, and Argon has its own scope.
- Third-party buckets are split into Claude and GPT scopes.

**Which earlier readings a new one removes.** The known buckets are `gemini-weekly`,
`gemini-5h`, `3p-weekly`, `3p-5h` and `gemini-argon-wtu-weekly`. A disabled bucket is
not counted.

- A reading in which every known, enabled bucket was readable removes earlier `event`
  windows and scopes of the account that it no longer reports. That happens in the same
  transaction, so they stop showing and gating without waiting for their old reset.
- A reading with an unreadable known bucket upserts its readable windows and removes
  nothing. Unreadable means enabled, but its fields do not parse into a reading.
- After such a reading, the unreadable bucket's earlier row, and any earlier scope it no
  longer reports, stay until a reading reads every known bucket.
- Limit-failure (`error`) observations keep their own expiry.
- A reading that parses to no windows removes nothing.

**What it never does.** It never reads assistant `response` text or treats token
accounting as quota. A five-second deadline and a 64 KiB output bound keep it advisory.
Unavailable commands, failed reads and unknown shapes record nothing and never fail the
run. Older versions without structured quota data can use
[`provider_limit_budgets`](20-provider-limits.md#budgets-for-providers-that-report-no-usage).

### Completion and final recovery

#### Resume a published candidate

When the resumed phase revisits a published candidate, Orbit authenticates the exact host
commit, branch, preparation and synchronization checkpoints.

- An interruption after a replay rebase can continue before the new head is pushed. The
  old push and PR outputs still describe the previous publication.
- The setup pin remains immutable. Ancestry alone cannot authorize a changed HEAD.
- Missing or inconsistent provenance refuses the candidate.
- Resuming the phase reruns candidate validation, configured review and handoff evidence.
  The existing pull request is reused.
- Republication is leased to the exact previously published head, including when the
  repeated sync has no rebase left to perform. A changed or deleted remote branch refuses
  that push.

#### A transient read failure during completion

A transient read-only PR or repository observation failure gets one host-authenticated
completion retry, within the original completion deadline.

1. The host first checks the unchanged publication, validation receipts and captured
   review certificate.
2. The retried completion reads PR state again.
3. It checks the published head and base before merging.

A host-certified managed rebase completed before publication is eligible, when its
successful sync receipt matches the published candidate. Ambiguous, altered or later
recovery remains governed. No source step or publication is replayed. The recovery
rationale records `transient-observation`.

Review provenance changes, and the retired capture-only after-landing timing, do not add
review obligations. New validation captures bind non-review inputs separately, so
review-only config drift can be checked against the candidate's captured obligations.
Older captures still require their original full policy digest to match.

#### GitHub rate limits during completion

GitHub's rate limit on the automation account's reads is shared by every pipeline on the
host. Completion's workflow-prerequisite reads are the repository, pull request, branch
policy, checks, statuses and workflow runs it reads before landing, and the run, jobs and
pinned workflow file it reads after them.

When those reads are rate-limited:

1. Completion reads the reset from GitHub's `rate_limit` endpoint, which spends no quota.
2. It waits for the reset and reads again.
3. It waits at most three times for each read pass: the snapshot, then the evidence read
   around it.
4. Each wait ends before the completion deadline. That deadline is never extended, and is
   the only bound on the whole step.

- A snapshot that spends its three waits ends the step with GitHub's diagnostic. The
  evidence read around it never reads the snapshot again with a fresh count.
- A wait only precedes a repeated read. A reserved workflow rerun is never sent again by
  a retried observation.

**When the reset falls past the deadline,** the delivery step fails with GitHub's
diagnostic. Final recovery requeues the unchanged publication without an agent, recording
`provider-rate-limit`. The next run's completion waits for the reset within its own
budget. The task is not blocked and no decision request opens. The requeue still counts
toward final recovery's requeue bound. A claimed leaf's failure still goes to its
recovery agent.

#### Read caches that save quota

The host's process keeps two small caches, so a completion poll can skip some repeat
reads.

- A worktree's repository identity is reused for ten minutes. Inconclusive snapshot
  evidence drops it early, so the next read fetches it again.
- A workflow file's contents at a full commit SHA never change, so they are reused while
  cached. The cache is shared by every worktree in the process and holds at most 256
  entries. It is emptied when a new read finds it full, and does not outlive the process.

A read the cache no longer holds, or that another process makes, spends quota again. Count
those reads when troubleshooting a rate limit.

#### A changed review obligation

A changed review obligation refuses completion reuse and records `policy-changed`. A
review obligation is the timing, reviewer pool, budget, baseline commands or host
evidence.

- The existing bounded requeue preserves the branch and PR for a successor delivery with
  fresh validation.
- Any fresh independent review follows that delivery's selected review policy, which may
  be off.
- Changed candidate or base bindings, mutation or rewrite provenance, and missing or stale
  evidence keep their refusals, recorded as `candidate-changed`.
- Conflicts, red checks and permission failures keep their existing recovery path.
- A lost mutation reply never grants this read-only retry.

#### A historical completion-repair grant

A historical supported completion-repair grant is a separate case. It may have renewed a
deadline without reaching a repair agent.

Fresh operator source repair can acknowledge that stopped lineage when these prove no
source or mutation effects: the host's unique grant record, the complete parent chain, the
receipt origin, the step audits, and the unchanged publication. Plain descendants must
keep the granted deadline and marker.

This admission creates a repair-only attempt, under current validation and review policy.
It preserves the old records, and inherits no completion, merge or automatic-fix
authority. See
[repairing a kept inline publication](../runbooks/RB-28-source-repair-published-pr.md#repair-a-kept-inline-publication-after-completion-expired).

### Auto-fix details

#### How the watcher reads checks

On an open blocked PR, the watcher reads authenticated required-check policy for the
pinned current head.

- Queued or running required checks keep waiting within the original completion deadline,
  even beside a failed required or optional check.
- Repair admission waits until all reported required checks conclude. It includes every
  required failure from the latest policy read.
- A required check that current branch policy names, and that a freshly pushed head has
  not reported yet, also waits. It is never treated as passed.
- An unclassified or optional pending check grants no wait.
- Review gates and stale evidence stop the watcher.

#### A failure goes to repair at once

Untouched-file or flaky attribution does not delay auto-fix. Unless the
[known-red-base path](#a-failure-the-base-already-has) applies, a source failure goes to
repair on its first completion poll. It needs no unchanged-head rerun or eligible-set
authorization. Suspicion alone never records `pr_auto_fix_base_red`.

#### What a merge needs

Every mergeable head is checked against its latest head-bound required-check results
before merge.

- A red required result stays blocking, whatever its attribution. Only a later passing run
  on that same head, or on the repaired head, clears it.
- Skipped or neutral reruns do not clear a required check that failed on that head.
  Neither does a skip when the head's check history is unreadable.
- A required check that concluded skipped or neutral without ever failing on the head,
  such as on a docs-only change, is satisfied, as branch protection reads it.

#### A failure the base already has

A failed required check whose job log shows a code failure is compared with the current
base before a repair is admitted.

1. Orbit reads the latest push run of the same workflow on the exact base tip.
2. When that run skipped the job, as a docs-only or change-scoped commit does, or lists no
   such job, Orbit reads back along the base branch's first-parent history.
3. It reads up to eight commits, including the tip, to the newest commit whose same job ran
   to success or failure.
4. It judges the failure there.

**The base passes.** When every failed required job succeeds on the base and the PR is
behind, completion can refresh it with a clean merge of the diagnosed base commit. See
[Refresh a pull request onto its base](#refresh-a-pull-request-onto-its-base).

**The failure is the candidate's.** A green base alone does not prove that the base fixed
a failure. A same-job pass at the head's fork point identifies that failure as
candidate-owned. After the normal hold check clears, completion skips refresh and admits
ordinary repair.

**The base fails the same way.** A matching failure on the base is known red. The watcher
records it and waits within the completion deadline, spending no repair attempt. A
distinct candidate failure keeps the ordinary repair path and three-attempt budget.

#### A wait while the base may be fixed

A failure the base already failed the same way at the head's fork point also waits,
without spending a repair attempt, while the moved tip cannot prove it fixed it. That is
when its same job is still pending, skipped or not listed, no commit within the bound ran
it, or its jobs cannot be read.

- Each poll evaluates the hold again.
- It is released only when the same job succeeds for every held check. That is judged on
  the tip, or on the newest earlier first-parent commit within the bound that ran it.
- The refresh then runs when the head is behind.
- A red result with the same signature keeps the hold. So does a pending or unreadable tip
  job.
- Once a head is recorded that way (`pr_auto_fix_base_red`), a later poll that cannot read
  the base evidence again keeps waiting instead of repairing.

#### Refresh a pull request onto its base

If preflight finds that the base moved, completion stops before preparing the local merge.
The published head stays unchanged. The two kinds of head take separate paths.

| Head | Refresh |
|---|---|
| Reviewed: a before-PR review certified it | Merged locally in its candidate checkout, validated on the exact base, and returned for independent re-review before publication |
| Unreviewed | The diagnosed base is merged locally in its candidate checkout. Required candidate validation runs on that merge. Completion publishes the validated commit with a lease on the failed head |

- For an unreviewed head, the base can move after preflight. A validated merge may then
  already exist in the candidate checkout when the final publication check stops before
  the push. The published head remains unchanged.
- Each refreshed head is one merge commit. Its first parent is the candidate head, and its
  second parent is the diagnosed base commit.
- The refresh does not resolve a conflict. On either path, a conflict takes ordinary
  conflict recovery, which rebases onto the current base.
- If the diagnosed base is already an ancestor of the failed head, no merge is created.
  Completion takes the ordinary failed-check repair path.

#### What a base refresh records

A base refresh records `pr_auto_fix_base_refresh` in task history before mutation. It
retains these in `auto-fix/<run>/landed-<failed-head>.json`: the failed and passing job
identities, the base commit each passing job ran on, and the exact base tip.

- Its owner-side reservation bounds base refreshes independently of the repair-attempt
  budget.
- Completion prepares one merge of the diagnosed base commit onto the failed head, and
  runs required candidate validation on that merge.
- A failed validation, or a base advance observed before publication, leaves the
  published head unchanged.
- For an unreviewed head, completion pushes the validated commit with a lease on the
  failed head. A reviewed head needs independent review of the merge before publication.

Old fork-point failure logs are unnecessary. The base's latest push jobs, read back from
the tip past commits that skipped the job, supply the evidence.

#### When some checks are the candidate's and some the base's

When the head's fork point, read back the same way, passed the same job, the failure is
the candidate's. That check does not by itself end the comparison.

- When every failed required check is candidate-owned that way, completion spends no base
  refresh and admits one ordinary repair. That holds even when the pull request's one base
  update is already reserved.
- The same repair path holds when one check is candidate-owned and another is green on
  the base without a successful fork-point job, as long as no required check is known-red
  on the base.
- A known-red sibling wins over a candidate-owned check. The base fails that sibling with
  the same diagnostic, completion records `pr_auto_fix_base_red`, and no repair attempt is
  admitted.
- Other matching current-base failures also record `pr_auto_fix_base_red`.
- Ordinary agent repairs keep their existing admission history.
- Missing refresh or known-red evidence leaves the inherited-failure wait and the ordinary
  diagnosis path in place.

#### Refresh after a failed unchanged-head rerun

A no-edit repair's unchanged-head rerun that fails again gets one base-inherited refresh
of the pull request. The refresh applies when all of these hold:

- every failed required check passed on a newer base commit, where the head's fork point
  conclusively failed the same job;
- no failed required check also fails on the base the same way;
- no failed log cites a path the candidate changed;
- the base tip is not already in the head.

The fork point's result is the newest success or failure of that job on its first-parent
history. The search covers at most eight commits, including the fork point, and reads past
commits whose job was skipped. With no decisive result within those eight commits, or a
pending, ambiguous or unreadable result, the refresh is held.

**The write.**

1. The run reserves the pull request's base update before the write. It records
   `pr_base_update_reserved` with `evidence.cause: "base_inherited_refresh"`, and
   `pr_refresh` rows.
2. That evidence holds the rerun failure, fork point, landed base and per-check evidence.
3. The write merges the base tip into the head as one conflict-free merge commit. It never
   rebases or force-pushes.
4. Completion adopts the refreshed head only when it carries base commits alone, then waits
   for the required checks on it.

A head is refreshed at most once. A refreshed head that fails again takes the ordinary
check path. An applied refresh and a deferred throttled read are pending automatic
recovery, not holds. A rerun already spent in CI history holds without a refresh.

A hold's reason names why no refresh ran or why it was refused:

- the failure is not base-inherited;
- the base tip is already in the head;
- the write conflicts with the base: the conflicting paths are named and the head is
  unchanged;
- the forge refused it, or returned a result that is not a base-only merge;
- a reservation exists whose head did not move;
- the pull request's base update is spent;
- the pull request, base or evidence cannot be read.

#### When a check repair is admitted

When a check repair is admitted, every watched task records `pr_auto_fix_head_failure`.
It holds the PR, the failed head, and each failed workflow check with its failed step and
normalized error signature.

- A repair that cannot clear the head holds the run. The task stays in `review` with its
  locks.
- If a `ci-failure-sweep` repair with that exact signature then waits on a selector the
  task's recovery added, admission reports the circular wait. It raises one owner decision
  on a human-crew task.

#### A conflict after a check repair

A conflict is rebased onto the current base by PR conflict recovery. If a published check
repair then conflicts, recovery follows the contiguous auto-fix pushes the host recorded
for that PR, from this run or its authenticated retry ancestors.

- The stopped rebase's branch and original head must both match that repaired head.
- Its target base remains pinned.
- Missing, unrelated or disconnected push records cannot authorize a different head.

#### An unreadable job log

When a required job's log is unreadable, auto-fix can rerun failed jobs once on the
unchanged head. That includes a truncated log with no complete failing command.

- The provider must authenticate one workflow and its full failed-job set.
- This uses the shared unchanged-head rerun budget and the original completion deadline.
- A second unreadable failure keeps the original stop.
- A readable result follows its usual classification.

#### Rerun-planner refusals

CI rerun-planner refusals are kept on the owning task in
`ci-rerun/<execution>/diagnostics.json`. They include the observed PR, head, run and job
identities, the planner stage, and a redacted reason header capped at 1 KiB. These are
observations, not authenticated mutation authority.

- The single replaceable artifact keeps the first refusal and the latest 15 transitions,
  with an omitted-transition count. Identical consecutive reads add no history.
- A later successful planner read clears the current refusal.
- A changed head clears it before any completion hold. Earlier heads remain historical
  observations.
- Completion keeps its typed outcome beside this journal. It includes a current refusal
  in the stop diagnostic, including when the original completion budget expires.
- A diagnostic write failure is reported in a warning, and never grants recovery
  permission.

#### A rerun-planner hold

A rerun-planner hold in owner-local `auto_fix=true` completion is bounded.

1. The owning task records `pr_auto_fix_ci_rerun_hold`, with the head and reason, when a
   hold begins on a head.
2. After 15 minutes on that head, or on the completion's last poll, the hold expires.
   `pr_auto_fix_ci_rerun_hold_expired` is recorded.
3. The failed checks take the ordinary repair path. Its known-red-base and evidence gates
   still admit a repair or stop with a reason.

A dependency-only record holds only when no other job failed. A failed sibling the logs
cannot tie to a changed file, such as a guardrail check, is still a candidate failure and
goes to repair.

#### Final recovery after `complete_pr`

Final recovery after `complete_pr` re-reads required checks on the current head. It
receives each failed check's name and diagnostic evidence in `required_check_failures`,
independently of the earlier step error.

The exception is an untouched-path failure whose base evidence is still incomplete:

- no passing same-check base run exists yet; or
- the base run passes, but no same-signature `pull_request` rerun of the unchanged head
  is recorded.

That wait withholds `required_check_failures` for every check. The attempt requeues the
published candidate instead of diagnosing it. Pending, unreadable or changing checks
refuse a partial diagnosis, without renewing the completion watch deadline.

#### A failed check that no workflow produced

A failed required check run that no workflow produced is repaired only from its own failure
annotations. An example is a provider app's aggregate result, such as a code-scanning
check beside passing analysis jobs.

The watcher reads the annotations from the forge, for the check run and app identity that
the head-bound required-check read reported. It requires a complete, unchanged answer
bound to the repository, pull request, head and base branch.

- Each failure annotation must name a relative source file that exists at that head,
  through an exact-head blob link, with a line and a message.
- A passing analysis job does not satisfy the aggregate. A failed workflow job beside it
  does not hide it. Every failed required check needs its own evidence.
- The answer is kept under `auto-fix/<run>/check-annotations-<failed-head>.json` before
  the repair is admitted, from the same attempt budget.

These stop the watcher without spending an attempt:

- duplicate, foreign, stale, truncated or changed provider answers;
- a missing identity;
- an aggregate without failure annotations;
- annotations on workflow configuration, on a path outside the checkout, or showing a
  runner or network failure.

#### A failed check that waits on another job

When a failed required check is a dependency waiter, auto-fix uses the authenticated
workflow and job evidence to include bounded excerpts from the failed dependencies in the
repair input. If a dependency log or the complete proof is unavailable, the repair keeps
the waiter excerpt. It explains the gap using the run and job IDs from the provider.

#### A job log too long to keep whole

A job log that exceeds the display or full-command retention limit can still supply
bounded failure regions.

- Recovery requires a fully scanned source, a complete command and region selection, and
  exactly one provider-reported failed step.
- Retained job and step columns must agree throughout.
- Raw job logs require a unique completed failed command.
- Missing provenance, conflicting labels and partial selections stop recovery without
  spending an attempt.

#### What a check repair may change

An admitted required-check repair may change the source files needed to fix its evidenced
failure, outside the original task description or selectors. That includes a defect
already on the shared base. Ordinary step recovery keeps its candidate-scope boundary.

1. The repair writes the run- and head-bound scope record named in its recovery input. It
   explains the cause and each changed path.
2. The host checks that record against its admission and actual edits before committing.
3. It keeps a pre-commit copy under `auto-fix/<run>/scope-<failed-head>.json`, and the
   committed record under `auto-fix/<run>/<repair-head>.json`.
4. It widens task selectors with recovery provenance.

**Refused.** Missing or stale records, unexplained files, protected metadata, environment
files, symlinks and CI workflow edits are refused. Explanations are agent evidence for
review. They cannot grant a repair admission or bypass validation. Required commands, test
assertions and branch rules must not be weakened.

#### When recovery selectors are released

Before a local drain or follower pull admits more work, the owner reconciles recovery-only
selectors against stopped local PR deliveries and their observed candidates.

- A selector is released only after an explicit candidate discard, or a verified candidate
  or publication that no longer changes that path.
- Original selectors stay.
- These keep their protection: live runs, unsettled claims, kept claim candidates,
  still-published repairs, uncommitted repairs that were not discarded, and unreadable or
  incomplete outcomes.
- Read-only readiness reports the last durable declaration. It does not perform this
  cleanup.
- Each cleanup records its released selectors and candidate observations in task history.

#### Recover an absent protected check without an agent

An absent protected check can be recovered without an agent when all of these hold:

- the forge supplies complete effective classic and ruleset policy, including integration
  identity;
- it supplies an exact PR, head and base, and the latest workflow attempt;
- the source directly links the missing job to a failed API-read prerequisite;
- the failed step shows an explicit GitHub HTTP 502, 503 or 504.

Credential or permission diagnostics veto recovery.

**The workflow graph.** The complete latest provider job and step table is bound to the
immutable workflow and its bounded dependency graph. `--failed` repeats failed jobs and
every transitive dependent, even a previously successful `if: always()` job.

- Recovery requires one uniquely diagnosed failed read job. Additional failed jobs or
  unknown conclusions hold.
- Every source step of a previously executed selected job must be certified safe to
  repeat. That includes earlier and later steps, and action pre and post effects.
- Unknown provider steps, incomplete source or matrix coverage, and unsupported repeated
  actions hold.

**Jobs that never ran.** Previously skipped selected jobs with zero steps may perform
their first execution of the unchanged protected CI job. That includes analysis, local
setup, immutable actions and check-result publication.

- This requires an effective protected context bound to that source job, or its literal
  matrix family, and the captured GitHub Actions app.
- Its explicit token permissions may grant reads and check, status or security-result
  publication, never unrelated writes.
- Deployment environments, foreign credentials or secrets, and unsupported actions hold.
- Unrelated fresh release, issue or deployment jobs have no such authority.
- Fresh unprotected jobs qualify only when their commands are supported reads.

**What binds the authority.** Source equality at the event base and head, the original
actor, the PR, ref and head, the provider run, attempt and suite, and the app bind this
authority. Job names or action pins alone grant nothing. The complete effect scope is
revalidated before mutation.

##### Which read commands qualify

- A literal `gh api repos/…` REST read may use the default GET, or one explicit
  `--method GET`, `--method=GET`, `-X GET` or `-XGET`.
- Live PR-state workflows use `gh api --method GET 'repos/…' --jq '…' >>
  "$GITHUB_OUTPUT"`, with a fixed merged/open/closed projection producing one bounded
  `state` output. Its endpoint may interpolate only the provider's numeric PR expression.
- The historical `set -euo pipefail` / `state="$(gh api … | jq -er …)"` / local output
  and log template also qualifies unchanged.
- In that template, repository and numeric PR bindings are trusted, and jq selects one of
  the same three scalars. The only writes are isolated runner output and stdout.

These are finite command templates, not a general shell parser or a workflow-specific
exception.

##### Where the reads may run

- Repeated reads require GitHub-hosted Ubuntu using the default shell, `bash` or `sh`. The
  historical template requires `bash`.
- Containers, services, actions, working-directory and
  shell-startup/executable/host/config/output overrides hold.
- Token bindings must use the repository GitHub token. `GH_REPO` must use
  `${{ github.repository }}`, and `PR_NUMBER` must use the provider's numeric PR.

These hold without reservation or rerun: other options (including fields and input
bodies), GraphQL, API writes, comments or echoed commands, arbitrary jq, pipelines outside
the historical template, and ambiguous shell composition.

##### Which workflows the adapter reads

- The adapter accepts literal job names and a bounded single-axis literal matrix: at most
  100 jobs and 64 KiB of workflow source.
- A global cycle check visits each node once and each edge twice, including unrelated
  dependencies, so converging paths cannot multiply work.
- Cyclic, unresolved, dynamic or ambiguous dependencies hold.
- The workflow blob must match both the event base and the exact PR head. That proves the
  merge-ref workflow uses that graph.
- Changed definitions, incomplete pages, source, jobs or logs, and additional
  administrative rules hold.

#### The infrastructure rerun reservation

Before rerunning failed jobs, the owner reserves one infrastructure rerun per repository
and PR. The reservation covers all heads, resumes and sibling executions, and is taken
under the primary task's write lock.

- Its original policy, workflow source, identities and log are kept in history and in
  `auto-fix/<run>/infrastructure-<workflow-run>-original.json`. Replies and observations
  are kept beside it.
- This budget is separate from the three agent repairs, and draws no crew.
- A lost reply spends the reservation. Later polls and resumed executions observe the
  current attempt and status, without repeating the mutation.
- A second failure, a superseded attempt, changed policy or identity, or an absent
  protected result holds the PR in review.

Reads, the mutation and waiting share one absolute completion deadline.

- Before each prerequisite policy, API, source, remote or log read, including log
  fallbacks, the adapter refuses an expired budget. It clamps the subprocess timeout to
  the remaining milliseconds.
- Expiry during a read prevents the next request, and any new rerun or merge.
- Pre-mutation revalidation uses that same deadline.

#### What stops the watcher

These stop the watcher with the reason:

- approvals, permissions and admin rules;
- unknown status;
- unreadable evidence outside the retries above;
- other infrastructure failures;
- optional checks failing alone.

Closed or merged PRs, and heads superseded by a newer push, get no repair.

#### The attempt ledger

Each admitted attempt is written to the primary task's history before any agent starts.
The entry holds the PR, head, blocker, attempt number, crew and the draw's source.

- That record removes duplicates across polls, restarts and owner and follower overlap.
  One run repairs a PR head at most once per blocker.
- A later run that finds the same head still blocked, after the earlier attempt's run
  ended, is admitted as a new attempt. That is when the earlier one published nothing, or
  the head still fails. An attempt whose run may still be live keeps refusing.
- The ledger caps each PR at three repairs across all heads and runs.
- Source-repair reservations for the same PR draw from that budget too. Each one leaves
  the watcher one fewer attempt.

When the budget runs out, the watcher stops with `auto_fix_budget_exhausted`. Its message
reports the combined spend (`N repairs are spent`), the source-repair reservation count
and the watcher attempts. The attempt list can be empty when reservations used up the
budget.

#### A resumed job's repairs

A resumed job inherits repair admissions, and contiguous publication edges, only from its
durable, same-job retry ancestors.

- It can keep watching a published repair.
- It can validate and lease-push an admitted local repair left committed before
  interruption.
- Unrelated runs confer no authority. PR, branch, exact-head and review guards still
  apply.
- A later base conflict leases against that authenticated current head, keeping the
  original publication checkpoint as provenance.
- The refreshed candidate passes captured validation before publication, or before
  returning for independent re-review. Concurrent remote movement is refused.
- Resume spends no new repair attempt merely to finish an inherited repair, and grants no
  merge authority.

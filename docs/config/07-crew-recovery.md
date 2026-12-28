---
type: context
summary: "What happens when a provider or account fails a run, and how holds and recovery route tasks around failed crews and accounts."
created_date: 2026-11-27
reader: "an operator whose task waits after a provider or account failed, or who configures failure holds and recovery"
question: "what happens when a provider or account fails a run, and how do I configure holds and recovery?"
---

# Provider failure holds and recovery

When a provider or account fails a run, Orbit puts a provider failure hold on the task, keeps the failing crews or account out of the draw until the hold clears, and lets another eligible crew take the work.

Other recovery questions have their own pages. [Where the other questions went](#where-the-other-questions-went) lists them: [Final recovery](26-final-recovery.md), [Pull-request repair](27-pr-repair.md) and [Crew recovery details](28-crew-recovery-details.md).

**On this page**

- [What happens when a provider fails a run](#what-happens-when-a-provider-fails-a-run)
- [Run a held task sooner](#run-a-held-task-sooner)
- [When a login fails on this host](#when-a-login-fails-on-this-host)
- [When the task-pilot routine waits for a provider](#when-the-task-pilot-routine-waits-for-a-provider)
- [Provider failures on a pull drain](#provider-failures-on-a-pull-drain)
- [When an account cannot use a model](#when-an-account-cannot-use-a-model)
- [What a usage-limit failure records on this host](#what-a-usage-limit-failure-records-on-this-host)
- [Where the other questions went](#where-the-other-questions-went)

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

Antigravity's `Third-party quota reached` covers its non-Gemini models, so its Gemini
crews stay usable. The limit names the family the run invoked, `claude` or `gpt`, and
`claude` when the run passed no model. The two share the quota, so the hold excludes the
account's `claude` and `gpt` crews, never its Gemini crews. When the account has neither,
the run's crew is excluded instead. Orbit records both families as exhausted, and
[delivery admission](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit)
skips the other family too unless the account's gate is off.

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

- **Capacity.** The first backoff is 15 minutes. It doubles for each earlier
  provider-failure hold on the task in the last 24 hours, with the exponent
  capped at six: six earlier holds give `15 minutes × 2^6 = 960 minutes`
  (16 hours), and seven give the same 16 hours. Capacity's effective maximum
  is therefore 16 hours.
- **Unavailability.** The first backoff is 30 minutes; the same doubling reaches
  the 24-hour cap.
- **Refusal.** The backoff is 24 hours.
- **An overlapping hold.** A new hold carries forward the exclusions of a
  still-standing earlier hold and keeps the later `not_before`. A capacity
  failure can therefore leave the task held longer than its 16-hour backoff
  when an earlier hold, such as a usage-limit hold with a later reset, is
  still in effect.
- **Usage limit with a readable reset.** The hold lasts until the provider's reset,
  clamped to between 5 minutes and 7 days after the failure, unless a newer usage reading
  on this host ends its exclusions sooner.
- **Usage limit with no readable reset.** The hold starts at 30 minutes. It doubles for
  each earlier usage-limit hold on that provider account in the last 24 hours, up to 6
  hours. This is the default hold backoff.
- **Usage limit cleared by a newer reading.** On a host where a newer gating reading below
  100% of the same provider account is stored after the hold was placed (with no live
  exhausted window covering those crews), the usage-limit hold no longer excludes the
  crews that reading covers, without changing the task's status.
- **When a newer reading changes nothing.** A reading at 100%, of another account, not
  covering the limited model, or older than the failure leaves the hold intact. Capacity,
  unavailability and refusal holds are unaffected.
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
| Antigravity | `Individual quota reached … Resets in 1h37m37s`, or `Third-party quota reached … Resets in 130h28m28s` |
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
[The task-pilot routine's hold](28-crew-recovery-details.md#the-task-pilot-routines-hold).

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

A Muse or Antigravity implementation run fails with the provider's diagnostic when the
provider's own failed terminal refuses the invoked model. Orbit records the refusal with
the exact model, the provider account and this host. Claimed leaves keep the diagnostic and
the record on the executing follower.

| Provider | Terminal error that counts as a refusal |
|---|---|
| Muse | The requested model does not exist or the account lacks access |
| Antigravity | `invalid model selection` because the model is not a known model, or because `--effort` is not supported for it |

- Antigravity gives the `--effort` reason for a retired model invoked with an effort. It
  gives the same reason for a listed model that takes no effort, so every crew on that
  model and account is excluded; the exclusion ends on a newer verified success of that
  model or after 12 hours.
- An effort that conflicts with the model, any other terminal error, and a successful answer
  that quotes a refusal record nothing.
- The step ends at once, with error code `muse_model_access_refused` or
  `antigravity_model_access_refused`. The run spends no retry, step recovery or final
  recovery on it.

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

Evidence stays where it was found. In these admissions, the owner's runs, another
follower's leaves and evidence from another provider account never exclude a model on that
follower. The follower's leaves never exclude one from owner-local admission.

### In the final-recovery draw

The [final-recovery](26-final-recovery.md#which-members-the-draw-skips) draw skips every
member whose exact model was refused on this host and account in the last 12 hours, net of
a newer verified success. It reads all of this host's implementation runs, owner-local and
claimed, for any task.

- It draws from the remaining enabled members by weight.
- With none left, no provider runs. The recovery returns no decision, and its diagnosis
  names the refused models.
- An activity with an explicit crew keeps it, and so does a run that already drew its crew.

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

After every Codex, Claude, Muse or Antigravity run, successful or not, the host also
records the provider's own reading of each window, with source `event`. A reading holds
the percent used (it can exceed 100), the window length when known, and the reset. How
each provider is read is under [How each provider's usage is read](28-crew-recovery-details.md#how-each-providers-usage-is-read).


## Where the other questions went

These questions have their own pages. Each old section of this page links to its new home, and its old anchor still works.

| Old section | Page that answers it |
|---|---|
| <a id="final-recovery-pool"></a><a id="choose-the-final-recovery-crews"></a>[Choose the final-recovery crews](26-final-recovery.md#choose-the-final-recovery-crews) | [How do I configure final recovery when a task exhausts retries?](26-final-recovery.md) |
| <a id="what-a-final-recovery-resume-carries"></a>[What a final-recovery resume carries](26-final-recovery.md#what-a-final-recovery-resume-carries) | [How do I configure final recovery when a task exhausts retries?](26-final-recovery.md) |
| <a id="when-final-recovery-keeps-a-task-blocked"></a>[When final recovery keeps a task blocked](26-final-recovery.md#when-final-recovery-keeps-a-task-blocked) | [How do I configure final recovery when a task exhausts retries?](26-final-recovery.md) |
| <a id="see-and-answer-a-waiting-task"></a>[See and answer a waiting task](26-final-recovery.md#see-and-answer-a-waiting-task) | [How do I configure final recovery when a task exhausts retries?](26-final-recovery.md) |
| <a id="pr-auto-fix-repairs"></a><a id="let-a-drain-repair-its-pull-requests"></a>[Let a drain repair its pull requests](27-pr-repair.md#let-a-drain-repair-its-pull-requests) | [How do I configure automatic and manual pull-request repair?](27-pr-repair.md) |
| <a id="repair-pull-requests-no-run-is-watching"></a>[Repair pull requests no run is watching](27-pr-repair.md#repair-pull-requests-no-run-is-watching) | [How do I configure automatic and manual pull-request repair?](27-pr-repair.md) |
| <a id="held-deliveries-a-fresh-read-can-clear"></a>[Held deliveries a fresh read can clear](27-pr-repair.md#held-deliveries-a-fresh-read-can-clear) | [How do I configure automatic and manual pull-request repair?](27-pr-repair.md) |
| <a id="fix-one-pull-request-from-the-dashboard"></a>[Fix one pull request from the dashboard](27-pr-repair.md#fix-one-pull-request-from-the-dashboard) | [How do I configure automatic and manual pull-request repair?](27-pr-repair.md) |
| <a id="details"></a>[Details](28-crew-recovery-details.md) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |
| <a id="the-task-pilot-routines-hold"></a>[The task-pilot routine's hold](28-crew-recovery-details.md#the-task-pilot-routines-hold) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |
| <a id="which-crew-a-pipelines-failure-counts-against"></a>[Which crew a pipeline's failure counts against](28-crew-recovery-details.md#which-crew-a-pipelines-failure-counts-against) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |
| <a id="failures-during-recovery-count-too"></a>[Failures during recovery count too](28-crew-recovery-details.md#failures-during-recovery-count-too) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |
| <a id="how-each-providers-usage-is-read"></a>[How each provider's usage is read](28-crew-recovery-details.md#how-each-providers-usage-is-read) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |
| <a id="completion-and-final-recovery"></a>[Completion and final recovery](28-crew-recovery-details.md#completion-and-final-recovery) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |
| <a id="auto-fix-details"></a>[Auto-fix details](28-crew-recovery-details.md#auto-fix-details) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |
| <a id="a-failed-check-that-no-workflow-produced"></a>[A failed check that no workflow produced](28-crew-recovery-details.md#a-failed-check-that-no-workflow-produced) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |
| <a id="how-the-watcher-reads-checks"></a>[How the watcher reads checks](28-crew-recovery-details.md#how-the-watcher-reads-checks) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |
| <a id="the-infrastructure-rerun-reservation"></a>[The infrastructure rerun reservation](28-crew-recovery-details.md#the-infrastructure-rerun-reservation) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |
| <a id="the-attempt-ledger"></a>[The attempt ledger](28-crew-recovery-details.md#the-attempt-ledger) | [What exactly does Orbit do in crew-recovery edge cases?](28-crew-recovery-details.md) |

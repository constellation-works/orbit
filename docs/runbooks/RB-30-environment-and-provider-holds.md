---
id: RB-30-environment-and-provider-holds
type: runbook
summary: Handle tasks and deliveries held by a red base branch, a provider failure, a provider usage limit, or transient forge push refusals.
reader: "an operator whose queue has stopped"
question: "what is holding the task or delivery, and how do I clear it?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: []
last_validated: 2026-12-09
created_date: 2026-12-10
---

# Recover tasks held for a red base, provider, or forge

Start with the readiness report to find why a task or delivery stopped and what must happen before it can continue; inspect the run when a push is held.

```sh
orbit run readiness --json
```

**Contents**

- [A task held for a red base](#a-task-held-for-a-red-base)
- [A task held after a provider failure](#a-task-held-after-a-provider-failure)
- [A task waiting on a provider usage limit](#a-task-waiting-on-a-provider-usage-limit)
- [A delivery held for the forge](#a-delivery-held-for-the-forge)

## A task held for a red base

A validation run may stop at `validate` with `[baseline_red]` and end `held`, not `failed`. Its diagnostic step carries code `baseline_red`. The candidate is the change the run produced; its pinned base is the exact integration-branch commit used for comparison. The marker means a required command failed on both in the same way, so waiting gate or automatic parent workflows pass the run as held.

When the candidate names at least one failure, every failure is a test that the base also fails, and there is no timeout or host-coverage refusal, Orbit records `known_red_validation` and continues.

A matching non-test failure, such as a build or lint error, can be held after the base confirms the same failure. When neither run names failure identities, the complete normalized diagnostics and exit status must match.

Candidate-only failures remain candidate defects. Mismatched or inconclusive comparisons do not establish a red-base hold; the failure remains unconfirmed and repair stays enabled.

**Do not resume or replay that run, and do not unblock the task.** No `[BLOCKED]` PR was opened. The task returns to `backlog`—the queue of tasks awaiting admission—under a `baseline_red_hold` history event, and its candidate is kept.

`orbit run readiness --json` reports the task with `reason: "baseline_red_hold"`. Its `detail` names the red base commit and any failures the hold recorded. Matching identity-less validation failures can show a diagnostic SHA-256 fingerprint as the failure identity.

A hold that recorded output but no failure identity shows up to five trailing output lines, as `no failing test named; the output ends ...`. A hold with no failure details has neither identities nor output lines. This can mean the hold predates failure records or the base run retained no output. Its `detail` names no failing test; reproduce the held command at the base commit to see what fails there.

The hold also carries the candidate to `refs/orbit/candidates/<task>/<run>` on `origin`, so a claim on any host can resume it. A claim is a follower host taking a task from its owner.

The one-line hold comment names the run, not the candidate's location. Read the typed record with `orbit task show <task> --json`, not the plain output: the plain history line summarizes the note, which drops the structured fields and may truncate the location. Take the `decision` of the last `candidate_held` entry in `history` (its `kind` is `candidate_held`); a task has one such entry per hold.

```sh
orbit task show <task> --json | jq '[.history[] | select(.event == "candidate_held")] | last | .decision | {run_id, head_sha, branch, machine_id, durable_ref, carry_failure}'
```

- `durable_ref` is set when the push succeeded. The candidate is on `origin` at that ref, so a run of the task on any host can fetch it.
- `carry_failure` is set when the push was refused and holds the push error. The candidate stays on the host that ran it, and a claim elsewhere implements fresh.
- `machine_id` names the machine whose object store has the commit. It is absent when the host has no machine identity.

An entry written before typed decisions has no `decision`; its note carries the same JSON after `[candidate_held]`.

Fix the base instead: land a repair for the failing command on the integration branch. When a hold records failures, the owner's periodic clock tick has already filed one `baseline-red-repair` task for it. That task names the failing tests—or, for an output-only hold, their output tail—the first red base, and every task held by the same failures.

Find it with `orbit task list --tag baseline-red-repair` and work that task rather than filing another. A hold with no recorded failure details files none.

After the ref advances, the owner's clock tick dispatches one `baseline_hold_refresh_pipeline` run. It runs the held command on the new tip and records a `baseline_red_hold_verdict` history event; the hold lifts only if the check passes.

The tick itself never runs the command, so a long check does not stall routines or auto-tasks. A failed or inconclusive check keeps the task in the backlog. Admission and readiness read only the verdict, so the task stays held until a refresh run has checked the new tip.

A stopped clock leaves the task held; inspect it with `orbit clock status`. Find refresh runs with `orbit run history -j baseline_hold_refresh_pipeline`. Only one runs per workspace at a time, and a tip with an inconclusive check gets a new run after the previous one ends.

The next delivery resumes the kept candidate. A claimed leaf on a follower releases its claim the same way, and the owner withholds the task from pulls until its own refresh run sees the base pass. The logs are attached to the task under a namespace keyed by the run's ID for an owner-local run, or by the claim's ID for a claimed leaf. An owner-local run attaches its candidate log as `validation/<run>/<n>.json` and its base log as `validation/<run>/<n>.baseline.json`. A claimed leaf attaches its candidate log as `validation/<claim_id>/<n>.failed.json` and its base log as `validation/<claim_id>/<n>.baseline.json`, on the owner's task. Here `<n>` is the command's index. See the [configuration reference](../config/30-validation-holds.md#a-red-base-is-held-not-blocked).

## A task held after a provider failure

A local run ending with `[provider_capacity]`, `[provider_unavailable]`, or `[provider_refusal]` failed on its provider, not on the work. The task is not blocked: it returns to the backlog under a `provider_failure_hold` history event. The event note names the excluded crews and the `not_before` time.

The candidate is committed on the run's branch, and no `[BLOCKED]` PR was opened. **Do not unblock or replay anything.** A follower is another host that pulls tasks from the owner. If its claimed leaf is refused by a provider, the follower releases the claim as a `provider` failure, and the owner records the hold with the leaf run.

Until `not_before`—the earliest time the hold expires—the drain, Orbit's local task scheduler, gives the task a crew the hold does not exclude. A refusal excludes every crew of the refusing provider. When no crew remains, `orbit run readiness --json` reports `reason: "provider_backoff"` and the release time.

To run the task sooner, set its `crew` to one the hold does not exclude, or move it through another status; any later status change lifts the hold. If a provider keeps refusing the content, pin the task to a crew on another provider. See the [configuration reference](../config/07-crew-recovery.md#provider-failure-holds).

A `[provider_unavailable]` failure, such as an expired login, belongs to the host. Its hold names the host's machine, so a follower with a working login may still pull the task on that crew.

The host also records a crew outage for every crew sharing that provider account. Until the hold's backoff ends, its local drain draws no task onto those crews or their `@<effort>` references (effort aliases for crews). Moving the held task through another status does not lift the outage.

Sign the provider in again on the host. Tasks draw that crew once the outage lapses: 30 minutes after the first failure, or longer when the failed task was held before.

## A task waiting on a provider usage limit

`orbit run readiness` reports `provider_limit` when every crew the task may run as belongs to a provider this host reads at or above its usage threshold, or exhausted. A crew is the configured provider/model assignment. The task line carries the provider, window, used percent, threshold, gate deadline (`until`), and skipped crews.

A `Provider limits:` line above the tasks names each gated window, its gate deadline, and skipped crews. `orbit doctor` warns on the provider's `provider-limits:<provider>` row.

A ledger budget reading is recomputed on each read and gates until its calculated spend expiry, even when it is not exhausted. The six-hour cap does not apply.

An exhausted reading gates until the provider reset, or its backoff/window lifetime when no reset exists. A newer gating reading below 100% for the same account and covering the limited model removes the older `error` row and releases older usage-limit task holds for covered crews on that host.

The sweep clock reads Antigravity (`agy usage --json`) directly at most once every five minutes while the host has an enabled crew on that provider. Claude, Codex, and Muse refresh after runs.

| Reading | Gate deadline |
|---|---|
| Ledger budget | The calculated spend expiry; the six-hour cap does not apply. |
| Exhausted reading | The provider reset, or its backoff/window lifetime when no reset exists. A newer below-100% reading may clear the older `error` row earlier. |
| Stored reading below exhaustion | The earlier of its reading lifetime or six hours after observation. |

For a stored non-exhausted reading—even one at or above threshold—the gate deadline and its effect on weekly usage pressure (the crew-selection preference for weekly capacity near reset) end at the earlier of the reading lifetime and six hours after observation. The reading stays visible with `gated` false until its reset or lifetime.

A stale reading with no other qualifying weekly window leaves pressure neutral at `1`. Nothing failed and nothing needs repair: the wait lifts at the next admission pass after the gate deadline, or when a fresh reading clears an older failure.

A run can refresh a stored reading. The sweep clock can refresh Antigravity readings without claiming the provider account has already reset. A ledger gate waits for spend expiry.

| Action | What it changes |
|---|---|
| Give the pool an unlimited member. | The task can draw an eligible crew from the pool. |
| Set the task's `crew` to a crew on another provider. | The task can use that provider. |
| Raise `workflow.provider_limit_overrides` for the provider. | The higher threshold applies; the default is a fixed 90%. |

To keep using accounts without a crew-specific override when a provider's plan window is exhausted but paid credits remain, set its provider fallback to `off`. For example, set `["codex:off"]`.

Readings stay recorded and shown. For an account governed by that fallback, readiness JSON reports threshold `off` and `gated` false. A crew account with its own numeric override keeps that threshold and can still be gated; for example, `claude:off` with `opus-credits:95` can gate a qualifying `opus-credits` reading. `orbit doctor --all` shows the default-login result on `provider-limits:<provider>` only when an enabled crew uses that account. If none does, there is no bare provider row; find a crew account's separate result on `provider-limits:<provider>/<crew>`. A later run that fails on a usage limit still records the task's provider failure hold, which signals that paid credits have run out. Removing the `off` entry restores the provider fallback threshold for accounts without their own override.

A task drawn from a purpose pool—the enabled crew group for its task purpose—moves to another enabled member of that pool. A task pinned to a named crew waits by default; with `workflow.provider_limit_explicit_crews = "pool"` it is drawn from its complexity pool instead. See the [configuration reference](../config/20-provider-limits.md#provider-usage-limits).

## A delivery held for the forge

The forge is GitHub, where Orbit pushes branches and opens pull requests. It may refuse every push temporarily while reads and API calls still work.

Transient push errors include `! [remote rejected] <branch> -> <branch> (Internal Server Error)`, `Service Unavailable`, `Bad Gateway`, `Gateway Timeout`, `missing necessary objects`, and `remote: Internal Server Error`.

GitHub's `remote: fatal error in commit_refs` and `remote: fatal error in commit_refs_rules` also qualify when accompanied by a `(failure)` ref rejection. `(failure)` alone does not qualify.

The push step treats these as transient. It makes up to 6 attempts, waiting 10 s after the first refusal and doubling to a 160 s cap between attempts, with jitter: at most about 5 minutes of waiting in all.

A `missing necessary objects` rejection is retried with `--no-thin`, so the next pack does not depend on thin-pack bases the server advertised while refs were moving. The step output records `push_attempts` and `push_waited_ms`, including that retry.

A refusal that names a policy—protected branch, `GH013`, a hook, authentication, or non-fast-forward—is permanent and fails at once. This remains true when the refusal appears beside an internal `commit_refs` failure or `missing necessary objects`.

When the retry budget runs out, the run does not fail. It ends `held` at that step. `orbit run show <run_id>` names `[forge_unavailable]` and the pushed head.

Step recovery, final recovery, and the failure handoff do not run. The task stays `in-progress` with one comment explaining the hold. The candidate, its worktree, and its review are kept. **Do not unblock, replay, or re-run the task.**

Each `orbit clock tick` resumes the held run from its checkpoints, the saved step state. The resumed run skips implementation and review, pushes the same head, and continues to the pull request. If the forge still refuses, that run holds again, and the next tick resumes it.

The clock retries for 2 hours from the first hold on the same push step, ref and commit. A later push gets its own window. After that, it expires the hold once and blocks only in-progress tasks still coupled to that run, including a resumed attempt that retains its checkpoint's earlier batch binding.

The `forge_unavailable_expired` history event names the held run. The run stays `held` with its expiry recorded, so later ticks leave it alone. A task re-queued and admitted under an unrelated run is also left alone, even if its old hold has not expired.

Once pushes work again, `orbit job resume <held_run_id>` re-admits tasks still owned by that run chain and pushes the kept candidate. The resumed run gets its own expiry acknowledgement if it holds again. A cancel (`orbit run cancel`) stops a push waiting between attempts.

A claimed leaf—a follower's run for an owner's task—does not wait for the clock: the clock never resumes a claimed run. Its pipeline sets `forge_retry.window_ms`, so the push retries the same head inside the run while holding the claim, for up to 2 hours from the first refusal.

When the forge accepts, the leaf continues to the pull request. If the window closes first, the run holds and the leaf releases its claim to the owner as a `transient` failure naming the head it kept.

That release does not stop the drain offering the crew or the host, and the task's next claim on that follower continues the kept candidate ([distributed drain](RB-37-follower-drain.md)).

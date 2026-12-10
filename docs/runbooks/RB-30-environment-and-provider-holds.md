---
id: RB-30-environment-and-provider-holds
type: runbook
summary: Handle tasks and deliveries held by a red base branch, a provider failure, a provider usage limit, or transient forge push refusals.
reader: "an operator seeing a task held for baseline_red, provider_backoff, provider_limit, or forge_unavailable"
question: "why is this task held by the base, provider, or forge, and when does it resume?"
tags: [operations, jobs, runs, recovery]
paths: ["crates/orbit-core/src/app/run/**", "crates/orbit-cli/src/command/run/**"]
related_features: [activity-job]
related_artifacts: []
last_validated: 2026-12-09
---

# Recover tasks held for a red base, provider, or forge

Use this runbook when a delivery or task is held by external conditions rather than a candidate defect: a red base branch, a provider outage or refusal, a provider usage limit, or forge push failures. Start with [Inspect the run](./RB-18-stuck-job-runs.md#inspect-the-run) or `orbit run readiness --json`.

## A task held for a red base

Sometimes a run stops at `validate` with `[baseline_red]` and ends `held`, not
`failed`; its diagnostic step carries code `baseline_red`, and the gate and auto
parents waiting on it pass it as held. That means a required
command also fails on the base, exactly as it fails on the candidate, and the
candidate fails a test the base does not, names no failing test to compare,
or names a failure that is not a test (a build or lint error).
A candidate whose failing tests all fail on the base too is not held: it
proceeds, with a `known_red_validation` history event naming those tests. Do not
resume or replay that run, and do not unblock the task. No `[BLOCKED]` PR was
opened. The task is in `backlog` under a `baseline_red_hold` history event, and
its candidate is kept. `orbit run readiness --json` reports the task with
`reason: "baseline_red_hold"`. Its `detail` names the red base commit and,
when the hold records any, the failures reproduced there. Matching
identity-less validation failures can show a diagnostic SHA-256 fingerprint as
the failure identity. A hold that recorded output but no failure identity
instead shows up to five trailing output lines, as `no failing test named; the
output ends ...`. A hold with no recorded failure details has neither
identities nor output lines. That is a hold written before failure records
existed, or one whose base run printed no retained output. Its `detail` adds
no failure clause for the held base, so it names no failing test; reproduce the
held command at the base commit to see what fails there.

The hold also carries the candidate to `refs/orbit/candidates/<task>/<run>` on
`origin`, so a claim on any host can resume it. The hold comment is one line
that names the run; it does not say where the candidate is. Read that from the
task's `candidate_held` history entry (`orbit task show <task>`): `durable_ref`
names the ref when the push succeeded, and `carry_failure` holds the push error
when it was refused. A refused push leaves the candidate on the host that ran
it, and a claim elsewhere implements fresh.

Fix the base instead: land a repair of the failing command on the integration
branch. For a hold that records failures, the owner's clock tick has already
filed one `baseline-red-repair` task for it, naming the failing tests (or, for
an output-only hold, its output tail), the first red base and every task the
same failures hold; find it with `orbit task list --tag baseline-red-repair`
and work that task rather than filing another. A hold with no recorded failure
details files none. After the ref advances, the owner's clock tick dispatches one
`baseline_hold_refresh_pipeline` run, which runs the held command on the new
tip and records a `baseline_red_hold_verdict` history event; the hold lifts
only when that check passes. The tick itself never runs the command, so a
long check does not stall routines or auto-tasks. A failing or inconclusive
check keeps the task in the backlog. Admission and readiness only read that
verdict, so a task stays held until a refresh run has checked the new tip; a
stopped clock (`orbit clock status`) leaves it held. Find the refresh runs
with `orbit run history -j baseline_hold_refresh_pipeline`; only one runs per
workspace at a time, and a tip whose check was inconclusive gets a new run
after the last one ends. The next delivery then resumes the kept candidate. A
claimed leaf on a follower releases its claim the same way, and the owner
withholds the task from pulls until its own refresh run sees the base pass.
Both runs' logs are attached to the task: `validation/<run>/<n>.json` and
`validation/<run>/<n>.baseline.json`. See
[configuration reference](../config/05-workflow-validation.md#a-red-base-is-held-not-blocked).

## A task held after a provider failure

A local run that ends with `[provider_capacity]`, `[provider_unavailable]` or
`[provider_refusal]` failed on its provider, not on the work. The task is not
blocked. It is in `backlog` under a `provider_failure_hold` history event. The
event's note names the excluded crews and the `not_before` time. The candidate
is committed on the run's branch, and no `[BLOCKED]` PR was opened. Do not
unblock or replay anything. A claimed leaf on a follower that a provider
refused is held the same way: its claim is released as a `provider` failure,
and the owner records the hold, naming the leaf run.

Until `not_before`, the drain gives the task to a crew the hold does not
exclude. A refusal excludes every crew of the refusing provider. When no crew
is left, `orbit run readiness --json` reports the task with
`reason: "provider_backoff"` and the release time.

To run the task sooner, set its `crew` to one the hold does not exclude, or
move it through another status: any later status change lifts the hold. If a
provider keeps refusing the content, pin the task to a crew on another
provider. See
[configuration reference](../config/07-crew-recovery.md#provider-failure-holds).

A `[provider_unavailable]` failure (an expired login, say) is the host's. Its
hold names the host's machine, so a follower whose login works may still pull
the task on that crew. The host also records a crew outage for every crew
sharing that provider account: until the hold's backoff ends, its local
drain draws no task onto those crews or their `@<effort>` references, and
moving the held task through another status does not lift that. Sign the
provider in again on the host; tasks draw the crew once the outage lapses
(30 minutes after the first failure, longer when the failed task was held
before).

## A task waiting on a provider usage limit

`orbit run readiness` reports `provider_limit` when every crew the task may
run as belongs to a provider this host reads at or above its usage threshold,
or exhausted. The task's line carries the detail: the provider, window, used
percent, threshold, gate deadline (`until`), and the crews skipped. A
`Provider limits:` line above the tasks names each gated window, its gate
deadline, and its skipped crews, and `orbit doctor` warns on the provider's
`provider-limits:<provider>` row.

A ledger budget reading is recomputed on each read and gates until its calculated
spend expiry, even when non-exhausted; the six-hour cap does not apply.
For an exhausted reading, the gate deadline is the provider reset (or its
backoff/window lifetime without a reset), unless a newer gating reading of the
same account below 100% covering the limited model removes the older `error` row
and releases older usage-limit task holds for its covered crews on that host.
The sweep clock reads Antigravity (`/usage`) and Grok (its billing API) directly
at most once every five minutes while the host has an enabled crew on them;
Claude, Codex and Muse refresh after runs. For a stored non-exhausted reading
(below exhaustion, even at or above threshold), the gate deadline—and its
effect on weekly usage pressure—ends at the earlier of that lifetime and six
hours after observation, while the reading itself stays visible (with `gated`
false) until its reset or lifetime; stale readings with no other qualifying
weekly window leave pressure neutral (`1`). Nothing failed and nothing needs
repair: the wait lifts by itself at the next admission pass after the gate
deadline or once a fresh reading clears an older failure. A stored reading can
then be refreshed by a run (or by the sweep clock for Antigravity and Grok)
without claiming the provider account has already reset; a ledger gate waits for
spend expiry.

To run it sooner, give the pool an unlimited member, set the task's `crew` to
a crew on another provider, or raise the threshold
(`workflow.provider_limit_overrides` for that provider; the default is a fixed 90%). To keep using a provider whose plan window is exhausted
while paid credits remain, set that provider's override to `off`
(`["codex:off"]`). Readings stay recorded and shown: readiness JSON lists
them with `threshold` `off` and `gated` false, and `orbit doctor`'s
`provider-limits:<provider>` row says gating is off. No reading then limits
a crew. A later run that actually fails on a usage limit still records the
task's provider failure hold, which is the signal that paid credits have run
out. Removing the `off` entry gates the same readings again. A task whose crew was drawn from a purpose pool moves to another enabled
member of that pool. An explicitly
crewed task waits by default; with
`workflow.provider_limit_explicit_crews = "pool"` it is drawn from its
complexity pool instead. See
[configuration reference](../config/20-provider-limits.md#provider-usage-limits).

## A delivery held for the forge

Sometimes GitHub refuses every push for a while: `! [remote rejected] <branch> ->
<branch> (Internal Server Error)`, `Service Unavailable`, `Bad Gateway`, `Gateway
Timeout`, `missing necessary objects`, or `remote: Internal Server Error`. Reads and API calls can keep working.
GitHub's `remote: fatal error in commit_refs` and `remote: fatal error in commit_refs_rules`
also qualify when accompanied by a `(failure)` ref rejection;
`(failure)` alone does not.
The push step treats these as transient. It makes up to 6 attempts, waiting 10 s
after the first refusal and doubling to a 160 s cap between attempts, with jitter:
at most about 5 minutes of waiting in all. A
`missing necessary objects` rejection is retried with `--no-thin`, so the next
pack does not depend on thin-pack bases the server advertised while refs were
moving. The step's output
records `push_attempts` and `push_waited_ms`, including that retry. A refusal that names a policy
(protected branch, `GH013`, a hook, authentication, non-fast-forward) is permanent and fails at once,
including when that refusal is printed beside an internal `commit_refs` failure
or `missing necessary objects`.

When the budget runs out, the run does not fail. It ends `held` at that step:
`orbit run show <run_id>` names `[forge_unavailable]` and the pushed head. Step
recovery, final recovery and the failure handoff do not run. The task stays
`in-progress` with one comment explaining the hold. The candidate, its worktree and
its review are kept. Do not unblock, replay or re-run the task.

Each `orbit clock tick` resumes the held run from its checkpoints. The resumed run
skips implementation and review, pushes the same head, and continues to the pull
request. If the forge still refuses, the resumed run holds again, and the next tick
resumes that one. The clock retries for 2 hours from the first hold. After that, it
expires that hold once and blocks only in-progress tasks still coupled to that run,
including a resumed attempt that retains its checkpoint's earlier batch binding.
The `forge_unavailable_expired` history event names the held run. The run stays
`held`, with its expiry recorded, so later ticks leave it alone. A task re-queued
and admitted under an unrelated run is also left alone, even if its old hold has
not yet expired. Once pushes work again, `orbit job resume <held_run_id>` re-admits
tasks still owned by that lineage and pushes the kept candidate; the resumed run
gets its own expiry acknowledgement if it holds again. A cancel (`orbit run cancel`)
stops a push that is waiting between attempts.

A claimed leaf on a follower does not wait for the clock: the clock never resumes a
claimed run. Its pipeline sets `forge_retry.window_ms`, so the push keeps retrying
the same head inside the run, holding the claim, for up to 2 hours from the first
refusal. When the forge accepts, the leaf continues to the pull request. When the
window closes first, the run holds and the leaf releases its claim to the owner as a
`transient` failure naming the head it kept. That release does not stop the drain
offering the crew or the host, and the task's next claim on that follower continues
the kept candidate ([distributed drain](RB-07-distributed-drain.md)).

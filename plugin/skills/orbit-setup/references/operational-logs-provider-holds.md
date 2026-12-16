# Operational logs: provider failure holds

## Contents

- [Provider failure holds](#provider-failure-holds)

## Provider failure holds

When a provider, not the work, fails, the step error carries a typed marker
and `provider=<name>`. Only the provider CLI's own stderr, terminal error or
failure frames set it; a transcript or tool output mentioning a rate limit
does not. Diagnose read-only: the hold lifts by itself and the next run
resumes the kept candidate. Do not clear state files, unblock or replay the
task, file a duplicate, or redispatch to force it.

This table describes owner-local runs. Claimed leaves use claim settlement:
`provider_unavailable` releases the claim to its owner instead of applying
the owner-local task hold.

| Marker | Meaning | Run outcome | Excluded crews | Base backoff |
| --- | --- | --- | --- | --- |
| `[provider_capacity]` | Selected model at capacity. | `held` (`provider_capacity`) | The run's crew; if the step ran on another provider or account, only the named account's crew (`account=<crew>`); for a default-login failure, the provider's crews without their own credentials. | 15 minutes |
| `[provider_unavailable]` | Unusable on this host, e.g. failed login. | Owner-local run: `held` (`provider_unavailable`) | As for `[provider_capacity]`. | 30 minutes |
| `[provider_refusal]` | Content policy refused the task. | `held` (`provider_refusal`) | Every crew of the refusing provider. | 24 hours |
| `[provider_limit]` | Account hit a usage limit. | `held` (`provider_limit`) | The failing account's crews on that provider; if the failure names a model and some of them run a model containing it (case-insensitive), only those. | Until the reported reset (below) |

Capacity starts at 15 minutes and doubles per earlier provider-failure hold on
the task in the last 24 hours, with the exponent capped at six. Six earlier
holds give `15 minutes × 2^6 = 960 minutes` (16 hours); seven give the same
16-hour capacity maximum. Unavailability starts at 30 minutes and the same
doubling reaches the 24-hour cap. Refusal lasts 24 hours.

A new hold keeps exclusions from a still-standing earlier hold and uses the
later `not_before`. A usage-limit reset later than 16 hours can therefore keep
a task held beyond a capacity failure's calculated backoff.

A usage-limit hold lasts until the provider's reset, clamped to 5 minutes–7
days; with no readable reset it starts at 30 minutes and doubles per earlier
usage-limit hold on that provider account in the last 24 hours, up to 6 hours.

On a host where a newer gating reading below 100% of the same provider account
is stored after the hold (with no live exhausted window covering those crews),
the usage-limit hold stops excluding the covered crews without changing task
status; capacity, unavailability and refusal holds are unaffected.

A crew with its own credentials is its own account (`account=<crew>` in the
marker): a limit, capacity or unavailability failure excludes it alone.
Otherwise the failure is the default login's and excludes only crews without
their own credentials. A refusal excludes every crew of the provider.

An unavailability hold names the host: a failed login excludes crews only
there, while crews excluded by an earlier still-standing capacity, limit or
refusal hold stay excluded on every machine. A claimed run another host's
provider refused releases its claim the same way; the owner records the hold
from its own crews.

Until release, the drain gives the task to a non-excluded crew: its own crew or
pool, then other enabled members of its purpose or type pool, its complexity
pool, then the workspace default.

Exception: under the default `workflow.provider_limit_explicit_crews = wait`, a
usage-limit hold on the task's explicit crew (`crew_source` `explicit`, or a
legacy pin) waits in the backlog until release; under `pool` it draws from its
complexity pool, then the workspace default. The draw source names the hold.

With no crew left, `orbit run readiness` reports `reason: "provider_backoff"`
and the release time. A run with an explicit crew input ignores the hold. The
hold ends at release or any later status change; do not move the task to lift
it.

A held run commits the candidate on its branch and pushes it to the candidate
ref on the origin (no branch or pull request); the next run resumes it, so
nothing needs re-running by hand.

Inspect read-only:

```bash
orbit run show <run-id> --no-reconcile --json
orbit task show <task-id>
orbit run readiness <task-id> --json
```

Plain `orbit run show` can reconcile a stale run, release task reservations
and settle orphaned pull claims; `--no-reconcile` reads stored records only.

`orbit run show` names the marker (with `account=<crew>` for a crew account),
diagnostic code, and `held` or `failed`. `orbit task show` keeps the task in
`backlog` under a `provider_failure_hold` history event naming class, provider,
excluded crews, release time and run.

`orbit run readiness` reports `reason: "provider_backoff"` with that run, class,
excluded crews and release time; eligibility commands never clear it. Check
`orbit run readiness --help`, `orbit run show --help` and `orbit task show
--help` on the host before scripting the output.

Two lookalikes. An unavailability host outage is recorded for this host only:
until its backoff lapses the local drain draws no task onto that crew, and
moving the held task through another status does not lift it. Sign the provider
in again there; tasks draw the crew once it lapses.

A provider usage-budget wait reports `reason: "provider_limit"` with a `Provider
limits:` line naming each gated window, its gate deadline (`until`), and skipped
crews; `orbit doctor` warns on the provider's `provider-limits` row.

Nothing failed: admission retries the crews after the gate deadline (at spend
expiry for a ledger budget reading, at reset or lifetime for an exhausted
reading unless a newer covering reading below 100% removes an older `error` row
sooner, or at the earlier of lifetime and six hours after observation for a
stored non-exhausted reading).

The sweep clock reads Antigravity (`agy usage --json`) and Grok (its billing API)
directly at most once every five minutes while the host has an enabled crew on
them; Claude, Codex and Muse refresh after runs. Ledger readings are recomputed
on each read and are not subject to the six-hour cap.

A stored non-exhausted reading stays visible (with `gated` false) until its
reset or lifetime, and stops steering weekly usage pressure at that same
six-hour deadline (leaving pressure neutral when no other qualifying weekly
window applies).

Thresholds and budgets: [configuration-settings-workflow.md](configuration-settings-workflow.md#common-settings).
When the scheduled task pilot withholds dispatch, its reason names the
provider or crew, backoff end, failing run and skipped crews. Once the hold
lifts, the pilot redispatches without operator action after the routine's
debounce; the first tick after lifting only starts the debounce.

---
type: context
summary: "What Orbit does as a provider account nears its usage limit, and how to set the threshold, spend capacity about to reset, and budget a provider that reports no usage."
created_date: 2026-12-10
reader: "an operator whose tasks wait on a provider limit, or who sets how Orbit spends an account's capacity"
question: "what happens as an account nears its limit, and how do I set that?"
---

# Provider usage limits

As an account nears a usage limit, Orbit stops sending work to the crews on it until the limit resets. You set the threshold, whether capacity about to reset is spent first, and a budget for a provider that reports no usage. A crew is a named provider and model; see [Define a crew](06-crews.md#define-a-crew).

**On this page**

- [Stop sending work to an account near its limit](#stop-sending-work-to-an-account-near-its-limit)
- [Spend capacity that is about to reset](#spend-capacity-that-is-about-to-reset)
- [Set a budget for a provider that reports no usage](#set-a-budget-for-a-provider-that-reports-no-usage)

<a id="provider-usage-limits"></a>

## Stop sending work to an account near its limit

Orbit reads each provider account's usage on this host, and stops sending work to a crew
whose account is at or near a limit. A provider account is the provider's default login,
which every crew without [`env`](19-crew-accounts.md#give-one-crew-its-own-account) shares. Each crew that
sets `env` is an account of its own.

A [provider failure hold](07-crew-recovery.md#provider-failure-holds) learns of a limit
only after a run fails on it. Delivery admission also reads this host's limit record
before dispatch. It stops routing to a crew whose provider account, as logged in here, is
at or near a window's limit.

```toml
[workflow]
provider_limit_overrides = ["claude:80", "grok:100", "codex:off"]
provider_limit_budgets = ["grok:30usd/5h"]  # none by default
provider_limit_explicit_crews = "wait"      # or "pool"
```

### When a crew counts as limited

A crew is limited while a live, gating reading of its provider account is exhausted, or
at or above that account's threshold. The threshold is the account's
`provider_limit_overrides` entry, else a fixed 90%.

- **Model readings.** A reading that names a model, such as Claude's `seven_day_opus`,
  limits only crews whose model contains that name, ignoring case. Any other reading
  limits every crew of the account, aliases included.
- **Readings belong to one account.** A reading taken under the default login, such as
  Claude's `five_hour` and `seven_day` subscription windows, never limits a crew that
  sets `env`. A reading taken by such a crew limits only that crew.
- **A crew with `env` and no reading** is gated only by its own budget, if it has one.
- **Its threshold** is its own override, such as `opus-credits:95` or `opus-credits:off`.
  Else it is its provider's, else 90%.
- **A bad override fails load.** An override that names an undefined crew, or a crew
  without `env`, fails load and names it.
- **At `100`**, only an exhausted window gates. A reading at 99% gates nothing.
- **An overage window** (`gating` off) never gates.

How long a reading counts as live is under [How long a reading gates](21-crew-details.md#how-long-a-reading-gates).

### Turn the gate off for a provider

`provider:off`, such as `codex:off`, is the provider-level fallback for that provider's
accounts without an explicit override. It turns that fallback gate before dispatch off.

- Every live reading of an account governed by the `off` fallback is still
  recorded and shown, with `threshold` `off` and `gated` false. A crew account
  with its own numeric override keeps that numeric `threshold` and can still
  have `gated` true when a reading qualifies.
- No reading of that provider limits a crew without its own override at admission, in a
  drain or ship draw, or in the pull window. That covers an event reading, an observed
  usage-limit failure and a ledger budget reading.
- A crew account with its own numeric override is still gated by that override. For
  example, `claude:off` alongside `opus-credits:95` still lets a live qualifying reading
  of the `opus-credits` account gate that crew. An account with its own `off` stays
  ungated.
- `orbit doctor --all` shows the `provider-limits:<provider>` row saying gating is off for the
  default login, when an enabled crew uses it. If no enabled crew uses that
  account, there is no such row. A crew account has its own
  `provider-limits:<provider>/<crew>` row; its readings keep a numeric threshold
  and can still be gated when that crew has a numeric override. The dashboard
  applies the same per-account thresholds.
- A run that then fails on a usage limit still records the task's provider failure hold.
  `off` disables only the gate before dispatch.
- Removing the entry gates the same readings again, at 90%.

`off` is not a percent, so it does not change the arithmetic of
[`provider_limit_budgets`](#set-a-budget-for-a-provider-that-reports-no-usage).

### What waits and what is drawn again

The limit gate before dispatch applies to delivery admission: the crew draw of drains and
`orbit run ship`, and the pull window. What happens depends on where the task's crew came
from.

| The task's crew | At a limit |
|---|---|
| From a purpose pool (`purpose:<purpose>`) | Drawn again from the pool's unlimited, enabled, positive-weight members, keeping their weights and the run's allowlist. With none left, it continues as a pool task does |
| From a pool or the default (`pool:<tier>`, `default`), or none | Limited members are removed and the rest renormalized, as with `--allow-crew`. Drawn again from the unlimited members of the current complexity pool |
| From a type pool (`type:<type>/<tier>`) | Drawn first from its type pool's other unlimited members; see [Type pools at admission](21-crew-details.md#type-pools-at-admission) |
| Named (`explicit`, or an older pin) | `wait`, the default, keeps the task in the backlog, except that an `auto-task:*` task is still redrawn from its complexity pool unless an operator changed its crew after an earlier reassignment. `pool` draws from the unlimited members of its complexity pool |
| An explicit run crew (`--input crew=<name>` on `orbit run job`) | Not gated. It is the operator's decision. `crew_selection.provider_limit` records the limit |

Admission writes a changed crew back to the task as `redraw:provider_limit`. A weighted
[usage-pressure draw](#spend-capacity-that-is-about-to-reset) is the exception: it keeps
the task's `crew_source`.

With every member limited, the task waits. Filtering never falls through to
`workflow.default_crew`, which is usually the most expensive crew and often on the same
provider.

Other draws handle limits more lightly; see
[Which draws the limit covers](21-crew-details.md#which-draws-the-limit-covers).

### See why a task is waiting

A redrawn task's `crew_selection.source` names the limit. A task left with no unlimited
crew waits with `reason: "provider_limit"` in `orbit run readiness --json`, and this
detail:

```text
<provider> <window> at <used>% (limit <threshold>%) until <gate-deadline>; crews <list> skipped
```

The `<gate-deadline>` depends on the reading:

| Reading | Gate deadline |
|---|---|
| A ledger budget reading | Its spend expiry |
| An exhausted reading | Its lifetime (an `error` row is removed earlier once a newer reading of the same account below 100% covers the limited model; a Claude model's limit is [covered only by a reading of that model](21-crew-details.md#how-long-a-reading-gates)) |
| A stored reading that is not exhausted | At most six hours after `observed_at` |

The wait lifts by itself at the next admission pass after the gate deadline, or sooner
when a fresher reading below 100% clears an older `error` row. For Antigravity,
the sweep clock reads usage directly at most once every five minutes while the host has an
enabled crew on that provider; Claude, Codex and Muse refresh after a run completes. This
does not claim the provider account has already reset when the six-hour cap lifts.

- An `orbit run ship` that names such a task still runs it, on its usual draw.
- A standing [provider failure hold](07-crew-recovery.md#provider-failure-holds) that
  leaves no crew reports `provider_backoff` first.
- Operator steps are in the runbook:
  [stuck job runs](../runbooks/RB-30-environment-and-provider-holds.md#a-task-waiting-on-a-provider-usage-limit).

`orbit attention` raises a `provider_limit_wait` item for a backlog task with that
readiness wait, once both of these hold:

1. It has waited at least an hour since it became ready.
2. The limit resets more than an hour later.

A crew switched off with `[crews.<name>] enabled = false` is not this wait.
Admission draws another enabled member of that task's pool, or the drain skips
that task. Attention does not report the disabled crew as `provider_limit_wait`.

A shorter wait, or one whose reset is within the hour, raises nothing. So a five-hour
window running out stays quiet. The item names the crew, provider, reading, reset and
host, and suggests a next step. For a pool-drawn crew, clear the crew so the next pass
draws again. Otherwise set another crew. Waiting for the reset is always an option.

### Where limits show

Every surface shares admission's view of live readings: liveness, threshold and crew
rules. None shows a crew as runnable while admission skips it.

| Surface | What it shows |
|---|---|
| `orbit run readiness` | A `Provider limits:` line per gated reading, and each waiting task's detail. See [Readiness output](21-crew-details.md#readiness-output) |
| `orbit run show` of a drain | `Task <id>: provider_limit (<detail>)` for each waiting task. See [Limits on pull drains](21-crew-details.md#limits-on-pull-drains) |
| `orbit attention` | `provider_limit_wait`, as above |
| `orbit doctor --all` | A `provider-limits:` row per account, including info rows. See [Doctor rows](21-crew-details.md#doctor-rows) |
| The dashboard | The provider strip, the Settings › Crews **Limit** column and the Drain card. See [The dashboard provider strip](21-crew-details.md#the-dashboard-provider-strip) |
| Owner readiness | A task held back by an executor's limit. See [Owner readiness](21-crew-details.md#owner-readiness) |

<a id="usage-pressure-draws"></a>

## Spend capacity that is about to reset

```toml
[workflow]
crew_selection = "usage_pressure"   # default "static"
```

With `workflow.crew_selection = "usage_pressure"`, crew pool draws spend weekly capacity
that is about to reset before capacity that is not. A Claude week 10% used with six hours
left has a pressure of about 25. It wins over a fresh Codex week, with a pressure of 1.

### How pressure changes the weights

Each pool member draws on `weight × clamp(pressure, 1/8, 8)`. The pressure is its crew's
[weekly usage pressure](21-crew-details.md#weekly-usage-pressure) on this host.

- Tickets are whole numbers: the effective weight times 1000, rounded. A weight-1
  member at the `1/8` floor keeps 125 tickets.
- A positive weight never rounds to zero, and a weight of `0` stays undrawable.
- A draw with a single candidate has nothing to weigh.
- The multiplier follows each caller's existing membership filters. Task admission
  applies it before the run's `--allow-crew` list. Other draws apply it after their
  existing filters.
- Narrowing by provider threshold depends on the caller; see
  [Draws usage pressure covers](21-crew-details.md#draws-usage-pressure-covers).

### An exhausted member

A member whose live reading is exhausted holds zero tickets, not the floor. Exhausted
means flagged exhausted, or at 100%, with its reset still ahead. This holds while another
member the draw can actually take still has quota.

- "Can actually take" means a positive weight that the run's `--allow-crew` list permits.
- A crew the list excludes is never that alternative. So the only allowed crew keeps its
  floor tickets when an excluded crew has quota.
- With no such alternative, the exhausted member keeps its weighted tickets. The pool
  draws as it would without exhaustion.

A reading above the provider threshold that is not exhausted is different. In a draw
without threshold narrowing, a reading at 95% with a 90% threshold keeps its weighted
tickets, and may still win. `provider_limit_overrides = ["<provider>:off"]` turns off
readings governed by that provider fallback, so they are not exhausted for this draw.
A crew account with its own numeric override still uses that threshold.

Under `static`, or with the keys unset, every seeded draw uses its original configured
weights and consumes the same random tickets. Recorded members have no pressure fields.
The pressure is this host's reading: a drain admitting on this host weighs its own
readings.

What usage pressure covers, and what it records, are under
[Details](21-crew-details.md#draws-usage-pressure-covers).

<a id="budgets-for-providers-that-report-no-usage"></a>

## Set a budget for a provider that reports no usage

Orbit learns of Grok and Gemini limits when a run reports exhaustion. To set an
earlier threshold, configure a budget. Other accounts without a usage reading can
use the same fallback.

`provider_limit_budgets` declares your allowance per rolling window. Orbit then gates the
provider before the allowance runs out.

```toml
[workflow]
provider_limit_budgets = ["grok:30usd/5h", "opus-credits:200usd/30d"]
```

- **Format.** `provider:<amount><unit>/<window>`. The amount is positive, in `usd` or in
  whole `tokens`. The window is `<n>h` or `<n>d`, up to 31 days. Name each provider once.
  `xai` is stored as `grok`. There are no defaults. Load and `orbit config set` reject a
  malformed entry.
- **Crew accounts.** An entry may name a crew that sets [`env`](19-crew-accounts.md#give-one-crew-its-own-account)
  instead of a provider, such as `opus-credits:200usd/30d`. It reads only that crew's own
  spend, and gates only that crew.
- **Provider budgets.** A provider's budget reads only its default login's spend: the
  invocations of its crews without `env`. A name that is a provider is the provider. An
  entry that names an undefined crew, or a crew without `env`, fails load and names it.
- **This host only.** Interactive use and other hosts on the same login are invisible.
  Set the budget below the account's allowance, and keep the provider's own failure as
  the backstop.

How the reading is computed is under [How a budget reading works](21-crew-details.md#how-a-budget-reading-works).

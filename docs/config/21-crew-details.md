---
type: context
summary: "Reference for the odd cases of crew selection, effort, human crews, credentials, usage limits, usage pressure and budgets, for someone changing Orbit or debugging one."
created_date: 2026-12-10
reader: "a contributor changing Orbit's crew code, or an operator debugging an odd case"
question: "what exactly does Orbit do in this odd case?"
---

# Crew details

This page says exactly what Orbit does in each odd case of crew selection, effort, human crews, credentials, usage limits, usage pressure and budgets. Each part stands alone.

Some parts mention hosts working together. The owner is the host that holds a
workspace's tasks. A follower is another host that runs a pull drain: it pulls tasks from
the owner and runs them. A task a follower takes this way is a claimed leaf.

**On this page**

- [Task crews](#task-crews)
- [Type pools](#type-pools)
- [Effort](#effort)
- [Orbit's own work](#orbits-own-work)
- [Human-crew tasks](#human-crew-tasks)
- [Credentials](#credentials)
- [Usage limits](#usage-limits)
- [Usage pressure](#usage-pressure)
- [Budgets](#budgets)

## Task crews

### What a crew change records

At creation, a `crew_assigned` history entry records where the crew came from:
`explicit`, `pool:<complexity>`, `type:<type>/<tier>`, `purpose:<purpose>` or `default`.
The entry is a second write, made after the task is inserted. If it fails, the task is
still created and returned, and the failure is logged.

A redraw is logged as `crew_redrawn`, with the previous and the new crew and source. It
happens in the same change that moved the complexity.

- A crew you named stays, even when an update names the same crew a pool had already
  chosen.
- `task update --crew <name>` names a crew. `--crew ""` draws again.
- Every stored change records who made it, the crew before and after, and whether it was
  named or drawn.

Each `crew_assigned` and `crew_redrawn` entry also carries a typed `decision` of kind
`crew_assignment`, with the crew and `crew_source` before and after. For entries written
before that field existed, Orbit reads the same facts from the entry's note.

### Tiers and the pilot

The tiers are `low`, `medium`, `hard` and `xhard`. The task pilot never moves a task out
of `xhard`.

If the pilot returns `unassessed` for a task that already has a tier, the task keeps that
tier and its pool. It is held on its unresolved footprint until the pilot assesses it
again.

The pilot may leave `recommended_crew` out, or null, when the checkout it inspects has no
workspace configuration.

### Usage limits at creation

Creation, clearing a crew and a complexity change all skip pool members covered by this
host's live [usage limits](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit). The skip
happens before the image-capability filter and before weighting.

### Hosts and operating systems

A crew's executor may run on one operating system only (`host_os`). At creation, Orbit
keeps such a crew when another host that serves this workspace can run it. The task then
keeps the drawn crew and waits for that host. The same holds when clearing a crew or a
complexity change draws again.

A host serves this workspace when both of these hold:

1. It is in the owner's host registry. `orbit host list` shows each host's recorded
   `host_os`, read from the host at `orbit host add`.
2. It holds an execution claim in this workspace from the last seven days.

Registration alone does not count. A registered host that serves only other workspaces
changes nothing. A follower that stops pulling ages out after the seven days, and its
OS-only crews stop being drawn. Tasks already drawn keep their crew and wait.

Other rules:

- With no serving host of the needed OS, the draw skips the crew.
- Admission on each host, and activity and purpose-pool draws, filter by the executing
  host alone.
- Before they draw, creation, clearing a crew and a complexity change also drop
  complexity-pool crews whose executor cannot match the task's `os:` tags. If that
  empties the pool, the task gets `default_crew`.
- A tag edit made in the same update supplies the tags for that draw.
- A task with no `os:` tags can still draw a crew that only a follower can run.
- A crew you name that cannot match the task's `os:` tags is refused before anything is
  saved.

### What admission checks

| The task has | Admission does |
|---|---|
| A pool crew that is still an enabled, positive-weight member for the current tier | Keeps it |
| A pool crew that no longer fits, a `default` fallback, or no crew | Draws from the current pool, then [the default chain](06-crews.md#the-default-chain) |
| A crew you named | Keeps it. A `default` fallback is never treated as one |

For a task with no `crew_source`, Orbit recovers the source from older assignment
history. A crew with no assignment evidence at all counts as named.

### The write-back after admission

`task.crew` normally names the latest delivery crew. After a released task changes
complexity, it can show the new automatic assignment for future work. The prior
run retains its actual crew and selection evidence. When admission runs a task on a
different crew, it writes that crew back. It records a `crew_source` naming why, and a
`crew_assigned` entry, such as
``crew changed from `muse-wonder` to `luna` by experiment exp-4e3e0399 arm cheap-pool``.

The source is `experiment:<id>/<arm>` for an experiment arm's crew overlay. Otherwise it
is `redraw:<reason>`, with a reason from
[See what was chosen, and why](06-crews.md#see-what-was-chosen-and-why).

| Rule | Detail |
|---|---|
| It is not a standing assignment | The next admission draws again from the pool, the experiment arm or the run's crew |
| It lands only once the run is durably admitted | A refused or disabled submission changes nothing. Neither does a keyed resubmission that resolves an existing run |
| It applies only while the task still names the crew the draw read | A task edited in between is left alone |
| A terminal task is never rewritten | |
| It can replace a crew you named | Only when a run crew or a provider hold overrode it. The history names the earlier crew, and `orbit.task.update` names it again |

A claimed leaf draws its crew on the host that executes it. The owner writes the leaf's
reported crew back when the leaf settles, as `redraw:claimed_leaf` unless an experiment
chose it. Only the settlement the owner commits writes it. A replayed settlement,
including one that overlapped the first, returns the original receipt and leaves the
crew alone.

`orbit migrate --backfill-task-crews` repairs tasks admitted before the write-back
existed. It records them as `crew_source: backfill:admission`. It preserves a
newer explicit assignment or recorded redraw for future work.

### Allowlists

With `--allow-crew`, the draw is made over the permitted members only, and their ratios
are kept.

- A pool with no permitted positive-weight member cannot be drawn from.
  `orbit run readiness --allow-crew <crew>` reports `crew_not_allowed`.
- Without `--allow-crew`, readiness and the dashboard's Drain card apply the live drain's
  own set, and report it as `capacity.allowed_crews`.
- When a crew drawn earlier from a purpose, type or complexity pool is now excluded,
  admission draws again from permitted members of the current pool. An allowlist
  cannot reopen a previous complexity tier. Orbit records the crew
  that ran on the task and the run.
- A crew you named, or an older pin, waits. So does a task whose pool has no permitted
  member.
- The allowlist also applies to system and review activities at dispatch.

### A pool crew that stays excluded

A positive-weight crew in a complexity or type pool can be excluded on every admission
pass. After at least two minutes and two passes, Orbit warns.

- `orbit run show` and readiness show a run-level warning.
- On an owner drain, Orbit also files a deduplicated automation friction, its record of
  a process problem. On a follower, it raises a structured `crew_pool_excluded` warning
  signal instead.

Two kinds of exclusion keep the run-level warning but file no friction:

- a provider usage window with a known reset time, since it lifts by itself at the
  reset;
- a crew that an operator's `--allow-crew` window leaves out on purpose.

A crew that is also unset, or excluded for another reason, still files its friction.
The streak resets when the crew is available again, or leaves the pool. Reading
readiness alone never advances it.

### What a run freezes

The admitting run captures the pools in effect in its input, as `auto_crew_pools`. Its
descendants inherit them. Retries and resumes keep them.

Each admitted leaf records `crew` and `crew_selection`, shown as `Crew Selection:` in
`orbit run show`. `crew_selection` holds the task ID, the complexity, the source, and the
eligible members as `[{name, weight}]`, after the allowlist is applied.

Under [usage pressure](20-provider-limits.md#spend-capacity-that-is-about-to-reset), each member also has
`pressure` and `effective_weight`. A run admitted before [ORB-22804] may carry a
`performance` factor for each member.

## Type pools

### Type pools: sources and notes

A type-pool draw records `crew_source: type:<type>/<tier>`, such as `type:ui/hard`. Its
`crew_assigned` or `crew_redrawn` history names that source, and `orbit task show` prints
it.

In `orbit run show`, `crew_selection.source` keeps that `type:` value while the task
keeps its assigned member. A draw from the whole pool records the pool's key,
`workflow.type_complexity_crews.<type>.<tier>`.

Notes are added to the source in this order:

1. `; provider hold excludes <crews> until <time>` or `; provider limit: <detail>`, from
   the hold or limit that applies to it;
2. `; usage pressure`, when usage pressure weighs the draw.

OS filtering and usage-pressure weights apply to type-pool members as they do to
complexity-pool members.

### Type pools: when they draw

A type pool is drawn from at creation, on `task update --crew ""`, on a complexity change
before admission, and at a fresh admission.

A pilot assessment or direct update that changes the assessed tier can redraw a
pool, type or default assignment on proposed, backlog or someday work after
delivery ends. Orbit checks for live reservations, claims and retained candidates.
A linked run must be local and have a matching terminal selection. Held or
interrupted runs keep their assignment. A redraw records the new source even if
the same crew wins both tiers. It does not release holds or start another run.

Editing a task's tags or context files can move it to another type. If the task is
proposed, backlog or someday work that no run has reserved, and its source is a pool,
type or default, it is drawn again in the same update, as a complexity change does.

Such an edit does not change the crew or source of:

- an admitted delivery, including a stopped run and a preserved candidate;
- in-progress or review work;
- work reserved by a delivery run that has not ended, or by a protecting execution claim,
  even before setup binds the run to the task.

Other rules:

- Scope metadata still changes under its existing authority rules. It never rewrites the
  crew or model a run recorded, and never logs a redraw for a crew that did not run.
- Local admission serializes selection, run insertion and the write-back with task edits.
- An authorized recovery or requeue lets a fresh admission read the updated type, and
  record the crew it selects. A candidate resume keeps the source of its original
  admission.
- Explicit, audited crew corrections keep their existing authority rules.

### Type pools at admission

Admission keeps a `type:` crew while the task still has that type and tier, and the crew
is still an enabled, positive-weight member. Otherwise the task draws from the pool it
now routes to.

When a failure hold covers the crew, admission draws from the pool's other members, then
the complexity pool, then `default_crew`.

When a usage limit covers the crew, admission draws from the pool's other unlimited
members, then the complexity pool. With every member limited, the task waits. Filtering
never falls through to `workflow.default_crew`, which is usually the most expensive crew
and often on the same provider.

A claimed leaf on a follower keeps the owner's type-pool crew. The exception is a
verified [model refusal](07-crew-recovery.md#when-an-account-cannot-use-a-model) for that
crew on the follower. The follower then draws from the type and tier named in the
snapshot's crew source.

## Effort

### What an auto-effort draw records

These record the resolved `<crew>@<effort>`, never `@auto`: the run, its crew selection,
the reviewer record, the Implementers, Pilots and Reviewers analytics tables, and
experiment readouts.

An implementer's `crew_selection` carries `auto_effort`, with these fields:

- `requested` and `resolved`;
- `policy`;
- `basis`: `band`, `fallback` or `escalation`;
- `band`, the index of the matching band;
- `explored`;
- `signal`.

A frozen activity draw and an admitted reviewer carry the same record. Their `source`
ends with `auto effort opus@auto -> opus@medium (band 2)`.

A task keeps its `@auto` member while the effort it resolves to moves. The next admission
resolves it again, against the task's current tier and footprint.

A task-pilot run draws one crew from its pool, as before. When that pool has `@auto`
members, preparation also splits partitions so each resolves to a single effort. That
holds for whichever `@auto` crew the run draws. Each partition freezes its own
`<crew>@<effort>` in the run's crew draws, under
`workflow.purpose_crews.task_pilot#pilots:<partition>`.

### Trying other efforts

A fixed share of `0.1` (10%) of seeded draws dispatches at another effort that the
crew's bands or table name. So each side of a cutover keeps getting data.

An explored draw records `explored: true`, with the `policy` reference it replaced. Its
source says `explored`.

The roll is seeded so that a retried selection resolves alike. It is seeded by the task
for implementers, by the run and partition for pilots, and by the run and candidate head
for reviewers. A task's creation draw never explores.

### Pilot escalation

A pilot that ran at an `@auto` effort can be run again once, at a higher effort. That
happens when the pilot does either of these:

- raises the task above its filed tier, to one whose band maps to a higher effort;
- reports confidence `medium` or `low`. The target is then the highest effort the crew's
  bands name.

The apply step holds that valid assessment back as `escalated`. The run's repair round
pilots the task again at the higher effort, under
`workflow.purpose_crews.task_pilot#repair_pilots:<partition>`, with basis `escalation`.

The higher-effort assessment is the one applied. The repair round never escalates again.
An effort at or below the one the pilot ran at never escalates.

### What a launch records about effort

Each provider launch records its resolved crew, model and `reasoning_effort` before the
process starts. It does so after crew and inline precedence, and after configuration
admission.

- `null` means no effort option was rendered, so the provider's default applied.
- `"unknown"` marks history without a dispatch record.
- Editing a crew never changes these records, and audit history is not backfilled.

`orbit run show --json` and `orbit.run` action `show` expose `agent_executions` on the
run and its displayed steps. That includes retries and interrupted launches. The
dashboard shows the same provenance on run detail and step rows.

### Effort in scorecards and experiments

Scorecard rows are one per model and recorded effort. Each row's `effort_breakdown`
lists completed invocations for that model and its contributing crews, at every recorded
effort. It gives counts, linked tasks, duration, tokens and provider-reported cost.

Those counts are not the row's scored units. Scored units count each unit once, under its
main invocation's effort. The dashboard and `orbit agent show` label the list that way,
and name each crew.

The top-level scorecard `effort_breakdown` covers completed workspace invocations in the
selected window. `effort_population` names that population.

Experiment arms include the completed invocations linked to their enrolled tasks. Managed
usage buckets break down by actual crew, model and effort. Null or default effort, and
historical unknown effort, stay separate.

## Orbit's own work

### How an activity draws from a pool

A pilot, recovery or auto-fix activity names its purpose as
`crew_config_key: workflow.purpose_crews.<purpose>`. An older asset may still name
`workflow.<tier>_complexity_crews`, which draws that pool directly.

The run draws once per pool, on its first such dispatch.

- The pool's weights apply.
- Disabled crews, and crews outside the run's `allowed_crews`, are skipped.
- Crews at a [provider usage limit](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit) are
  skipped while another member is left.

Every later dispatch of that pool in the run, and a resume, reuses the draw. The run's
state records it, with the eligible members.

An empty or wholly disabled pool falls back to `workflow.default_crew`, as an unassigned
task does. The recorded draw says so.

### Pilots and triage need a crew that can inspect source

The task pilot and escalation triage inspect pinned source with a CLI's own native
file-read and command tools. So their draws keep only crews whose provider has a CLI
runtime, and whose executor declares
[`inspection_args`](31-provider-capabilities.md#let-a-pilot-inspect-source).

A pool with no such member passes to the next tier up, then to `workflow.default_crew`.
When that cannot inspect either, the activity fails with `inspection_crew_unavailable`,
before a provider launches. The recorded draw names the filter and the crews it skipped.
The failed step records `inspection_crew_unavailable` as its error code. A pilot that
fails this way says nothing about its tasks, so they are not held and a later drain
pilots them again.

Trust in an inspection still comes from its result. Each result reports the `HEAD` and
tree it observed in its checkout. The apply step refuses a result whose proof is missing
or differs from the pinned source. For triage, `orbit.task.block_triage` refuses it.

A pilot-warning triager is drawn by weight, seeded by task, from the inspecting members
only. For a pilot warning, the crew that wrote the held assessment is passed over while
the pool offers another. A pool with no inspecting member keeps the hard-tier route: the
next tier up, then `workflow.default_crew`, as above.

The recorded draw names its source as `purpose:pilot_warning_triage`, or as
`pool:<tier>` or `default` on the hard-tier route. It appears in each prepared task row
(`crew_source`) and partition (`draws`).

### Old pool keys

The config-file aliases for these renamed keys were removed. In `config.toml`, each old
key now warns as an unknown config key and is ignored on load (not translated);
`orbit config set` refuses it, and `orbit doctor --fix-retired-config-keys` removes it.

| Retired config key | Replacement key |
|---|---|
| `workflow.final_recovery_crews` | `workflow.purpose_crews.final_recovery` |
| `operation.review_crew` | `workflow.purpose_crews.review` |
| `workflow.purpose_crews.ci_failure_sweep`, `dependabot`, `merged_head_repair` | `workflow.purpose_crews.sweep_tasks` |

Persisted references and activity bindings remain separate from `config.toml` keys:

- Tasks and runs recorded under the old sweep purposes keep resolving. A `crew_source` of
  `purpose:ci_failure_sweep`, `purpose:dependabot` or `purpose:merged_head_repair`, and a
  `crew-purpose:` tag naming one, read as `sweep_tasks`.
- The final-recovery activity's `crew_config_key` binding keeps the old
  `workflow.final_recovery_crews` name, so draws earlier runs froze under it resume.

`workflow.system_crew` is also an ordinary unknown config key: loading warns and ignores
it, and `orbit doctor --fix-retired-config-keys` removes it (there is no single
replacement key; system work routes through the complexity pools). Orbit no longer defines
a built-in `system` crew, or aliases it to `[crews.qa]`.

A template, job or activity that still names `crew: system`, or
`crew_config_key: workflow.system_crew`, resolves through the pools with a warning. A
template goes by its complexity. A job or activity step goes through `medium`. A
`[crews.system]` table you wrote yourself is an ordinary crew, and keeps working wherever
it is named.

## Human-crew tasks

### Human-crew tasks are never run

- A drain or a pull follower skips a human-crew task, even when `--allow-crew` names the
  crew. `--allow-crew` accepts a human crew's name, but it admits nothing.
- `orbit run readiness` reports the task with reason `human_crew`, and the crew.
- An explicit ship of the task admits nothing. The dashboard shows no Ship control for
  it.

### Human-crew tasks are never piloted

- The task pilot leaves the task out (`human_crew`), and refuses an explicit request
  (`task_pilot_human_crew`). It records no assessment, warning or hold on the task.
- A task-pilot run that names a human crew still starts. That crew is not the run's
  agent crew. Prepare leaves the task out, and the run keeps an agent crew.
- An approve-proposed drain does not select the task.

## Credentials

### Task identity is Orbit's

`ORBIT_TASK_ID`, `ORBIT_ACTIVE_TASK_ID` and `AGENT_TASK` are reserved for Orbit's task
identity.

- Load refuses an `ORBIT_*` name in `env`, so only `AGENT_TASK` can be written there.
  It loads, but is then dropped before the provider starts. An `AGENT_TASK` entry in a
  crew does not set the provider identity.
- CLI dispatch clears all three names from every provider environment. That includes
  values inherited from the launching process, listed in `pass`, or mapped by a crew's
  `env`. The auth probe clears them too.
- An activity bound to one task sets all three to that task's ID. An unbound or bundled
  (multi-task) activity receives none, whatever the crew names.

The [execution reference](10-execution.md#executionenv--the-agent-subprocess-environment)
states the same rule.

## Usage limits

### How long a reading gates

A stored reading stays live in the store until its `resets_at`. Without one, it stays
live for its window's length, or 60 minutes when that is unknown. An exhausted error
reading without a `resets_at` stays live for the first usage-limit backoff instead:
30 minutes. A newer gating reading of the same provider account below 100% that covers the
limited model removes an older `error` row early; a reading at 100%, of another account,
not covering the limited model, or older than the failure leaves it.

A reading that names no model covers every model, except on Claude. Claude can report a
model's window, such as `seven_day_opus`, only while that window is the limiting one. So a
limit on a Claude model is covered only by a reading of that model, and a later snapshot
that does not name the model's window neither removes nor ungates it.

| Reading | Gates crews until |
|---|---|
| Exhausted | The end of its full lifetime, or until a newer reading of the same account below 100% covering its model removes an `error` row |
| A ledger budget reading | Its calculated spend expiry, even when not exhausted. It is recomputed on each read, and the six-hour cap does not apply |
| Stored and not exhausted, even at or above the threshold | The earlier of its lifetime and six hours after `observed_at` |

The sweep clock reads Antigravity (`agy usage --json`) directly at most
once every five minutes while the host has an enabled crew on that provider, without
waiting for a run. A failed, timed-out or unreadable direct read leaves stored rows
unchanged and does not fail the sweep. Claude, Codex and Muse report usage only inside a
run, so they are still read after a run completes.

The six-hour cap also ends the reading's effect on
[weekly usage pressure](#weekly-usage-pressure). It exists because providers that report
usage only inside a run are read only after a run completes, and a gated crew does not
run. Without it, a weekly reading days from its reset would block its crews long after the
account had reset or been raised.

Past that six-hour deadline, the reading stays visible until its lifetime ends. It shows
`gated` false, and `stale` once the deadline passes, even on the same UTC date.
Admission can draw the crew again at the next pass, with no provider probe. Its run then
takes a fresh reading.

### Which draws the limit covers

The limit gate before dispatch applies only to delivery admission. System, review,
final-recovery and task-pilot crews are not subject to it.

- **Activity and review draws narrow instead.** Ordinary complexity and purpose activity
  draws skip limited candidates before weighting, while another eligible member remains.
  So do review draws. That includes the task-pilot, final-recovery, step-failure and
  PR-conflict-recovery draws.
- **The narrowing is lighter.** It never waits or redirects the way the delivery gate
  does.
- **Escalation-triage draws** do not narrow by provider threshold.
- **Failure holds.** Purpose and complexity-pool activity draws, final recovery included,
  also skip crews under a host provider failure hold for unavailability or capacity.
  That hold alone can withhold the task-pilot routine; see
  [When the task-pilot routine waits for a provider](07-crew-recovery.md#when-the-task-pilot-routine-waits-for-a-provider).

### Limits on pull drains

Each pass of a follower's pull drain reads its own store again. It advertises a timed
`provider_limit` exclusion for each limited crew that the run's `allowed_crews` permits.
Without an `allowed_crews` restriction, all limited crews are considered.

- These exclusions have an `until` time, and lift at that time within the same drain.
- A reset for a crew the run forbids is not advertised. It cannot affect the owner's
  reset forecast.
- Meanwhile, the owner never hands the follower a task on an excluded crew, with one
  exception below.

The exception is a task whose crew the system drew (`pool:<tier>`, `purpose:<purpose>`,
`type:<type>/<tier>` or `default`). When another member of its pool is runnable in the
follower's window, the owner offers the task on that member. The member is drawn by
weight from the pool's enabled, positive-weight members, and the follower runs the task
on it. The owner writes the crew back when the leaf settles, as `redraw:claimed_leaf`;
see [The write-back after admission](#the-write-back-after-admission).

| Case | What happens |
|---|---|
| Every pool member is excluded in the window | The task waits, with no offer |
| The task's own crew is excluded for a provider limit | The owner's receipt lists it under `provider_limited`, not `crew_unavailable`. The follower records it as `provider_limit` |
| A named crew (`explicit`, or an older pin) under `provider_limit_explicit_crews = "wait"` | Not drawn again on a pull |
| A named crew under `"pool"` | Offered on a runnable member of its complexity pool |

The owner's own provider readings apply only to owner-local work. Neither the owner's
admission answer nor a settlement supplies readings to the follower's window. Each
provider-limit exclusion names the host whose local store supplied it. The owner's
before-PR reviewer is not gated.

`orbit run show` of a pull drain shows each exclusion as
`excluded <crew> (provider_limit until <time>): <reading>; reading from host <machine-id>`.
The host is `unregistered` when the runtime has no machine identity.

`orbit run show` of any drain, local or pull, reads `Task <id>: provider_limit (<detail>)`
for each task kept waiting. The `idle:` line counts such tasks as
`waiting for a provider usage limit to reset`. A crew the follower cannot run for another
reason is still `crew_unavailable`. The dashboard run detail shows the same lines.

On a pull drain, the detail is the owner's reason:
``crew `<crew>` is excluded on the executor: <reading>; reading from host <machine-id>``.

### Readiness output

The text output has a `Provider limits:` line per gated reading. Examples are
`claude five_hour 93% >= 90% until 15:00Z: opus, sonnet skipped`, and
`claude/opus-credits 30d budget …` for a crew account. A deadline on another UTC day
includes its date. Each waiting task shows its detail. `Provider pressure:` and
`Crew pressure:` lines follow.

`--json` has a top-level `provider_limits` array of every live reading. Each item has
these fields.

| Field | Meaning |
|---|---|
| `provider` | The provider |
| `account` | Present only for a crew account's reading |
| `scope` | The model a reading names, else `null` |
| `window`, `used_percent`, `exhausted` | The window and how much of it is used |
| `resets_at` | The provider's reported reset, kept separate from `until` |
| `source`, `observed_at` | Where and when the reading was taken |
| `age_seconds` | The reading's age. Never negative |
| `stale` | True when its gate deadline has passed, or `observed_at` is an earlier UTC date than the snapshot |
| `gating`, `partial` | Whether the window gates, and whether the reading is a lower bound |
| `threshold` | The effective account threshold: a percent, or `off` when the provider fallback or the account's own override is off. A crew account's override takes precedence over the provider fallback |
| `gated` | Whether this reading gates now. False when its effective account threshold is `off`; a numeric crew-account override can still gate a reading even when its provider fallback is `off` |
| `until` | The gate deadline while `gated` is true. Once `gated` is false, the reading's reset or window lifetime, while the reading stays visible |
| `crews` | The enabled crews it covers |

The gate deadline in `until` is at most six hours after `observed_at` for a stored
reading that is not exhausted. It is the calculated spend expiry for a ledger reading,
and the reading's lifetime for an exhausted one.

The additive `provider_pressures` array lists every enabled crew account, with
`provider`, an optional `account`, `reports_usage`, `threshold`, `gated`, `crews`,
`pressure` and `pressure_window`. It adds `shares_default_login` when that `env` account
shares another enabled crew's credential, and no crew of the provider uses the default
login.

`crew_pressures` lists every enabled crew, with `crew`, `pressure` and `pressure_window`.
`pressure_window` names the binding `window`, the model `scope`, `used_percent` and
`resets_at`. It is `null` for neutral, unknown usage.

`provider_auth_failures` lists each host and provider account with an uncleared
authentication failure (`provider_unavailable`) in the last 7 days (by run recency: finish
time, else start time, else creation time). A failure clears when a matching run or
invocation of that provider account on that host (matched by machine ID when recorded),
started strictly after the failure, succeeds. When a failure remains open behind a busy
`provider.invocation.observed` stream, readiness checks the crew-indexed observations
first and then scans up to 20 additional 200-event pages backward so unrelated activity
does not keep a recovered warning standing. For candidate successful runs on still-open
host and provider pairs, it also checks up to 200 `provider.invocation.observed` events
per run so a crowded workspace or per-crew scan cannot fall back to owner configuration
or the crew-name account. A run that reaches that per-run cap is treated as potentially
observed and skipped for fallback inference. The run scan covers at most 200 recent
failures, 200 recent held runs and 200 recent successes. Each item has these fields:

- `host` and `provider`;
- `account`, present only for a crew that sets `env`, which is grouped and cleared on
  its own. A successful run with no trusted `provider.invocation.observed` event for
  that provider still clears the account the owner configures for its crew. When the
  owner defines that crew without `env`, such a run can also clear the crew's own
  account name. Once the run has an observation for that provider, neither inference
  applies: only a matching successful observation of the same account clears it. A
  successful observation of a different account, or a failed observation, leaves the
  standing failure in place;
- `runs`, as `run_id` and `at`, oldest first;
- `fix_command`: the executor's auth-probe hint, else the provider's re-login command.
  For a crew account, it names only the variable names its `env` passes (never secret
  values or local file paths) and omits the variable list when none are configured on
  this host.

Crew attribution uses the same recorded draws and verifier partitions as the routine's
[provider failure hold](28-crew-recovery-details.md#which-crew-a-pipelines-failure-counts-against). So a successful
pilot or recovery on another provider cannot clear the card. A failure or success outside
the 7-day window is not part of the projection.

### Owner readiness

In owner readiness, a backlog task waits with `reason: "provider_limit"` when an executor
holds its crew back for a live limit and no live executor would take it. Owner readiness
is `orbit run readiness --json`, the dashboard task row and its Readiness card.

- **A live follower executor** declared what it can run within the last ten minutes.
- **The owner's declaration** is live only while it is that fresh and its declaring drain
  run is still running. A fresh declaration whose run is terminal no longer counts. So a
  stopped owner drain never holds a task on its declaration.
- **An executor would take the task** if it could run its crew, or, for a pool-drawn
  crew, another member of its pool.
- **With no live census row of its own**, the owner's current readings count as one more
  executor.

When every eligible crew is limited, the reported `resets_at` is the earliest gate
deadline (`until`) that lets an eligible executor retry a crew. That is the calculated
spend expiry for a ledger reading, and the provider reset or lifetime for an exhausted
one. For a stored reading that is not exhausted, it is at most six hours after
`observed_at`. Its crew, provider, reading and host identify that limit. Named crews
under the `wait` policy keep their own gate deadline.

The entry carries a `provider_limit` object with these fields: `crew`, `provider`
(`null` when the owner does not configure the crew), `reading`, `resets_at`, `host` (the
machine whose reading holds it) and `pool_drawn`.

The task row reads `Provider limit · resets <time>`. The tooltip and Readiness card name
the reading and the next step. The wait clears on the first read after the task becomes
runnable.

### Doctor rows

`orbit doctor --all` shows `provider-limits:<provider>` for a provider's default login when at
least one enabled crew without `env` uses it. If no enabled crew uses that default
account, there is no bare provider row. A crew with `env` has its own
`provider-limits:<provider>/<crew>` row; look for it separately from the default-login
row.

| The account | Its row |
|---|---|
| Its provider reports no usage windows and it has no budget | `info`. Every provider except Codex, Claude, Muse and Antigravity reports no windows |
| It has a budget | Its `ledger` reading, such as `grok 5h budget 67%` |
| Its effective account threshold is `off` | Says gating is off, and lists its readings |

Each account row appends its raw weekly pressure, and its binding window and reset, or
neutral unknown usage.

A `provider-limits:workflow.purpose_crews.review` warning appears when that ungated lane
uses a gated provider. A `provider-limits:workflow.purpose_crews.pre_landing_review`
warning does the same for that pool while it is set.

Row meanings are in [health checks](../runbooks/RB-10-health-checks.md#provider-limits-checks).
`orbit doctor providers` shows the same per executor, in a `LIMITS` column, and as
`provider_limits` in `--json`.

### The dashboard provider strip

The provider strip shows one chip per provider login. A crew that sets its own
credential is its own chip.

- Crews that set the same credential are marked `shares_default_login`, when none of that
  provider's crews uses the default login. They merge into the provider's chip.
- That chip's pressure is the default login's weekly pressure. It includes weekly
  readings stored on those crews, never another login's.
- Antigravity omits its Claude and GPT (`3p-*`) windows from the top-bar chip,
  dialog windows, severity, reset and bar pressure selection (including cached
  readings and both weekly and short windows), so Gemini windows determine the
  display and a login with only those third-party windows reads `no usage reported`
  with neutral `×1` pressure. Raw observations, standalone Claude and Codex,
  readiness, doctor, gates and scheduling keep every window.
- A login with no reading stays its own chip, reading `no usage reported`.
- Each login's chip and summary row pick their headline from fresh readings before stale
  ones, and from gating windows before non-gating ones (falling back when a login only
  has stale or non-gating readings). A stale reading that is still `gated` competes with
  the fresh ones, so an active gate shows on the chip. A login whose only readings are
  stale still shows its headline marked `old`.
- The strip shows the pressure beside the readings.

Open a provider chip to see its dialog. It lists that login's usage windows and resets,
including the binding window, with fresh gating windows first and any older reading
marked `old`. When a reset is known, its relative time appears in the window row, and
its absolute time in the reset label's tooltip. On narrow bars, open the summary chip
to see a dialog listing every login with its worst window.

The Settings › Crews **Limit** column shows the tightest window, the used percent, the
reset, and a `gated` badge. It shows `gating off` when the provider's gate is off.

The Drain card shows:

- one line per provider account with a gated reading, with when it resets. Open the line
  for each window's use, threshold, reset and skipped crews. Readings below their
  threshold are not shown;
- each standing `provider_auth_failures` item, led by its fix command, then its host,
  provider and latest run link. Earlier run links open on demand. The dismiss button is
  per group (browser-local per workspace, host, provider, account and failing runs; a
  fresh failure reappears, and dismissing does not mutate drains, credentials, audit
  history or Fleet holds);
- tasks waiting with `provider_limit`.

## Usage pressure

### Weekly usage pressure

Weekly usage pressure is shown raw on the surfaces under
[Where limits show](20-provider-limits.md#where-limits-show). It changes draws only under
[`workflow.crew_selection = "usage_pressure"`](20-provider-limits.md#spend-capacity-that-is-about-to-reset).

It counts only live, provider-reported, gating windows of exactly 10080 minutes. Muse's
`weekly` window is normalized to 10080 minutes when parsed. Five-hour and overage windows
do not count.

```text
pressure = max(0, 1 - used_percent / 100) / clamp(time_to_reset / 7 days, ε, 1)
```

It is shown uncapped, for example `claude ×25.2 (seven_day 10%, resets 18:00Z)` with six
hours left.

- **Account pressure** uses the account-wide weekly readings. When a provider has none
  that counts, it takes the minimum across its model-scoped weekly readings instead.
  Antigravity, for example, reports every window under a model.
- **Crew pressure** takes the minimum across the account-wide weekly readings and the
  weekly model windows covering its model.
- **Crews with `env`** use only their own account.
- **Six-hour deadline.** A stored weekly reading that is not exhausted stops steering
  pressure six hours after `observed_at`, or at its reset or lifetime if earlier. This is
  the same deadline as admission gating.

Pressure is neutral, `1`, with no valid weekly reading, a reading past its gate deadline,
a missing or past reset, an error reading or a ledger budget. A neutral unknown does not
constrain other valid weekly windows.

### Draws usage pressure covers

- **Fresh task draws.** Task creation, `task update --crew ""` and the draw after a
  complexity change. Each is a fresh draw from the purpose, type or complexity pool,
  recorded under that pool's source.
- **Delivery admission.** See [Usage pressure at admission](#usage-pressure-at-admission).
- **A follower's claimed leaf.** A leaf whose snapshot crew came from a `pool:`,
  `purpose:` or `default` source is drawn again inside that source's pool, as the
  follower captures it. A `type:` crew stays the owner's.
- **Activity and review draws.** Ordinary complexity and purpose activity draws, task
  pilots and final recovery included, and review draws. They narrow out limited
  candidates before weighting, when another eligible member remains.
- **Escalation-triage draws.** The purpose and inspection fallback draws use the same
  multiplier, without narrowing by provider threshold.

A follower's leaf draw uses the follower's own readings, and the follower's hold, limit
and `--allow-crew` narrowing. The owner's readings never weigh a follower's run. A
follower never rewrites the owner's task: the leaf simply runs on the crew its own host
drew.

Because triage does not narrow by threshold, a crew at 95% with a 90% threshold can
still win there, unless the [exhaustion rule](20-provider-limits.md#an-exhausted-member) removes it.

The original rollout also covered finding-verification pools and agent explore
[ORB-17771]. Finding verification was retired with [ORB-22844], and the explorer path was
removed with [ORB-20383].

### Usage pressure at admission

At admission, a task whose crew the system chose is drawn again from that source's whole
pool, instead of keeping its assigned member. That is a `crew_source` of `pool:<tier>`,
`purpose:<purpose>`, `type:<type>/<tier>` or `default`. The same OS, hold, usage-limit and
allowlist narrowing applies.

For a claimed type-pool leaf, the follower keeps the owner's crew under usage pressure
alone. If the follower has a verified refusal for that crew's model, it opens the named
type pool, and applies usage-pressure weights when configured.

When the weighted draw picks another crew, the task record takes the new crew and keeps
its `crew_source` unchanged. Its history gains a `crew_redrawn` entry naming both crews
and their pressures, such as:

```text
crew redrawn from pool:hard (`sol`) to pool:hard (`opus`) at admission under usage pressure: `sol` ×1 (…), `opus` ×25.2 (…)
```

A named crew is never drawn again: `crew_source` `explicit`, an older pin, or an explicit
run-input `crew`.

### What a pressure draw records

A weighted admission's `crew_selection.source` ends in `; usage pressure`. Each
`eligible_pool` member gains `pressure`, the raw value, and `effective_weight`, the weight
it drew on, beside its configured `weight`.

Activity draws freeze these fields in `activity_crew_draws`. Admitted reviewers record
them in `reviewer.eligible_pool`. Retries reuse frozen activity records, including their
original weights. Single-candidate draws keep configured weights, without pressure fields.

### Pull offer order

A follower under `usage_pressure` also reports each crew's weekly pressure in its pull
capability. It is recomputed each pass. It is absent under `static`, and an absent report
reads as neutral `1`.

The owner orders that follower's offers by it, but only below band, priority, expiry and
census reach or affinity. Among tasks tied on all of those, the one whose pool contains
the follower's highest-pressure crew is offered first.

Pressure never overrides a higher priority or an expiring task, and never gates
admission. Owner-local dispatch has no pressure input, and orders exactly as before.

## Budgets

### How a budget reading works

A budget reading has source `ledger` and covers the whole account. It is this host's
spend on the provider account in the trailing window, divided by the amount. It gates at
the account's threshold.

- `usd` sums each invocation's reported cost. `tokens` sums input plus output tokens from
  the invocation ledger.
- Its reset is the earliest moment enough old spend ages out to drop below the
  threshold. At a threshold of `100`, that is below the budget.
- `provider:off` does not change this arithmetic. The reset stays on the fixed 90%,
  because `off` is not a percent. The reading is still shown, with `threshold` `off` and
  `gated` false, and it does not limit crews.
- **Partial.** A `usd` reading where some invocation recorded no cost is `partial`
  (`"partial": true`). Its spend is a lower bound. Surfaces note
  `partial: some invocations report no cost`.
- **Precedence.** A live reading or limit failure reported by the provider, for the
  provider account, wins. The ledger applies again when it lapses. The ledger reading is
  computed on each read, never stored.

An invocation counts for the provider it ran on. It also counts for the crew account it
ran under, when its crew sets `env`. That account is the invocation ledger's `account`,
shown with each invocation record.

Older invocations are attributed by agent name. So an earlier Antigravity run, recorded
under its model's family, does not count toward an `antigravity` budget. Every invocation
recorded before accounts were named counts as the default login's.

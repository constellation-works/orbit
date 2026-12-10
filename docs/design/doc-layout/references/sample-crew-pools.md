---
title: "Sample rewrite: how Orbit picks a crew for a task"
owner: claude
last_updated: 2026-12-10
last_validated: 2026-12-10
type: reference
summary: "A rewrite of one section of the crews configuration page, kept beside the original so the two can be read against each other. Not the live reference."
---

# How Orbit picks a crew for a task

> **This is a sample, not the reference.** It rewrites
> [Per-task crew override](../../../config/06-crews.md#per-task-crew-override) in
> `docs/config/06-crews.md`, the section the README links to twice. Every fact is taken from
> that section as it stood on 2026-12-10. Read the original first, then this.

A task that names no crew gets one drawn from a pool you configure. The pool is chosen by the
task's complexity. A crew you name yourself is always kept.

**On this page**

- [The order Orbit tries](#the-order-orbit-tries)
- [Set up the pools](#set-up-the-pools)
- [When the crew is chosen, and when it changes](#when-the-crew-is-chosen-and-when-it-changes)
- [What takes a crew out of a draw](#what-takes-a-crew-out-of-a-draw)
- [Pools for a kind of task](#pools-for-a-kind-of-task)
- [Name the crew yourself](#name-the-crew-yourself)
- [See what was chosen, and why](#see-what-was-chosen-and-why)
- [Details](#details)

## The order Orbit tries

Orbit takes the first of these that applies.

| # | Source | Set by |
|---|---|---|
| 1 | The crew the task names | `--crew`, the dashboard, or `crew` over MCP |
| 2 | The pool for the task's purpose | [Purpose crew pools](../../../config/06-crews.md#purpose-crew-pools) |
| 3 | The pool for the task's type and complexity | [Pools for a kind of task](#pools-for-a-kind-of-task) |
| 4 | The pool for the task's complexity | [Set up the pools](#set-up-the-pools) |
| 5 | `workflow.default_crew` | The fallback |

A pool is a preference, not an allowlist. A crew that a task, a run, a review job or a
preparation job names is kept, even when no pool lists it.

One `orbit run ship` can mix crews, because each task is resolved on its own. A single child
pipeline is stricter: if its tasks name different crews, or some name one and some do not, it
fails. It does not fall back to the default.

## Set up the pools

There is one pool for each complexity tier.

```toml
[workflow]
low_complexity_crews    = ["luna"]
medium_complexity_crews = ["grok", "sol"]
hard_complexity_crews   = ["astra"]
xhard_complexity_crews  = ["fable", "astra"]
```

| Case | What Orbit does |
|---|---|
| The task's complexity is unset or `unassessed` | Uses the default chain |
| The pool is empty (`[]`, which `orbit init` writes) | Uses `default_crew` |
| Every member is [disabled](../../../config/06-crews.md#disabled-crews) | Uses `default_crew` |
| An entry is blank or names an unknown crew | Fails before dispatch |
| No crews are configured at all | Leaves the task's crew unset |

### Weights

A weight makes one crew more likely than another.

```toml
[workflow]
medium_complexity_crews = ["grok:70", "opus:10", "sol:20"]
hard_complexity_crews   = ["opus", "sol"]          # no weights: an even draw
```

- Weights are relative whole numbers. `["grok:7", "sol:3"]` is the same as
  `["grok:70", "sol:30"]`.
- A pool is all bare names or all weighted. A mix is an error.
- `grok:-1` and `grok:2.5` are errors.
- Weight `0` parks a crew: it is never drawn. At least one entry must weigh more than `0`.
- A weighted pool names each crew once. Repeats in a bare pool count once.

These errors are raised when the config loads, in `orbit config set` and on the command-line
flags. The draw walks the pool in name order over the total weight.

### For one drain only

`orbit run auto --low-complexity-crews <names>` replaces that pool for one drain. The same
flag exists for `--medium-`, `--hard-` and `--xhard-`. Given no names, the flag turns the
pool off. `orbit run ship` has no such flags.

## When the crew is chosen, and when it changes

| When | What happens |
|---|---|
| A task is created with no crew | Orbit draws one and stores it on the task as `crew`, with where it came from as `crew_source` |
| The task's complexity changes before admission | A drawn crew is drawn again from the new tier's pool. A crew you named stays |
| You clear the crew (`--crew ""`) | Orbit draws again for the current complexity |
| A drain or ship admits the task | Orbit checks the drawn crew against the pool as it is now, and draws again if it no longer fits |
| The run uses a different crew than the task recorded | Orbit writes that crew back to the task, with the reason |

Three points are easy to miss.

- **Creation** means any way a task is made: `orbit task add`, `orbit.task.add`, an import,
  or an auto-task whose template names no crew.
- **A redraw on a complexity change** applies only to proposed, backlog or someday work that
  no run has reserved. A change of status never redraws.
- **The pilot's `recommended_crew` is advice.** Orbit draws from the pool for the complexity
  the pilot assessed. The crew that does the assessing comes from the task-pilot purpose
  pool, which is separate.

The exact rules for each row are under [Details](#details).

## What takes a crew out of a draw

| Cause | Effect |
|---|---|
| The crew is disabled, or its weight is `0` | Never drawn |
| A live [provider usage limit](../../../config/06-crews.md#provider-usage-limits) covers it | Skipped until the reading resets |
| A standing [provider failure hold](../../../config/07-crew-recovery.md#provider-failure-holds) excludes it | Skipped while the hold stands |
| Its executor cannot run on a host that serves this workspace | Skipped |
| Its executor cannot match the task's `os:` tags | Skipped |
| `--allow-crew` on the run does not list it | Skipped for that run |

If a usage limit covers every member of the pool, the task stays unassigned and admission
tries again later. It does not fall back to another pool or to `default_crew`.

A crew you named is not skipped by a usage limit. It keeps its assignment, and admission
applies the configured policy for explicit crews.

## Pools for a kind of task

A type pool sends one kind of task to its own crews.

```toml
[workflow.type_complexity_crews.ui]
hard = ["opus"]

[workflow.type_complexity_crews.security]
hard   = ["opus"]
medium = ["sol:200", "opus:50"]
```

A task's type comes from [`workflow.task_types`](../../../config/03-workflow.md#task-types),
which reads the task's tags and context files. When a pool is set for that type and the
task's tier, it replaces the complexity pool for that draw. Every other task, type `other`
included, draws as before.

| Rule | Detail |
|---|---|
| Entries | `crew` or `crew:weight`. Each must be a defined, enabled crew with a positive weight |
| Empty pool | Not allowed. Remove the key to fall back to the complexity pool |
| Keys | The type must be a `workflow.task_types` name. The tier is `low`, `medium`, `hard` or `xhard` |
| A broken entry | A load error that names the full key |
| Workspace and global | A workspace pool replaces the global pool of the same type and tier. The global's other pools still apply |
| Every member excluded by OS | The draw falls through to the complexity pool |

`orbit config show` and `orbit config keys` list the table. In the dashboard, Settings ›
Crews shows each type pool a crew is in, under **Used by**.

## Name the crew yourself

| Surface | How |
|---|---|
| Dashboard | The crew dropdown on a task card. `default: <crew>` means the task has no crew and inherits `default_crew` |
| CLI | `orbit task add --crew <name>`, or `orbit task update <id> --crew <name>` |
| MCP | `crew` on `orbit.task.add` or `orbit.task.update` |

To hand the choice back to Orbit, clear the crew: `--crew ""` on `update`, or an empty string
over MCP. Over MCP, `null` is rejected, and leaving `crew` out keeps the crew you named.

A crew name is checked when you write it. If you later delete a crew that a task names,
`orbit run ship` fails at the start of the run, before any agent starts. Drawn crews are
checked again at admission, so keep the pools valid when you delete a member.

## See what was chosen, and why

| Where | What it shows |
|---|---|
| `orbit task show` | `crew`, the stored choice, and `crew_source`, where it came from |
| The task's history | A `crew_assigned` or `crew_redrawn` entry for every change |
| `orbit run show` | `Crew Selection:` with the pool the run drew from and each member's weight |

`crew_source` takes one of these values.

| Value | Meaning |
|---|---|
| `explicit` | You named it |
| `purpose:<purpose>` | Drawn from a purpose pool |
| `type:<type>/<tier>` | Drawn from a type pool, such as `type:ui/hard` |
| `pool:<complexity>` | Drawn from a complexity pool |
| `default` | The `default_crew` fallback |
| `experiment:<id>/<arm>` | An experiment arm chose the crew at admission |
| `redraw:<reason>` | Admission changed it. The reason is `provider_hold`, `provider_limit`, `usage_pressure`, `run_crew`, `pool` or `claimed_leaf` |
| `backfill:admission` | Repaired by `orbit migrate --backfill-task-crews` |

`orbit.task.show` also returns `resolved_crew` and `crew_model` when this host can resolve
them. A run's stored resolution wins over the current config. A `fields: ["crew"]` projection
returns the stored choice only. Older records have no `crew_source`.

## Details

The rest of this page is reference. Each part stands alone.

### The history entry at creation

The `crew_assigned` entry is a second write, made after the task is inserted. If it fails,
the task is still created and returned, and the failure is logged.

### What a redraw records

A redraw is logged as `crew_redrawn`, with the previous and the new crew and source. It
happens in the same change that moved the complexity.

- A crew you named stays, even when an update names the same crew a pool had already chosen.
- `task update --crew <name>` names a crew. `--crew ""` draws again.
- Every stored change records who made it, the crew before and after, and whether it was
  named or drawn.

Each `crew_assigned` and `crew_redrawn` entry also carries a typed `decision` of kind
`crew_assignment`, with the crew and `crew_source` before and after. For entries written
before that field existed, Orbit reads the same facts from the entry's note.

### Tiers and the pilot

The tiers are `low`, `medium`, `hard` and `xhard`. The task pilot never moves a task out of
`xhard`.

If the pilot returns `unassessed` for a task that already has a tier, the task keeps that
tier and its pool. It is held on its unresolved footprint until the pilot assesses it again.

The pilot may leave `recommended_crew` out, or null, when the checkout it inspects has no
workspace configuration.

### Usage limits at creation

Creation, clearing a crew and a complexity change all skip pool members covered by this
host's live usage limits. The skip happens before the image-capability filter and before
weighting.

### Hosts and operating systems

A crew's executor may run on one operating system only (`host_os`). At creation, Orbit keeps
such a crew when another host that serves this workspace can run it. The task then waits for
that host.

A host serves this workspace when both of these hold:

1. It is in the owner's host registry. `orbit host list` shows each host's recorded
   `host_os`, read from the host at `orbit host add`.
2. It holds an execution claim in this workspace from the last seven days.

Registration alone does not count. A host that stops pulling ages out after the seven days,
and its OS-only crews stop being drawn. Tasks already drawn keep their crew and wait.

Other rules:

- With no serving host of the needed OS, the draw skips the crew.
- Admission on each host, and activity and purpose-pool draws, filter by the executing host
  alone.
- Before they draw, creation, clearing a crew and a complexity change also drop
  complexity-pool crews whose executor cannot match the task's `os:` tags. If that empties
  the pool, the task gets `default_crew`.
- A tag edit made in the same update supplies the tags for that draw.
- A task with no `os:` tags can still draw a crew that only a follower can run.
- A crew you name that cannot match the task's `os:` tags is refused before anything is
  saved.

### What admission checks

Admission is a drain or a ship taking the task.

| The task has | Admission does |
|---|---|
| A pool crew that is still an enabled, positive-weight member for the current tier | Keeps it |
| A pool crew that no longer fits, a `default` fallback, or no crew | Draws from the current pool, then the default chain |
| A crew you named | Keeps it. A `default` fallback is never treated as one |

For a task with no `crew_source`, Orbit recovers the source from older assignment history. A
crew with no assignment evidence at all counts as named.

### The write-back after admission

`task.crew` names the crew of the task's latest delivery. When admission runs a task on a
different crew, it writes that crew back with a `crew_source` and a `crew_assigned` entry,
such as ``crew changed from `muse-wonder` to `luna` by experiment exp-4e3e0399 arm cheap-pool``.

| Rule | Detail |
|---|---|
| It is not a standing assignment | The next admission draws again from the pool, the experiment arm or the run's crew |
| It lands only once the run is durably admitted | A refused or disabled submission changes nothing. Neither does a keyed resubmission that resolves an existing run |
| It applies only while the task still names the crew the draw read | A task edited in between is left alone |
| A terminal task is never rewritten | |
| It can replace a crew you named | Only when a run crew or a provider hold overrode it. The history names the earlier crew, and `orbit.task.update` names it again |

A claimed leaf draws its crew on the host that executes it. The owner writes the leaf's
reported crew back when the leaf settles, as `redraw:claimed_leaf` unless an experiment chose
it. Only the settlement the owner commits writes it. A replayed settlement, including one that
overlapped the first, returns the original receipt and leaves the crew alone.

`orbit migrate --backfill-task-crews` repairs tasks admitted before the write-back existed.

### Allowlists

With `--allow-crew`, the draw is made over the permitted members only, and their ratios are
kept.

- A pool with no permitted positive-weight member cannot be drawn from. `orbit run readiness
  --allow-crew <crew>` reports `crew_not_allowed`.
- Without `--allow-crew`, readiness and the dashboard's Drain card apply the live drain's own
  set and report it as `capacity.allowed_crews`.
- When a crew drawn earlier is now excluded, admission draws again from the permitted members
  of the same pool, and records the crew that ran on the task and the run.
- A crew you named waits. So does a task whose pool has no permitted member.
- The allowlist also applies to system and review activities at dispatch.

### What a run freezes

The admitting run captures the pools in effect in its input, as `auto_crew_pools`. Its
descendants inherit them. Retries and resumes keep them.

Each admitted leaf records `crew` and `crew_selection`: the task ID, the complexity, the
source, and the eligible members with their weights after the allowlist is applied. Under
[usage-pressure draws](../../../config/06-crews.md#usage-pressure-draws) each member also has
`pressure` and `effective_weight`. A run admitted before [ORB-22804] may carry a
`performance` factor for each member.

### Type pools: source and notes

A type-pool draw records `crew_source: type:<type>/<tier>`. `orbit task show` prints it.

In `orbit run show`, `crew_selection.source` keeps that `type:` value while the task keeps
its assigned member. A draw from the whole pool records the pool's key,
`workflow.type_complexity_crews.<type>.<tier>`.

Notes are added to the source in this order:

1. `; provider hold excludes <crews> until <time>` or `; provider limit: <detail>`
2. `; usage pressure`, when usage pressure weighs the draw

OS filtering and usage-pressure weights apply to type-pool members as they do to
complexity-pool members.

### Type pools: when they draw

A type pool is drawn from at creation, on `task update --crew ""`, on a complexity change
before admission, and at a fresh admission.

Editing a task's tags or context files can move it to another type. If the task is
unreserved proposed, backlog or someday work with a pool, type or default source, it is
redrawn in the same update.

Such an edit does not change the crew or source of:

- an admitted delivery, including a stopped run and a preserved candidate;
- in-progress or review work;
- work reserved by a delivery run that has not ended, or by a protecting execution claim,
  even before setup binds the run to the task.

Other rules:

- Scope metadata still changes under its existing authority rules. It never rewrites the crew
  or model a run recorded, and never logs a redraw for a crew that did not run.
- Local admission serializes selection, run insertion and the write-back with task edits.
- An authorized recovery or requeue lets a fresh admission read the updated type and record
  the crew it selects. A candidate resume keeps the source of its original admission.
- Explicit, audited crew corrections keep their existing authority rules.

### Type pools at admission

Admission keeps a `type:` crew while the task still has that type and tier, and the crew is
still an enabled, positive-weight member. Otherwise the task draws from the pool it now
routes to.

When a usage limit or a failure hold covers the crew, admission draws from the pool's other
members, then the complexity pool, then `default_crew`.

A claimed leaf on a follower keeps the owner's type-pool crew. The exception is a verified
Muse model refusal for that crew on the follower, which then draws from the type and tier
named in the snapshot's crew source.

## Task References

- [ORB-22804] — the change after which a run no longer records a `performance` factor.

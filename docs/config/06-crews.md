---
type: context
summary: "Which provider and model run a task: defining crews, the pools Orbit draws them from, naming a crew yourself, reasoning effort, per-crew credentials and provider usage limits."
created_date: 2026-11-27
---

# Crews and crew selection

A crew is a named provider and model, and Orbit draws one for each task from the pool for its complexity unless you name a crew yourself.

**On this page**

- [Define a crew](#define-a-crew)
- [How Orbit picks a crew for a task](#how-orbit-picks-a-crew-for-a-task)
- [Set up the pools](#set-up-the-pools)
- [When the crew is chosen, and when it changes](#when-the-crew-is-chosen-and-when-it-changes)
- [What takes a crew out of a draw](#what-takes-a-crew-out-of-a-draw)
- [Pools for a kind of task](#pools-for-a-kind-of-task)
- [Name the crew yourself](#name-the-crew-yourself)
- [See what was chosen, and why](#see-what-was-chosen-and-why)
- [Set how hard a crew reasons](#set-how-hard-a-crew-reasons)
- [Give each purpose its own pool](#give-each-purpose-its-own-pool)
- [Switch a crew off](#switch-a-crew-off)
- [Track work a person does](#track-work-a-person-does)
- [Give one crew its own account](#give-one-crew-its-own-account)
- [Stop sending work to an account near its limit](#stop-sending-work-to-an-account-near-its-limit)
- [Spend capacity that is about to reset](#spend-capacity-that-is-about-to-reset)
- [Set a budget for a provider that reports no usage](#set-a-budget-for-a-provider-that-reports-no-usage)
- [Edit crews and see them](#edit-crews-and-see-them)
- [Fix a crew name that contains a colon](#fix-a-crew-name-that-contains-a-colon)
- [Details](#details)

<a id="crewsname--which-provider-model-runs-the-task"></a>

## Define a crew

A crew is one provider and one model, under a name you choose. The provider is the agent
CLI that does the work, such as `claude` or `codex`. Define each crew in a
`[crews.<name>]` table.

```toml
[crews.sol]
model = "gpt-6.2-sol"
provider = "codex"
effort = "high"
description = "Systems implementation"
tags = ["implementation", "review"]

[crews.argon]
enabled = false
model = "gemini-4-argon-high"
provider = "antigravity"
```

| Field | Required | What it sets |
|---|---|---|
| `provider` | Yes | `claude`, `codex`, `antigravity`, `gemini`, `grok`, `copilot` or `muse`. See [provider identity](08-providers.md#which-providers-can-i-name) |
| `model` | Yes | The model ID passed to the provider CLI |
| `enabled` | No | Default `true`. `false` keeps the crew defined and listed, but refuses to run it. See [Switch a crew off](#switch-a-crew-off) |
| `effort` | No | Reasoning effort. Left out, the provider's default applies. See [Set how hard a crew reasons](#set-how-hard-a-crew-reasons) |
| `description` | No | A summary. Trimmed; a blank one counts as absent |
| `tags` | No | Labels for finding the crew. Trimmed, blanks dropped, sorted and deduplicated |
| `env` | No | Variables only this crew's agents receive, on top of `execution.env.pass`, as `NAME` or `NAME=SOURCE`. Never overlays Orbit's task identity. Global config only. See [Give one crew its own account](#give-one-crew-its-own-account) |
| `vision` | No | Default `true`. `false` opts a text-only model out of image input on an image-capable lane. See [executor image input](08-providers.md#send-images-to-a-model) |
| `kind` | No | `"agent"` by default, or `"human"` for a person's own work. See [Track work a person does](#track-work-a-person-does) |

An activity is one step of a run, such as implementing or reviewing a task. It uses the
crew named in its rendered input. Without one, it uses the run's resolved crew.

### The crews Orbit ships

A config with no `[crews]` table uses the full built-in set below. The families are
listed in the order `orbit init` prefers them. A model you pinned explicitly is kept as
written.

| Family | Binary | Crews (model) | Default crew |
|---|---|---|---|
| `claude` | `claude` | `opus` (`opus`), `sonnet` (`sonnet`), `haiku` (`haiku`), `fable` (`claude-fable-5-2`) | `opus` |
| `codex` | `codex` | `astra` (`gpt-6.2-astra`), `sol` (`gpt-6.2-sol`), `terra` (`gpt-6.1-terra`), `luna` (`gpt-6-luna`) | `astra` |
| `antigravity` | `agy` | `gemini-flash` (`gemini-3.8-flash-high`), `argon` (`gemini-4-argon-high`), `neon` (`gemini-4-neon-high`), `hydrogen` (`gemini-4-hydrogen-high`), `carbon` (`gemini-4-carbon-high`) | `gemini-flash` |
| `grok` | `grok` | `grok` (`grok-4.7`) | `grok` |
| `copilot` | `copilot` | `copilot` (`claude-sonnet-5`) | `copilot` |
| `muse` | `muse` | `muse-spark` (`muse-spark-1.3`), `muse-wonder` (`muse-wonder-1.0`), `muse-wonder-full` (`muse-wonder-full-1.0`) | `muse-spark` |

`opus`, `sonnet` and `haiku` are Claude CLI aliases. They follow the installed CLI's
current release. `fable` is pinned to the Fable 5.2 model ID instead, because the CLI's
`fable` alias can trail the newest Fable model. CLI 2.1.319 resolves it to
`claude-fable-5-1`.

The legacy Gemini CLI lane has no built-in crew. To use it, define one under
`[crews.<name>]`.

### Rules Orbit checks when it loads crews

- `model` and `provider` must not be empty.
- `workflow.default_crew` must name a defined crew. Left unset while crews are defined,
  it is `opus`. Without an `opus` crew, the config refuses to load.
- A crew name may not contain `:` or `@`. The [crew-reference grammar](#name-the-effort-with-the-crew)
  reserves them. To repair a config that already uses one, see
  [Fix a crew name that contains a colon](#fix-a-crew-name-that-contains-a-colon).
- An Antigravity crew needs a model slug from `agy models`. A bare Gemini CLI ID, such as
  `gemini-3.8-flash`, fails with migration guidance.
- The retired `backend` key fails load with migration guidance. `cli` is ignored, and
  `http` and `auto` are refused. The same holds in `ORBIT_BACKEND` and `[runtime] backend`.
  Remove the key.

<a id="per-task-crew-override"></a>

## How Orbit picks a crew for a task

A task that names no crew gets one drawn from a pool you configure. A pool is a list of
crews, and a draw picks one of them at random, by weight. Which pool is used depends
mostly on the task's complexity tier, which the task pilot assesses. The task pilot is
the agent run that reviews new tasks before work starts. A crew you name yourself is
always kept.

Orbit takes the first of these that applies.

| # | Source | Set by |
|---|---|---|
| 1 | The crew the task names | `--crew`, the dashboard, or `crew` over MCP |
| 2 | The pool for the task's purpose | [Give each purpose its own pool](#give-each-purpose-its-own-pool) |
| 3 | The pool for the task's type and complexity | [Pools for a kind of task](#pools-for-a-kind-of-task) |
| 4 | The pool for the task's complexity | [Set up the pools](#set-up-the-pools) |
| 5 | `workflow.default_crew` | The fallback |

A pool is a preference, not an allowlist. A crew that a task, a run, a review job or a
preparation job names is kept, even when no pool lists it.

Two things still steer a task's crew draw. A standing
[provider failure hold](07-crew-recovery.md#provider-failure-holds) steers it away from
the crews the hold excludes. A [provider usage limit](#stop-sending-work-to-an-account-near-its-limit)
removes limited crews from it.

`orbit run ship` delivers the tasks you name. It resolves each task on its own, by the
[resolution precedence](08-providers.md#which-provider-and-crew-does-orbit-use), so one ship can mix crews.
Each child run records its crew, shown as `resolved_crew` in `orbit run show`.

A single child pipeline is stricter. If its tasks name different crews, or some name one
and some do not, it fails. It does not fall back to the default.

<a id="automatic-crew-pools-by-complexity"></a>

## Set up the pools

There is one pool for each complexity tier: `low`, `medium`, `hard` and `xhard`.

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
| Every member is [disabled](#switch-a-crew-off) | Uses `default_crew` |
| An entry is blank or names an unknown crew | Fails before dispatch |
| No crews are configured at all | Leaves the task's crew unset |

<a id="weighting-a-pool"></a>

### Weights

A weight makes one crew more likely than another.

```toml
[workflow]
low_complexity_crews    = ["luna:50", "sonnet:50"]
medium_complexity_crews = ["grok:70", "opus:10", "sol:20"]
hard_complexity_crews   = ["opus", "sol"]          # no weights: an even draw
```

- Weights are relative whole numbers, `0` or more. `["grok:7", "sol:3"]` is the same as
  `["grok:70", "sol:30"]`.
- A pool is all bare names or all weighted. A mix is an error.
- `grok:-1` and `grok:2.5` are errors.
- Weight `0` parks a crew: it is never drawn. At least one entry must weigh more than `0`.
- A weighted pool names each crew once. Repeats in a bare pool count as one ticket.

These errors are raised when the config loads, in `orbit config set` and on the
command-line flags. The draw walks the pool in name order over `[0, total_weight)`.

### For one drain only

A drain is `orbit run auto`, which works through the backlog.
`orbit run auto --low-complexity-crews <names>` replaces that pool for one drain. The
same flag exists as `--medium-`, `--hard-` and `--xhard-complexity-crews`. Given no
names, the flag turns the pool off. `orbit run ship` has no such flags.

## When the crew is chosen, and when it changes

| When | What happens |
|---|---|
| A task is created with no crew | Orbit draws one and stores it on the task as `crew`, with where it came from as `crew_source` |
| The task's complexity changes before admission | A crew from a complexity or type pool, or the `default` fallback, is drawn again for the new tier. A crew you named, or one from a purpose pool, stays |
| You clear the crew (`--crew ""`) | Orbit draws again for the current complexity |
| A drain or ship admits the task | Orbit checks the drawn crew against the pool as it is now, and draws again if it no longer fits |
| The run uses a different crew than the task recorded | Orbit writes that crew back to the task, with the reason |

Admission is the moment a drain or a ship takes a task and starts a run for it.

Three points are easy to miss.

- **Creation** means any way a task is made: `orbit task add`, `orbit.task.add`, an
  import, or an auto-task whose template names no crew.
- **A redraw on a complexity change** applies only to proposed, backlog or someday work
  that no run has reserved. The pilot or `task update --complexity` can make the change.
  A change of status never redraws.
- **The pilot's `recommended_crew` is advice.** Orbit draws from the pool for the
  complexity the pilot assessed. The crew that does the assessing comes from the
  task-pilot purpose pool, which is separate from the task's own crew.

The exact rules for each row are under [Details](#details): the
[history entries](#what-a-crew-change-records), [tiers and the pilot](#tiers-and-the-pilot),
[what admission checks](#what-admission-checks) and
[the write-back after admission](#the-write-back-after-admission).

## What takes a crew out of a draw

These rows cover a task's crew draw at creation, when you clear its crew, and when its
complexity changes. `--allow-crew` is a run's list, so it applies at admission only.
Admission skips disabled, limited and held crews too, and applies its own checks; see
[What admission checks](#what-admission-checks) and
[What waits and what is drawn again](#what-waits-and-what-is-drawn-again).

| Cause | Effect |
|---|---|
| The crew is disabled, or its weight is `0` | Never drawn |
| A live [provider usage limit](#stop-sending-work-to-an-account-near-its-limit) covers it | Skipped until the reading resets |
| A standing [provider failure hold](07-crew-recovery.md#provider-failure-holds) excludes it | Skipped while the hold stands |
| Its executor cannot run on a host that serves this workspace | Skipped. Admission and activity draws check the executing host alone. See [Hosts and operating systems](#hosts-and-operating-systems) |
| Its executor cannot match the task's `os:` tags | Skipped |
| `--allow-crew` on the run does not list it | Skipped for that run. See [Allowlists](#allowlists) |

If a usage limit covers every positive-weight member of the pool at creation, the task
stays unassigned and admission tries again later. It does not fall back to another pool
or to `default_crew`. Once the reading resets, the member can be drawn again.

A crew you named is not skipped by a usage limit. It keeps its assignment, and admission
applies the [policy for explicit crews](#what-waits-and-what-is-drawn-again).

<a id="type-pools-by-task-type-and-complexity"></a>

## Pools for a kind of task

A type pool sends one kind of task to its own crews.

```toml
[workflow.type_complexity_crews.ui]
hard = ["opus"]

[workflow.type_complexity_crews.security]
hard   = ["opus"]
medium = ["sol:200", "opus:50"]
```

A task's type comes from [`workflow.task_types`](03-workflow.md#task-types), which reads
the task's current tags and context files. It is the same type the implementer scorecard
measures by. When `workflow.type_complexity_crews.<type>.<tier>` is set for that type and
the task's tier, it replaces `workflow.<tier>_complexity_crews` for that draw. Every other
task, type `other` included, draws from its complexity pool as before.

| Rule | Detail |
|---|---|
| Entries | `crew` or `crew:weight`, as in a complexity pool. Each must be a defined, enabled crew with a positive weight |
| Empty pool | Not allowed. Remove the key to fall back to the complexity pool |
| Keys | The type must be a `workflow.task_types` name. The tier is `low`, `medium`, `hard` or `xhard` |
| A broken entry | A load error that names the full key |
| Workspace and global | Each `<type>.<tier>` pool is one setting. A workspace pool replaces the global pool of the same type and tier. The global's other pools still apply |
| Every member excluded by `host_os` or the task's `os:` tags | The draw falls through to the complexity pool |

`orbit config show` and `orbit config keys` list the table. In the dashboard,
Settings › Crews shows each type pool a crew is in, under **Used by**.

When a type pool draws, and what admission does with its crew, are under
[Type pools: sources and notes](#type-pools-sources-and-notes) and the two sections after it.

<a id="setting-taskcrew"></a>

## Name the crew yourself

| Surface | How |
|---|---|
| Dashboard | The crew dropdown on a task card. `default: <crew>` means the task has no crew and inherits `default_crew` |
| CLI | `orbit task add --crew <name>`, or `orbit task update <id> --crew <name>` |
| MCP | `crew` on `orbit.task.add` or `orbit.task.update` |

To hand the choice back to Orbit, clear the crew: `--crew ""` on `update`, or an empty
string over MCP. Orbit then draws again for the current complexity.

Over MCP, `null` is rejected. Leaving `crew` out keeps a crew you named. A complexity
change can still redraw a crew a pool chose, or the default fallback.

A crew name is checked when you write it. If you later delete a crew that a task names,
`orbit run ship` fails at the start of the run, before any agent starts. Drawn crews are
checked again at admission, so keep the pools valid when you delete a member.

<a id="what-ran-vs-what-was-selected"></a>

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
| `redraw:<reason>` | Admission changed it. The reason is `provider_hold`, `provider_limit`, `usage_pressure`, `run_crew`, `allowlist`, `pool` or `claimed_leaf` |
| `backfill:admission` | Repaired by `orbit migrate --backfill-task-crews` |

`run_crew` means an explicit run-input `crew` replaced the task's crew. `allowlist` means
the run's `--allow-crew` list excluded it. Older records may also carry
`redraw:image_capable`, from a draw that needed image support.

`orbit.task.show` also returns `resolved_crew` and `crew_model` when this host can resolve
them. A run's stored resolution wins over the current config. A `fields: ["crew"]`
projection returns the stored choice only. Older records have no `crew_source`.

## Set how hard a crew reasons

Choose capability with the model, then tune `effort` within it. Effort is how much the
model reasons before it answers.

| Provider | Accepted `effort` | Rendered as |
|---|---|---|
| `claude`, `codex`, `muse` | `low`, `medium`, `high`, `xhigh`, `max` | `--effort` · `model_reasoning_effort` · `--reasoning-effort` |
| `antigravity` | `low`, `medium`, `high` | `--effort` |
| `grok` (`grok-4.7`, `grok-4.6`) | `low`, `medium`, `high`, `xhigh` | `--reasoning-effort` |
| `grok` (`grok-4.5`) | `low`, `medium`, `high` | `--reasoning-effort` |
| others | none | — |

A crew's `effort` that its provider does not accept is ignored for that crew, never
remapped. Examples are `max` on Grok, or `effort = "hard"`. A warning names the file, the
crew, the value and the accepted values. `orbit doctor` lists ignored properties, and
`orbit config set` refuses a value that load would drop.

A selected crew's provider, model and effort each override an activity's inline
baseline.

### Name the effort with the crew

Wherever you name a crew, you can add an effort: `<crew>@<effort>`. In a pool, the usual
`:<weight>` follows it.

```toml
[workflow]
hard_complexity_crews = ["opus@medium:100", "opus:100", "sol:100"]
```

This works in the complexity, type, purpose, review and final-recovery pools, in
`workflow.default_crew`, in a task's or auto-task's `crew`, and in `--crew` and MCP `crew`
inputs.

The reference runs that crew at that effort. It wins over the crew's own `effort` and the
activity's inline baseline. Without `@effort`, the crew's own `effort` applies, as
before.

`opus@medium` and `opus` are separate pool members, each with its own weight. Runs,
scorecards and experiments record them under those names. They still share the crew's
provider account, holds and limits. A
[provider failure hold](07-crew-recovery.md#provider-failure-holds) or a pull-drain
exclusion on either one covers the whole family.

A crew table's unsupported `effort` is only ignored, but a reference's is refused. Load
and `orbit config set` refuse a reference effort the provider or model does not accept,
such as `grok@max` or `luna@hard`. The error names the reference and the accepted values.
This is why crew names may contain neither `:` nor `@`.

### Let the draw choose the effort (`<crew>@auto`)

A pool entry can leave the effort to the draw: `opus@auto`, or `opus@auto:100` in a
weighted pool. The crew needs bands in `workflow.auto_effort.bands`, which map what the
draw knows about the work to an effort.

```toml
[workflow.auto_effort]
bands.opus = [
  { complexity = ["hard", "xhard"], effort = "xhigh" },
  { below_files = 4, effort = "medium" },
  { below_lines = 400, effort = "medium" },
]
```

Each band sets an `effort` and at least one condition. The first band whose every
condition the draw's signal meets chooses the effort.

| Condition | Met when |
|---|---|
| `complexity = [..]` | The signal's tier is listed (`low`, `medium`, `hard`, `xhard`) |
| `below_files = N` | The signal counts fewer than `N` files |
| `below_lines = N` | The signal counts fewer than `N` reviewable lines |

Only these pools accept `@auto`:

- the implementer pools, `workflow.<tier>_complexity_crews` and
  `workflow.type_complexity_crews`;
- `workflow.purpose_crews.task_pilot`;
- the two review pools, `workflow.purpose_crews.review` and
  `workflow.purpose_crews.pre_landing_review`.

Any other pool refuses it, and so does a crew without bands, `workflow.default_crew`, a
task's `crew` and `--crew`. The refusal comes at load, from `orbit config set` and on run
overrides.

Each role resolves its effort at admission, from the best signal it has.

| Role | Signal |
|---|---|
| Implementer | The task's assessed complexity, and its declared footprint: the number of distinct files its `context_files` name. It never reads the final diff, so `below_lines` never matches |
| Task pilot | The filed complexity only, because the pilot is what produces a size |
| Reviewer | The candidate's reviewable lines, as `workflow.non_reviewable_paths` counts them, its changed files, and the reviewed tasks' highest settled complexity |

The implementer's footprint is the size the task-risk forecast uses before dispatch.

With no signal, or no band that matches, the crew's own `effort` applies. That is `opus`,
or `opus@high` when its table sets `effort = "high"`. Tune the bands from the size curves
under Analytics › Agents › Implementers. Orbit ships none.

| Key | Default | What it does |
|---|---|---|
| `workflow.auto_effort.bands` | `{}` | **Advanced.** Per crew, the ordered bands a `<crew>@auto` pool entry resolves through. Name the crew as in its `[crews.<name>]` table, never as `<crew>@<effort>` |

Each band needs an `effort` the crew's provider and model accept, and at least one of
`complexity`, `below_files` and `below_lines`. Bounds must be above `0`.

What the run records, how Orbit tries other efforts, and when a pilot is run again at a
higher effort are under [Details](#what-an-auto-effort-draw-records).

<a id="purpose-crew-pools"></a>

## Give each purpose its own pool

A purpose is a kind of work Orbit runs or files for itself, such as piloting tasks or
recovering a failed step. Each purpose can draw its crew from a weighted pool of its own.
Write it like a [complexity pool](#weights).

```toml
[workflow.purpose_crews]
task_pilot = ["luna:3", "sonnet:1"]
failure_recovery = ["sol"]
auto_fix = ["luna"]
baseline_red_repair = ["opus"]
```

| Purpose | Key | Chooses the crew for | While unset or `[]` |
|---|---|---|---|
| Task pilot | `workflow.purpose_crews.task_pilot` | `task_pilot_pipeline`'s pilot activities | `workflow.low_complexity_crews` |
| Failure recovery | `workflow.purpose_crews.failure_recovery` | Step-failure and PR conflict recovery | `workflow.medium_complexity_crews` |
| Final recovery | `workflow.purpose_crews.final_recovery` | The [final-recovery](07-crew-recovery.md#final-recovery-pool) activity | Its own default. There is no other route |
| PR auto-fix | `workflow.purpose_crews.auto_fix` | [`--auto-fix`](07-crew-recovery.md#pr-auto-fix-repairs) repairs | `workflow.low_complexity_crews` |
| Automatic review | `workflow.purpose_crews.review` | [Automatic review](11-review.md#review-and-operation--automatic-review): after-landing review tasks, and the reviewer before landing while the next row is unset | The review's existing rules |
| Pre-landing review | `workflow.purpose_crews.pre_landing_review` | Before-PR and before-landing review | `workflow.purpose_crews.review` |
| Red-base repair | `workflow.purpose_crews.baseline_red_repair` | Tasks the red-base re-check files (`baseline-red-repair` tag) | The task's matching [type pool](#pools-for-a-kind-of-task), when it has one, then its complexity pool, then `default_crew` |
| Sweep tasks | `workflow.purpose_crews.sweep_tasks` | Tasks the CI failure sweep files (`ci-failure-sweep` tag), tasks the Dependabot and code-scanning sweeps file, and merged-head repairs a review reconciliation files (its follow-up tag) | The same as red-base repair |
| Pilot-warning triage | `workflow.purpose_crews.pilot_warning_triage` | The triager of each held task-pilot assessment (`escalation_triage_pipeline`, subject `pilot_warning`) | `workflow.hard_complexity_crews` |

Final recovery keeps its own rules: it has no fallback, and `[]` turns it off. Automatic
review keeps its own rules too. It is required for a review layer before landing, and it
avoids the crew that implemented the reviewed work.

### The order a purpose draw follows

The first rule that applies wins.

1. **Explicit crew.** A `crew` on the task, on the auto-task template or in the activity
   input is used as it is, and the purpose is skipped. An activity's explicit `crew`
   also beats its `crew_config_key`.
2. **Purpose pool.** The purpose's pool, drawn by weight: once per run for an activity,
   and at creation for a task. Disabled crews are skipped. `--allow-crew` narrows the
   draw, and a pool with no permitted member fails as a complexity pool does.
3. **Earlier route.** A purpose whose pool is unset, `[]` or wholly disabled resolves to
   the right-hand column above. So does a pilot pool with no member that can inspect
   source.

Within the purpose pool, some crews are passed over:

- For activity draws, crews under a [usage limit](#stop-sending-work-to-an-account-near-its-limit)
  or a [failure hold](07-crew-recovery.md#provider-failure-holds) are skipped while
  another member is left.
- At task creation, limited members are skipped. If none remain, the task stays
  unassigned, and admission tries again.
- The task pilot keeps only members that
  [inspect source natively](#pilots-and-triage-need-a-crew-that-can-inspect-source).

On the earlier route, only the tasks the red-base re-check and the sweeps file
(`baseline_red_repair`, `sweep_tasks`) consult a matching [type pool](#pools-for-a-kind-of-task),
before their complexity pool. The activity purposes `task_pilot`, `failure_recovery` and
`auto_fix` go straight to their complexity pool.

### How a task gets a purpose

A task's purpose comes from its tags. A `crew-purpose:<purpose>` tag names one of the
`workflow.purpose_crews` purposes. Without one, the purpose comes from the tag the system
filed the task with. An auto-task template names a purpose for the tasks it mints by
adding a `crew-purpose:<purpose>` tag.

A task drawn from its purpose pool records `crew_source: purpose:<purpose>`. Admission
keeps that crew while it is still an enabled, positive-weight member of the pool.
Otherwise it draws again, as for a stale pool assignment. Admission writes the crew it
runs back to the task; see [The write-back after admission](#the-write-back-after-admission).

| Case | What the purpose task does |
|---|---|
| A usage limit or failure hold covers its crew | Draws from the pool's other enabled, positive-weight members, keeping their weights and the run's allowlist. Then the complexity pool |
| Its pool is unset, `[]` or wholly disabled | Falls back to its matching type pool, when one exists, then its complexity pool |
| Every pool member is held or limited | Tries its other members, then the complexity pool. Never the type pool |
| Its complexity changes | Keeps its crew, because the purpose does not depend on the tier |

### See which pool a purpose used

`orbit config show --all` lists **Crew purposes**: each purpose's resolved pool, the key
it came from and that key's layer. The default text view leaves that block out, because
each purpose key is already a row. `--json` always includes `crew_purposes`.

`orbit run show` prints one `Activity Crew:` line per pool a run drew from. It names the
crew, the key and the draw's source. `--json` adds `activity_crew_draws`, with a `rule`
of `default_crew`, `purpose_pool`, `purpose_unset_fallback`, `final_recovery_pool` or
`complexity_pool`.

Purpose pools are read from the current configuration when a run first draws. They are
then frozen in its state, like a complexity draw. A run that froze a complexity-pool draw
before purpose pools existed keeps it on resume.

<a id="system-work-draws-from-the-complexity-pools"></a>

### What Orbit's own work uses while its purpose pool is unset

Orbit's own work draws from the [complexity pools](#set-up-the-pools) like a task does,
unless its purpose pool is configured. This table is the route each kind of work keeps
while its purpose pool is unset.

| Work | Pool | Why |
|---|---|---|
| Shipped auto-task templates, such as code review, QA sweeps and doc duties | The template's `complexity` | The minted task carries no crew, so it draws like any crew-less task |
| Task pilot (`task_pilot_pipeline`) | `low` | Piloting reads tasks and writes a bounded proposal |
| Step-failure recovery and PR conflict recovery | `medium` | Recovery diagnoses failures in work of any tier, so it is not low work. Medium is also the tier an unassessed task is verified on |
| [`orbit run auto --auto-fix`](07-crew-recovery.md#pr-auto-fix-repairs) repairs of failed required checks and merge conflicts on the drain's PRs | `low` | The repair is bounded to one named blocker, on a candidate that already passed its gates |

For an auto-task template, a `template.crew` setting or an explicit template `crew`
still wins. For `delivery-code-review`, a set `workflow.purpose_crews.review` wins over
both. The definition's own crew applies only while that key is unset, and
`orbit auto-task show` and `update` say so when it names one.

How these activities draw and which crews can pilot are under
[How an activity draws from a pool](#how-an-activity-draws-from-a-pool). Renamed and
retired pool keys are under [Old pool keys](#old-pool-keys).

<a id="disabled-crews"></a>

## Switch a crew off

`enabled = false` switches a crew off without deleting it. A table without the key is
enabled. To switch it back on, run `orbit config set crews.<name>.enabled true`.

| Where | What a disabled crew does |
|---|---|
| Listings | `orbit config show` has an `ENABLED` column and counts disabled crews. `orbit config get crews.<name>.enabled` answers `true` or `false`. `orbit.workspace.list` carries `enabled`. The dashboard Config tab marks the row and offers a toggle |
| Pools | Never drawn. A pool whose members are all disabled acts as empty, so the task falls through to `default_crew`. The crew may stay listed, so switching it on restores its share |
| Agent dispatch | Refused, never replaced. A task's `crew`, an explicit run or activity crew, or a `default_crew` that resolves to a disabled crew fails with its name and `orbit config set crews.<name>.enabled true` |
| Deterministic jobs | Still run. See below |
| Config load | Succeeds. See below |
| Task creation | Does not pin the default. See below |

A job whose steps and hooks are all deterministic accepts a disabled crew and records no
run crew. Retention and reap jobs therefore run on hosts without a provider CLI. An
unknown crew name still fails at startup.

A lane key that names a disabled crew does not stop unrelated commands from loading the
config. `orbit doctor` warns about it under `config`, with the command that switches it
on.

A task created with no crew while `default_crew` is disabled keeps `crew` unset. Dispatch
then refuses the default by name. `orbit task show` and the dashboard still report a
disabled configured crew.

<a id="human-crews"></a>

## Track work a person does

A human crew stands for a person, not an agent. Its tasks are ones the person does
themselves, such as approving a contract or renewing a domain. They are tracked beside
agent work, but never dispatched.

```toml
[crews.dk]
kind = "human"
description = "Daniel's own work"
```

`kind` defaults to `"agent"`. Any other value than `"agent"` or `"human"` fails load.

| Rule | Detail |
|---|---|
| Keys | Only `description` and `tags`. Setting `provider`, `model`, `effort`, `env` or any other agent key fails load |
| Name | Must not match an agent crew, built-in ones included |
| A `[crews]` table with only human crews | Still gets the built-in agent crews, because human crews are kept apart from agent crews |
| Never drawn | Not allowed in `workflow.default_crew`, the complexity, type and purpose pools, `purpose_crews.review`, or an experiment arm's overlay. A redraw never selects one or moves a task onto one |
| Never admitted | See [Human-crew tasks are never run](#human-crew-tasks-are-never-run) |
| Never piloted | See [Human-crew tasks are never piloted](#human-crew-tasks-are-never-piloted) |
| Out of agent analytics | Crew analytics, performance rankings and provider usage leave human crews out |

Config load refuses a human crew in the first four places. `orbit experiment start`
refuses it in an arm.

### Close a human-crew task

Only the operator can close a human-crew task. The operator is you, working through the
CLI or the dashboard rather than an agent.

- `orbit task update <id> --status <status>` moves a human-crew task from any status to
  any other. So does the dashboard's status control, which offers every status for such a
  task.
- For example, it can go from `proposed` straight to `done`. No plan, review, completion
  evidence or `--force` is needed, and a note is optional.
- An agent-attributed `orbit.task.update`, one that passes `model`, cannot move the task
  to `done`. `orbit.task.update` and MCP keep the normal lifecycle on the same task, so
  assigning a human crew never lets an agent skip review.

Each move is recorded as a `forced` status entry. It names the actor, the from and to
statuses, and the human crew in a note (`human-crew bypass`).

Two limits still apply. A local run that owns the task and has not finished still refuses
the move. Leaving `done` or `archived` still needs `--force`.

### Where human crews show

- `orbit config show` lists a human crew with provider `human`.
  `orbit config get crews.<name>.kind` answers `human`. For an agent crew, `kind` is
  absent.
- The dashboard tags each human-crew task `for <name>`.
- The **Waiting on you** chip, under **More** on the Tasks page, counts open human-crew
  tasks and tasks with open decisions. It never counts a `done`, `archived`, `rejected` or
  cancelled task.
- The **My work** chip beside it (`#tasks?crew=mine`) keeps the open tasks of the
  viewer's human crew. That is the only human crew, or else the one matching the OS user
  that runs `orbit web serve`.

The dashboard classifies each task by the task's own workspace. Task reads and write
responses carry `human_crew` (`{name, description}`) for a task assigned to a human crew.
So the tag, the operator status control and the missing Ship control hold in the
All workspaces view too. They hold even when another workspace configures the same name
as an agent crew.

### The human crew `orbit init` adds

When the global config has no human crew, `orbit init` adds one named after the OS user.
The name is normalized to lowercase letters, digits, `_` and `-`.

- At a terminal, init prompts, with the OS user as the default.
- Without a terminal, or with `--non-interactive`, it takes the OS user as it is.
- `--human-name <NAME>` sets the name.
- A name an agent crew already holds is asked again at a terminal. Otherwise it is
  refused, before init writes anything.
- A re-run leaves an existing human crew unchanged.

<a id="per-crew-credentials-env"></a>

## Give one crew its own account

By default, every crew of a provider reads its credential from the same agent
environment, so they share one account. A crew's `env` list points that crew alone at
another account. An example is an API key with prepaid credits next to a Claude
subscription.

```toml
# ~/.orbit/config.toml (global only)
[crews.opus-credits]
provider = "claude"
model = "claude-opus-5-5"
effort = "high"
env = ["ANTHROPIC_API_KEY=ANTHROPIC_CREDITS_API_KEY_1"]

# or read the key from a file instead of a variable
[crews.opus-credits-file]
provider = "claude"
model = "claude-opus-5-5"
effort = "high"
env = ["ANTHROPIC_API_KEY=file:~/.config/anthropic/credits-key"]   # chmod 600
```

| Entry | What this crew's agents receive |
|---|---|
| `NAME` | `NAME` from the launching process, whether or not [`pass`](10-execution.md#executionenv--the-agent-subprocess-environment) lists it |
| `NAME=SOURCE` | `NAME`, set to the value of `SOURCE` from the launching process. For [clock-started runs](10-execution.md#executionenv--the-agent-subprocess-environment), the value can come from `~/.orbit/clock.env`. The agent never receives `SOURCE` itself |
| `NAME=file:PATH` | `NAME`, set to the contents of the file at `PATH`, with the trailing newline trimmed |

Keep a `SOURCE` under a name no CLI reads, such as `ANTHROPIC_CREDITS_API_KEY_1`.
Interactive shells and other crews are then unaffected, and different crews can use
different keys.

A `file:` source is read by the host itself each time it starts an agent, outside the
agent sandbox. The host sets only `NAME` in the agent's environment. No login shell,
service unit or `~/.orbit/clock.env` has to export anything. So one config line works for
CLI, dashboard and clock-started drains alike.

`PATH` must be absolute or start with `~/`, because the launchers have different working
directories. The `file:` prefix cannot be mistaken for a variable name, which never
contains `:`.

### Rules for `env` entries

- **Names and paths only, never values.** `NAME` and a variable `SOURCE` must be variable
  names: letters, digits and `_`, not starting with a digit. Neither may be an `ORBIT_*`
  name.
- **Malformed entries fail load.** So does a `file:` path that is empty, relative or ends
  in `/`, and so do two entries for one `NAME`. The error names the crew and the entry.
- **Global config only.** A workspace `config.toml` that sets `crews.<name>.env` fails
  load, naming the crew. `orbit config set` refuses it without `--global`. So a checkout
  cannot choose which host secrets its agents read.
- **The crew's entry wins.** It replaces the same name from `pass`, except for the
  task-identity names; see [Task identity is Orbit's](#task-identity-is-orbits). Other
  crews keep the shared `pass` environment.
- **One Claude credential.** When the entry sets `ANTHROPIC_API_KEY` or
  `CLAUDE_CODE_OAUTH_TOKEN`, the other one is removed from that crew's agents. Exactly
  the credential the crew chose is present.

Set an entry from the command line like this:

```bash
orbit config set --global crews.opus-credits.env '["ANTHROPIC_API_KEY=ANTHROPIC_CREDITS_API_KEY_1"]'
```

### A file source must be private

A `file:` source is held to the `clock.env` rules. The file must be a regular file owned
by the user running Orbit, with mode `600` or stricter. It must not be a symlink, though a
symlinked parent directory is fine.

Orbit does not read a missing, empty, symlinked, foreign-owned, or group- or
world-readable file. The crew is then unavailable, exactly like a crew whose source
variable is unset: the drain's window leaves it out, and its activities are refused.

The warning names the crew, the variable, the path and the file's state, never the
value. Examples of the state are `does not exist` and `refusing mode 644 … run chmod 600`.

### A crew with `env` is an account of its own

A crew that sets `env` is a provider account of its own. Every other crew of the
provider shares the provider's default login. The following key on the provider and that
crew for such a crew, and on the provider alone for the rest:

- [usage-limit readings](#stop-sending-work-to-an-account-near-its-limit);
- [provider failure holds](07-crew-recovery.md#provider-failure-holds), and host holds
  of the task-pilot routine;
- pull-drain [authentication exclusions and probes](08-providers.md#re-admit-a-provider-after-an-authentication-failure);
- `--allow-crew`;
- `provider_limit_budgets` and `provider_limit_overrides`.

Crews without `env` behave as before. The subscription reaching its 5-hour limit does not
stop `opus-credits`. An expired or invalid key on `opus-credits` neither holds nor
excludes the subscription's crews.

Surfaces name such an account `provider/crew`, as in `claude/opus-credits`. Records
written before accounts were named carry no account, and read as the provider's default
login's.

### When a source is unset

A drain or ship start reports each crew whose source is unset or empty in its `warning`.
That covers `orbit run auto` (`--pull` included), `orbit run ship`, MCP and the
dashboard. `orbit run job` warns on stderr instead.

- Each warning names the crew, the source and the variable.
- The run records them: `Unset crew env:` in `orbit run show`, `run.crew_env_unset` in
  JSON, and the dashboard run detail.
- The drain's crew window leaves the crew out. A pull drain's preflight lists it as
  excluded.
- An activity dispatched as that crew anyway, such as with an explicit `--input crew=`,
  is refused before its provider starts. It is not run on the provider's default login.
- `orbit doctor`'s `env-pass` row reports it.

Readiness shows tasks excluded this way as `crew_env_unset`, with the crew and source
names. With a live drain, readiness uses that drain's recorded missing sources.
Otherwise it checks the current launching environment.

When a crew stays out of a pool for a while, Orbit warns; see
[A pool crew that stays excluded](#a-pool-crew-that-stays-excluded).

### Make the source reach a service

A `file:` source needs none of this section: the host reads it directly in every
launcher. A variable source has to be in the environment of whatever starts the drain.

| Drain started from | Inherits |
|---|---|
| The dashboard | `orbit-web.service`, or the web LaunchAgent on macOS |
| The clock | `orbit-sweep.service` or `com.orbit.sweep`, plus `~/.orbit/clock.env` |

A variable exported by a login shell does not reach a service that is already running.

- **Linux.** Put the sources in an owner-only environment file. Reference it with
  `EnvironmentFile=/absolute/path/to/crew.env` in a `[Service]` drop-in, created with
  `systemctl --user edit orbit-web.service`. Run `systemctl --user daemon-reload`,
  restart the service, and start a new drain.
- **Linux, the sweep unit.** Configure it the same way if needed. Clock runs can instead
  read the sources from an owner-only `~/.orbit/clock.env`.
- **macOS.** Provide the source in the LaunchAgent's `EnvironmentVariables` and reload
  it. Or use `~/.orbit/clock.env` for clock runs.

Keep values out of config and command arguments.

`orbit config set crews.<crew>.env` and `orbit doctor` warn separately about missing
shell sources and about installed managed services. A `file:` source is reported by its
file's state instead. A stopped or unreadable service is reported as unverified, never
assumed to inherit the shell.

On Linux, the check reads the running unit's process environment. On macOS, it reads
launchd's service environment. Clock sources in `~/.orbit/clock.env` are checked
separately, and never assumed to supply the web service.

### Where the overlay applies

The overlay applies to implementer, reviewer and recovery agents. It also applies to a
pull drain's [authentication probe](08-providers.md#re-admit-a-provider-after-an-authentication-failure)
for that crew.

A detached worker receives each source variable by name, through a name-only
`systemd-run --setenv` under [containment](02-machine.md#worker-containment). It composes
the crew's environment itself, and reads a `file:` source from disk as the same user.

`orbit config show` and `config get crews.<name>.env` print the entries as written. The
dashboard shows them under the crew's name. None of these, `orbit doctor`, run records or
logs ever print a value.

<a id="provider-usage-limits"></a>

## Stop sending work to an account near its limit

Orbit reads each provider account's usage on this host, and stops sending work to a crew
whose account is at or near a limit. A provider account is the provider's default login,
which every crew without [`env`](#give-one-crew-its-own-account) shares. Each crew that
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

How long a reading counts as live is under [How long a reading gates](#how-long-a-reading-gates).

### Turn the gate off for a provider

`provider:off`, such as `codex:off`, turns that provider's gate before dispatch off.

- Every live reading is still recorded and shown, with `threshold` `off` and `gated`
  false.
- No reading of that provider limits a crew at admission, in a drain or ship draw, or in
  the pull window. That covers an event reading, an observed usage-limit failure and a
  ledger budget reading.
- `orbit doctor`'s `provider-limits:<provider>` row says gating is off. The dashboard
  marks the reading the same way.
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
| From a pool or the default (`pool:<tier>`, `type:<type>/<tier>`, `default`), or none | Limited members are removed and the rest renormalized, as with `--allow-crew`. Drawn again from the unlimited members of the current complexity pool |
| From a type pool (`type:`) | Drawn first from its type pool's other unlimited members; see [Type pools at admission](#type-pools-at-admission) |
| Named (`explicit`, or an older pin) | `wait`, the default, keeps the task in the backlog. `pool` draws from the unlimited members of its complexity pool |
| An explicit run crew (`--input crew=<name>` on `orbit run job`) | Not gated. It is the operator's decision. `crew_selection.provider_limit` records the limit |

Admission writes a changed crew back to the task as `redraw:provider_limit`. A weighted
[usage-pressure draw](#spend-capacity-that-is-about-to-reset) is the exception: it keeps
the task's `crew_source`.

With every member limited, the task waits. Filtering never falls through to
`workflow.default_crew`, which is usually the most expensive crew and often on the same
provider.

Other draws handle limits more lightly; see
[Which draws the limit covers](#which-draws-the-limit-covers).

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
| An exhausted reading | Its lifetime |
| A stored reading that is not exhausted | At most six hours after `observed_at` |

The wait lifts by itself at the next admission pass after the gate deadline. A run can
then retry the crew and refresh usage. This does not claim the provider account has
already reset.

- An `orbit run ship` that names such a task still runs it, on its usual draw.
- A standing [provider failure hold](07-crew-recovery.md#provider-failure-holds) that
  leaves no crew reports `provider_backoff` first.
- Operator steps are in the runbook:
  [stuck job runs](../runbooks/RB-18-stuck-job-runs.md#a-task-waiting-on-a-provider-usage-limit).

`orbit attention` raises a `provider_limit_wait` item for a backlog task with that
readiness wait, once both of these hold:

1. It has waited at least an hour since it became ready.
2. The limit resets more than an hour later.

A shorter wait, or one whose reset is within the hour, raises nothing. So a five-hour
window running out stays quiet. The item names the crew, provider, reading, reset and
host, and suggests a next step. For a pool-drawn crew, clear the crew so the next pass
draws again. Otherwise set another crew. Waiting for the reset is always an option.

### Where limits show

Every surface shares admission's view of live readings: liveness, threshold and crew
rules. None shows a crew as runnable while admission skips it.

| Surface | What it shows |
|---|---|
| `orbit run readiness` | A `Provider limits:` line per gated reading, and each waiting task's detail. See [Readiness output](#readiness-output) |
| `orbit run show` of a drain | `Task <id>: provider_limit (<detail>)` for each waiting task. See [Limits on pull drains](#limits-on-pull-drains) |
| `orbit attention` | `provider_limit_wait`, as above |
| `orbit doctor` | A `provider-limits:` row per account. See [Doctor rows](#doctor-rows) |
| The dashboard | The provider strip, the Settings › Crews **Limit** column and the Drain card. See [The dashboard provider strip](#the-dashboard-provider-strip) |
| Owner readiness | A task held back by an executor's limit. See [Owner readiness](#owner-readiness) |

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
[weekly usage pressure](#weekly-usage-pressure) on this host.

- Tickets are whole numbers: the effective weight times 1000, rounded. A weight-1
  member at the `1/8` floor keeps 125 tickets.
- A positive weight never rounds to zero, and a weight of `0` stays undrawable.
- A draw with a single candidate has nothing to weigh.
- The multiplier follows each caller's existing membership filters. Task admission
  applies it before the run's `--allow-crew` list. Other draws apply it after their
  existing filters.
- Narrowing by provider threshold depends on the caller; see
  [Draws usage pressure covers](#draws-usage-pressure-covers).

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
tickets, and may still win. `provider_limit_overrides = ["<provider>:off"]` turns the
provider's reading off, so it is never exhausted.

Under `static`, or with the keys unset, every seeded draw uses its original configured
weights and consumes the same random tickets. Recorded members have no pressure fields.
The pressure is this host's reading: a drain admitting on this host weighs its own
readings.

What usage pressure covers, and what it records, are under
[Details](#draws-usage-pressure-covers).

<a id="budgets-for-providers-that-report-no-usage"></a>

## Set a budget for a provider that reports no usage

Gemini does not report how close an account is to its limit. Orbit learns of the limit
only from the failure. Antigravity's structured `/usage` command and Grok's CLI billing
API provide live windows when available. Accounts or CLI versions without a reading can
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
- **Crew accounts.** An entry may name a crew that sets [`env`](#give-one-crew-its-own-account)
  instead of a provider, such as `opus-credits:200usd/30d`. It reads only that crew's own
  spend, and gates only that crew.
- **Provider budgets.** A provider's budget reads only its default login's spend: the
  invocations of its crews without `env`. A name that is a provider is the provider. An
  entry that names an undefined crew, or a crew without `env`, fails load and names it.
- **This host only.** Interactive use and other hosts on the same login are invisible.
  Set the budget below the account's allowance, and keep the provider's own failure as
  the backstop.

How the reading is computed is under [How a budget reading works](#how-a-budget-reading-works).

## Edit crews and see them

Crew fields are `crews.<name>.<field>`.

```bash
orbit config set crews.sol.effort high
orbit config get crews.sol.effort
orbit config set crews.argon.enabled true
```

`config set` refuses invalid values, provider and model pairs that do not go together,
and misspelled fields. It cannot create a crew. Add a `[crews.<name>]` table with `model`
and `provider` first.

`orbit.workspace.list` with `include: ["crews"]` returns each checkout's effective,
normalized crews, with `enabled` (schema version 3). It returns `crews_error` instead when
the checkout's config cannot be read.

In the dashboard, **Settings › Crews** lists each crew's provider, model, usage
**Limit**, effort, tags, layer and **Used by**. At 900 px or less, the fields show
inline labels. A crew's `env` entries show under its name. The **Limit** column is
described under [Where limits show](#where-limits-show).

**Used by** is resolved on the server. It covers the default and review crews, the
final-recovery and complexity pools, and enabled auto-tasks with an explicit crew whose
plugin is active. If the auto-task listing fails, it leaves them out and logs a warning.
Crew writes still work.

<a id="repairing-a-config-that-already-names-a-crew-with-a-colon"></a>

## Fix a crew name that contains a colon

A crew name with `:` or `@` makes every command refuse to load the config, `orbit config
set` included. So edit the file by hand. Layers are checked before they are merged, so
the error names the file that defines the crew.

```text
error: invalid input: [crews]: crew name 'gpt-5:codex' must not contain ':' or '@'; ...
Edit '~/.orbit/config.toml' and rename or remove the [crews."gpt-5:codex"] table, then rerun the command
```

Rename the table, or delete it. Update every reference to it: `default_crew`, pool
entries and a task's `crew`. Then rerun the command.

## Details

The rest of this page is reference. Each part stands alone.

Some parts mention hosts working together. The owner is the host that holds a
workspace's tasks. A follower is another host that runs a pull drain: it pulls tasks from
the owner and runs them. A task a follower takes this way is a claimed leaf.

### Task crews

#### What a crew change records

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

#### Tiers and the pilot

The tiers are `low`, `medium`, `hard` and `xhard`. The task pilot never moves a task out
of `xhard`.

If the pilot returns `unassessed` for a task that already has a tier, the task keeps that
tier and its pool. It is held on its unresolved footprint until the pilot assesses it
again.

The pilot may leave `recommended_crew` out, or null, when the checkout it inspects has no
workspace configuration.

#### Usage limits at creation

Creation, clearing a crew and a complexity change all skip pool members covered by this
host's live [usage limits](#stop-sending-work-to-an-account-near-its-limit). The skip
happens before the image-capability filter and before weighting.

#### Hosts and operating systems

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

#### What admission checks

| The task has | Admission does |
|---|---|
| A pool crew that is still an enabled, positive-weight member for the current tier | Keeps it |
| A pool crew that no longer fits, a `default` fallback, or no crew | Draws from the current pool, then the default chain |
| A crew you named | Keeps it. A `default` fallback is never treated as one |

For a task with no `crew_source`, Orbit recovers the source from older assignment
history. A crew with no assignment evidence at all counts as named.

#### The write-back after admission

`task.crew` names the crew of the task's latest delivery. When admission runs a task on a
different crew, it writes that crew back. It records a `crew_source` naming why, and a
`crew_assigned` entry, such as
``crew changed from `muse-wonder` to `luna` by experiment exp-4e3e0399 arm cheap-pool``.

The source is `experiment:<id>/<arm>` for an experiment arm's crew overlay. Otherwise it
is `redraw:<reason>`, with a reason from
[See what was chosen, and why](#see-what-was-chosen-and-why).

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
existed. It records them as `crew_source: backfill:admission`.

#### Allowlists

With `--allow-crew`, the draw is made over the permitted members only, and their ratios
are kept.

- A pool with no permitted positive-weight member cannot be drawn from.
  `orbit run readiness --allow-crew <crew>` reports `crew_not_allowed`.
- Without `--allow-crew`, readiness and the dashboard's Drain card apply the live drain's
  own set, and report it as `capacity.allowed_crews`.
- When a crew drawn earlier from a purpose, type or complexity pool is now excluded,
  admission draws again from the permitted members of the same pool. It records the crew
  that ran on the task and the run.
- A crew you named, or an older pin, waits. So does a task whose pool has no permitted
  member.
- The allowlist also applies to system and review activities at dispatch.

#### A pool crew that stays excluded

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

#### What a run freezes

The admitting run captures the pools in effect in its input, as `auto_crew_pools`. Its
descendants inherit them. Retries and resumes keep them.

Each admitted leaf records `crew` and `crew_selection`, shown as `Crew Selection:` in
`orbit run show`. `crew_selection` holds the task ID, the complexity, the source, and the
eligible members as `[{name, weight}]`, after the allowlist is applied.

Under [usage pressure](#spend-capacity-that-is-about-to-reset), each member also has
`pressure` and `effective_weight`. A run admitted before [ORB-22804] may carry a
`performance` factor for each member.

### Type pools

#### Type pools: sources and notes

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

#### Type pools: when they draw

A type pool is drawn from at creation, on `task update --crew ""`, on a complexity change
before admission, and at a fresh admission.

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

#### Type pools at admission

Admission keeps a `type:` crew while the task still has that type and tier, and the crew
is still an enabled, positive-weight member. Otherwise the task draws from the pool it
now routes to.

When a usage limit or a failure hold covers the crew, admission draws from the pool's
other members, then the complexity pool, then `default_crew`.

A claimed leaf on a follower keeps the owner's type-pool crew. The exception is a
verified Muse model refusal for that crew on the follower. The follower then draws from
the type and tier named in the snapshot's crew source.

### Effort

#### What an auto-effort draw records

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

#### Trying other efforts

A fixed share of `0.1` (10%) of seeded draws dispatches at another effort that the
crew's bands or table name. So each side of a cutover keeps getting data.

An explored draw records `explored: true`, with the `policy` reference it replaced. Its
source says `explored`.

The roll is seeded so that a retried selection resolves alike. It is seeded by the task
for implementers, by the run and partition for pilots, and by the run and candidate head
for reviewers. A task's creation draw never explores.

#### Pilot escalation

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

#### What a launch records about effort

Each provider launch records its resolved crew, model and `reasoning_effort` before the
process starts. It does so after crew and inline precedence, and after configuration
admission.

- `null` means no effort option was rendered, so the provider's default applied.
- `"unknown"` marks history without a dispatch record.
- Editing a crew never changes these records, and audit history is not backfilled.

`orbit run show --json` and `orbit.run` action `show` expose `agent_executions` on the
run and its displayed steps. That includes retries and interrupted launches. The
dashboard shows the same provenance on run detail and step rows.

#### Effort in scorecards and experiments

Scorecard rows are one per model and recorded effort. Each row's `effort_breakdown`
lists completed invocations for that model and its contributing crews, at every recorded
effort. It gives counts, linked tasks, duration, tokens and provider-reported cost.

Those counts are not the row's scored units. Scored units count each unit once, under its
main invocation's effort. The dashboard and `orbit agents show` label the list that way,
and name each crew.

The top-level scorecard `effort_breakdown` covers completed workspace invocations in the
selected window. `effort_population` names that population.

Experiment arms include the completed invocations linked to their enrolled tasks. Managed
usage buckets break down by actual crew, model and effort. Null or default effort, and
historical unknown effort, stay separate.

### Orbit's own work

#### How an activity draws from a pool

A pilot, recovery or auto-fix activity names its purpose as
`crew_config_key: workflow.purpose_crews.<purpose>`. An older asset may still name
`workflow.<tier>_complexity_crews`, which draws that pool directly.

The run draws once per pool, on its first such dispatch.

- The pool's weights apply.
- Disabled crews, and crews outside the run's `allowed_crews`, are skipped.
- Crews at a [provider usage limit](#stop-sending-work-to-an-account-near-its-limit) are
  skipped while another member is left.

Every later dispatch of that pool in the run, and a resume, reuses the draw. The run's
state records it, with the eligible members.

An empty or wholly disabled pool falls back to `workflow.default_crew`, as an unassigned
task does. The recorded draw says so.

#### Pilots and triage need a crew that can inspect source

The task pilot and escalation triage inspect pinned source with a CLI's own native
file-read and command tools. So their draws keep only crews whose provider has a CLI
runtime, and whose executor declares
[`inspection_args`](08-providers.md#let-a-pilot-inspect-source).

A pool with no such member passes to the next tier up, then to `workflow.default_crew`.
When that cannot inspect either, the activity fails with `inspection_crew_unavailable`,
before a provider launches. The recorded draw names the filter and the crews it skipped.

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

#### Old pool keys

Some keys were renamed. Each still loads, with a deprecation warning.

| Old key | Loads into |
|---|---|
| `workflow.final_recovery_crews` | `workflow.purpose_crews.final_recovery` |
| `operation.review_crew` | `workflow.purpose_crews.review` |
| The `ci_failure_sweep`, `dependabot` and `merged_head_repair` purpose pools | `workflow.purpose_crews.sweep_tasks` |

- A file that also sets the replacement keeps the replacement.
- A file whose old sweep pools name different pools fails to load. Merge them into
  `sweep_tasks`, because every task a sweep files now draws from one pool.
- Tasks and runs recorded under the old purposes keep resolving. A `crew_source` of
  `purpose:ci_failure_sweep`, `purpose:dependabot` or `purpose:merged_head_repair`, and a
  `crew-purpose:` tag naming one, read as `sweep_tasks`.
- The final-recovery activity's `crew_config_key` binding keeps the old
  `workflow.final_recovery_crews` name. So the draws earlier runs froze under it resume.

`workflow.system_crew` still loads for one release but is ignored, with a deprecation
warning naming the pools. Orbit no longer defines a built-in `system` crew, or aliases it
to `[crews.qa]`.

A template, job or activity that still names `crew: system`, or
`crew_config_key: workflow.system_crew`, resolves through the pools with a warning. A
template goes by its complexity. A job or activity step goes through `medium`. A
`[crews.system]` table you wrote yourself is an ordinary crew, and keeps working wherever
it is named.

### Human-crew tasks

#### Human-crew tasks are never run

- A drain or a pull follower skips a human-crew task, even when `--allow-crew` names the
  crew. `--allow-crew` accepts a human crew's name, but it admits nothing.
- `orbit run readiness` reports the task with reason `human_crew`, and the crew.
- An explicit ship of the task admits nothing. The dashboard shows no Ship control for
  it.

#### Human-crew tasks are never piloted

- The task pilot leaves the task out (`human_crew`), and refuses an explicit request
  (`task_pilot_human_crew`). It records no assessment, warning or hold on the task.
- A task-pilot run that names a human crew still starts. That crew is not the run's
  agent crew. Prepare leaves the task out, and the run keeps an agent crew.
- An approve-proposed drain does not select the task.

### Credentials

#### Task identity is Orbit's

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

### Usage limits

#### How long a reading gates

A stored reading stays live in the store until its `resets_at`. Without one, it stays
live for its window's length, or 60 minutes when that is unknown. An exhausted error
reading without a `resets_at` stays live for the first usage-limit backoff instead:
30 minutes.

| Reading | Gates crews until |
|---|---|
| Exhausted | The end of its full lifetime |
| A ledger budget reading | Its calculated spend expiry, even when not exhausted. It is recomputed on each read, and the six-hour cap does not apply |
| Stored and not exhausted, even at or above the threshold | The earlier of its lifetime and six hours after `observed_at` |

The six-hour cap also ends the reading's effect on
[weekly usage pressure](#weekly-usage-pressure). It exists because usage is read only
after a run completes, and a gated crew does not run. Without it, a weekly reading days
from its reset would block its crews long after the account had reset or been raised.

Past that six-hour deadline, the reading stays visible until its lifetime ends. It shows
`gated` false, and `stale` once the deadline passes, even on the same UTC date.
Admission can draw the crew again at the next pass, with no provider probe. Its run then
takes a fresh reading.

#### Which draws the limit covers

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

#### Limits on pull drains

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

#### Readiness output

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
| `threshold` | A percent, or the string `off` when that provider's gate is off |
| `gated` | Whether it gates now. False for every reading of a provider set to `off` |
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

`provider_auth_failures` lists each host and provider with an uncleared authentication
failure (`provider_unavailable`) in the last 7 days. A failure clears when a run of that
provider on that host, started after the failure, succeeds. The scan covers at most 200
recent failures and 200 recent successes. Each item has these fields:

- `host` and `provider`;
- `account`, present only for a crew that sets `env`, which is grouped and cleared on
  its own;
- `runs`, as `run_id` and `at`, oldest first;
- `fix_command`: the executor's auth-probe hint, else the provider's re-login command.
  For a crew account, it names the variables its `env` passes.

Crew attribution uses the same recorded draws and verifier partitions as the routine's
[provider failure hold](07-crew-recovery.md#which-crew-a-pipelines-failure-counts-against). So a successful
pilot or recovery on another provider cannot clear the card. A failure or success outside
the 7-day window is not part of the projection.

#### Owner readiness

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

#### Doctor rows

`orbit doctor` shows one `provider-limits:<provider>` row per provider that an enabled
crew without `env` uses. It shows one `provider-limits:<provider>/<crew>` row per enabled
crew that sets `env`.

| The account | Its row |
|---|---|
| Its provider reports no usage windows and it has no budget | `info`. Every provider except Codex, Claude, Muse, Grok and Antigravity reports no windows |
| It has a budget | Its `ledger` reading, such as `grok 5h budget 67%` |
| Its provider is set to `off` | Says gating is off, and lists its readings |

Each account row appends its raw weekly pressure, and its binding window and reset, or
neutral unknown usage.

A `provider-limits:workflow.purpose_crews.review` warning appears when that ungated lane
uses a gated provider. A `provider-limits:workflow.purpose_crews.pre_landing_review`
warning does the same for that pool while it is set.

Row meanings are in [health checks](../runbooks/RB-10-health-checks.md#run-orbit-doctor).
`orbit doctor providers` shows the same per executor, in a `LIMITS` column, and as
`provider_limits` in `--json`.

#### The dashboard provider strip

The provider strip shows one chip per provider login. A crew that sets its own
credential is its own chip.

- Crews that set the same credential are marked `shares_default_login`, when none of that
  provider's crews uses the default login. They merge into the provider's chip.
- That chip's pressure is the default login's weekly pressure. It includes weekly
  readings stored on those crews, never another login's.
- A login with no reading stays its own chip, reading `no usage reported`.
- The strip shows the pressure beside the readings.

Open a provider chip to see its dialog. It lists that login's usage windows and resets,
including the binding window. When a reset is known, its relative time appears in the
window row, and its absolute time in the reset label's tooltip. On narrow bars, open the
summary chip to see a dialog listing every login with its worst window.

The Settings › Crews **Limit** column shows the tightest window, the used percent, the
reset, and a `gated` badge. It shows `gating off` when the provider's gate is off.

The Drain card shows:

- the gated readings, by name;
- every live reading, with its age: `today` for a reading that is not stale, otherwise
  how long ago;
- a stale marker when `stale` is set, and `gating off` for a reading whose gate is off;
- each standing `provider_auth_failures` item, with its host, provider, run links and
  fix command;
- tasks waiting with `provider_limit`.

### Usage pressure

#### Weekly usage pressure

Weekly usage pressure is shown raw on the surfaces above. It changes draws only under
[`workflow.crew_selection = "usage_pressure"`](#spend-capacity-that-is-about-to-reset).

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

#### Draws usage pressure covers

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
still win there, unless the [exhaustion rule](#an-exhausted-member) removes it.

The original rollout also covered finding-verification pools and agent explore
[ORB-17771]. Finding verification was retired with [ORB-22844], and the explorer path was
removed with [ORB-20383].

#### Usage pressure at admission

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

#### What a pressure draw records

A weighted admission's `crew_selection.source` ends in `; usage pressure`. Each
`eligible_pool` member gains `pressure`, the raw value, and `effective_weight`, the weight
it drew on, beside its configured `weight`.

Activity draws freeze these fields in `activity_crew_draws`. Admitted reviewers record
them in `reviewer.eligible_pool`. Retries reuse frozen activity records, including their
original weights. Single-candidate draws keep configured weights, without pressure fields.

#### Pull offer order

A follower under `usage_pressure` also reports each crew's weekly pressure in its pull
capability. It is recomputed each pass. It is absent under `static`, and an absent report
reads as neutral `1`.

The owner orders that follower's offers by it, but only below band, priority, expiry and
census reach or affinity. Among tasks tied on all of those, the one whose pool contains
the follower's highest-pressure crew is offered first.

Pressure never overrides a higher priority or an expiring task, and never gates
admission. Owner-local dispatch has no pressure input, and orders exactly as before.

### Budgets

#### How a budget reading works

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

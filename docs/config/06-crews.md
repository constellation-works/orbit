---
type: context
summary: "Which crew runs a task and how to change that: how Orbit picks a crew, how to define crews and pools, and how to name or switch off a crew."
created_date: 2026-11-27
reader: "someone who wants to know which crew will run a task, or to change it"
question: "which crew runs my task, and how do I change that?"
---

# Crews and crew selection

A task runs on the crew you named for it, or on one Orbit draws from a pool you configure, and you change that by naming a crew or by editing the pools. A crew is a named provider and model. A pool is a list of crews, and a draw picks one of them at random, by weight.

Other questions about crews have their own pages. [Where the other questions went](#where-the-other-questions-went) lists them.

**On this page**

- [How Orbit picks a crew for a task](#how-orbit-picks-a-crew-for-a-task)
- [Define a crew](#define-a-crew)
- [Set up the pools](#set-up-the-pools)
- [When the crew is chosen, and when it changes](#when-the-crew-is-chosen-and-when-it-changes)
- [What takes a crew out of a draw](#what-takes-a-crew-out-of-a-draw)
- [Pools for a kind of task](#pools-for-a-kind-of-task)
- [Name the crew yourself](#name-the-crew-yourself)
- [See what was chosen, and why](#see-what-was-chosen-and-why)
- [Switch a crew off](#switch-a-crew-off)
- [Edit crews and see them](#edit-crews-and-see-them)
- [Fix a crew name that contains a colon](#fix-a-crew-name-that-contains-a-colon)
- [Where the other questions went](#where-the-other-questions-went)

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
| 2 | The pool for the task's purpose | [Give each purpose its own pool](16-crew-purposes.md#give-each-purpose-its-own-pool) |
| 3 | The pool for the task's type and complexity | [Pools for a kind of task](#pools-for-a-kind-of-task) |
| 4 | The pool for the task's complexity | [Set up the pools](#set-up-the-pools) |
| 5 | `workflow.default_crew` | The fallback |

A pool is a preference, not an allowlist. A crew that a task, a run, a review job or a
preparation job names is kept, even when no pool lists it.

Two things still steer a task's crew draw. A standing
[provider failure hold](07-crew-recovery.md#provider-failure-holds) steers it away from
the crews the hold excludes. A [provider usage limit](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit)
removes limited crews from it.

`orbit run ship` delivers the tasks you name. It resolves each task on its own, by the
[resolution precedence](08-providers.md#which-provider-and-crew-does-orbit-use), so one ship can mix crews.
Each child run records its crew, shown as `resolved_crew` in `orbit run show`.

A single child pipeline is stricter. If its tasks name different crews, or some name one
and some do not, it fails. It does not fall back to the default.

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

[crews.neon]
enabled = false
model = "gemini-4-neon-high"
provider = "antigravity"
```

| Field | Required | What it sets |
|---|---|---|
| `provider` | Yes | `claude`, `codex`, `antigravity`, `gemini`, `grok`, `copilot` or `muse`. See [provider identity](08-providers.md#which-providers-can-i-name) |
| `model` | Yes | The model ID passed to the provider CLI |
| `enabled` | No | Default `true`. `false` keeps the crew defined and listed, but refuses to run it. See [Switch a crew off](#switch-a-crew-off) |
| `effort` | No | Reasoning effort. Left out, the provider's default applies. See [Set how hard a crew reasons](17-crew-effort.md#set-how-hard-a-crew-reasons) |
| `description` | No | A summary. Trimmed; a blank one counts as absent |
| `tags` | No | Labels for finding the crew. Trimmed, blanks dropped, sorted and deduplicated |
| `env` | No | Variables only this crew's agents receive, on top of `execution.env.pass`, as `NAME` or `NAME=SOURCE`. Never overlays Orbit's task identity. Global config only. See [Give one crew its own account](19-crew-accounts.md#give-one-crew-its-own-account) |
| `vision` | No | Default `true`. `false` opts a text-only model out of image input on an image-capable lane. See [executor image input](31-provider-capabilities.md#send-images-to-a-model) |
| `kind` | No | `"agent"` by default, or `"human"` for a person's own work. See [Track work a person does](18-human-crews.md#track-work-a-person-does) |

An activity is one step of a run, such as implementing or reviewing a task. It uses the
crew named in its rendered input. Without one, it uses the run's resolved crew.

### The crews Orbit ships

A config with no `[crews]` table uses the full built-in set below. The families are
listed in the order `orbit init` prefers them. A model you pinned explicitly is kept as
written.

| Family | Binary | Crews (model) | Default crew |
|---|---|---|---|
| `claude` | `claude` | `opus` (`opus`), `sonnet` (`sonnet`), `haiku` (`haiku`), `fable` (`claude-fable-5-2`) | `opus` |
| `codex` | `codex` | `astra` (`gpt-6.3-astra`), `sol` (`gpt-6.2-sol`), `terra` (`gpt-6.1-terra`), `luna` (`gpt-6-luna`) | `astra` |
| `antigravity` | `agy` | `neon` (`gemini-4-neon-high`), `helium` (`gemini-helium-high`), `hydrogen` (`gemini-4-hydrogen-high`), `carbon` (`gemini-4-carbon-high`) | `neon` |
| `grok` | `grok` | `grok` (`grok-4.7`) | `grok` |
| `copilot` | `copilot` | `copilot` (`claude-sonnet-5`) | `copilot` |
| `muse` | `muse` | `muse-ember` (`muse-ember-1.1`), `muse-spark` (`muse-spark-1.3`), `muse-wonder` (`muse-wonder-1.0`), `muse-wonder-full` (`muse-wonder-full-1.0`) | `muse-ember` |

`opus`, `sonnet` and `haiku` are Claude CLI aliases. They follow the installed CLI's
current release. `fable` is pinned to the Fable 5.2 model ID instead, because the CLI's
`fable` alias can trail the newest Fable model. CLI 2.1.319 resolves it to
`claude-fable-5-1`.

The legacy Gemini CLI lane has no built-in crew. To use it, define one under
`[crews.<name>]`.

### Rules Orbit checks when it loads crews

- `model` and `provider` must not be empty.
- `workflow.default_crew` must name a defined crew. Left unset while crews are defined,
  it is `opus`. Without an `opus` crew, the config refuses to load, and the error lists
  the crews you can choose.
- A crew name may not contain `:` or `@`. The [crew-reference grammar](17-crew-effort.md#name-the-effort-with-the-crew)
  reserves them. To repair a config that already uses one, see
  [Fix a crew name that contains a colon](#fix-a-crew-name-that-contains-a-colon).
- An Antigravity crew needs a model slug from `agy models`. A bare Gemini CLI ID, such as
  `gemini-3.8-flash`, fails with migration guidance.
- Built-in `argon` and `gemini-flash` crews were removed. Use `neon` (the Antigravity default),
  `hydrogen` or `carbon`, or define a custom `[crews.argon]` / `[crews.gemini-flash]` table with
  `provider` and `model`. A bare reference in `workflow.default_crew`, a pool or a task crew fails
  with migration guidance naming the replacement; a drain redraws automatic pool tasks or skips an
  explicit pin with that message.
- Agent activities always run through the provider's CLI. The retired `backend`
  setting in `[crews.<name>]`, `[runtime]` and the former backend environment
  override were removed (along with `--backend`): leftover `backend` keys are
  reported as unknown and removed by `orbit doctor --fix-retired-config-keys`.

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

<a id="the-default-chain"></a>

When no pool applies, Orbit uses the default chain. It is the crews Orbit tries, in this
order, and it takes the first that is set:

1. `workflow.default_crew`.
2. The crew that the `CONSTELLATION_DEFAULT_PROVIDER` environment variable selects.
3. The `opus` crew.

The chain is the last three tiers of the
[resolution precedence](08-providers.md#which-provider-and-crew-does-orbit-use).

| Case | What Orbit does |
|---|---|
| The task's complexity is unset or `unassessed` | Uses the default chain |
| The pool is empty (`[]`, which `orbit init` writes only for a tier with no detected provider crew) | Uses `default_crew` |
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
| The task's assessed complexity changes and no run has reserved it | A crew from a complexity or type pool, or the `default` fallback, is drawn again for the new tier, as the task's next assignment. A crew you named, or one from a purpose pool, stays |
| You clear the crew (`--crew ""`) | Orbit draws again for the current complexity |
| A drain or ship admits the task | Orbit checks the drawn crew against the pool as it is now, and draws again if it no longer fits |
| The run uses a different crew than the task recorded | Orbit writes that crew back to the task, with the reason |

Admission is the moment a drain or a ship takes a task and starts a run for it.

Three points are easy to miss.

- **Creation** means any way a task is made: `orbit task add`, `orbit.task.add`, an
  import, or an auto-task whose template names no crew.
- **A redraw on a complexity change** applies only to proposed, backlog or someday work
  that no run has reserved. That includes work whose delivery has ended. The redraw sets
  the task's next assignment: `task.crew` then shows it, and the finished run keeps the
  crew it used, in `orbit run show`. A later `orbit migrate --backfill-task-crews` keeps
  such a redraw while it still stands. The pilot or `task update --complexity` can make
  the change. A change of status never redraws.
- **The pilot's `recommended_crew` is advice.** Orbit draws from the pool for the
  complexity the pilot assessed. The crew that does the assessing comes from the
  task-pilot purpose pool, which is separate from the task's own crew.

The exact rules for each row are under [Details](21-crew-details.md): the
[history entries](21-crew-details.md#what-a-crew-change-records), [tiers and the pilot](21-crew-details.md#tiers-and-the-pilot),
[what admission checks](21-crew-details.md#what-admission-checks) and
[the write-back after admission](21-crew-details.md#the-write-back-after-admission).

## What takes a crew out of a draw

These rows cover a task's crew draw at creation, when you clear its crew, and when its
complexity changes. `--allow-crew` is a run's list, so it applies at admission only.
Admission skips disabled, limited and held crews too, and applies its own checks; see
[What admission checks](21-crew-details.md#what-admission-checks) and
[What waits and what is drawn again](20-provider-limits.md#what-waits-and-what-is-drawn-again).

| Cause | Effect |
|---|---|
| The crew is disabled, or its weight is `0` | Never drawn |
| A live [provider usage limit](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit) covers it | Skipped until the reading resets |
| A standing [provider failure hold](07-crew-recovery.md#provider-failure-holds) excludes it | Skipped while the hold stands |
| Its executor cannot run on a host that serves this workspace | Skipped. Admission and activity draws check the executing host alone. See [Hosts and operating systems](21-crew-details.md#hosts-and-operating-systems) |
| Its executor cannot match the task's `os:` tags | Skipped |
| `--allow-crew` on the run does not list it | Skipped for that run. See [Allowlists](21-crew-details.md#allowlists) |

If a usage limit covers every positive-weight member of the pool at creation, the task
stays unassigned and admission tries again later. It does not fall back to another pool
or to `default_crew`. Once the reading resets, the member can be drawn again.

A crew you named is not skipped by a usage limit. It keeps its assignment, and admission
applies the [policy for explicit crews](20-provider-limits.md#what-waits-and-what-is-drawn-again).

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
[Type pools: sources and notes](21-crew-details.md#type-pools-sources-and-notes),
[Type pools: when they draw](21-crew-details.md#type-pools-when-they-draw) and
[Type pools at admission](21-crew-details.md#type-pools-at-admission).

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

<a id="disabled-crews"></a>

## Switch a crew off

`enabled = false` switches a crew off without deleting it. A table without the key is
enabled. To switch it back on, run `orbit config set crews.<name>.enabled true`.

| Where | What a disabled crew does |
|---|---|
| Listings | `orbit config show` has an `ENABLED` column and counts disabled crews. `orbit config get crews.<name>.enabled` answers `true` or `false`. `orbit.workspace.list` carries `enabled`. The dashboard Config tab marks the row and offers a toggle |
| Pools | Never drawn. A pool whose members are all disabled acts as empty, so the task falls through to `default_crew`. The crew may stay listed, so switching it on restores its share |
| Agent dispatch | A pool- or purpose-assigned task crew, including one stored as the task's `crew` after that assignment, is drawn again from that pool's remaining enabled members. An explicit crew outside those pools, an explicit run or activity crew, or a `default_crew` that resolves to a disabled crew is refused and not replaced: the error names the crew and `orbit config set crews.<name>.enabled true`. A drain skips only that task and continues |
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

## Edit crews and see them

Crew fields are `crews.<name>.<field>`.

```bash
orbit config set crews.sol.effort high
orbit config get crews.sol.effort
orbit config set crews.neon.enabled true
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
described under [Where limits show](20-provider-limits.md#where-limits-show).

**Used by** is resolved on the server. It covers `workflow.default_crew`, the
complexity pools (`workflow.low_complexity_crews`, `workflow.medium_complexity_crews`,
`workflow.hard_complexity_crews`, `workflow.xhard_complexity_crews`), the purpose pools
`workflow.purpose_crews.task_pilot`, `workflow.purpose_crews.failure_recovery`,
`workflow.purpose_crews.final_recovery`, `workflow.purpose_crews.auto_fix`,
`workflow.purpose_crews.review`, `workflow.purpose_crews.pre_landing_review`,
`workflow.purpose_crews.baseline_red_repair` and `workflow.purpose_crews.sweep_tasks`,
every `workflow.type_complexity_crews.<type>.<tier>` pool, and enabled auto-tasks with an
explicit crew whose plugin is active. `workflow.purpose_crews.pilot_warning_triage` is
not included. If the auto-task listing fails, it leaves them out and logs a warning.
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

## Where the other questions went

These questions have their own pages. Each old section of this page links to its new home, and its old anchor still works.

| Old section | Page that answers it |
|---|---|
| <a id="give-each-purpose-its-own-pool"></a><a id="purpose-crew-pools"></a>[Give each purpose its own pool](16-crew-purposes.md#give-each-purpose-its-own-pool) | [Which crew does Orbit's own work?](16-crew-purposes.md) |
| <a id="system-work-draws-from-the-complexity-pools"></a>[What Orbit's own work uses while its purpose pool is unset](16-crew-purposes.md#what-orbits-own-work-uses-while-its-purpose-pool-is-unset) | [Which crew does Orbit's own work?](16-crew-purposes.md) |
| <a id="set-how-hard-a-crew-reasons"></a>[Set how hard a crew reasons](17-crew-effort.md#set-how-hard-a-crew-reasons) | [How hard does a crew reason?](17-crew-effort.md) |
| <a id="name-the-effort-with-the-crew"></a>[Name the effort with the crew](17-crew-effort.md#name-the-effort-with-the-crew) | [How hard does a crew reason?](17-crew-effort.md) |
| <a id="track-work-a-person-does"></a><a id="human-crews"></a>[Track work a person does](18-human-crews.md#track-work-a-person-does) | [How do I track work a person does?](18-human-crews.md) |
| <a id="give-one-crew-its-own-account"></a><a id="per-crew-credentials-env"></a>[Give one crew its own account](19-crew-accounts.md#give-one-crew-its-own-account) | [How do I give a crew its own account?](19-crew-accounts.md) |
| <a id="stop-sending-work-to-an-account-near-its-limit"></a><a id="provider-usage-limits"></a>[Stop sending work to an account near its limit](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit) | [What happens as an account nears its limit?](20-provider-limits.md) |
| <a id="what-waits-and-what-is-drawn-again"></a>[What waits and what is drawn again](20-provider-limits.md#what-waits-and-what-is-drawn-again) | [What happens as an account nears its limit?](20-provider-limits.md) |
| <a id="spend-capacity-that-is-about-to-reset"></a><a id="usage-pressure-draws"></a>[Spend capacity that is about to reset](20-provider-limits.md#spend-capacity-that-is-about-to-reset) | [What happens as an account nears its limit?](20-provider-limits.md) |
| <a id="set-a-budget-for-a-provider-that-reports-no-usage"></a><a id="budgets-for-providers-that-report-no-usage"></a>[Set a budget for a provider that reports no usage](20-provider-limits.md#set-a-budget-for-a-provider-that-reports-no-usage) | [What happens as an account nears its limit?](20-provider-limits.md) |
| <a id="details"></a>[Details](21-crew-details.md) | [What exactly does Orbit do in this odd case?](21-crew-details.md) |
| <a id="old-pool-keys"></a>[Old pool keys](21-crew-details.md#old-pool-keys) | [What exactly does Orbit do in this odd case?](21-crew-details.md) |
| <a id="how-an-activity-draws-from-a-pool"></a>[How an activity draws from a pool](21-crew-details.md#how-an-activity-draws-from-a-pool) | [What exactly does Orbit do in this odd case?](21-crew-details.md) |
| <a id="pilots-and-triage-need-a-crew-that-can-inspect-source"></a>[Pilots and triage need a crew that can inspect source](21-crew-details.md#pilots-and-triage-need-a-crew-that-can-inspect-source) | [What exactly does Orbit do in this odd case?](21-crew-details.md) |
| <a id="doctor-rows"></a>[Doctor rows](21-crew-details.md#doctor-rows) | [What exactly does Orbit do in this odd case?](21-crew-details.md) |
| <a id="allowlists"></a>[Allowlists](21-crew-details.md#allowlists) | [What exactly does Orbit do in this odd case?](21-crew-details.md) |
| <a id="hosts-and-operating-systems"></a>[Hosts and operating systems](21-crew-details.md#hosts-and-operating-systems) | [What exactly does Orbit do in this odd case?](21-crew-details.md) |
| <a id="how-a-budget-reading-works"></a>[How a budget reading works](21-crew-details.md#how-a-budget-reading-works) | [What exactly does Orbit do in this odd case?](21-crew-details.md) |

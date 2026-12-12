# Configuration: crews

## Contents

- [Crews](#crews)
  - [Defining crews](#defining-crews)
  - [Enabling crews](#enabling-crews)
  - [Crew environment and credentials](#crew-environment-and-credentials)
  - [Init seeding](#init-seeding)
  - [Human crews](#human-crews)
  - [Crew names containing a colon](#crew-names-containing-a-colon)
- [Crew selection and actual execution](#crew-selection-and-actual-execution)

## Crews

A crew is one named provider-and-model assignment. A task's `crew` field
selects its executor; `workflow.default_crew` covers the rest.

Optional `effort` tunes the provider-mapped reasoning vocabulary. Any crew
reference (pools, `default_crew`, task `crew`, `--crew`) may override it as
`<crew>@<effort>`: the reference wins over the crew's `effort`, is a distinct
pool member and scorecard row, shares the crew's account, and an effort the
provider rejects is refused at load. Crew names may not contain `@`.

Each launch records the effective effort after crew/inline precedence and
admission, with its resolved crew and model. `orbit run show --json` or the
operator-only `orbit.run` action `show` MCP tool exposes `agent_executions` on
the run and displayed steps: `reasoning_effort: null` means provider default;
`"unknown"` means historical execution without a record. Editing a crew never
rewrites history.

Scorecards, experiment arms and managed usage break down by effort; inspect
those when tuning a crew. Rankings keep their crew/model score, with effort
shown as descriptive usage.

### Defining crews

```toml
[crews.reviewer]
provider = "claude"
model = "opus"
description = "Deep review passes"
tags = ["review"]
```

Crews layer by name *and* field, so a workspace can override just the model of
a global crew. A `default_crew` naming an undefined crew fails config load,
rather than silently dispatching to the wrong model.

### Enabling crews

`enabled = false` keeps a crew defined and listed (`orbit config show` has an
`ENABLED` column; `orbit.workspace.list` with `include: ["crews"]` returns
`enabled` per crew) but out of execution. Omitted `enabled` means enabled. A
disabled crew is never drawn from a complexity or purpose pool; a pool whose
members are all disabled routes to `default_crew`, like an empty pool.

A task whose stored crew was assigned from one of those pools, including a
pool member later recorded as the task's `crew`, is drawn again from the
pool's remaining enabled members.

An explicit crew outside those pools, an explicit run or activity crew, or
`default_crew` landing on a disabled crew refuses dispatch with an error
naming the crew, with no substitution. A drain skips only that task, names
the crew, and continues. Config still loads; `orbit doctor` warns when a
lane key names a disabled crew. Enable one with:

```bash
orbit config set crews.argon.enabled true
```

A crew can opt out of image input with `vision = false`; see
[Executor image input](configuration-image-input.md#executor-image-input-image_input).

### Crew environment and credentials

A crew can run on its own provider account through `env`, variables its agents
receive on top of `execution.env.pass` (names only, never values;
`ORBIT_TASK_ID`, `ORBIT_ACTIVE_TASK_ID` and `AGENT_TASK` are reserved and never
taken from `pass` or `env`: CLI dispatch clears them, then stamps the activity's
task on a bound activity and leaves them unset otherwise):

```toml
# ~/.orbit/config.toml only
[crews.opus-credits]
provider = "claude"
model = "claude-opus-5-5"
env = ["ANTHROPIC_API_KEY=ANTHROPIC_CREDITS_API_KEY_1"]   # or a bare "NAME"
```

`NAME=SOURCE` gives the agent `NAME` from the launching process, or from
`~/.orbit/clock.env` for clock, dashboard and owner MCP jobs.
A set process value wins. A bare `NAME` is this crew only.

`NAME=file:/abs/path` (or `file:~/path`) reads the value from an owner-only file
the host opens at agent start, so no shell, service or `clock.env` has to export
it (a symlink, another user's file, or a group- or world-readable, missing or
empty file leaves the crew unavailable). The entry wins over `pass`, and setting
one Claude credential removes the other from that crew.

`env` is global-only: a workspace `config.toml` setting it fails to load, and
`orbit config set` needs `--global`. With the source unset, drain, ship and job
starts warn, the drain leaves the crew out of its window, its activities are
refused rather than run on the default login, and `orbit doctor`'s `env-pass`
row reports it.

A crew with `env` is its own account: its own usage readings, failure holds,
pull-drain auth exclusions and probes, and
`workflow.provider_limit_budgets` / `provider_limit_overrides` may name it
(`opus-credits:200usd/30d`).

### Init seeding

`orbit init` writes every built-in crew (Claude: `opus`, `sonnet`, `haiku`, and
`fable` pinned to `claude-fable-5-2`; Codex: `astra`, `sol`, `terra`, `luna`;
Antigravity: `gemini-flash`, `argon`, `neon`, `hydrogen`, `carbon`; Grok:
`grok`; Copilot: `copilot`; Muse: `muse-spark`, `muse-wonder`,
`muse-wonder-full`; no built-in Gemini CLI crew; the `cursor`, `pi`, and
`opencode` lanes were [retired](providers.md#provider-identity-and-resolution)):
- with `enabled = true` on crews whose agent CLI it detects and `enabled =
  false` on the rest, and points `workflow.default_crew` at the preferred
  family's default (`opus` on a Claude host, `gemini-flash` on an Antigravity
  host).

Interactive init offers the enabled crews by name; `--non-interactive` writes
the recommendation.

Init writes no `custom` or `system` crew table nor system-crew key.

The four `workflow.*_complexity_crews` pools are seeded from the detected
families:
- Claude only: `haiku` / `sonnet` / `opus` / `fable`;
- Codex only: `luna` / `terra` / `sol` / `astra`;
- both: `haiku, luna` / `terra, sonnet` / `sol, opus` / `fable, astra`;
- grok joins `medium`;
- a detected `agy` appends `gemini-flash` to `low`, `hydrogen` to `medium`,
  `argon` and `neon` to `hard`, and `carbon` to `xhard`;
- a detected `muse` appends `muse-spark`, `muse-wonder`, and `muse-wonder-full`
  to `low`, `medium`, and `hard`;
- Copilot and other families leave them `[]`.

A user-authored legacy `qa` crew still loads, but init never creates it.

Init also writes the `workflow.purpose_crews` pools as fixed lists filtered to
the enabled crews: `review` from `sol, sonnet, muse-wonder, grok, opus@medium`;
`task_pilot` from `luna@high, haiku@high, muse-spark@high`; `failure_recovery`
from `luna, haiku, muse-spark, grok`; `auto_fix` and `pre_landing_review` from
`luna, haiku, muse-spark`; `final_recovery` from `sol, muse-wonder,
opus@medium`; `baseline_red_repair` from `terra, sonnet, muse-wonder, grok`.

An empty pool is omitted, except `final_recovery`, written as `[]` (off).
Editing `workflow.*_complexity_crews` later does not move purpose pools; edit
`workflow.purpose_crews.<purpose>` directly.

`sweep_tasks` and `pilot_warning_triage` are not written: until an operator sets
`workflow.purpose_crews.pilot_warning_triage`, pilot-warning triage stays on the
hard-tier route and draws from `workflow.hard_complexity_crews`.

Creating this machine's identity also sets
`machine.auto_concurrency.mode = "enforce"` (an existing machine keeps its
mode), and the seed sets `experiments.enabled = true`,
`workflow.crew_selection = "static"`, `workflow.mid_run_steering.enabled = true`,
`workflow.task_pilot_freshness.material_fields = ["description", "criteria"]` and
`workflow.unlocked_context_paths = ["**/*.json", "**/*.txt", "**/*.md", "**/mod.rs", "**/*.toml"]`.

With no supported agent CLI, every crew is written disabled and no default
crew is set, so nothing dispatches until you enable one. To see which provider
CLIs this machine can launch, and each executor's sandbox mode:

```bash
orbit doctor providers
```

Executors are how a provider is invoked; you choose crews, executors are
infrastructure. For provider IDs, dispatch precedence and refusal diagnostics,
see [Provider identity and resolution](providers.md#provider-identity-and-resolution).
To add a lane or fix its login, follow [Provider setup](providers.md#provider-setup).

### Human crews

`kind = "human"` declares a crew for work a person does themselves, tracked
beside agent work but never dispatched. `kind` defaults to `"agent"`; any
other value fails load.

```toml
[crews.operator]
kind = "human"
description = "Operator's own work"
tags = ["ops"]
```

**Supported keys and restrictions.** Besides `kind`, only `description` and
`tags`. An agent key (`provider`, `model`, `effort`, `env`, `vision`,
`enabled`, `backend`) fails load naming the crew. The name must not match an
agent crew, built-ins included. Human crews are kept apart from agent crews,
so a `[crews]` table of only human crews still gets the built-in agent crews.
Names normalize to lowercase letters, digits, `_` and `-`.

**Seeding and adding another.** When the global config has no human crew, `orbit
init` adds one named after the OS user: offered as the default at a terminal,
taken as-is without one or with `--non-interactive`; `--human-name <NAME>` picks
another. A name an agent crew holds is re-asked at a terminal and refused
otherwise, before init writes anything.

A re-run keeps an existing human crew and never adds a second. To track another
operator's work, hand-author a second `[crews.<name>]` table in the global
config.

**Never drawn.** `workflow.default_crew`, the complexity, type and purpose
pools, `purpose_crews.review`, and experiment arm overlays may not name a
human crew: config load refuses the reference, and experiment start refuses
such an arm. A redraw never selects or moves a task onto a human crew.

**Never admitted.** A drain or pull follower skips a human-crew task even
when `--allow-crew` names the crew (it accepts the name but admits nothing).
An explicit ship admits nothing, and the dashboard shows no Ship control.

**Never piloted.** The task pilot excludes the task (reason `human_crew`),
refuses an explicit request (`task_pilot_human_crew`), and records no
assessment, warning or hold. A task-pilot run naming one still starts: that
crew is not the run's agent crew, preparation leaves the task out, and the run
keeps an agent crew. An approve-proposed drain does not select the task.

**Closed by the operator.** The operator's `orbit task update <id> --status
<status>` or the dashboard status control (which offers every status) moves a
human-crew task between any statuses, e.g. proposed to done, with no plan,
review, completion evidence or `--force`; a note is optional.

Each move is recorded as a `forced` status entry with the actor, from and to
statuses and a note naming the human crew (`human-crew bypass`). Only the
operator's CLI and dashboard get this; tool and MCP updates keep the normal
lifecycle, so a human crew never lets an agent skip review.

A non-terminal local run owning the task still refuses the move, and leaving
`done` or `archived` still needs `--force`.

**Out of agent analytics.** Crew analytics, performance rankings and provider
usage exclude human crews. The dashboard tags each such task `for <name>`.

**Verify with config and readiness.** A failing reference names the crew and
offending key before anything dispatches:

```bash
orbit config show
orbit config get crews.operator.kind
orbit config get crews.operator.description
orbit run readiness --json
```

`orbit config show` must exit 0 and list the human crew with provider
`human`; `orbit config get crews.operator.kind` answers `human` (absent for an
agent crew). `orbit run readiness` reports the task with reason `human_crew`
and its crew. After an operator move, history holds the `forced` entry naming
the human-crew bypass.

### Crew names containing a colon

Pool entries (`workflow.*_complexity_crews`, `workflow.purpose_crews.*`) are
written `crew[@effort]` or `crew[@effort]:weight`, so `:` is reserved. Orbit
refuses any crew name containing a colon, where defined and in
`orbit config set crews.<name>.<field>`, checking each config file on its own
before the layers merge.

A `config.toml` already defining one, such as `[crews."gpt-5:codex"]`, stops
every command that loads configuration, including `orbit config show`,
`orbit config set` and `orbit doctor`. The refusal names the file:

```
error: invalid input: [crews]: crew name 'gpt-5:codex' must not contain ':' or '@'; ... The crew is defined in '~/.orbit/config.toml'; Orbit refuses to load that config, so `orbit config set` cannot repair it either. Edit '~/.orbit/config.toml' and rename or remove the [crews."gpt-5:codex"] table, then rerun the command
```

Two apparent repairs fail:

- `orbit config set` loads the same files first and is refused too; edit the
  file by hand.
- A workspace override does not help: the global file is checked before the
  merge, so a valid `<workspace>/.orbit/config.toml` leaves the refusal, and a
  workspace table with the same colon name is refused too.

Edit only the file the refusal names:

1. Rename the table without a colon, such as `[crews."gpt-5-codex"]`, or
   delete it if unused. Keep the crew's other fields, every other table, and
   any `env` entries (variable names, not values) unchanged.
2. Update every reference to the old name:
   - `workflow.default_crew`. When any crew is defined it must name one; an
     undefined crew fails load with
     `crew '<name>' is not defined in [crews.*]`.
   - Each entry of `workflow.*_complexity_crews`, `workflow.type_complexity_crews`
     and `workflow.purpose_crews.<purpose>`, keeping any `:weight` suffix.
   - A task's crew, with `orbit task update <task-id> --crew <new-name>`; an
     empty value draws a fresh crew instead.
3. Run `orbit config show`; it should exit 0 and list the renamed crew with
   its `ENABLED` state. Then `orbit doctor`. Once configuration loads, a
   provider CLI, sandbox or permissions row is a separate finding; for a
   missing CLI, follow [Provider setup](providers.md#provider-setup).

## Crew selection and actual execution

For ship dispatch, an explicit run crew overrides the task's explicit pin,
validated pool assignment, or `default` fallback; otherwise the chain below
applies.

A creation without a crew draws from: its purpose pool, when a system tag or
`crew-purpose:<purpose>` tag names a configured purpose pool with an enabled
member; else its type pool, `workflow.type_complexity_crews.<type>.<tier>`,
when one exists; else its complexity pool, falling back to `default_crew`. It
stores `crew_source` as `explicit`, `purpose:<purpose>`, `type:<type>/<tier>`,
`pool:<complexity>` or `default`, also in assignment history.

A complexity re-rate, or a tag or context-file edit changing the type pool,
redraws a pool-, type- or default-sourced crew and records previous and new
sources and crews in `crew_redrawn` history; explicit and purpose-sourced
crews stay pinned. A `default` fallback is not an explicit pin. Status
transitions alone keep the choice.

Admission revalidates pool and type-pool assignments and `default` fallbacks
against the current tier and enabled members, recovering legacy provenance
from assignment history when needed, without writing to the task. An empty
crew string on task update redraws for the current complexity.

Discover crew names through the connected server's crew discovery when
available, or effective configuration; executor names are not crew names.

A returned `resolved_crew` and `crew_model` describe the recorded run, not
today's default. An unsupported or unavailable explicitly selected provider
fails rather than switching vendors. Check provider login and model
availability on the execution host before dispatch.

For lane authentication, sandbox grants and MCP versus shell access, follow
[Provider setup](providers.md#provider-setup). Shell access through
`orbit tool run` enforces the same allowlist and caller-role gates as MCP;
disabling that shell also removes Orbit tool reach for a shell-only lane.

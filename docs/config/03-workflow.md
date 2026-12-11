---
type: context
summary: "Core `[workflow]` settings: base branch, crew defaults and pools, task types, merge gates, distributed completion, `orbit init` defaults, and removed keys."
reader: "an operator configuring core repository workflow settings under [workflow]"
question: "how do I configure my repository's core workflow (base branch, crew selection, task types, merge gates, and orbit init)?"
created_date: 2026-11-27
---

# Workflow configuration

Configure your repository's core workflow under `[workflow]` in `config.toml` by setting the base branch, crew pools, task types, merge gates, and distributed completion, or start from what `orbit init` seeds.

Other `[workflow]` questions have their own pages; [Where the other questions went](#where-the-other-questions-went) lists them alongside [workflow concurrency](22-workflow-concurrency.md), [light delivery and line classification](23-workflow-light-delivery.md), and [budgets, piloting, steering, and risk](24-workflow-budgets-and-pilot.md).

**On this page**

- [Find a setting](#find-a-setting)
- [Terms on this page](#terms-on-this-page)
- [Set the base branch](#set-the-base-branch)
- [Choose which crew runs a task](#choose-which-crew-runs-a-task)
- [Group tasks into types](#group-tasks-into-types)
- [Require checks before a delivery lands](#require-checks-before-a-delivery-lands)
- [Let an accepted handoff land itself](#let-an-accepted-handoff-land-itself)
- [See what `orbit init` seeds](#see-what-orbit-init-seeds)
- [Keys that no longer work](#keys-that-no-longer-work)
- [Where the other questions went](#where-the-other-questions-went)

## Find a setting

Each row names the keys for one job and the section that explains them.

| I want to | Keys | Section |
|---|---|---|
| Change the base branch | `base_branch` | [Set the base branch](#set-the-base-branch) |
| Choose which crew runs a task | `default_crew`, `*_complexity_crews`, `type_complexity_crews`, `purpose_crews`, `crew_selection`, `provider_limit_*`, `final_recovery_wait_hours` | [Choose which crew runs a task](#choose-which-crew-runs-a-task) |
| Sort tasks into types | `task_types` | [Group tasks into types](#group-tasks-into-types) |
| Require checks before landing | `required_validation_commands`, `unlocked_path_validation_commands`, `post_sync_check_commands` | [Require checks before a delivery lands](#require-checks-before-a-delivery-lands) |
| Land an accepted handoff | `distributed_completion` | [Let an accepted handoff land itself](#let-an-accepted-handoff-land-itself) |
| See `orbit init` defaults | `default_crew`, pools, `unlocked_context_paths`, `mid_run_steering`, `task_pilot_freshness` | [See what `orbit init` seeds](#see-what-orbit-init-seeds) |
| Check a key that is gone | `system_crew`, `crew_performance*`, `regression_risk.*`, `agent_corpus`, `explore.*`, `[lease]` | [Keys that no longer work](#keys-that-no-longer-work) |

For file overlap, host throttling, and drains see [Workflow concurrency](22-workflow-concurrency.md); for light delivery and line counting see [Light delivery and diff classification](23-workflow-light-delivery.md); for budgets, piloting, steering, and risk see [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md).

**Advanced** in a table marks a key that `orbit config` shows only when a file sets it. See [configuration layers and tiers](README.md).

## Terms on this page

| Term | Meaning |
|---|---|
| Crew | A named provider and model that runs agent work. See [Crews](06-crews.md). |
| Pool | A list of crews that Orbit draws one from, by weight. |
| Complexity tier | `low`, `medium`, `hard` or `xhard`: the rating the task pilot gives a task. |
| Task pilot | The agent run that assesses a task before work starts. |
| Purpose pool | A pool for one kind of Orbit's own work, set in `workflow.purpose_crews`. |
| Drain | A run that admits waiting tasks and delivers them, started with `orbit run auto`. |
| Ship | `orbit run ship`, which delivers the tasks you name. |
| Footprint | The paths a task declares in `context_files`. |
| Context lock | A lock on a footprint path, so two tasks do not edit one file at once. |
| Candidate | The changes a task's run produces, before they land. |
| Owner, follower | The owner host holds a workspace's task records. A follower pulls work from it. |
| Routine | A scheduled automation. The task-pilot routine pilots tasks without being asked. |

## Set the base branch

```toml
[workflow]
base_branch = "main"
```

| Key | Default | What it does |
|---|---|---|
| `workflow.base_branch` | `main` | **Advanced.** Fallback base branch for ship, auto and pilot runs. |

### Which base branch wins

1. The workspace registry's value, which `orbit workspace show` prints, wins over `workflow.base_branch`.
2. `--base <branch>` overrides both, for the ship target only. It does not change the provider boundary guard.
3. For a two-branch repository, register the workspace with `--base-branch agent-main`.

### What the provider boundary guard does with it

The guard's baseline for the primary checkout is the workspace base branch: the registered value, else `workflow.base_branch`.

- A primary checkout left on another branch is tolerated with a warning while it stays put.
- The guard accepts a qualifying return to the base branch.
- Any other primary move fails with `primary_checkout_drift`, unless a confined claimed run qualifies for a [retry hold](../design/activity-job/4_decisions.md#claimed-runs-hold-on-disjoint-primary-commit-moves).

## Choose which crew runs a task

These keys pick the crew for a task that names none, and for Orbit's own work. [Crews and crew selection](06-crews.md) explains how a draw works. The tables here list the keys.

```toml
[workflow]
default_crew = "opus"
low_complexity_crews = []
medium_complexity_crews = []
hard_complexity_crews = []
xhard_complexity_crews = []
provider_limit_overrides = []
provider_limit_budgets = []
provider_limit_explicit_crews = "wait"
crew_selection = "static"
# [workflow.type_complexity_crews.<type>] <tier> = [...]  (unset)
```

### Default crew and complexity pools

| Key | Default | What it does |
|---|---|---|
| `workflow.default_crew` | see [resolution](08-providers.md#which-provider-and-crew-does-orbit-use) | Crew for a task with no `crew`. Must name a defined crew. |
| `workflow.low_complexity_crews` | `[]` | Pool a crew-less `low` task draws from. Empty uses `default_crew`. See [pools](06-crews.md#automatic-crew-pools-by-complexity). |
| `workflow.medium_complexity_crews` | `[]` | The same, for `medium`. |
| `workflow.hard_complexity_crews` | `[]` | The same, for `hard`. |
| `workflow.xhard_complexity_crews` | `[]` | The same, for `xhard`. |
| `workflow.type_complexity_crews.<type>.<tier>` | unset | Pool a task of [type](#group-tasks-into-types) `<type>` at complexity `<tier>` draws from, instead of `workflow.<tier>_complexity_crews`. See [type pools](06-crews.md#type-pools-by-task-type-and-complexity). |

### What the low and medium pools also serve

Two of the pools also feed Orbit's own work while that work's purpose pool is unset.

- The `low` pool serves the task pilot and PR auto-fix, while their [purpose pools](16-crew-purposes.md#purpose-crew-pools) are unset.
- The `medium` pool serves step-failure recovery and PR conflict recovery, while `workflow.purpose_crews.failure_recovery` is unset.

### Purpose pools

| Key | Default | What it does |
|---|---|---|
| `workflow.purpose_crews.<purpose>` | `[]` | Weighted pool for one purpose of work. Unset or `[]` keeps the purpose's earlier route. See [purpose crew pools](16-crew-purposes.md#purpose-crew-pools). |
| `workflow.final_recovery_wait_hours` | `24` | **Advanced.** Hours before an uncleared [final-recovery wait](26-final-recovery.md#see-and-answer-a-waiting-task) becomes a decision request. |

`<purpose>` is one of these.

- `task_pilot`, `failure_recovery`, `auto_fix`, `baseline_red_repair`, `sweep_tasks` and `pilot_warning_triage` are ordinary purpose pools.
- `pilot_warning_triage` keeps only crews whose executor declares `inspection_args`. It falls back to `workflow.hard_complexity_crews` while unset, or when no member qualifies.
- `final_recovery` defaults to `["sol:100", "opus:20"]`, and `[]` disables it. See the [final recovery pool](26-final-recovery.md#final-recovery-pool).
- `review` and `pre_landing_review` keep their own rules. See [automatic review](11-review.md#review-and-operation--automatic-review).

### Provider usage limits

| Key | Default | What it does |
|---|---|---|
| `workflow.provider_limit_overrides` | `[]` | Per-provider thresholds that replace the fixed 90%. Each entry is `provider:percent` or `provider:off`. See [overrides](#provider-limit-overrides). |
| `workflow.provider_limit_budgets` | `[]` | **Advanced.** Rolling budgets for providers that report no usage. See [budgets](#provider-limit-budgets). |
| `workflow.provider_limit_explicit_crews` | `wait` | **Advanced.** What happens to a task whose explicit crew is limited: `wait` keeps it in the backlog. `pool` draws from the unlimited members of its complexity pool. |

#### Provider limit overrides

Admission skips a crew whose provider or model usage window is exhausted, or used at or above the threshold. The default threshold is 90%. See [provider usage limits](20-provider-limits.md#provider-usage-limits).

- Write each entry as `provider:percent`, such as `["claude:80", "grok:100"]`.
- Write `provider:off`, such as `["codex:off"]`, to record readings without gating admission.
- Give one entry per provider. The percent runs from `1` to `100`. An alias such as `anthropic` is stored as its provider.
- An entry may instead name a crew that sets [`env`](19-crew-accounts.md#per-crew-credentials-env), such as `opus-credits:off`. That crew has its own account.

#### Provider limit budgets

Write each entry as `provider:<amount><usd|tokens>/<n><h|d>`, such as `["grok:30usd/5h"]`. An entry may name one crew that sets [`env`](19-crew-accounts.md#per-crew-credentials-env), such as `opus-credits:200usd/30d`. See [budgets](20-provider-limits.md#budgets-for-providers-that-report-no-usage).

### How a draw weighs pool members

| Key | Default | What it does |
|---|---|---|
| `workflow.crew_selection` | `static` | **Advanced.** How task creation, complexity re-rate and admission draws weigh pool members. |

- `static` uses the configured weights.
- `usage_pressure` scales each weight by its crew's weekly usage pressure. It re-draws a system-chosen crew at admission. See [usage-pressure draws](20-provider-limits.md#usage-pressure-draws).

This is the policy key. The `crew_selection` object in `orbit run show` and in run input is the recorded draw, not the setting.

<a id="task-types"></a>

## Group tasks into types

`workflow.task_types` is an ordered list of task types. [Type pools](06-crews.md#type-pools-by-task-type-and-complexity) route by it, and the implementer scorecard's by-type matrix splits by it.

| Key | Default | What it does |
|---|---|---|
| `workflow.task_types` | `[]` | **Advanced.** Ordered task types, each a `[[workflow.task_types]]` table with `name`, `tags` and `paths`. |

Write one table per type. Each needs a `name` and at least one of `tags` or `paths`.

```toml
[[workflow.task_types]]
name = "review"
tags = ["no-diff-expected"]

[[workflow.task_types]]
name = "ui"
tags = ["ui"]
paths = ["web/**"]
```

### How a task gets its type

A task takes the first type whose `tags` it carries, any of them, or whose `paths` globs match any of its `context_files`. A task that matches none is `other`.

- Names must be unique and non-empty.
- `other` is reserved.
- An entry with neither `tags` nor `paths` is refused with a config error that names the entry.
- Orbit ships no types beyond `other`, so an empty list puts every task in `other`.

### Where the list is read

Two readers use the list.

- [Type pools](06-crews.md#type-pools-by-task-type-and-complexity) route a task of a type through `workflow.type_complexity_crews`.
- The implementer scorecard splits its cells by type: `orbit agents scorecard --role implementers --by-type`.

The scorecard classifies historical tasks with the current list at scan time, so editing the list re-sorts history.

## Require checks before a delivery lands

| Key | Default | What it does |
|---|---|---|
| `workflow.required_validation_commands` | `[]` | Commands every delivered candidate must pass before push or merge. Empty runs no required check. See [required validation](05-workflow-validation.md#required-validation). |
| `workflow.unlocked_path_validation_commands` | `[]` | Commands a repaired candidate runs instead of the full required list. Empty always runs the full list. See [the unlocked-path repair](05-workflow-validation.md#revalidating-an-unlocked-path-repair). |
| `workflow.post_sync_check_commands` | `[]` | Build checks that run before required validation when base synchronization rebased the candidate onto new base commits. Empty adds none. See [post-sync build check](05-workflow-validation.md#post-sync-build-check). |

`unlocked_path_validation_commands` applies only when the candidate's tree differs from the run's last fully validated tree in [`workflow.unlocked_context_paths`](22-workflow-concurrency.md#unlocked-context-paths) alone.

## Let an accepted handoff land itself

| Key | Default | What it does |
|---|---|---|
| `workflow.distributed_completion` | `review` | How far this owner takes an accepted distributed-drain handoff. |

- `review` waits for an operator's **Approve handoff**.
- `done` authorizes the handoff on acceptance and lands it through `task_landing_pipeline`. The owner rechecks this key before the merge.

Under `done`, the owner's [`completion.hold`](11-review.md#completionhold--keep-risky-completions-in-review) rules can still hold a risky candidate in `review`.


<a id="what-orbit-init-seeds"></a>

## See what `orbit init` seeds

`orbit init` seeds only the global file, and only when it is absent or under `--force`. It writes these.

- Every [built-in crew](06-crews.md#the-crews-orbit-ships), enabled for each detected provider CLI and `enabled = false` otherwise.
- `default_crew`: the default crew of the first detected family in preference order.
- The four complexity pools, as bare lists. See [the pools it writes](#the-pools-init-writes).
- These [purpose pools](#the-purpose-pools-init-writes), each keeping only members whose crew is enabled.
- `experiments.enabled = true` and `workflow.crew_selection = "static"`.
- `workflow.unlocked_context_paths = ["**/*.json", "**/*.txt", "**/*.md", "**/mod.rs", "**/*.toml"]`.
- `workflow.mid_run_steering.enabled = true` and `workflow.task_pilot_freshness.material_fields = ["description", "criteria"]`.
- When init creates this machine's identity, `machine.auto_concurrency.mode = "enforce"` beside it, unless already set. An existing machine keeps its mode.

These choices apply to newly seeded global configurations. Existing crew tables and complexity or purpose pools keep their explicit values. Workspace overrides keep their normal precedence. To use the new defaults in an existing configuration, edit those choices explicitly.

### The pools init writes

| Detected | `low` | `medium` | `hard` | `xhard` |
|---|---|---|---|---|
| codex + claude | `["haiku", "luna"]` | `["terra", "sonnet"]` | `["sol", "opus"]` | `["fable", "astra"]` |
| codex only | `["luna"]` | `["terra"]` | `["sol"]` | `["astra"]` |
| claude only | `["haiku"]` | `["sonnet"]` | `["opus"]` | `["fable"]` |

These additions apply on any row, and alone when neither codex nor claude is detected.

| Detected | Added to |
|---|---|
| `grok` | `medium`: `grok` |
| `agy` | `low`: `gemini-flash`. `medium`: `hydrogen`. `hard`: `argon` and `neon`. `xhard`: `carbon`. |
| `muse` | `low`: `muse-spark`. `medium`: `muse-wonder`. `hard`: `muse-wonder-full`. |

With codex, claude, grok, `agy` and `muse` all detected, the pools are:

```toml
low = ["haiku", "luna", "gemini-flash", "muse-spark"]
medium = ["terra", "sonnet", "grok", "hydrogen", "muse-wonder"]
hard = ["sol", "opus", "argon", "neon", "muse-wonder-full"]
xhard = ["fable", "astra", "carbon"]
```

Copilot leaves the pools as they are. An empty pool routes to `default_crew`. Init fails rather than write a pool entry it does not seed enabled.

### The purpose pools init writes

Each pool keeps only the members whose crew is enabled.

```toml
review = ["sol", "sonnet", "muse-wonder", "grok", "opus@medium"]
task_pilot = ["luna@high", "haiku@high", "muse-spark@high"]
failure_recovery = ["luna", "haiku", "muse-spark", "grok"]
auto_fix = ["luna", "haiku", "muse-spark"]
final_recovery = ["sol", "muse-wonder", "opus@medium"]
baseline_red_repair = ["terra", "sonnet", "muse-wonder", "grok"]
pre_landing_review = ["luna", "haiku", "muse-spark"]
```

- A pool left empty is omitted and keeps its earlier route.
- `final_recovery` is the exception. It is written as `[]`, which turns final recovery off, so it never falls back to a crew this host does not run.
- `sweep_tasks` and `pilot_warning_triage` are not written.

### The default crew at init

Interactive init asks for the default crew by name, and offers only enabled crews. It does not write or ask for `workflow.system_crew`. System work draws from the pools.

With no supported CLI, init writes every crew disabled and leaves `default_crew` unset. It then resolves to the disabled `opus`, and agent dispatch refuses until you run `orbit config set crews.<name>.enabled true`. Deterministic jobs such as store retention still run.

Init never writes `[crews.system]`, `[crews.custom]` or `[crews.qa]`.


## Keys that no longer work

These keys are gone, deprecated or retired. Delete each from your `config.toml`. `orbit doctor --fix-retired-config-keys` rewrites or removes the ones it knows, and backs up each affected file first.

| Key | State | What to do |
|---|---|---|
| `workflow.system_crew` | Deprecated, ignored | Delete it. See [system crew](#workflowsystem_crew). |
| `workflow.crew_performance_types` | Deprecated, still loads | Rename it to `workflow.task_types`. |
| `workflow.crew_performance`, `_strength`, `_cap`, `_window_days` | Removed | Delete them. Route by type with `workflow.type_complexity_crews`. |
| `workflow.regression_risk.*` | Removed | Delete them. |
| `workflow.explore.*`, `workflow.purpose_crews.explorer` | Removed | Delete them. |
| `workflow.agent_corpus` | Deprecated, still loads | See [agent corpus](#deprecated-workflowagent_corpus). |
| `[lease]` and `lease.*` | Removed | Nothing reads them. See [path leases](#path-leases). |

A removed key is an ordinary unknown setting. It loads with the unknown-key warning, and `orbit config get` and `set` report it as an unknown key.

### `workflow.system_crew`

It loads with a deprecation warning for one release, and `config get` and `set` refuse it. System work draws from the complexity pools instead. See [old pool keys](21-crew-details.md#old-pool-keys). Delete the key.

### `workflow.crew_performance_types`

The former name of `workflow.task_types`, from before [ORB-22804]. It still loads into `workflow.task_types` with a deprecation warning and the same entries. A file that also sets `workflow.task_types` keeps that.

The code names 2026-12-07 as the end of this spelling, and it still loads today. `orbit doctor --fix-retired-config-keys` rewrites it.

### Removed crew-performance keys

`workflow.crew_performance`, `workflow.crew_performance_strength`, `workflow.crew_performance_cap` and `workflow.crew_performance_window_days` are removed [ORB-22804].

- Crew-performance weighting, its scorecard snapshots and the `crew_performance_refresh` routine were removed.
- The window closed on 2026-12-07.
- Route by type with `workflow.type_complexity_crews`, and delete the keys.

### Removed regression-risk keys

Regression-risk prompt marks were removed [ORB-22806].

- Implement and review prompts no longer carry a `task.regression_risk` section.
- No task records a new `regression_risk_marked` history event. Earlier ones still load.
- Analytics › Codebase has no with-marks comparison.
- `workflow.regression_risk.enabled`, `window_days`, `min_support`, `threshold_percent` and `max_files` are now unknown settings. Their window closed on 2026-12-07.

### Retired explorer configuration

These are now unknown settings. Their window closed on 2026-12-07, and nothing reads their values.

- `workflow.explore.enabled`
- `workflow.explore.max_calls_per_run`
- `workflow.explore.max_concurrent_per_run`
- `workflow.explore.timeout_seconds`
- `workflow.explore.max_answer_bytes`
- `workflow.purpose_crews.explorer`

Existing files still load with the unknown-key warning. Remove the keys with `orbit doctor --fix-retired-config-keys`, which backs up each affected file first. Or delete the lines by hand from the `config.toml` that sets them.

Explorer delegation and its MCP tool have been removed. Stored runs and experiment readouts remain readable.

### Deprecated `workflow.agent_corpus`

Orbit no longer adds corpus guidance to activity prompts. Existing `[workflow.agent_corpus]` tables load with a deprecation warning.

The legacy mapping is used only by workspace-local pilot audits that locate their issue corpus through it.

<a id="path-leases"></a>

### Path leases

Path leases are not configurable for now. The `lease.*` keys, `orbit lease` and the `orbit.lease.*` tools were withdrawn.

A `[lease]` table is an ordinary unknown table. It warns as unknown and has no effect ([ORB-22808]; [design](../design/path-leases/1_overview.md)).

The lease machinery is retained but stays disabled.

## Where the other questions went

These questions have their own pages. Each moved section of this page links to its new home, and its old anchor still works.

| Old section | Page that answers it |
|---|---|
| <a id="let-tasks-overlap-on-a-file"></a>[Let tasks overlap on a file](22-workflow-concurrency.md#let-tasks-overlap-on-a-file) | [How do I control file overlap, host load throttling, and clock-started drains?](22-workflow-concurrency.md) |
| <a id="unlocked-context-paths"></a>[Unlocked context paths](22-workflow-concurrency.md#unlocked-context-paths) | [How do I control file overlap, host load throttling, and clock-started drains?](22-workflow-concurrency.md) |
| <a id="footprint-lock-modes"></a>[Footprint lock modes](22-workflow-concurrency.md#footprint-lock-modes) | [How do I control file overlap, host load throttling, and clock-started drains?](22-workflow-concurrency.md) |
| <a id="generated-paths-are-regenerated-not-merged"></a>[Generated paths are regenerated, not merged](22-workflow-concurrency.md#generated-paths-are-regenerated-not-merged) | [How do I control file overlap, host load throttling, and clock-started drains?](22-workflow-concurrency.md) |
| <a id="hold-work-while-the-host-is-busy"></a><a id="workflowresource_throttle--host-pressure"></a>[Hold work while the host is busy](22-workflow-concurrency.md#hold-work-while-the-host-is-busy) | [How do I control file overlap, host load throttling, and clock-started drains?](22-workflow-concurrency.md) |
| <a id="let-the-clock-start-drains"></a><a id="workflowstanding_drain--the-opt-in-drain-keeper"></a>[Let the clock start drains](22-workflow-concurrency.md#let-the-clock-start-drains) | [How do I control file overlap, host load throttling, and clock-started drains?](22-workflow-concurrency.md) |
| <a id="skip-review-or-validation-for-light-changes"></a>[Skip review or validation for light changes](23-workflow-light-delivery.md#skip-review-or-validation-for-light-changes) | [How do I skip review or validation for light changes and classify landed lines?](23-workflow-light-delivery.md) |
| <a id="count-landed-lines-as-code-tests-or-other"></a><a id="landed-diff-classification"></a>[Count landed lines as code, tests or other](23-workflow-light-delivery.md#count-landed-lines-as-code-tests-or-other) | [How do I skip review or validation for light changes and classify landed lines?](23-workflow-light-delivery.md) |
| <a id="give-regression-fixes-a-layer"></a><a id="regression-layers"></a>[Give regression fixes a layer](23-workflow-light-delivery.md#give-regression-fixes-a-layer) | [How do I skip review or validation for light changes and classify landed lines?](23-workflow-light-delivery.md) |
| <a id="set-when-a-task-is-piloted-again"></a><a id="workflowtask_pilot_freshness--when-a-task-is-piloted-again"></a>[Set when a task is piloted again](24-workflow-budgets-and-pilot.md#set-when-a-task-is-piloted-again) | [How do I set agent time budgets, repilot cadence, mid-run comments, and risk scoring?](24-workflow-budgets-and-pilot.md) |
| <a id="change-an-agents-time-budget"></a><a id="workflowactivity_timeouts--cli-agent-wall-clock-budgets"></a>[Change an agent's time budget](24-workflow-budgets-and-pilot.md#change-an-agents-time-budget) | [How do I set agent time budgets, repilot cadence, mid-run comments, and risk scoring?](24-workflow-budgets-and-pilot.md) |
| <a id="deliver-operator-comments-mid-run"></a><a id="workflowmid_run_steering--operator-comments-after-dispatch"></a>[Deliver operator comments mid-run](24-workflow-budgets-and-pilot.md#deliver-operator-comments-mid-run) | [How do I set agent time budgets, repilot cadence, mid-run comments, and risk scoring?](24-workflow-budgets-and-pilot.md) |
| <a id="read-a-tasks-riskiness-score"></a><a id="task-riskiness-scores"></a>[Read a task's riskiness score](24-workflow-budgets-and-pilot.md#read-a-tasks-riskiness-score) | [How do I set agent time budgets, repilot cadence, mid-run comments, and risk scoring?](24-workflow-budgets-and-pilot.md) |

### Deep section bookmarks

These former subsection fragments remain as bookmarks here; each link opens the exact section at its new home.

| Former fragment | Current section |
|---|---|
| <a id="a-missing-assessment-artifact"></a>[A missing assessment artifact](24-workflow-budgets-and-pilot.md#a-missing-assessment-artifact) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="a-task-made-only-of-unlocked-paths-still-locks"></a>[A task made only of unlocked paths still locks](22-workflow-concurrency.md#a-task-made-only-of-unlocked-paths-still-locks) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="approval-under-an---approve-proposed-drain"></a>[Approval under an --approve-proposed drain](24-workflow-budgets-and-pilot.md#approval-under-an---approve-proposed-drain) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="ask-for-a-pilot-yourself"></a>[Ask for a pilot yourself](24-workflow-budgets-and-pilot.md#ask-for-a-pilot-yourself) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="backlog-work-with-no-footprint"></a>[Backlog work with no footprint](24-workflow-budgets-and-pilot.md#backlog-work-with-no-footprint) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="change-the-setting-while-runs-are-in-flight"></a>[Change the setting while runs are in flight](24-workflow-budgets-and-pilot.md#change-the-setting-while-runs-are-in-flight) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="check-what-a-drain-admitted"></a>[Check what a drain admitted](22-workflow-concurrency.md#check-what-a-drain-admitted) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="choose-the-cpu-source"></a>[Choose the CPU source](22-workflow-concurrency.md#choose-the-cpu-source) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="claimed-pipelines"></a>[Claimed pipelines](24-workflow-budgets-and-pilot.md#claimed-pipelines) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="classification-defaults"></a>[Classification defaults](23-workflow-light-delivery.md#classification-defaults) | [Light delivery and diff classification](23-workflow-light-delivery.md) |
| <a id="clear-a-pilot-hold"></a>[Clear a pilot hold](24-workflow-budgets-and-pilot.md#clear-a-pilot-hold) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="disk-io-pressure"></a>[Disk I/O pressure](22-workflow-concurrency.md#disk-io-pressure) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="drains-and-scheduled-discovery"></a>[Drains and scheduled discovery](24-workflow-budgets-and-pilot.md#drains-and-scheduled-discovery) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="during-a-live-pilot"></a>[During a live pilot](24-workflow-budgets-and-pilot.md#during-a-live-pilot) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="edits-to-context_files"></a>[Edits to context_files](24-workflow-budgets-and-pilot.md#edits-to-context_files) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="fields-that-count-as-drift"></a>[Fields that count as drift](24-workflow-budgets-and-pilot.md#fields-that-count-as-drift) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="how-a-fix-gets-its-layer"></a>[How a fix gets its layer](23-workflow-light-delivery.md#how-a-fix-gets-its-layer) | [Light delivery and diff classification](23-workflow-light-delivery.md) |
| <a id="how-a-path-gets-its-class"></a>[How a path gets its class](23-workflow-light-delivery.md#how-a-path-gets-its-class) | [Light delivery and diff classification](23-workflow-light-delivery.md) |
| <a id="how-a-verdict-is-reached"></a>[How a verdict is reached](22-workflow-concurrency.md#how-a-verdict-is-reached) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="how-the-budget-is-spent"></a>[How the budget is spent](24-workflow-budgets-and-pilot.md#how-the-budget-is-spent) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="how-the-score-is-fitted"></a>[How the score is fitted](24-workflow-budgets-and-pilot.md#how-the-score-is-fitted) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="how-to-see-the-keeper"></a>[How to see the keeper](22-workflow-concurrency.md#how-to-see-the-keeper) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="how-utilization-is-sampled"></a>[How utilization is sampled](22-workflow-concurrency.md#how-utilization-is-sampled) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="leave-lines-out-of-the-reviewable-count"></a>[Leave lines out of the reviewable count](23-workflow-light-delivery.md#leave-lines-out-of-the-reviewable-count) | [Light delivery and diff classification](23-workflow-light-delivery.md) |
| <a id="light-delivery-path-defaults"></a>[Light delivery path defaults](23-workflow-light-delivery.md#light-delivery-path-defaults) | [Light delivery and diff classification](23-workflow-light-delivery.md) |
| <a id="macos-cpu-baselines"></a>[macOS CPU baselines](22-workflow-concurrency.md#macos-cpu-baselines) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="pilot-warnings-on-the-dashboard"></a>[Pilot warnings on the dashboard](24-workflow-budgets-and-pilot.md#pilot-warnings-on-the-dashboard) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="read-the-host-report"></a>[Read the host report](22-workflow-concurrency.md#read-the-host-report) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="scheduled-host-shutdown"></a>[Scheduled host shutdown](22-workflow-concurrency.md#scheduled-host-shutdown) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="see-it-on-the-dashboard"></a>[See it on the dashboard](22-workflow-concurrency.md#see-it-on-the-dashboard) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="set-the-marks"></a>[Set the marks](22-workflow-concurrency.md#set-the-marks) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="set-your-own-layers"></a>[Set your own layers](23-workflow-light-delivery.md#set-your-own-layers) | [Light delivery and diff classification](23-workflow-light-delivery.md) |
| <a id="source-sensitivity"></a>[Source sensitivity](24-workflow-budgets-and-pilot.md#source-sensitivity) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="the-crash-breaker"></a>[The crash breaker](22-workflow-concurrency.md#the-crash-breaker) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="the-gate-before-commit"></a>[The gate before commit](24-workflow-budgets-and-pilot.md#the-gate-before-commit) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="the-rules-for-the-table"></a>[The rules for the table](24-workflow-budgets-and-pilot.md#the-rules-for-the-table) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="the-triaging-pill"></a>[The triaging pill](24-workflow-budgets-and-pilot.md#the-triaging-pill) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="the-waits-around-the-budget"></a>[The waits around the budget](24-workflow-budgets-and-pilot.md#the-waits-around-the-budget) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="validation-scope-and-defaults"></a>[Validation, scope and defaults](22-workflow-concurrency.md#validation-scope-and-defaults) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="what-a-keeper-drain-may-do"></a>[What a keeper drain may do](22-workflow-concurrency.md#what-a-keeper-drain-may-do) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="what-a-shared-path-costs"></a>[What a shared path costs](22-workflow-concurrency.md#what-a-shared-path-costs) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="what-conflict-recovery-does"></a>[What conflict recovery does](22-workflow-concurrency.md#what-conflict-recovery-does) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="what-fails-the-repair"></a>[What fails the repair](22-workflow-concurrency.md#what-fails-the-repair) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="what-holds-dispatch-after-an-edit"></a>[What holds dispatch after an edit](24-workflow-budgets-and-pilot.md#what-holds-dispatch-after-an-edit) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="what-queues-a-fresh-pilot"></a>[What queues a fresh pilot](24-workflow-budgets-and-pilot.md#what-queues-a-fresh-pilot) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="what-stays-running-while-cpu-is-held"></a>[What stays running while CPU is held](22-workflow-concurrency.md#what-stays-running-while-cpu-is-held) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="what-the-pilot-checks-in-a-task"></a>[What the pilot checks in a task](24-workflow-budgets-and-pilot.md#what-the-pilot-checks-in-a-task) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="what-the-score-does-not-drive"></a>[What the score does not drive](24-workflow-budgets-and-pilot.md#what-the-score-does-not-drive) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="what-the-watermark-is"></a>[What the watermark is](24-workflow-budgets-and-pilot.md#what-the-watermark-is) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="what-to-leave-out-of-the-list"></a>[What to leave out of the list](22-workflow-concurrency.md#what-to-leave-out-of-the-list) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="when-a-comment-reaches-the-agent"></a>[When a comment reaches the agent](24-workflow-budgets-and-pilot.md#when-a-comment-reaches-the-agent) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="when-a-pilot-cannot-reserve-its-tasks"></a>[When a pilot cannot reserve its tasks](24-workflow-budgets-and-pilot.md#when-a-pilot-cannot-reserve-its-tasks) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="when-the-gate-blocks-the-task"></a>[When the gate blocks the task](24-workflow-budgets-and-pilot.md#when-the-gate-blocks-the-task) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="when-the-gate-cannot-decide"></a>[When the gate cannot decide](24-workflow-budgets-and-pilot.md#when-the-gate-cannot-decide) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="when-the-keeper-stops-and-starts"></a>[When the keeper stops and starts](22-workflow-concurrency.md#when-the-keeper-stops-and-starts) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="when-the-pilot-routine-is-off"></a>[When the pilot routine is off](24-workflow-budgets-and-pilot.md#when-the-pilot-routine-is-off) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="where-an-unlocked-path-still-holds"></a>[Where an unlocked path still holds](22-workflow-concurrency.md#where-an-unlocked-path-still-holds) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="where-lock-modes-are-checked"></a>[Where lock modes are checked](22-workflow-concurrency.md#where-lock-modes-are-checked) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="where-readings-come-from"></a>[Where readings come from](22-workflow-concurrency.md#where-readings-come-from) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="where-the-cpu-source-shows"></a>[Where the CPU source shows](22-workflow-concurrency.md#where-the-cpu-source-shows) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="where-the-mode-applies"></a>[Where the mode applies](22-workflow-concurrency.md#where-the-mode-applies) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="where-the-score-shows"></a>[Where the score shows](24-workflow-budgets-and-pilot.md#where-the-score-shows) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="where-the-warnings-are-exposed"></a>[Where the warnings are exposed](24-workflow-budgets-and-pilot.md#where-the-warnings-are-exposed) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="which-entry-wins"></a>[Which entry wins](22-workflow-concurrency.md#which-entry-wins) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="which-tasks-get-a-first-pilot"></a>[Which tasks get a first pilot](24-workflow-budgets-and-pilot.md#which-tasks-get-a-first-pilot) | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) |
| <a id="who-may-turn-it-on"></a>[Who may turn it on](22-workflow-concurrency.md#who-may-turn-it-on) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="why-disk-io-uses-full-not-some"></a>[Why disk I/O uses full, not some](22-workflow-concurrency.md#why-disk-io-uses-full-not-some) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |
| <a id="workspace-overrides"></a>[Workspace overrides](22-workflow-concurrency.md#workspace-overrides) | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) |

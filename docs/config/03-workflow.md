---
type: context
summary: "Every `[workflow]` setting: base branch, crew defaults, locks, throttles, pilot freshness, timeouts, the drain keeper, and the keys that no longer work."
reader: "an operator tuning how Orbit delivers tasks"
question: "what can I set under [workflow], and what does each key do?"
created_date: 2026-11-27
---

# Workflow configuration

This page lists every `[workflow]` key in `config.toml`, with its default and what it does, for an operator tuning how Orbit delivers tasks.

**On this page**

- [Find a setting](#find-a-setting)
- [Terms on this page](#terms-on-this-page)
- [Set the base branch](#set-the-base-branch)
- [Choose which crew runs a task](#choose-which-crew-runs-a-task)
- [Group tasks into types](#group-tasks-into-types)
- [Require checks before a delivery lands](#require-checks-before-a-delivery-lands)
- [Let an accepted handoff land itself](#let-an-accepted-handoff-land-itself)
- [Let tasks overlap on a file](#let-tasks-overlap-on-a-file)
- [Skip review or validation for light changes](#skip-review-or-validation-for-light-changes)
- [Count landed lines as code, tests or other](#count-landed-lines-as-code-tests-or-other)
- [Give regression fixes a layer](#give-regression-fixes-a-layer)
- [See what `orbit init` seeds](#see-what-orbit-init-seeds)
- [Hold work while the host is busy](#hold-work-while-the-host-is-busy)
- [Set when a task is piloted again](#set-when-a-task-is-piloted-again)
- [Change an agent's time budget](#change-an-agents-time-budget)
- [Deliver operator comments mid-run](#deliver-operator-comments-mid-run)
- [Let the clock start drains](#let-the-clock-start-drains)
- [Read a task's riskiness score](#read-a-tasks-riskiness-score)
- [Keys that no longer work](#keys-that-no-longer-work)

## Find a setting

Each row names the keys for one job and the section that explains them.

| I want to | Keys | Section |
|---|---|---|
| Change the base branch | `base_branch` | [Set the base branch](#set-the-base-branch) |
| Choose which crew runs a task | `default_crew`, `*_complexity_crews`, `type_complexity_crews`, `purpose_crews`, `crew_selection`, `provider_limit_*`, `final_recovery_wait_hours` | [Choose which crew runs a task](#choose-which-crew-runs-a-task) |
| Sort tasks into types | `task_types` | [Group tasks into types](#group-tasks-into-types) |
| Require checks before landing | `required_validation_commands`, `unlocked_path_validation_commands`, `post_sync_check_commands` | [Require checks before a delivery lands](#require-checks-before-a-delivery-lands) |
| Land an accepted handoff | `distributed_completion` | [Let an accepted handoff land itself](#let-an-accepted-handoff-land-itself) |
| Let two tasks share a file | `unlocked_context_paths`, `lock_modes`, `generated_paths` | [Let tasks overlap on a file](#let-tasks-overlap-on-a-file) |
| Skip review or validation | `light_delivery_paths`, `review_skip_tags` | [Skip review or validation for light changes](#skip-review-or-validation-for-light-changes) |
| Count landed lines | `test_paths`, `non_code_paths`, `non_reviewable_paths` | [Count landed lines as code, tests or other](#count-landed-lines-as-code-tests-or-other) |
| Name the layer of a fix | `regression_layers` | [Give regression fixes a layer](#give-regression-fixes-a-layer) |
| Hold work when the host is busy | `resource_throttle.*` | [Hold work while the host is busy](#hold-work-while-the-host-is-busy) |
| Control when a task is piloted again | `task_pilot_freshness.*` | [Set when a task is piloted again](#set-when-a-task-is-piloted-again) |
| Give an agent more time | `activity_timeouts` | [Change an agent's time budget](#change-an-agents-time-budget) |
| Deliver comments to a running task | `mid_run_steering.*` | [Deliver operator comments mid-run](#deliver-operator-comments-mid-run) |
| Let the clock start drains | `standing_drain.*` | [Let the clock start drains](#let-the-clock-start-drains) |
| Check a key that is gone | `system_crew`, `crew_performance*`, `agent_corpus`, `explore.*` | [Keys that no longer work](#keys-that-no-longer-work) |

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
| `workflow.final_recovery_wait_hours` | `24` | Hours before an uncleared [final-recovery wait](07-crew-recovery.md#see-and-answer-a-waiting-task) becomes a decision request. |

`<purpose>` is one of these.

- `task_pilot`, `failure_recovery`, `auto_fix`, `baseline_red_repair`, `sweep_tasks` and `pilot_warning_triage` are ordinary purpose pools.
- `pilot_warning_triage` keeps only crews whose executor declares `inspection_args`. It falls back to `workflow.hard_complexity_crews` while unset, or when no member qualifies.
- `final_recovery` defaults to `["sol:100", "opus:20"]`, and `[]` disables it. See the [final recovery pool](07-crew-recovery.md#final-recovery-pool).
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

`unlocked_path_validation_commands` applies only when the candidate's tree differs from the run's last fully validated tree in `workflow.unlocked_context_paths` alone.

## Let an accepted handoff land itself

| Key | Default | What it does |
|---|---|---|
| `workflow.distributed_completion` | `review` | How far this owner takes an accepted distributed-drain handoff. |

- `review` waits for an operator's **Approve handoff**.
- `done` authorizes the handoff on acceptance and lands it through `task_landing_pipeline`. The owner rechecks this key before the merge.

Under `done`, the owner's [`completion.hold`](11-review.md#completionhold--keep-risky-completions-in-review) rules can still hold a risky candidate in `review`.

## Let tasks overlap on a file

Two tasks whose footprints overlap normally cannot run together. The second waits for the first. That holds for a local drain wave, a pull admission, a reservation and a claim.

| Key | Default | What it does |
|---|---|---|
| `workflow.unlocked_context_paths` | `["**/*.md"]` | Path globs whose `context_files` entries take no context lock. |
| `workflow.lock_modes` | `[]` | **Advanced.** Ordered `[[workflow.lock_modes]]` tables, each a `pattern` regex and a `mode`. A `shared` path does not block admission when two footprints overlap there. |
| `workflow.generated_paths` | `{}` | Generated files, as path glob = regenerate command. Conflict recovery regenerates a matching conflict instead of merging it. |

<a id="unlocked-context-paths"></a>

### Unlocked context paths

`workflow.unlocked_context_paths` lists workspace-relative globs. `*` matches within one path component and `**` spans components. So `**/*.md` is every Markdown file, and `docs/**` is everything under `docs/`.

A `context_files` entry whose path matches stays in the task's context, and the agent still receives it. It takes no context lock.

Local drain waves, readiness, backlog admission, `orbit task eligible`, lock contention and lock reservations skip it. So two tasks that share only a design doc, beside their own code, run together. Landing reconciles the text by merge and conflict recovery.

The value is read when an Orbit process opens the workspace.

#### A task made only of unlocked paths still locks

A task whose every entry matches, such as a rewrite of one document, still locks them all. Two rewrites of one file are where a merge can silently produce contradictory text.

A mixed task touching that file is not held back by the rewrite, since it does not request the file.

#### What to leave out of the list

Leave build and CI definitions (`Makefile`, `.github/workflows/*.yml`) and code out of the list. They define the gates, so a bad merge there breaks every delivery.

`[]` locks every entry, as before the setting existed.

#### Where an unlocked path still holds

- Owner pull admission still checks a remote claim's full declared footprint.
- A live execution claim's frozen footprint holds unlocked entries too. A task cannot start work while any of its entries, unlocked ones included, overlaps such a claim.
- Drain admission and readiness defer that task as `context_lock_conflict`, naming the claim's task and run, until the claim settles.
- A claim on known `no-diff-expected` work holds only its own task. Drain admission and the work-start guard both apply this exemption.
- A missing or unsettled holder is treated as ordinary.

#### Check what a drain admitted

For a local drain wave, `orbit run events <run-id> --type admission.footprint --json` shows each admitted task's effective selectors. It also shows whether its wave footprint check ran.

A resumed publication can bypass that check. It is recorded as `skipped`. Audit-write failures are logged as warnings.

<a id="footprint-lock-modes"></a>

### Footprint lock modes

`workflow.lock_modes` names paths where an overlap is allowed. Use it for files that merge cleanly or are regenerated, such as append-only `mod.rs` registration lists or a generated catalog.

```toml
[[workflow.lock_modes]]
pattern = '(^|/)mod\.rs$'
mode = "shared"

[[workflow.lock_modes]]
pattern = '^crates/orbit-core/assets/auto_tasks/body-history\.json$'
mode = "shared"
```

- Each `pattern` is a Rust [`regex`](https://docs.rs/regex/latest/regex/#syntax). It is searched for in the selector's normalized, workspace-relative anchor path. A `symbol:` selector uses its backing file.
- Anchor patterns with `^` and `$` to match the whole path.
- `mode` is `exclusive`, the default and the behaviour without the setting, or `shared`.

#### Which entry wins

The first matching entry wins, in config order. A path no entry matches is `exclusive`. So an earlier `exclusive` entry can carve an exception out of a later `shared` one.

#### Where the mode applies

The mode applies at the **overlap point**. That is the narrower selector's anchor, or the common anchor when the two anchors are equal.

| Selectors | Result |
|---|---|
| `file:a/mod.rs` against `file:a/mod.rs`, with `mod.rs` shared | Waived. |
| `dir:a` against `file:a/mod.rs` | Waived, because they meet at the shared file. |
| `dir:a` against `file:a/lib.rs` | Blocks, because `lib.rs` is exclusive. |

A task stays blocked while any of its overlaps is not waived. Admission diagnostics name only the overlaps that still block.

`module:` and `command:` selectors have no path, so they always lock exclusively.

#### Where lock modes are checked

Every footprint check that admits or defers work applies the setting. That covers:

- local drain waves, readiness, backlog admission and `orbit task eligible`;
- lock reservations, owner pull admission and owner-wave admission;
- execution-claim checks and the in-progress footprint guard.

#### What a shared path costs

A shared path trades prevention for repair. Two tasks may both change it. The second to land resolves the conflict through `base_conflict`, a rebase or a landing repair.

Keep build and CI definitions and most code exclusive.

#### Validation, scope and defaults

- An invalid regex, an empty pattern or an unknown mode fails config validation. The error names the entry by position and pattern.
- The setting belongs to the owner. A follower never sends it, and it is not part of the request fingerprint. An owner or follower that predates it treats every overlap as exclusive.
- Orbit ships no shared patterns.
- The value is read when an Orbit process opens the workspace.

<a id="generated-paths-are-regenerated-not-merged"></a>

### Generated paths are regenerated, not merged

`workflow.generated_paths` maps a generated file's path glob to the command that rebuilds it. The default is empty: the agent resolves every conflict.

```toml
[workflow.generated_paths]
"docs/INDEX.md" = "make docs-index"
"docs/design/FEATURES.md" = "make docs-index"
```

#### What conflict recovery does

When a stopped rebase conflicts on a matching path, the conflict recovery agent is told not to hand-merge it. Its input lists the path under `regenerated_paths`.

After the agent has resolved the other files and exits, the host continuation does these steps.

1. It takes the upstream side of the file, or the replayed side when upstream deleted it.
2. It runs each distinct command once in the checkout, with the validation environment, for at most ten minutes.
3. It stages the output with the rest of the resolution.

Other files the command rewrites join the continued commit. The certified continuation lists the regenerated paths.

#### What fails the repair

A command that exits non-zero, times out, leaves conflict markers in the file, or changes HEAD, the branch or the index fails the repair. The stopped rebase then goes to the failure handoff, as any refused continuation does.

## Skip review or validation for light changes

| Key | Default | What it does |
|---|---|---|
| `workflow.light_delivery_paths` | see [defaults](#light-delivery-path-defaults) | Path globs a candidate must change only within for a `skip-review` or `skip-validation` task to skip agent review or local validation. A leading `!` excludes. `[]` disables both tags. |
| `workflow.review_skip_tags.<tag>.paths` | unset | Path globs a candidate carrying `<tag>` must change only within to skip agent review. Same syntax; `["**"]` is allowed. |
| `workflow.review_skip_tags.<tag>.guard` | unset | Optional repository-relative executable that must exit 0 for `<tag>` to skip agent review. |

See [light delivery](04-workflow-tags.md#light-delivery-skip-review-and-skip-validation) and [review-skip tags](04-workflow-tags.md#review-skip-tags-workflowreview_skip_tags).

The guard is read from the delivery's base revision. It receives the base and head as its first two arguments.

### Light delivery path defaults

```toml
[workflow]
light_delivery_paths = [
  "docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**",
  "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py",
]
```

<a id="landed-diff-classification"></a>

## Count landed lines as code, tests or other

Each landed delivery records the lines it added and deleted, and the files it changed. They go in three classes for Analytics › Metrics › Lines changed.

| Key | Default | What it does |
|---|---|---|
| `workflow.test_paths` | see [defaults](#classification-defaults) | **Advanced.** Path globs whose changed lines count as tests. |
| `workflow.non_code_paths` | see [defaults](#classification-defaults) | **Advanced.** Path globs whose changed lines count as other: docs, config, data and assets. |
| `workflow.non_reviewable_paths` | `[]` | **Advanced.** Path globs left out of the reviewable-lines denominator. |

### How a path gets its class

A changed path that matches `workflow.test_paths` counts as tests. Otherwise one that matches `workflow.non_code_paths` counts as other. Anything else counts as code.

Both lists use the `workflow.light_delivery_paths` glob syntax. `*` matches within a component, `**` across components, and a leading `!` excludes. A list with no positive glob matches nothing.

The defaults are language-neutral naming conventions. Set them to your repository's layout.

```toml
[workflow]
test_paths = ["**/tests/**", "e2e/**"]
non_code_paths = ["docs/**", "**/*.md", "website/**"]
```

A rename counts its changed lines only. A binary file counts as a changed file with no lines. A change to either list applies to deliveries recorded after it. Rows already recorded keep their classes.

### Classification defaults

- `workflow.test_paths` matches test directories and `*_test.*`, `*.test.*`, `test_*.*`, `*_spec.*` and `*.spec.*` files.
- `workflow.non_code_paths` matches docs, Markdown, data, lock files, goldens and images.

```toml
[workflow]
test_paths = [
  "**/test/**", "**/tests/**", "**/__tests__/**", "**/spec/**", "**/testdata/**",
  "**/*_test.*", "**/*.test.*", "**/test_*.*", "**/*_spec.*", "**/*.spec.*",
]
non_code_paths = [
  "docs/**", "**/*.md", "**/*.mdx", "**/*.rst", "**/*.txt", "**/*.json",
  "**/*.yaml", "**/*.yml", "**/*.toml", "**/*.lock", "**/*.csv", "**/*.golden",
  "**/*.png", "**/*.jpg", "**/*.jpeg", "**/*.gif", "**/*.webp", "**/*.svg",
  "**/*.ico", "**/LICENSE*",
]
```

### Leave lines out of the reviewable count

`workflow.non_reviewable_paths` is a separate exclusion, for the reviewable-lines denominator used by the per-line experiment metrics, `cost_per_line` and `lead_time_per_line`. It uses the same glob syntax.

```toml
[workflow]
non_reviewable_paths = ["**/*.golden", "**/*.lock", "**/generated/**"]
```

- Docs and config stay reviewable. List lockfiles, goldens, snapshots and generated files here.
- This list is not `non_code_paths`, and it is not a built-in toolchain list. Unset and `[]` exclude nothing.
- A pure rename, a path move with no edited lines, is also left out.
- Each task's count is taken from that task's own commits.
- A row recorded before the denominator existed, or whose commits cannot be isolated to that task, keeps an unavailable denominator. Re-diffing a shared landing range never fills it in.
- A change to the list applies only to deliveries recorded after it.

<a id="regression-layers"></a>

## Give regression fixes a layer

`orbit codebase analytics` and `show`, and the dashboard's Codebase view, give each `regression_from` link a layer. The layer is where the regression task's fix sits.

| Key | Default | What it does |
|---|---|---|
| `workflow.regression_layers` | `ci_tests` and `docs_skills` rows | **Advanced.** Ordered `[[workflow.regression_layers]]` tables, each a `name` plus `prefixes`, `dirs` and `suffixes` path rules. |

### How a fix gets its layer

A fix's landed paths, else its declared footprint, map through `workflow.regression_layers`. A path is in the first row with a matching rule.

- It starts with one of the row's `prefixes`.
- One of its directory components equals one of the row's `dirs`.
- It ends with one of the row's `suffixes`.

A path no row matches is `other`. A fix with no path is `unknown`.

The fix takes the layer most of its paths map to. Ties go to the earlier row. `ci_tests` and `docs_skills` count only when the fix touched nothing else.

Breakdowns list the layers in row order, then `other` and `unknown`. `--layer`, the tool's `layer`, accepts exactly those names.

### Set your own layers

Unset, the list holds two repository-neutral rows. Setting it replaces them, so repeat them if you want them.

```toml
[[workflow.regression_layers]]
name = "ci_tests"
prefixes = [".github/"]
dirs = ["tests", "testdata", "fixtures"]

[[workflow.regression_layers]]
name = "docs_skills"
prefixes = ["docs/"]
suffixes = [".md"]

[[workflow.regression_layers]]
name = "web"
prefixes = ["web/", "packages/ui/"]
```

- Each row needs a unique `name` other than `other` and `unknown`, and at least one rule.
- Each `dirs` entry is a single path component.
- A refused list is a load error that names the key.
- `[]` puts every path in `other`.
- Layers are computed when the analytics scan runs, so a changed list applies to the next scan.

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

<a id="workflowresource_throttle--host-pressure"></a>

## Hold work while the host is busy

`[workflow.resource_throttle]` holds new admission while the host is under pressure. Running work is never cancelled.

CPU, memory, disk I/O (Linux) or a watched filesystem can reach its high mark and stay there. Admission that uses those thresholds is held until the reading falls below the resume mark.

Drain, ship and readiness behavior is in the [host resource pressure runbook](../runbooks/RB-42-host-shutdown-and-pressure.md#host-resource-pressure).

### Set the marks

| Key | Default | What it does |
|---|---|---|
| `workflow.resource_throttle.enabled` | `true` | **Advanced.** Enable the throttle verdict. `false` restores unthrottled admission. Telemetry and severity are still reported. |
| `workflow.resource_throttle.cpu_source` | `"load"` | CPU signal: `load` or `utilization`. See [the CPU source](#choose-the-cpu-source). |
| `workflow.resource_throttle.cpu_high_percent` | `90` | CPU high-water mark. |
| `workflow.resource_throttle.cpu_resume_percent` | `85` | Resume below this CPU percentage. |
| `workflow.resource_throttle.memory_high_percent` | `90` | Memory high-water mark. |
| `workflow.resource_throttle.memory_resume_percent` | `85` | Resume below this memory percentage. |
| `workflow.resource_throttle.disk_high_percent` | `90` | High-water mark for each watched filesystem. |
| `workflow.resource_throttle.disk_resume_percent` | `85` | Resume below this filesystem percentage. |

- Percentages are integers from `1` to `100`. Each resume mark must be below its high mark.
- The global `memory_high_percent` must stay above auto-concurrency's fixed 75% memory limit, since both memory thresholds count non-reclaimable memory.

### What stays running while CPU is held

A local drain may still admit eligible CPU-light auto-tasks while CPU alone is held and reserved slots remain. Memory, disk and I/O pressure also hold CPU-light work. Pull drains do not use the budget.

A local drain still starts up to 2 `no-diff-expected` auto-tasks, such as reviews and curation, while CPU is the only held resource.

The 2-task limit and the I/O marks below were the keys `cpu_light_leaves`, `io_full_high_percent` and `io_full_resume_percent` until [ORB-22808]. Those keys are now ordinary unknown settings.

### Disk I/O pressure

On Linux, disk I/O stall is the `full avg60` reading in `/proc/pressure/io`. It is the share of the last minute in which every runnable task was stalled on I/O.

- It throttles at 20% and resumes below 10%. These marks are fixed.
- Hosts without pressure stall information, such as macOS and kernels without PSI, are not gated. They report no I/O reading.
- A held reading reads `io full` in readiness and in the drain's last pass.

#### Why disk I/O uses full, not some

The CPU, memory and filesystem-space marks cannot see disk bandwidth. A host whose storage saturates before its CPU keeps admitting deliveries into I/O contention.

`some` counts time when at least one task waits on I/O, which a healthy build host does constantly. `full` counts time when no runnable task could make progress. It rises only when the disk, not one slow process, is the bottleneck.

`avg60` smooths bursts such as a single link step. The ten-second sustain window below still applies.

A 47% `full avg60` on a single NVMe running a dozen validating deliveries is the saturation this guards. The fixed 20% and 10% marks hold new admissions well before that, and release once the backlog drains.

On storage that sustains more concurrent builds, lower the drain ceiling instead. The mark guards admission only. Running deliveries are never cancelled or paused.

### Choose the CPU source

`cpu_source` picks how CPU pressure is read.

- `load` is the default. On Linux it is `/proc/loadavg` divided by online CPUs. It includes the run queue and I/O wait, and can exceed 100%.
- `utilization` uses the same busy tick accounting as auto-concurrency, whose own CPU threshold measures forecast utilization.
- On macOS, Mach utilization is used for either choice.

#### How utilization is sampled

Utilization measures the interval between fresh samples, normally five seconds during admission. It has the same ten-second sustain window and high and resume marks as load mode.

On Linux, utilization is unknown, and fails open until a usable pair arrives, after any of these:

- the first sample;
- a missing counter, or a counter reset;
- a CPU-count change;
- a gap over fifteen seconds.

It never falls back to load. I/O pressure remains independently gated by `io full`.

#### Where the CPU source shows

Readiness reports `capacity.resource_cpu_source` in JSON and a CPU source line in text. It does so while admission is healthy and while the throttle is disabled. `orbit doctor` reports the effective source as well.

### How a verdict is reached

Below the resume mark a resource is `ok`. Between resume and high it is `elevated`. At or above high it is `critical`.

- A resource is held once its high readings span ten seconds, and it stays held until it is below resume.
- Repeated reads of one cached sample do not count. A gap over fifteen seconds restarts the window.
- A sample that is unavailable, invalid, future-dated or older than fifteen seconds is `unknown`. That releases the resource's hold, so the throttle fails open.

Readiness, `orbit run show`, `orbit run auto`, MCP and the dashboard Drain card name the held resource, value, threshold and since-when.

### Where readings come from

Readings are usage estimates, not OS memory-pressure classes. They are cached two seconds. They are read from procfs, Mach/sysctl and statvfs (via fs2), never a subprocess.

| Resource | Linux | macOS |
|---|---|---|
| CPU | `load`: one-minute load ÷ online CPUs × 100. `utilization`: busy `/proc/stat` tick deltas, excluding idle and I/O wait. | Busy fraction of aggregate Mach CPU tick deltas. See [macOS CPU baselines](#macos-cpu-baselines). |
| Memory | `(MemTotal - MemAvailable) / MemTotal` | Physical memory minus free and reclaimable inactive pages. Compressed and wired memory count as used. |
| Disk | `(total - available) / total`, with space available to the current user. | Same. |

For disk, Orbit reads each checkout's filesystem, `.orbit/state/worktrees` (or its nearest existing ancestor) and the global Orbit root (`~/.orbit` or the serving root override).

On macOS, speculative pages are already free, and purgeable pages overlap other categories. See Apple's [VM](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/mach/vm_statistics.h) and [host CPU](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/mach/host_info.h) statistics.

#### macOS CPU baselines

A fresh process reuses a CPU tick window from the host's shared pressure history when its baseline is at most fifteen seconds old. Without a usable baseline it waits about 1.1 seconds and reads again. That crosses the kernel's shared statistics cache window.

[XNU caches host statistics after a shared query quota is reached](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/kern/host.c). So identical CPU tick counters do not mean zero utilization.

The shared history retains both ends of the last measured window. Repeated kernel counters reuse a real delta without refreshing the baseline's timestamp.

Missing, stale or future-dated baselines require a new sampling pair across the one-second cache window. Orbit does not poll or raise the query rate. A failed native read remains `unknown` with reason `unavailable`.

### Scheduled host shutdown

A scheduled host shutdown is a separate hold. It stands new unattended work down only when the schedule is 180 minutes away or sooner. So a reboot set for tomorrow does not idle the host all day.

Readiness still names a later schedule. See [scheduled host shutdown](../runbooks/RB-42-host-shutdown-and-pressure.md#scheduled-host-shutdown-or-reboot).

### Workspace overrides

A workspace override applies only to that workspace's admission.

- Workspaces with identical high and resume marks share each resource's hysteresis history. CPU history also requires the same source.
- Different marks or CPU sources keep independent sustain windows and holds against the same host readings.
- The host dashboard uses the serving machine's global values, read when its monitor first opens. Restart it after changing them.

### Read the host report

`GET /api/host/resources` reports one `disk` object: the highest known percentage, severity and path. It is `null` when none is known. A disk hold names only the highest held path, though every watched path takes part in admission.

- The endpoint covers every active registered local checkout, whatever `?workspace=` says, or with none. It never covers remote hosts.
- It returns severity, sample time and age, thresholds, verdict and reason.
- It carries `provider_limits`, the same live readings as readiness's `provider_limits`, for the dashboard's top bar. They are read through the default workspace's effective config for thresholds and crew coverage.
- It also carries additive `provider_pressures` and `crew_pressures` arrays. See [usage pressure](20-provider-limits.md#usage-pressure-draws).
- These fields are `null` when no workspace can be opened or the store cannot be read.

### See it on the dashboard

The rail foot's host block shows the selected host's readings ([UI design §6](../design/user-interface/2_design.md#6-top-level-navigation)).

- `load` is CPU as a multiple of online cores. It is `cpu`, a busy percentage, when `cpu_source = "utilization"`.
- `mem` and `disk` are shown, and an `io` row on hosts that report disk I/O pressure.
- Each shows severity and held resources.
- The block polls every five seconds. It marks aging data unknown even while a request is pending.

The top bar shows one warning chip only while a reading is elevated or worse.

**Settings › Machine** shows the enable switch and each resource's high and resume marks, with source, live reading, severity and verdict.

- It has six marks for CPU, memory and disk.
- On Linux hosts that report disk I/O pressure it adds an `io` row with its fixed 20% and 10% marks. These cannot be edited.
- Its edits share the topic pages' `PUT /api/config/keys/{key}` validation. They write the **global** file by default, because this host's readings and admission read global settings.
- A workspace override is marked, and wins for that workspace's runtimes.

<a id="workflowtask_pilot_freshness--when-a-task-is-piloted-again"></a>

## Set when a task is piloted again

The task pilot assesses a task before work starts. `[workflow.task_pilot_freshness]` decides when that assessment is stale and the task is piloted again.

```toml
[workflow.task_pilot_freshness]
material_fields = ["title", "description", "criteria", "plan", "selectors"]
source_sensitivity = "ignore"
```

| Key | Default | What it does |
|---|---|---|
| `workflow.task_pilot_freshness.material_fields` | `["title", "description", "criteria", "plan", "selectors"]` | **Advanced.** Task inputs checked for drift while a pilot is prepared and applied. |
| `workflow.task_pilot_freshness.source_sensitivity` | `ignore` | **Advanced.** Whether a move of the observed branch head makes an assessment stale. |

A task-pilot routine's `trigger.state.freshness` overrides either key. The order is routine, then this table, then defaults. The resolved value still guards prepare and apply drift. See [automation triggers](../design/automation-triggers/references/operations.md).

### Fields that count as drift

Name at least one of these in `material_fields`.

| Field | What it covers |
|---|---|
| `title`, `description`, `criteria`, `plan` | The task's own text. |
| `selectors` | `context_files`. |
| `tags`, `tools`, `type`, `complexity` | The task's labels and settings. |
| `crew` | The stored crew and its resolved model and provider. |
| `relations`, `dependencies` | Each dependency's status and meaning. |
| `instructions` | `AGENTS.md` and `CLAUDE.md` at the pinned revision. |

### Source sensitivity

- `ignore`: a branch head move never makes an assessment stale. The pinned revision is still recorded.
- `context_files`: the head changed a path a selector names. `file:` and `dir:` match by prefix, and `symbol:` through its file.
- `any`: every move makes it stale.

### What queues a fresh pilot

For an applied assessment, an edit to the description or criteria queues a fresh pilot through the task-pilot routine. That happens when the routine admits the task and no live execution claim or unresolved failed pilot holds it.

Edits to the other fields never queue one on their own.

#### During a live pilot

A live pilot run withholds preparation across consumers. During that hold:

- `repilot: true` defers an update only when its description or criteria changed. It saves the requested fields without submitting duplicate work.
- Freshness discovery selects the task after the current run finishes.
- A `context_files`-only update with `repilot: true` is refused as `PilotRunning`.
- After a pilot, a selector edit by itself reselects only when the latest assessment holds a warning or an admission hold.

#### Drains and scheduled discovery

An `--approve-proposed` drain queues a fresh pilot automatically when no live execution claim holds the task, and its certified description or criteria changed, or other material did. Other material means selectors, complexity, crew or provenance, relations, or a configured material field. It pilots the task the way it pilots a new proposal.

Scheduled discovery does so only when the certified description or criteria changed, and no live execution claim holds the task.

A failed repilot holds the task until its meaning changes again or an operator acts.

#### Edits to `context_files`

A person's or agent session's edit to `context_files` on a proposed or backlog task queues a fresh pilot the same way. It applies only when the latest assessment holds a warning or an admission hold. History records `pilot_context_files_edited` against the assessment it follows.

These do not queue one, so a pilot cannot re-trigger itself:

- a comment;
- a plan or execution-summary update;
- the pilot's own selector writes;
- a run's `context_files_widened` records.

#### Ask for a pilot yourself

The `pilot_warning` and `pilot_hold` attention items and the dashboard's **Pilot warnings** callout say which edits clear a hold. After editing the description, acceptance criteria or `context_files`, run `task repilot`, since automatic re-pilot depends on the routine. A comment alone does not clear the hold.

An operator can request a pilot with any of these:

- `orbit task repilot <id>`;
- `orbit.task.recover` action `repilot`;
- task update `repilot: true`;
- a decision option action `re_pilot`.

A request naming a task tagged `no-diff-expected`, `no-diff-needed` or `no-pilot` is refused unless forced with `orbit task repilot <id> --force`.

### What holds dispatch after an edit

A description or criteria edit holds dispatch as `pilot_assessment_stale` until a new assessment completes. Two tags change that.

- A task tagged `no-diff-expected` or `no-diff-needed` has no pilot hold, `host_operational` included.
- An operator can skip pilot admission with `no-pilot`. It bypasses a stale assessment and ordinary findings, but not a current `host_operational` hold.

Adding either tag after a receipt, or while a pilot is pending, requires operator authority. Other readiness and delivery holds still apply.

### Approval under an `--approve-proposed` drain

The drain checks freshness under the approval lock. It compares against the exact material certified by the pilot's atomic write.

- The pilot's OS routing tag, selectors, complexity and automatic crew redraw permit approval.
- Later tag, crew, assignment provenance, relation or configured material edits withhold it.
- The `no-auto-approve` and `no-drain` opt-outs always win.
- Replayed writes use their recorded audit, not the task's current values. A pending approval from an older audit without that record needs a new assessment.
- Approval preserves routing and native-host admission holds.

A fresh assessment from an explicit or routine pilot is approved without another pilot.

A stale one is selected again for a fresh drain pilot, like a new proposal, when its certified description or criteria, or other material, drifted and no live execution claim holds it. A failed repilot, a holding warning, a live claim or a running pilot keeps it proposed until the task changes or an operator acts.

### Backlog work with no footprint

A backlog task with no `context_files` and no `no-diff-expected` tag holds no file lock.

In a local drain or discovery ship with more than one slot (`max_active_leaf_runs` > 1), it waits as `awaiting_footprint`. That lasts while an enabled `preparation_eligible` routine owned by this host would still prepare it. The wait is at most the trigger's `max_wait_minutes + deadline_minutes` from the task's last change.

If the workspace has an enabled pilot and the task cannot get selectors from it, the task runs only when no other leaf is in flight. It waits as `awaiting_exclusive_slot` and holds the tree while it runs.

A single-slot drain, an explicit `orbit run ship <id>` and owner pull admission skip this footprint check. `orbit run readiness` reports both waits with the fix.

### When the pilot routine is off

A checkout with no enabled `preparation_eligible` routine waives both backlog readiness gaps, as the operator's `readiness-waived` tag does for one task.

- Selector-free tasks can run beside other editing work without reserving the tree or holding file locks.
- Tasks with selectors keep their file locks.
- Unassessed tasks use their configured or default crew.
- A host-local pause, another machine's ownership and an eligibility filter leave an enabled pilot in effect.
- Proposed approval and host, dependency and lock checks still apply.

Task readiness and backlog write warnings explain the waived gaps. `orbit run readiness` and the dashboard Drain card report the pilot as off and list the unprepared backlog tasks. A drain with more than one slot prints one line at start.

`orbit routine disable` and `orbit routine enable` print the switch when they turn the pilot off or on. The dashboard toggle API (`POST /api/routines/toggle`) and MCP `orbit.routine.control` include `task_pilot: "off"` or `"on"` only when the edit switches that state.

A local drain records `admitted_unprepared` with its run ID and the gaps waived because the pilot is off. Only an operator adds the explicit tag. History records `readiness_waived` and `readiness_waiver_removed`.

### Which tasks get a first pilot

A routine's `eligibility` block decides which never-assessed tasks receive their first automatic pilot.

### When a pilot cannot reserve its tasks

Pilot preparation reserves its selection atomically inside the task commit boundary. If acquiring that boundary times out before the reservation starts, preparation does these things.

- It excludes the waiting tasks as `pilot_reservation_lock_busy`.
- It records the readable lock diagnostic in `reservation_deferred`.
- It returns no pilot partitions, and launches no pilot agent.

Apply supersedes that preparation attempt, so state-triggered members can be observed afresh, including CI-sweep children. Existing live pilot reservations remain in force.

Reservation I/O errors and errors after the operation starts still fail. Preparation never retries an operation that may have written state.

### Pilot warnings on the dashboard

The Auto-drain card shows a hold breakdown by reason. The pilot-warning count links to proposed tasks filtered by their holding findings.

Task rows, including the grouped status cards, carry an amber **⚠ pilot warnings · N** chip. The detail's **Pilot warnings** callout lists the full findings by kind.

These come from the task's latest durable pilot verification, so they remain visible without a live drain. Advisory findings do not count.

Approval, leaving proposed, or a clean pilot verification clears them. An ordinary comment or edit alone does not.

#### Where the warnings are exposed

Task list and detail JSON and MCP expose the same `pilot_warnings` array of `{kind, text}` entries. CLI readiness uses that source for warning holds. The dashboard drain payload omits per-finding text.

#### A missing assessment artifact

A proposed task whose referenced pilot assessment artifact is missing, unreadable or does not match its receipt reports one `pilot_assessment_unavailable` entry in its own `pilot_warnings`. The other tasks in the same list or page are unaffected. The same task's `pilot_notes` is then empty.

Automatic pilot discovery likewise excludes only that task. It counts the task under `pilot_assessment_unavailable` in its `excluded_by_reason`, and keeps preparing the rest.

#### The triaging pill

Task rows and details show a blue **triaging** pill while a triage or recovery run is bound to the task. It links to that run in the task's workspace. Its tooltip names the recorded crew, or says the crew assignment is pending.

- The dashboard computes it from active escalation preparation and recovery checkpoints, including inline final recovery and the blocked-task backstop.
- The dashboard task payload exposes `active_triage`, an array of `{run_id, crew}` entries, only while such a binding is active.
- Finishing the run clears it. An inline recovery decision also clears it while delivery continues.
- The owner view uses the same projection in local and federated lists.
- If an active run's pipeline state cannot be read, the service logs a warning and shows no triage for any task until it can be read. The task list, detail and writes still succeed.

### What the pilot checks in a task

The pilot checks concrete contracts that a task's description and criteria require, against pinned source. A contract is a tool and its output fields, a schema, a port method, a config section or an authority requirement.

It reads the workspace's repository guides for ownership rules, and the recorded dependencies' scopes.

If a required contract is absent, no dependency supplies it, and the task is not permitted and scoped to add it, a holding `utility_warnings` finding names these:

- the contract;
- the source or tool-schema evidence;
- the dependency coverage;
- a suggested prerequisite or criterion rewrite.

It follows the existing warning hold and triage path. A dependency that explicitly adds the contract gates execution through its existing edge, and needs no additional warning hold.

### Clear a pilot hold

Full task records expose `resolvable_pilot_admission_hold`. It is derived from the current admission finding and trusted resolutions, independently of `pilot_warnings`.

A held backlog task's detail offers **Clear hold** and **Approve anyway**. Each requires evidence through the operator-only typed route. Resolved holds remove these actions.

When an open pilot-admission decision exists, its **Decision needed** answers serve as the single action set instead. Promotion warnings keep their proposed-only semantics.

<a id="workflowactivity_timeouts--cli-agent-wall-clock-budgets"></a>

## Change an agent's time budget

`[workflow.activity_timeouts]` sets the wall-clock budget, in seconds, for a CLI agent activity. It applies to CLI agent-loop activities, including custom activities, whatever the provider.

```toml
[workflow.activity_timeouts]
agent_implement = 28800 # 8 hours, overriding the shipped 6-hour budget
```

### The rules for the table

- It maps exact activity names to integer seconds from `1` to `43200`, inclusive. The maximum is 12 hours.
- Zero, negative, non-integer or excessive values fail config loading with an error that identifies the key.
- Names must be non-empty and contain no whitespace.
- A workspace table replaces the global table. Omitted activities keep their declaration, with the runner fallback for a zero declaration.
- An empty table overrides nothing.
- Restart long-running processes after editing.

`orbit config get workflow.activity_timeouts` shows the effective table. `orbit config set workflow.activity_timeouts '{ agent_implement = 28800 }'` replaces it.

### How the budget is spent

The budget is resolved once per activity step. Continuations and response corrections spend what remains, rather than renewing it.

An admitted review keeps its `review.minutes` bound ahead of activity overrides. Recovery and review budgets are independent. They do not enclose implementation.

### The waits around the budget

| What | Seconds | Hours |
|---|---|---|
| Shipped `agent_implement` default | 21600 | 6 |
| Task gate's child wait and reservation TTL | 46800 | 13 |
| Auto pipeline's gate wait | 54000 | 15 |
| Most a child wait or reservation TTL accepts | 86400 | 24 |

The task gate's 13 hours cover the maximum 12-hour override plus a bounded 1-hour delivery and review tail. The auto pipeline's 15 hours include admission and tail headroom.

Custom jobs and explicitly shorter enclosing waits can still cancel a child first. Keep those waits and reservation TTLs consistent with activity budgets.

<a id="workflowmid_run_steering--operator-comments-after-dispatch"></a>

## Deliver operator comments mid-run

`[workflow.mid_run_steering]` delivers an operator's task comment to a run that is already working. The design is in [mid-run steering](../design/mid-run-steering/2_design.md#3-promotion-gate).

```toml
[workflow.mid_run_steering]
enabled = false
max_rounds = 2
```

| Key | Default | What it does |
|---|---|---|
| `workflow.mid_run_steering.enabled` | `false` | Record each run's *steering watermark*. Deliver operator comments written after it at later prompts. Hold the shipped delivery pipelines before `commit` while one is undelivered. |
| `workflow.mid_run_steering.max_rounds` | `2` | **Advanced.** Steering rounds a run may consume at the promotion gate before it holds as `steering_unconsumed` (`1`–`10`). |

A new global config seeded by `orbit init` sets `enabled` to `true`. When the key is absent it resolves to `false`. With `enabled = false`, prompts, task records and run state are exactly what they are without the feature.

`orbit doctor`'s `mid-run-steering` row shows the resolved values.

### What the watermark is

The watermark is the newest task comment that each agent prompt embedding task context included. It is stored per task under `steering_watermarks` in the run's pipeline state, for the run as a whole and for each step.

- It names a comment by its position in the task's append-only comment log plus the comment's recorded timestamp. It never uses a clock reading, so a comment written in the same instant as the prompt still orders by position.
- It only advances.
- It belongs to the run. A resumed run starts without one, and two runs of a task never share it.
- Agent output cannot write it.

### When a comment reaches the agent

The run's first task-context prompt for a task records the watermark. Each later prompt for that task is a *safe point*: a recovery attempt, a repair round, final recovery or a re-dispatch.

At a safe point with operator comments waiting after the watermark, the prompt's task context leads with a `steering` block. It names the run and its snapshot, and carries those comments oldest first.

- Comments from Orbit's own automation and agents are not steering. Task history entries never are.
- The block holds at most 32 KiB. Past that it keeps its head and tail around a marker that names the full size and `orbit task show <id>`.
- Building the prompt records a `steering_delivered` event in the task's history. It names the run, the step, and the comments carried in full and those cut down.
- The watermark advances only past what the block carried in full, so a comment is delivered once per run.
- A safe point with nothing waiting builds the prompt as before and records no event.
- A task that no longer accepts implementer writes gets no block.

A persisted run with no watermark first delivers outstanding guidance from its inherited or post-dispatch baseline, including after mid-flight enablement. An admitted steering round also supplies the candidate source the gate inherited. So comments omitted by the bounded task context stay protected.

A claimed follower leaf reads the task and its comments from its owner. The owner keeps the leaf's watermark against its claim and records its `steering_delivered` events.

### The gate before commit

With steering on, `task_pr_pipeline` and `task_local_pipeline` gate `commit`. Before committing, the run re-reads the task. While an operator comment its prompts never carried in full remains, it does not commit.

Each refusal spends one steering round, recorded under `steering_rounds` in the run's state. The implement step runs again, even for a carried candidate, with `input.steering_round` set. Its prompt delivers the comments onto the candidate still uncommitted in the worktree.

A run that carries an earlier run's candidate judges from the watermark that earlier run's prompts left. So a comment written after that prompt and before the new run is outstanding.

A resumed run starts with its full budget of rounds.

#### When the gate blocks the task

The task is blocked under a `steering_unconsumed` history event that names each outstanding comment. The run fails without committing. That happens when:

- the run has spent `max_rounds`; or
- its last round delivered none of the comments still outstanding, because one was too long for the block, for example.

Read the comments with `orbit task show <id>`. Then requeue the task, answer them differently, or accept the candidate as it is through the normal review record.

#### When the gate cannot decide

A gate that cannot read the task or the run fails the run before `commit` with `[steering_gate_unreadable]`. So does a carried candidate whose source cannot be traced.

A task that is `done` or `archived` stops the run there, naming the steering it never received.

#### Claimed pipelines

Both claimed pipelines gate `commit` too. They read the comment log and the claim's watermark from the owner.

- An owner the leaf cannot read fails the run before `commit` with `[steering_gate_unreadable]`.
- A replica never certifies delivery.
- A claim's watermark outlives its settlement, so the task's next claim or owner run never delivers the same comments again.
- While an execution claim protects a task, the owner allows human operator comment-only writes. Other unscoped writes stay refused. The live leaf reads those comments and records delivery through its owner.

### Change the setting while runs are in flight

Steering settings refresh at prompt and gate checkpoints.

- Enabling with runs in flight leaves missing watermarks absent. Their gates treat post-dispatch operator comments as undelivered, or use an inherited candidate or claim baseline when present.
- Disabling stops recording and gating at the next checkpoint. Existing watermarks and steering-round state stay inert, not deleted.
- Invalid config retains the last successfully resolved settings.
- Prefer enabling between drains. Enabling does not change admission authority.

See the [migration notes](../design/mid-run-steering/specs/steering-delivery.md#migration).

<a id="workflowstanding_drain--the-opt-in-drain-keeper"></a>

## Let the clock start drains

`[workflow.standing_drain]` is the opt-in drain keeper. When enabled, the owner host's clock tick submits one bounded `workspace_auto_pipeline` drain, through the same path as `orbit run auto`. It does so only when all of these hold.

- No drain is pending, running or held.
- `backlog` or `proposed` work is waiting.
- The workspace's drain intent is `on`.

```toml
[workflow.standing_drain]
enabled = false
window = "24h"
# concurrency = 5            (unset: the drain job's default)
complete = false
approve_proposed = false
auto_fix = false
min_resubmit_interval = "10m"
max_failed_resubmits = 3
```

| Key | Default | What it does |
|---|---|---|
| `workflow.standing_drain.enabled` | `false` | Lets the owner host's clock tick submit keeper drains. `false` on every workspace and host: nothing is submitted and no keeper attention item appears. |
| `workflow.standing_drain.window` | `"24h"` | **Advanced.** Window of each keeper drain (`1m`–`24h`), the `run auto --for` value. |
| `workflow.standing_drain.concurrency` | unset | **Advanced.** Worker ceiling of each keeper drain (`1`–`64`). Unset uses the drain job's default of 5, as `run auto` without `--concurrency` does. |
| `workflow.standing_drain.complete` | `false` | **Advanced.** Keeper drains land shipped tasks and mark them `done`, as `run auto --complete` does. |
| `workflow.standing_drain.approve_proposed` | `false` | **Advanced.** Keeper drains approve `proposed` tasks that pass the task pilot, as `run auto --approve-proposed` does. |
| `workflow.standing_drain.auto_fix` | `false` | **Advanced.** Keeper drains repair failing checks and conflicts on their pull requests, as `run auto --auto-fix` does. |
| `workflow.standing_drain.min_resubmit_interval` | `"10m"` | **Advanced.** Least time from the newest drain's end to the keeper's next submission (`1m`–`24h`). |
| `workflow.standing_drain.max_failed_resubmits` | `3` | **Advanced.** Crash breaker threshold (`1`–`100`). See [the crash breaker](#the-crash-breaker). |

The forecast mode of a keeper drain stays `machine.auto_concurrency.mode`.

### Who may turn it on

**Setting `enabled` and `approve_proposed` is the operator's (Daniel's) decision**, as creating a routine is. `enabled` lets the clock start drains with nobody present. `approve_proposed` lets those drains approve work.

No agent session sets them. No session sets `enabled = true` on a live host for a test. QA runs under a disposable home.

Orbit has no operator-only class of config key, so this is a rule, not something the config layer enforces.

### When the keeper stops and starts

The keeper never resumes a pause. A hand stop, `orbit run auto --stop` or the dashboard's Stop, records the intent `paused`. Only a hand start, from the CLI, dashboard or MCP, sets it back to `on`.

- A workspace whose intent was never recorded (`off`) is not acted on either.
- A window end or a crashed drain does not pause. The keeper resubmits after `min_resubmit_interval`.
- Settings are re-read each tick, so turning `enabled` off stops the keeper at its next tick.
- A replica checkout never submits.

### The crash breaker

Once `max_failed_resubmits` keeper drains end `failed` or `interrupted` within one hour of each other, the keeper submits nothing. An upgrade interruption does not count. The breaker stays open however much time passes, until a person starts a drain. A later pause preserves that reset, so only keeper failures created after the latest hand start count. For paused records created before this reset was stored, the view can only use the last hour of history.

### What a keeper drain may do

The keeper admits no task. The drain it submits goes through the unchanged admission ladder. Its flags come from these keys and never from the last run.

### How to see the keeper

- Its submissions are recorded as the keeper's: trigger routine and actor `standing-drain-keeper`.
- Each leaves a `drain.keeper.submit` audit event with the effective window, concurrency, `complete`, `approve_proposed` and `auto_fix`.
- A skip leaves `drain.keeper.skip` with its `reason`, when the reason differs from the keeper's previous decision.
- While it is enabled, `orbit run readiness`, the owner's `orbit doctor` `standing-drain` row and the attention kinds `drain_paused` and `drain_breaker_open` report it. `drain_paused` means paused over 12 hours with work waiting.

Operation: [distributed-drain runbook](../runbooks/RB-41-standing-drain.md#standing-drain-keeper-phase-2).

<a id="task-riskiness-scores"></a>

## Read a task's riskiness score

The riskiness score is fitted on task size alone, over the done tasks of the trailing 30 days. Both numbers are fixed. Analytics uses the score.

### How the score is fitted

- Before a diff exists, size is the declared path count.
- Once a review candidate or landed diff resolves, size is the lines changed, if a lines-based fit is available. Otherwise it falls back to the declared path count.
- A fit needs at least 5 done tasks on its basis.

### Where the score shows

The Tasks row shows the score as a percentage. It is prefixed with `~` when some selectors name no path. When no estimate is available, the row shows no risk part.

Task detail shows the score with its basis, its size and how many recent done tasks of that size or larger regressed.

When there is no estimate, task detail gives the reason.

| Reason | Meaning |
|---|---|
| **no files** | The task has no context files and no diff. |
| **no paths** | Its selectors identify no file or directory. |
| **thin history** | Too few done tasks in the window to fit. |
| **unavailable** | The estimate could not be computed. |

### What the score does not drive

`@auto` effort does not read the riskiness score. It uses configured bands based on complexity and declared files, or review diff lines. It falls back to the crew's configured effort when no band matches.

Regression-risk prompt marks were removed [ORB-22806]. See [removed regression-risk keys](#removed-regression-risk-keys).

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

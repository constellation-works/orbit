---
title: Configuration
description: "Look up a key Orbit's config.toml accepts, with its type, default and purpose, and find the page that has the rest."
reader: "someone setting up or changing Orbit's configuration"
question: "what can I set, and what does each key do?"
---

This page lists every key you can set in Orbit's `config.toml`, with its type,
default and purpose, for anyone setting Orbit up. Each group of keys links the
repository page that holds its rules, refusals and edge cases.

## File locations

| Path | Scope |
|---|---|
| `~/.orbit/config.toml` | Global |
| `~/.orbit/clock.env` | Global, machine only. Credentials for clock-started runs; see [Scheduled credentials: clock.env](#scheduled-credentials-clockenv) |
| `~/.orbit/hosts.toml` | Global, machine only. Remote hosts; see [Host registry](#host-registry) |
| `.orbit/config.toml` | Workspace, per user (gitignored) |

Each key resolves on its own: the workspace value wins, then the global value,
then the built-in default. Tables merge setting by setting, while scalars and
arrays replace the global value whole. A few exceptions, such as the security
keys that never inherit from the global file, are in
[How the global and workspace files combine](https://github.com/constellation-works/orbit/blob/main/docs/config/README.md).

```bash
orbit config path              # the config.toml in effect
orbit config show              # values with their source
orbit config show --all        # every key, plus summaries
orbit config get workflow.default_crew
orbit config set workflow.default_crew opus
orbit config keys              # fixed registry, including read-only identity keys
```

`orbit config set` writes the workspace file, or the global one with
`--global`. `orbit config show` hides **Advanced** keys that no file sets. The
flags each command takes are in
[Inspecting and editing](https://github.com/constellation-works/orbit/blob/main/docs/config/README.md#inspecting-and-editing).

Workspace state lives in the repository's `.orbit/` directory and global state
under `~/.orbit/`; see [Scoping](/reference/scoping/).

### What orbit init seeds

`orbit init` writes the global file when it is absent and never rewrites an
existing one. `orbit init --force` atomically resets shipped defaults,
including `config.toml` outside `[machine]` and shipped files you customized.
It keeps definitions you added, the machine identity and operator state such as
`tasks/`, `hosts.toml` and `orbit.db`. Only
`orbit init --wipe-all --confirm` with `--machine-name` and `--task-prefix`
replaces the entire global root and the machine identity. A new global
`config.toml` sets these values explicitly. Several differ from the built-in
defaults listed under [Settable keys](#settable-keys).

- **Crews.** Every built-in crew, enabled when its provider CLI is detected
  and disabled otherwise, plus a [human crew](#human-crews). `default_crew`
  is the default crew of the first detected provider family.
- **Complexity pools.** From the detected families:

  | Detected | `low` | `medium` | `hard` | `xhard` |
  |---|---|---|---|---|
  | Codex and Claude | `haiku, luna` | `terra, sonnet` | `sol, opus` | `fable, astra` |
  | Codex only | `luna` | `terra` | `sol` | `astra` |
  | Claude only | `haiku` | `sonnet` | `opus` | `fable` |

  Other providers add to these pools. Grok appends `grok` to `medium`.
  Antigravity (`agy`) appends `hydrogen` to `low`, `helium` to `medium`,
  `neon` to `hard` and `carbon` to `xhard`.
  Muse appends `muse-ember` to `low`, `muse-wonder` to `medium` and
  `muse-wonder-full` to `hard`. Copilot adds nothing.
- **Purpose pools.** Init keeps only the members whose crew it seeds enabled
  and omits a pool left empty, except `final_recovery`, which it writes as `[]`
  (final recovery off) when empty. It does not write `sweep_tasks` or
  `pilot_warning_triage`.

  | Purpose | Members |
  |---|---|
  | `review` | `sol`, `sonnet`, `muse-wonder`, `grok`, `opus@medium`, `helium`, `neon` |
  | `task_pilot` | `luna@high`, `haiku@high`, `muse-ember@high`, `hydrogen@high` |
  | `failure_recovery` | `luna`, `haiku`, `muse-ember`, `grok`, `hydrogen` |
  | `auto_fix` | `luna`, `haiku`, `muse-ember`, `hydrogen` |
  | `final_recovery` | `sol:100`, `opus:100`, `neon:100` |
  | `baseline_red_repair` | `terra`, `sonnet`, `muse-wonder`, `grok`, `helium`, `neon` |
  | `pre_landing_review` | `luna`, `haiku`, `muse-ember`, `hydrogen` |

- **Other keys.**

  | Key | Seeded value | Built-in default |
  |---|---|---|
  | `experiments.enabled` | `true` | `false` |
  | `workflow.crew_selection` | `"static"` | `static` |
  | `workflow.mid_run_steering.enabled` | `true` | `false` |
  | `workflow.unlocked_context_paths` | `["**/*.json", "**/*.txt", "**/*.md", "**/mod.rs", "**/*.toml"]` | `["**/*.md"]` |
  | `workflow.task_pilot_freshness.material_fields` | `["description", "criteria"]` | also `title`, `plan`, `selectors` |
  | `execution.codex.sandbox` | `"danger-full-access"` | `workspace-write` |
  | `machine.auto_concurrency.mode` | `"enforce"`, when init creates this machine's identity | `off` |

- **Review-skip profiles** for the shipped auto-tasks' `auto-task:<name>`
  tags, limited to documentation and CI paths. See
  [Review-skip tags](#review-skip-tags).

To use a seeded value in a config that already exists, set the key yourself:

```bash
orbit config set --global experiments.enabled true
```

## Settable keys

The tables list the fixed registry, which `orbit config keys` prints.
`orbit config set` accepts every key below except the read-only `machine.id`
and `machine.task_prefix`. It also accepts each crew's fields, as
`crews.<name>.<field>` (see [Crews](#crews)), and an installed plugin's
declared settings, as `plugins.<ns>.<key>` (see
[Install and grant plugins](/how-to/plugins/)). **Advanced** keys are hidden
from `orbit config show` until a file sets them.

A pool is a list of crews, written `crew[@effort]` or `crew[@effort]:weight`,
all bare or all weighted. Path globs use `*` within a path component and `**`
across components.

### Base branch and crew pools

The rules for these keys are in
[Crews and crew selection](https://github.com/constellation-works/orbit/blob/main/docs/config/06-crews.md)
and [Workflow configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/03-workflow.md).

| Key | Type, default and purpose |
|---|---|
| `workflow.base_branch` | **Advanced.** string · **Default:** `main`<br>Base branch for ship, auto and the task pilot when the registered workspace has none. |
| `workflow.default_crew` | string · **Default:** See [Crews](#crews)<br>Crew for a task that names none and gets no override. |
| `workflow.low_complexity_crews` | array&lt;string&gt; · **Default:** `[]`<br>Crew pool for low-complexity tasks with no crew. Some of Orbit's own work draws from it too; see [Crew pools](#crew-pools). |
| `workflow.medium_complexity_crews` | array&lt;string&gt; · **Default:** `[]`<br>Crew pool for medium-complexity tasks with no crew. |
| `workflow.hard_complexity_crews` | array&lt;string&gt; · **Default:** `[]`<br>Crew pool for hard-complexity tasks with no crew. |
| `workflow.xhard_complexity_crews` | array&lt;string&gt; · **Default:** `[]`<br>Crew pool for xhard-complexity tasks with no crew. |
| `workflow.type_complexity_crews` | table&lt;string,table&lt;string,array&lt;string&gt;&gt;&gt; · **Default:** `{}`<br>Per task type and tier, a weighted pool that replaces the tier's complexity pool. |

### Pools for Orbit's own work

Each purpose's fallback and pick order are in
[Crew pools for Orbit's own work](https://github.com/constellation-works/orbit/blob/main/docs/config/16-crew-purposes.md).
Final recovery is in
[Final recovery](https://github.com/constellation-works/orbit/blob/main/docs/config/26-final-recovery.md),
and the review pools are in
[Review and completion](https://github.com/constellation-works/orbit/blob/main/docs/config/11-review.md).

| Key | Type, default and purpose |
|---|---|
| `workflow.purpose_crews.auto_fix` | array&lt;string&gt; · **Default:** `[]`<br>Pool for repairs under `orbit run auto --auto-fix`. |
| `workflow.purpose_crews.baseline_red_repair` | array&lt;string&gt; · **Default:** `[]`<br>Pool for the tasks the red-base re-check files. |
| `workflow.purpose_crews.failure_recovery` | array&lt;string&gt; · **Default:** `[]`<br>Pool for step-failure and PR conflict recovery. |
| `workflow.final_recovery_wait_hours` | **Advanced.** integer · **Default:** `24`<br>Hours, 1–720, an outstanding final-recovery wait can stand before Orbit raises a decision request. |
| `workflow.purpose_crews.final_recovery` | array&lt;string&gt; · **Default:** `["sol:100", "opus:100", "neon:100"]`<br>Pool for final recovery, drawn once per run after step recovery is exhausted. `[]` turns final recovery off. |
| `workflow.purpose_crews.pilot_warning_triage` | array&lt;string&gt; · **Default:** `[]`<br>Pool for the triager of each held task-pilot assessment. |
| `workflow.purpose_crews.pre_landing_review` | string or array · **Default:** Unset<br>Crew or pool for before-PR and before-landing review. |
| `workflow.purpose_crews.review` | string or array · **Default:** Unset<br>Crew or pool for after-landing review tasks, and for review before landing while `pre_landing_review` is unset. |
| `workflow.purpose_crews.sweep_tasks` | array&lt;string&gt; · **Default:** `[]`<br>Pool for every task a sweep files: CI failure, Dependabot, code-scanning and merged-head repairs. |
| `workflow.purpose_crews.task_pilot` | array&lt;string&gt; · **Default:** `[]`<br>Pool for the task pilot. |

### Provider usage limits

How a reading gates a crew, and for how long, is in
[Provider usage limits](https://github.com/constellation-works/orbit/blob/main/docs/config/20-provider-limits.md).

| Key | Type, default and purpose |
|---|---|
| `workflow.provider_limit_overrides` | array&lt;string&gt; · **Default:** `[]`<br>Per provider, or per crew that sets `env`, the usage percentage at which admission skips a crew (90 by default), as `name:percent` or `name:off`. |
| `workflow.provider_limit_budgets` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Rolling budgets for providers that report no usage, such as `["grok:30usd/5h"]`. |
| `workflow.provider_limit_explicit_crews` | **Advanced.** string · **Default:** `wait`<br>A task whose explicit crew is usage-limited waits in the backlog (`wait`) or redraws from its complexity pool (`pool`). |
| `workflow.crew_selection` | **Advanced.** string · **Default:** `static`<br>How pool draws weigh members: by the configured weights (`static`), or scaled by each crew's weekly usage pressure (`usage_pressure`). |

### Task types, labels, time budgets and effort

Task types and time budgets are in
[Workflow configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/03-workflow.md),
tag labels in
[Machine configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/02-machine.md),
and effort bands in
[Crew reasoning effort](https://github.com/constellation-works/orbit/blob/main/docs/config/17-crew-effort.md).

| Key | Type, default and purpose |
|---|---|
| `workflow.task_types` | **Advanced.** array&lt;table&gt; · **Default:** `[]`<br>Ordered task types, matched by tag or context-file path, for type pools and `orbit agent scorecard --role implementers --by-type`. |
| `workflow.tag_requires_labels` | **Advanced.** table&lt;string,array&lt;string&gt;&gt; · **Default:** `{}`<br>Host capability labels each task tag adds to the labels a host needs before it may start the task. |
| `workflow.activity_timeouts` | **Advanced.** table&lt;string,integer&gt; · **Default:** `{}`<br>Wall-clock seconds per CLI agent activity name (1–43200), such as `agent_implement = 28800`. |
| `workflow.auto_effort.bands` | **Advanced.** table · **Default:** `{}`<br>Per crew, the ordered bands a `<crew>@auto` pool entry resolves through. See [Reasoning effort](#reasoning-effort). |

### Validation

The rules for these keys are in
[Workflow validation](https://github.com/constellation-works/orbit/blob/main/docs/config/05-workflow-validation.md).

| Key | Type, default and purpose |
|---|---|
| `workflow.required_validation_commands` | array&lt;string&gt; · **Default:** `[]`<br>Commands every delivered candidate must pass before push, merge or acceptance of a distributed handoff. |
| `workflow.distributed_completion` | string · **Default:** `review`<br>How far this owner takes an accepted distributed handoff: `review` waits for an operator's approval; `done` lands it. |
| `workflow.unlocked_path_validation_commands` | array&lt;string&gt; · **Default:** `[]`<br>Commands a repaired candidate runs instead of the full required list when its new changes touch only unlocked context paths. |
| `workflow.post_sync_check_commands` | array&lt;string&gt; · **Default:** `[]`<br>Build checks that run before required validation when a rebase brought in new base commits. |
| `workflow.validation_env.path` | array&lt;string&gt; · **Default:** `[]`<br>`PATH` entries put ahead of the resolved `PATH` for required validation and `local_shell` steps. |
| `workflow.validation_env.build_output_env` | array&lt;string&gt; · **Default:** `[]`<br>Environment variable names bound to a managed host output directory for required validation. See [Workspace build output](#workspace-build-output). |

### Context locks and path classes

The rules for these keys are in
[Workflow configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/03-workflow.md);
light delivery is in
[Workflow tags](https://github.com/constellation-works/orbit/blob/main/docs/config/04-workflow-tags.md).

| Key | Type, default and purpose |
|---|---|
| `workflow.unlocked_context_paths` | array&lt;string&gt; · **Default:** `["**/*.md"]`<br>Path globs whose `context_files` entries take no context lock, though the agent still receives them as context. |
| `workflow.lock_modes` | **Advanced.** array&lt;table&gt; · **Default:** `[]`<br>Ordered path patterns, each `exclusive` or `shared`, so tasks that overlap only at shared paths can run together. |
| `workflow.generated_paths` | table&lt;string,string&gt; · **Default:** `{}`<br>Generated files, as path glob = regenerate command, which conflict recovery regenerates instead of merging. |
| `workflow.approval_hold_tags` | array&lt;string&gt; · **Default:** `["security", "security-review", "breaking-change"]`<br>Task tags whose proposals no drain, CI sweep, resident or act council approves. Holds proposals only; to hold a tag added during a run before merge, add a `[[completion.hold]]` rule with `tags = ["breaking-change"]`. |
| `workflow.light_delivery_paths` | array&lt;string&gt; · **Default:** `["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]`<br>Path globs a candidate must stay within for a `skip-review` or `skip-validation` tag to apply. |
| `workflow.test_paths` | **Advanced.** array&lt;string&gt; · **Default:** test directories and test-file name patterns<br>Path globs whose changed lines count as tests in landed-delivery diff stats. |
| `workflow.non_code_paths` | **Advanced.** array&lt;string&gt; · **Default:** docs, Markdown, data, lock, golden and image globs<br>Path globs whose changed lines count as other; a path matching neither list counts as code. |
| `workflow.regression_layers` | **Advanced.** array&lt;table&gt; · **Default:** a `ci_tests` row (`.github/`; `tests`, `testdata` and `fixtures` directories) and a `docs_skills` row (`docs/`; `.md` files)<br>Ordered layers that `orbit codebase analytics` and `show` classify a regression fix into, by path. |
| `workflow.non_reviewable_paths` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Path globs left out of the reviewable-lines count behind the per-line metrics, such as lockfiles and goldens. |

### Task pilot and mid-run steering

The rules for these keys are in
[Workflow configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/03-workflow.md).

| Key | Type, default and purpose |
|---|---|
| `workflow.task_pilot_freshness.material_fields` | **Advanced.** array&lt;string&gt; · **Default:** `title`, `description`, `criteria`, `plan`, `selectors`<br>Task fields checked for drift between task-pilot preparation and apply. |
| `workflow.task_pilot_freshness.source_sensitivity` | **Advanced.** string · **Default:** `ignore`<br>Whether a branch-head change counts as that drift: `ignore`, `context_files` or `any`. |
| `workflow.mid_run_steering.enabled` | bool · **Default:** `false`<br>Lead a run's later prompts with the operator comments written on its task since the run last read them. |
| `workflow.mid_run_steering.max_rounds` | **Advanced.** integer · **Default:** `2`<br>Steering rounds (1–10) a run may spend at the promotion gate before it holds as `steering_unconsumed`. |

### Standing drain

What the keeper does, and who may turn it on, is in
[Workflow configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/03-workflow.md);
see also [Standing drain](/how-to/standing-drain/).

| Key | Type, default and purpose |
|---|---|
| `workflow.standing_drain.enabled` | bool · **Default:** `false`<br>Let the owner host's clock submit one bounded drain, as `orbit run auto` does, when none is live and work waits. |
| `workflow.standing_drain.window` | **Advanced.** string · **Default:** `"24h"`<br>Window of each keeper drain, `1m` to `24h`. |
| `workflow.standing_drain.concurrency` | **Advanced.** integer · **Default:** unset<br>Worker ceiling of each keeper drain (1–64); unset uses the drain job's default. |
| `workflow.standing_drain.complete` | **Advanced.** bool · **Default:** `false`<br>Keeper drains land shipped tasks and mark them `done`, like `orbit run auto --complete`. |
| `workflow.standing_drain.approve_proposed` | **Advanced.** bool · **Default:** `false`<br>Keeper drains approve `proposed` tasks that pass the task pilot, like `orbit run auto --approve-proposed`. |
| `workflow.standing_drain.auto_fix` | **Advanced.** bool · **Default:** `false`<br>Keeper drains repair failing checks and conflicts on their pull requests, like `orbit run auto --auto-fix`. |
| `workflow.standing_drain.min_resubmit_interval` | **Advanced.** string · **Default:** `"10m"`<br>Least time from the newest drain's end to the keeper's next submission, `1m` to `24h`. |
| `workflow.standing_drain.max_failed_resubmits` | **Advanced.** integer · **Default:** `3`<br>Keeper drains (1–100) that may end failed or interrupted within an hour before the keeper stops submitting. |

### CI retries and sweep archival

The rules for these keys are in
[Operational settings and limits](https://github.com/constellation-works/orbit/blob/main/docs/config/13-operations.md).

| Key | Type, default and purpose |
|---|---|
| `workflow.ci_infrastructure_signatures` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Log-line prefixes a failed CI job prints when infrastructure, not the change, failed; a match reruns the failed jobs. |
| `workflow.ci_infrastructure_retry.max_attempts` | **Advanced.** integer · **Default:** `3`<br>Total failed-job reruns on one PR head for infrastructure failures (0–10; `0` disables). |
| `workflow.ci_infrastructure_retry.backoff_seconds` | **Advanced.** integer · **Default:** `60`<br>Initial delay between infrastructure reruns (1–3600), doubled after each. |
| `workflow.ci_infrastructure_retry.handoff_steps` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Names of CI steps that await another job's output, whose failure is retried as infrastructure without reading logs only when every failed check is answered by an unsuccessful workflow job, all answering jobs belong to one workflow run, and each unsuccessful job in that run has a failure conclusion and one matching failed step; when that log-free rule does not apply, ordinary workflow job failures fall back to per-job log-based classification, while cancelled or timed-out jobs keep their conclusion-only route without reading logs. |
| `workflow.ci_sweep_resolution_runs` | **Advanced.** integer · **Default:** `2`<br>Consecutive passing runs (0–10; `0` disables) before admission archives a CI-sweep repair as resolved elsewhere. |

### Host pressure throttle

The rules for these keys are in
[Workflow configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/03-workflow.md).
Each percentage is 1–100, and each resume mark must be lower than its
high-water mark.

| Key | Type, default and purpose |
|---|---|
| `workflow.resource_throttle.enabled` | **Advanced.** bool · **Default:** `true`<br>Hold new task admission while host CPU, memory, disk space or, on Linux, disk I/O pressure is at or above its high mark. |
| `workflow.resource_throttle.cpu_source` | string · **Default:** `"load"`<br>CPU signal: `load` or `utilization`. |
| `workflow.resource_throttle.cpu_high_percent` | integer · **Default:** `90`<br>CPU high-water mark. |
| `workflow.resource_throttle.cpu_resume_percent` | integer · **Default:** `85`<br>Resume below this CPU percentage. |
| `workflow.resource_throttle.memory_high_percent` | integer · **Default:** `90`<br>Memory high-water mark. |
| `workflow.resource_throttle.memory_resume_percent` | integer · **Default:** `85`<br>Resume below this memory percentage. |
| `workflow.resource_throttle.disk_high_percent` | integer · **Default:** `90`<br>Disk high-water mark, per observed filesystem. |
| `workflow.resource_throttle.disk_resume_percent` | integer · **Default:** `85`<br>Resume below this disk percentage. |

### This machine

These keys live only in the global file. The rules for them are in
[Machine configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/02-machine.md).

| Key | Type, default and purpose |
|---|---|
| `machine.name` | string · **Default:** Set by `orbit init`<br>This machine's display name. |
| `machine.labels` | array of strings · **Default:** `[]`<br>Capability labels, such as `["gpu", "xcode"]`; a host starts a task only when it carries every label the task requires. |
| `machine.id` | string · **Default:** Set by `orbit init`<br>Read-only. This machine's generated identity (`hm_…`), written once by `orbit init`. |
| `machine.task_prefix` | string · **Default:** Set by `orbit init`<br>Read-only. Namespace for task IDs minted on this machine, chosen once at `orbit init`. |
| `machine.worker_containment` | string · **Default:** `warn`<br>How detached pipeline workers are bounded: `warn`, `strict` or `off`. |
| `machine.worker_memory_high` | **Advanced.** string · **Default:** `40%`<br>Linux worker scope `MemoryHigh=` (throttle point): a size such as `6G`, a percentage of RAM, or `infinity`. |
| `machine.worker_memory_max` | **Advanced.** string · **Default:** `50%`<br>Worker scope `MemoryMax=` (OOM point), and the macOS watchdog's memory ceiling. |
| `machine.worker_tasks_max` | **Advanced.** integer · **Default:** `4096`<br>Worker scope `TasksMax=` (processes plus threads). |
| `machine.mcp.toolsets` | array&lt;string&gt; · **Default:** `[]`<br>MCP toolsets `orbit mcp serve` and `orbit mcp listen` advertise beside the role or the default surface. See [MCP toolsets](/how-to/mcp-integration/#toolsets). |
| `machine.mcp.role` | string · **Default:** unset<br>MCP role those servers serve: `operator`, `manager`, `resident`, `agent` or `reader`. See [MCP roles](/how-to/mcp-integration/#roles). |
| `machine.web.trusted_hosts` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>DNS names, besides loopback, that `orbit web serve` admits as `Host`. See [Open it over Tailscale Serve](/how-to/dashboard/access/#open-it-over-tailscale-serve). |
| `machine.web.trusted_logins` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Tailscale login names admitted through a trusted host; required when `machine.web.trusted_hosts` is set. |
| `machine.web.public_url` | string · **Default:** Unset<br>Origin readers use to open this machine's dashboard links. See [Set the public dashboard address](/how-to/dashboard/access/#set-the-public-dashboard-address). |
| `machine.worker_cpu_quota` | **Advanced.** integer · **Default:** `0`<br>Linux only. Worker scope `CPUQuota=` as a percentage of one core; `0` sets no limit. |
| `machine.script_timeout_max_seconds` | **Advanced.** integer · **Default:** `3600`<br>Longest timeout, in seconds, any [script step](/reference/job-scripts/) runs with on this host, even when its grant records more (1–4294967295). |
| `machine.script_scratch_max_bytes` | **Advanced.** integer · **Default:** `1073741824`<br>Largest scratch directory, in bytes (default 1 GiB), a script step gets on this host, even when its grant records more (at least 1). |
| `machine.delivery.agent_link` | **Advanced.** bool · **Default:** `false`<br>Let an identified agent session link a hand-built pull request to its task before the merge. Only the operator's own `orbit config set` changes it. |
| `machine.auto_concurrency.mode` | string · **Default:** `off`<br>Forecast admission: `off`, `shadow` (record only) or `enforce`. |
| `machine.auto_concurrency.admit_cpu_percent` | integer · **Default:** `90`<br>Maximum forecast CPU utilization as a percentage of host cores (1–100). |
| `machine.auto_concurrency.min_profile_deliveries` | integer · **Default:** `10`<br>Completed deliveries needed before a profile is used without fallback. |
| `machine.github.app.client_id` | string · **Default:** unset<br>Global GitHub App client ID. |
| `machine.github.app.installation_id` | integer · **Default:** unset<br>Global positive GitHub App installation ID. |
| `machine.github.app.private_key` | string · **Default:** unset<br>Global absolute or `~/` path to an owner-only RSA PEM file. |
| `machine.github_quota.agent_reserve_percent` | integer · **Default:** `20`<br>Share of the host's GitHub API quota per resource that agents' `github.*` reads may not spend (0–100; `0` disables the agent reserve). On `core`, a nonzero agent reserve is raised to at least the delivery reserve below; `graphql` agent reads use their independent agent reserve. |
| `machine.github_quota.background_reserve_percent` | integer · **Default:** `10`<br>The same for background reads, such as sweeps and auto-task sources (0–100; `0` disables the background reserve). On `core`, a nonzero background reserve is raised to at least the delivery reserve below; `graphql` background reads use their independent background reserve. |
| `machine.github_quota.delivery_reserve_percent` | integer · **Default:** `2`<br>Share of the host's GitHub API `core` quota (0–100) kept for delivery mutations; Core delivery polling reads stop at this threshold. It is a Core-only floor for agent and background reads when their own reserve is nonzero; a zero own reserve disables that class's refusal. `graphql` has no delivery reserve, so agent and background reads use their own reserves independently. A reserve is a caller threshold, not an exhaustion hold; an authenticated primary rate-limit hold still refuses all reads of that resource, including delivery mutations. |
| `machine.github_quota.refresh_interval_seconds` | **Advanced.** integer · **Default:** `60`<br>Shortest interval between unclipped rate-limit probes on the host (10–3600). A zero budget skips a probe, and a deadline-clipped probe does not consume the interval, so the next caller may probe immediately. |

### Task IDs, decisions, seeding and housekeeping

The rules for these keys are in
[Operational settings and limits](https://github.com/constellation-works/orbit/blob/main/docs/config/13-operations.md);
seeding is in
[Experiments, workspace seeding, and plugins](https://github.com/constellation-works/orbit/blob/main/docs/config/14-extensions.md).

| Key | Type, default and purpose |
|---|---|
| `tasks.id_start` | integer · **Default:** Unset<br>Floor for this machine's task-ID allocator. It moves only forward, so machines can hold disjoint ID ranges. |
| `decision_channel.enabled` | bool · **Default:** `false`<br>Raise decision requests for work held on a human decision. |
| `decision_channel.notice_after` | string · **Default:** `"60m"`<br>How long a warn notice that an operator did not post stands before a `notice_standing` state routine observes it, or `off`. |
| `acts.host_workspace` | string · **Default:** Unset<br>Global config only. Workspace this machine owns (name or `ws_*` ID) that holds operator act requests about the machine itself or raised from a replica checkout. |
| `acts.env_pass` | array&lt;string&gt; · **Default:** `[]`<br>Global config only. Environment variable names a `free_form` operator act may ask to have passed to its command line; none may start with `ORBIT_`. |
| `acts.machine_approval` | string · **Default:** `"off"`<br>Global config only. Whether a council reads the act approval table: `off` leaves every act to the operator, `shadow` lets a seated council record its ballots while the operator still decides, `on` lets a seated council release an act. A council is seated only while the workspace holding the request enables the `act-council` routine, which ships disabled. The act card's `approval` line reads `operator` unless `on` gives the act a threshold; it does not show whether a council sits. Any value but `off` needs a non-empty `acts.council`. |
| `acts.orbit` | string · **Default:** `"single"`<br>Global config only. Council approval an `orbit` act needs while `acts.machine_approval` is `shadow` or `on`: `single`, `quorum` or `all`. Read only for `orbit.auto_task` `add` and `update`; every other `orbit` act waits for the operator. |
| `acts.script` | string · **Default:** `"single"`<br>Global config only. The same for a `script` act. |
| `acts.free_form` | string · **Default:** `"all"`<br>Global config only. The same for a `free_form` act. |
| `acts.council` | array&lt;string&gt; · **Default:** `[]`<br>Global config only. Crews whose runs approve acts, one member per crew. Each is admitted by the host-global crew registry: the global config's agent crews, or the built-in crews when the global config has no `[crews]` table or only human crews whose names do not collide with built-in crews. A human crew name collision refuses configuration loading before council seating. Admission is not dispatch: the workspace holding the request must still enable the `act-council` routine and each crew, or the council is not seated. |
| `acts.council_runs` | string · **Default:** `"sandbox"`<br>Global config only. What a council-approved `free_form` act runs with: the script sandbox at `[acts.council_ceiling]`, or `host`, unconfined. |
| `acts.council_ceiling.write_roots` | array&lt;string&gt; · **Default:** `[]`<br>Global config only. Absolute directories a council-approved `free_form` act may write in the script sandbox. |
| `acts.council_ceiling.network` | string · **Default:** `"none"`<br>Global config only. Network it may reach there: `none`, `https` or `any`. |
| `acts.council_ceiling.env_pass` | array&lt;string&gt; · **Default:** `[]`<br>Global config only. Environment variable names it may be passed there; none may start with `ORBIT_`. |
| `acts.allow` | array&lt;table&gt; · **Default:** `[]`<br>Global config only. Command lines the operator approves ahead of time, one `[[acts.allow]]` table each: `line` and `cwd` (required, the directory matched exactly), and optional `branch`, `by` (`resident` or `any`), `approval` (`none`, `single`, `quorum` or `all`) and `timeout_seconds`. A line matches only when it is plain and its parsed words match an entry's `line` word by word. `orbit act check` reports the match and words, but a match alone does not settle a raised request. At raise, automatic settlement requires the recommended option to be the only option with acts and carry exactly one `free_form` act; neither the raw line nor any parsed word may contain `ORBIT_`; and the first matching entry for that exact directory must have `approval = "none"`. If set, `branch` must match a clean checkout, and `by` must admit the caller (`any` admits any caller; `resident` requires a resident cycle raised through its broker under a mandate in the request's workspace, with the directory in that workspace's checkout or a linked worktree). Otherwise the request waits for approval. A settled act runs its words with no shell. |
| `seeding.routines` | string or array&lt;string&gt; · **Default:** `all`<br>Which shipped default routines this workspace seeds: `"all"`, `"none"` or a list of file stems. |
| `seeding.auto_tasks` | string or array&lt;string&gt; · **Default:** `all`<br>The same policy for shipped default auto-tasks, by name. |
| `retention.audit_days` | integer · **Default:** `60`<br>Days `orbit gc audit` keeps audit rows (1–36500). |
| `retention.runs_days` | integer · **Default:** `30`<br>Days after a run finishes before `orbit gc runs` may drop its pipeline state (30–36500). |
| `worktree.reclaim` | **Advanced.** array&lt;string&gt; · **Default:** `["target", ".orbit/tmp/*-target", ".orbit/tmp/base-wt"]`<br>Relative globs of rebuildable paths reclaimed in kept terminal run worktrees; `[]` disables. |
| `worktree.reclaim_below_free_mib` | **Advanced.** integer · **Default:** Unset<br>Reclaim during admission when free MiB under the state directory falls below this. |

### Resident shifts

The rules for these keys are in
[Operational settings and limits](https://github.com/constellation-works/orbit/blob/main/docs/config/13-operations.md).

| Key | Type, default and purpose |
|---|---|
| `resident.default_rights` | array&lt;string&gt; · **Default:** `[]`<br>Rights a keeper-opened resident shift starts with; empty leaves shifts observe-only. See [Resident default rights](#resident-default-rights). |
| `resident.seats` | table&lt;string,string&gt; · **Default:** `{}`<br>Standing resident seats, mapping owned workspace names to crew references such as `sol@high`. |
| `resident.shift_start` | string · **Default:** `"07:00"`<br>Local time (`HH:MM`) the first seat in workspace-name order starts its shift; each later seat starts one hour later. |
| `resident.keeper.enabled` | bool · **Default:** `false`<br>Whether the owner clock opens standing resident shifts for configured seats. |
| `resident.shortfall_deferral_warn_cycles` | **Advanced.** integer · **Default:** `3`<br>Consecutive cycle deferrals (1–100) of a partial-criteria hold under `accept_shortfall` before one warn is posted on the task. |

#### Resident default rights

`resident.default_rights` takes the rights a resident may hold: `dispatch`,
`promote`, `merge`, `plugin_upgrade`, `refresh`, `recover`, `promote_held`,
`answer_triage`, `jobs`, `config`, `auto_task`, `accept_shortfall` and
`archive_superseded`. `config` and `auto_task` are retired: they still load,
but grant nothing. What each right allows is in
[Resident authority](/reference/resident-authority/#rights).

Widening the list is a human's decision:

- Adding a right, or writing one into a config file that does not already hold it, even when the global file already supplies it, applies immediately only when written by a human at a terminal.
- An agent or any other caller raises a `resident_authority` decision request and leaves the key unchanged until the human answers.
- Narrowing the list applies for any config writer.

### Experiments

The rules for these keys are in
[Experiments, workspace seeding, and plugins](https://github.com/constellation-works/orbit/blob/main/docs/config/14-extensions.md).

| Key | Type, default and purpose |
|---|---|
| `experiments.enabled` | bool · **Default:** `false`<br>Allow experiments to start in this workspace; while false, `orbit experiment start` is refused. |
| `experiments.config_keys` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Config keys an experiment arm may store for compatibility, with no per-run effect. |

### Pull requests, commits and branches

The rules and template placeholders are in
[Pull requests, commits, and branches](https://github.com/constellation-works/orbit/blob/main/docs/config/12-delivery.md).

| Key | Type, default and purpose |
|---|---|
| `github.auth` | string · **Default:** `"gh"`<br>Use the host GitHub CLI login (`gh`) or select an installation (`app`). App mode requires all three `machine.github.app` settings and currently blocks network Git. See [Authenticate with a GitHub App](/how-to/github-authentication/). |
| `pr.delivery_authors` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Forge logins whose pull requests count as Orbit-authored; empty means the login the forge CLI uses on this machine. |
| `pr.title_template` | **Advanced.** string · **Default:** Unset<br>Template for a single-task pull request title. Unset uses the task title. See [Delivery templates](#delivery-templates). |
| `pr.body_template` | **Advanced.** string · **Default:** Unset<br>Pull request body template: `"repo"` (the repository's `pull_request_template.md`) or a repository-relative path. |
| `pr.publish_held_task_text` | **Advanced.** bool · **Default:** `false`<br>Publish the description, acceptance criteria and review findings of a task with a tag from `workflow.approval_hold_tags`. Off, its pull request carries the title, the execution summary, the validation results and how many findings the review fixed. |
| `pr.agent_sections` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Body headings the implementer may fill through the `pr-sections.json` task artifact. |
| `pr.required_sections` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Body headings the implementer must fill. |
| `pr.missing_required_section` | **Advanced.** string · **Default:** `draft`<br>When a required section or field is unfilled: `draft` opens the pull request as a draft; `refuse` opens none. |
| `pr.required_fields` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Line-oriented `Key: value` fields that must be non-empty and non-placeholder in the rendered pull request body before ready publication. |
| `pr.labels` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Labels applied to each pull request Orbit opens. |
| `pr.awaiting_approval_label` | **Advanced.** string · **Default:** Unset<br>Label kept on a pull request while only a person's approval is missing. Unset sends no label request. The label is a sign only and approves nothing. |
| `pr.task_tag_labels` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Exact, case-sensitive allowlist of task tags mirrored as pull request labels. |
| `pr.task_type_labels` | **Advanced.** table&lt;string,string&gt; · **Default:** `{}`<br>Map `feature`, `bug`, `refactor` or `chore` to a label name, such as `{ bug = "bug" }`. |
| `pr.reviewers` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Reviewers (logins or `org/team`) requested on each pull request Orbit opens. |
| `commit.subject_template` | **Advanced.** string · **Default:** Unset<br>Template for single-task commit subjects; it must contain `[{{task_id}}]`. |
| `commit.body_template` | **Advanced.** string · **Default:** Unset<br>Template for single-task commit bodies, before the trailers. |
| `commit.implementer_email` | **Advanced.** string · **Default:** Unset<br>Bare Git email address for implementer commits and co-author trailers. Unset uses `implementer@orbit.invalid`. |
| `commit.reviewer_email` | **Advanced.** string · **Default:** Unset<br>Bare Git email address for reviewer repair commits. Unset uses `reviewer@orbit.invalid`. |
| `commit.recovery_email` | **Advanced.** string · **Default:** Unset<br>Bare Git email address for step-recovery commits. Unset uses `recovery@orbit.invalid`. |
| `commit.committer_email` | **Advanced.** string · **Default:** Unset<br>Bare Git email address for Orbit's committer role, including Orbit-authored fallback commits. Unset uses `orbit@orbit.invalid`. |
| `branch.name_template` | **Advanced.** string · **Default:** `{{prefix}}/{{task_id}}-{{hash}}`<br>Template for single-task delivery branch names; it must contain `{{task_id}}` and `{{hash}}`. |
| `pr.task_url_template` | **Advanced.** string · **Default:** Unset<br>URL template that links a task ID in pull request descriptions. |

### Agent execution

The rules for these keys are in
[Execution configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/10-execution.md).

| Key | Type, default and purpose |
|---|---|
| `execution.env.pass` | array&lt;string&gt; · **Default:** `HOME`, `PATH`, `CODEX_HOME`, `TMPDIR`, `USER` (plus `__CF_USER_TEXT_ENCODING` on macOS)<br>Environment variables passed to agent subprocesses; your list replaces the default. See [Provider credentials](#provider-credentials). |
| `execution.env.login_auth` | **Advanced.** array&lt;string&gt; · **Default:** `[]`<br>Providers (`claude`, `codex`) whose agents sign in through the CLI's own login, so their unset credential variables are not reported. |
| `execution.codex.sandbox` | string · **Default:** `workspace-write`<br>Codex sandbox mode: `read-only`, `workspace-write` or `danger-full-access`. |
| `execution.codex.approval_policy` | **Advanced.** string · **Default:** Unset<br>Codex approval policy: `untrusted`, `on-request` or `never`. |

### Review and completion

The rules for these keys are in
[Review and completion](https://github.com/constellation-works/orbit/blob/main/docs/config/11-review.md).
After-landing review is not a config key: turn it on with
`orbit auto-task enable delivery-code-review`.

| Key | Type, default and purpose |
|---|---|
| `review.timing` | string · **Default:** `off`<br>When a fresh reviewer, who fixes what it finds, runs before landing: `off`, `before_landing`, or the deprecated `before_pr`. |
| `review.before_landing_hosts` | array&lt;string&gt; · **Default:** `[]`<br>Machine IDs (`hm_…`) whose claimed leaves run before-landing review while this owner's own deliveries do not. |
| `review.minutes` | integer · **Default:** `30`<br>Time limit for one candidate's before-PR or before-landing review (1–1440). |
| `review.baseline_commands` | array&lt;string&gt; · **Default:** `[]`<br>Commands Orbit may rerun to confirm a reviewer's claim that a failed check also fails on the base. |
| `completion.hold` | array&lt;table&gt; · **Default:** `[]`<br>Ordered rules that keep a `--complete` run's task in `review`, with its pull request open. Use `tags = ["breaking-change"]` to hold a tag added during a run. |

## Provider credentials

No provider credential reaches an agent by default. Configure the one
authentication route you intend to use:

| Authentication route | Agent variable |
|---|---|
| Claude dedicated worker token (`claude setup-token`) | `CLAUDE_CODE_OAUTH_TOKEN` |
| Claude API key | `ANTHROPIC_API_KEY` |
| Codex noninteractive API-key override (`codex exec`) | `CODEX_API_KEY` |

Give the credential to every crew or to one:

- **Shared.** Add the name to the workspace's `execution.env.pass`, keeping
  the existing entries. Your list replaces the default.
- **Per crew.** Map a source in the crew's `env`, in the global config. The
  right-hand side names a variable in the launching environment, never a
  literal key:

  ```toml
  [crews.sol]
  env = ["CODEX_API_KEY=CODEX_CREDITS_API_KEY_1"]
  ```

Check the execution host, using your crew's name in place of `sol`. Orbit
reports credentials by name and never prints a value.

```bash
orbit config get execution.env.pass
orbit config get crews.sol.env
orbit doctor --check env-pass --json
```

Terminal runs start with your shell environment. CLI-launched owner jobs,
including drains, fill admitted names and crew sources missing or empty in
that process from [clock.env](#scheduled-credentials-clockenv). Dashboard jobs
and jobs an MCP server starts on this machine fill the same defaults from
their service process; clock-started runs read the file too. A non-empty
process value wins, and file values do not change that process. `orbit doctor`
checks its own process; its `env-pass` row counts file values for pass-listed
names and checks crew variable sources against that process, but does not
inspect a particular job's resolved environment. What happens when a name is
missing, and the `file:` source form, are in
[Execution configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/10-execution.md)
and [Crew accounts](https://github.com/constellation-works/orbit/blob/main/docs/config/19-crew-accounts.md).

:::caution
On macOS, a Claude activity with neither `CLAUDE_CODE_OAUTH_TOKEN` nor
`ANTHROPIC_API_KEY` in its environment is refused before `claude` starts.
:::

## Scheduled credentials: clock.env

`~/.orbit/clock.env` supplies credentials to clock-started runs, CLI-launched
owner jobs, jobs the web service starts, and jobs an MCP server starts on the
owner. A CLI-launched job uses its shell process as the base, then fills
admitted names missing or empty there from the file. Each line is
`NAME=value`, and a name loads only when a workspace's `execution.env.pass` or
a crew's `env` admits it. A non-empty value already in the process wins. The
file must be owner-only (mode `600`). It is read when that workspace runtime
opens; a later edit applies on the next CLI launch or when a service runtime
reopens. For setup, see
[Schedule recurring work](/how-to/recurring-work/#scheduled-credentials); the
file's format and checks are in
[Execution configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/10-execution.md).

## Crews

A **crew** is a named provider and model. A task runs on its own `crew`, or on
`[workflow] default_crew` when it names none.

```toml
[crews.sol]
provider = "codex"
model = "gpt-6.2-sol"
effort = "high"
description = "Systems implementation"
tags = ["implementation", "review"]

[crews.neon]
enabled = false
provider = "antigravity"
model = "gemini-4-neon-high"

[workflow]
default_crew = "sol"
```

| Field | Purpose |
|---|---|
| `provider` | Required. Agent CLI family: `claude`, `codex`, `antigravity`, `gemini`, `grok`, `copilot` or `muse`. |
| `model` | Required. Model ID passed to the provider CLI. |
| `enabled` | Default `true`. `false` keeps the crew listed but refuses to run it. |
| `effort` | Reasoning effort. See [Reasoning effort](#reasoning-effort). |
| `vision` | Default `true`. `false` keeps images from a text-only model. |
| `description` | Short summary for people. |
| `tags` | Discovery labels. |
| `env` | Variables this crew's agents receive on top of `execution.env.pass`. Global config only. See [Provider credentials](#provider-credentials). |
| `kind` | `agent` (default) or `human`. See [Human crews](#human-crews). |

Set a field with `orbit config set crews.<name>.<field> <value>`, for example
`orbit config set crews.sol.effort high`. The command cannot create a crew:
add a `[crews.<name>]` table with `provider` and `model` first. Load rules,
crew-name limits and how a dispatch picks its crew are in
[Crews and crew selection](https://github.com/constellation-works/orbit/blob/main/docs/config/06-crews.md)
and [Providers and executors](https://github.com/constellation-works/orbit/blob/main/docs/config/08-providers.md).
See also [Providers](/concepts/agents/#providers) and
[Set up an executor](/concepts/agents/#set-up-an-executor).

### Disabled crews

`orbit init` disables each built-in crew whose provider CLI it does not
detect. Turn one on with `orbit config set crews.neon.enabled true`. A
disabled crew stays listed but is never drawn from a pool and is refused when
named; see
[Crews and crew selection](https://github.com/constellation-works/orbit/blob/main/docs/config/06-crews.md).

### Human crews

A human crew holds work you do yourself, such as renewing a domain. You track
it in Orbit beside agent work, and nothing dispatches it.

```toml
[crews.owner]
kind = "human"
description = "My own work"
```

A human crew takes only `description` and `tags`. Only you close its tasks.
What agents may do with them, and how to write a task body a person can
follow, are in
[Human crews](https://github.com/constellation-works/orbit/blob/main/docs/config/18-human-crews.md).

### Reasoning effort

<a id="effort-per-reference"></a><a id="effort-chosen-per-draw-auto"></a>

`effort` is unset by default, which keeps the provider's own default. Name an
effort with the crew anywhere you name one, as `opus@medium`, or use `@auto` in
a supported pool to choose an effort for each draw. Define ordered bands for
that crew and set its own `effort` as the fallback:

```toml
[crews.opus]
provider = "claude"
model = "opus"
effort = "high" # fallback when no band matches

[workflow]
hard_complexity_crews = ["opus@auto"]

[workflow.auto_effort]
bands.opus = [
  { complexity = ["hard", "xhard"], effort = "xhigh" },
  { below_files = 4, effort = "medium" },
  { below_lines = 400, effort = "medium" },
]
```

The band key (`opus`) is the crew's name from `[crews.opus]`. Orbit checks
bands from top to bottom and uses the first band whose conditions all match.
Within `complexity`, any listed tier matches; when a band sets more than one
condition, all of them must match. `below_files` and `below_lines` mean fewer
than the stated count. Bounds must be positive, and each band must set at least
one condition and an effort accepted by that crew's provider and model.

On one in ten seeded `@auto` draws with another effort available, Orbit explores
by running a different effort named by the crew's bands or its own `effort`
setting; if that setting is unset, the provider default may also be tried. This
applies to implementer, task-pilot and reviewer draws; an explicit task-pilot
escalation uses its specified effort. With no signal or no matching band, the
crew's configured `effort` (or the provider default if it is unset) is the
policy choice, though an exploration draw may still use another available
effort.

The available signal depends on the role:

| Role | Signal used for bands |
|---|---|
| Implementer | Assessed complexity and the number of distinct files in `context_files`; no final-diff line count is available. |
| Task pilot | Filed complexity. |
| Reviewer | Highest settled complexity, changed files and reviewable lines. |

Complexity bands accept `low`, `medium`, `hard` and `xhard`. A missing signal
does not satisfy its condition, so `below_lines` only matches reviewers.

Use `@auto` only in `workflow.<tier>_complexity_crews`,
`workflow.type_complexity_crews`, or `workflow.purpose_crews.task_pilot`,
`workflow.purpose_crews.review` and
`workflow.purpose_crews.pre_landing_review`. Other pools reject it, as do
`workflow.default_crew`, a task's `crew` and `--crew`. Every crew named with
`@auto` needs at least one band under its own name in
`workflow.auto_effort.bands`.

### Crew pools

A task with no crew draws one, by weight, from a pool. Three kinds of pool
add to the complexity pools:

| Pool | What it covers | Where the rules are |
|---|---|---|
| <a id="system-work"></a>System work | Orbit's own work draws from the complexity pools until its purpose has a pool. | [Crew pools for Orbit's own work](https://github.com/constellation-works/orbit/blob/main/docs/config/16-crew-purposes.md) |
| <a id="purpose-pools"></a>Purpose pools | `[workflow.purpose_crews]` gives a purpose of work, such as the task pilot, its own pool. | [Crew pools for Orbit's own work](https://github.com/constellation-works/orbit/blob/main/docs/config/16-crew-purposes.md) |
| <a id="type-pools"></a>Type pools | `[workflow.type_complexity_crews]` gives a task type its own pool per tier. | [Crews and crew selection](https://github.com/constellation-works/orbit/blob/main/docs/config/06-crews.md) |

#### Task types and type pools

Name the kinds of work first, then give a kind its own pool per tier:

```toml
[[workflow.task_types]]
name = "ui"
tags = ["ui"]
paths = ["website/**"]

[[workflow.task_types]]
name = "security"
tags = ["security"]
paths = ["crates/orbit-policy/**"]

[workflow.type_complexity_crews.security]
hard = ["opus"]
medium = ["sol:200", "opus:50"]
```

A `security` task at `hard` draws `opus`; at `medium` it draws `sol` or
`opus` with relative weights 200 to 50. A `security` task at `low` has no
key, so it falls back to `workflow.low_complexity_crews`. A `ui` task and a
task of type `other` draw from their complexity pool as before.

How a task gets its type:

- `workflow.task_types` is ordered. A task takes the first entry whose
  `tags` it carries (any of them) or whose `paths` globs match any of its
  `context_files` (any of them); otherwise it is `other`.
- Each entry needs a `name` plus at least one of `tags` or `paths`. Names
  are unique and non-empty, and `other` is reserved. An empty list puts
  every task in `other`.
- A `symbol:` selector matches by its backing file
  (`symbol:<path>#<name>:<kind>`); a `dir:` selector also matches a glob
  that only matches beneath it. `module:` and `command:` selectors never
  match. It is the same type
  `orbit agent scorecard --role implementers --by-type` measures by.

Type-pool rules:

- `workflow.type_complexity_crews.<type>.<tier>` replaces
  `workflow.<tier>_complexity_crews` for that draw only. The type must be a
  `workflow.task_types` name and the tier one of `low`, `medium`, `hard` or
  `xhard`. Remove a key to use the complexity pool; an empty pool is
  refused.
- Entries are `crew` or `crew:weight`, as in a complexity pool, all bare or
  all weighted in one pool. Weights are relative whole numbers, and a
  weighted pool names each crew once. Every type-pool entry needs a
  positive weight and a defined, enabled crew; a broken entry is a load
  error naming the full key.
- Scope is the task's own crew draw: at creation, when its crew is cleared,
  and when its complexity changes. Purpose pools and `default_crew` are
  unaffected. When every member is excluded by the host or the task's `os:`
  tags, the draw falls through to the complexity pool.
- Each `<type>.<tier>` pool is one layered setting: a workspace pool
  replaces the global pool of the same type and tier, and the global's
  other pools still apply. A draw from a type pool is recorded as
  `crew_source` `type:<type>/<tier>`.

## Workspace presets

`orbit workspace init --preset <file>` applies a preset, a TOML file a
distribution ships to set a workspace up in one step. Add `--force` to apply
one to a registered workspace.

```toml
name = "graph-distro"            # required: 1-64 of A-Z a-z 0-9 . _ -

[seeding]                        # seeding.routines / seeding.auto_tasks
routines = ["worktree_gc"]
auto_tasks = "none"

[enable]                         # plugin-seeded definitions to switch on
routines = ["graph-refresh"]
auto_tasks = ["graph-reindex"]

[config]                         # workspace keys `orbit config set` accepts
"workflow.crew_selection" = "static"
```

Orbit checks the whole file before it writes anything, and a preset never
enables a plugin: run `orbit plugin enable <plugin>` first. What it refuses
and what `orbit workspace show` reports are in
[Experiments, workspace seeding, and plugins](https://github.com/constellation-works/orbit/blob/main/docs/config/14-extensions.md).

## Host registry

<a id="legacy-migration"></a>

`~/.orbit/hosts.toml` lists the remote Orbit installations this machine
reaches over SSH. Manage it with `orbit host add`, `rename` and `remove`, or
the dashboard's [Observe › Fleet](/how-to/dashboard/fleet/#fleet) page. For
setup and prefix routing, see [Run Orbit across hosts](/how-to/multi-host/).
Its fields, and how to replace a legacy `mcp-destinations.toml`, are in
[Machine configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/02-machine.md).

## Other settings

These settings have no key in the tables above. Each row links the page with
its rules. Host evidence, tag instructions and review-skip tags are written in
`config.toml`; the sections after the table show how to write each one.

| Setting | What it does | Where the rules are |
|---|---|---|
| <a id="unknown-settings"></a><a id="retired-settings"></a>Unknown and retired keys | An unknown or retired key loads with a warning, and `orbit doctor --fix-retired-config-keys` removes ordinary unknown keys. Deprecated `machine.worker_containment_strict` still translates on load when `machine.worker_containment` is unset, while doctor refuses deleting `true` unless `machine.worker_containment = "strict"` is set in the same file. Boolean `machine.worker_containment` and enabled retired review-gate keys (`operation.review_policy = "before-pr"` or `"before_pr"`, `review.before_pr = true`, `review.before_landing = true`) refuse both load and repair until the same file sets the canonical mode or `review.timing`; `operation.review_policy = "after-landing"` also refuses automatic repair. | [Validation and errors](https://github.com/constellation-works/orbit/blob/main/docs/config/15-validation.md) |
| [GitHub quota reserve](#github-quota-reserve) | Agent and background reads use their own per-resource reserves; the delivery threshold applies only to Core polling and is a Core-only floor for classes with nonzero reserves. | [Machine configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/02-machine.md) |
| [Host evidence](#host-evidence) | `[[review.host_evidence]]` declares checks that run on one OS only, so a leaf on another OS owes them. | [Review and completion](https://github.com/constellation-works/orbit/blob/main/docs/config/11-review.md#owed-host-evidence) |
| [Tag instructions](#tag-instructions) | `[workflow.tag_instructions.<tag>]` adds a committed file's guidance to every task carrying a tag. | [Workflow tags](https://github.com/constellation-works/orbit/blob/main/docs/config/04-workflow-tags.md) |
| [Review-skip tags](#review-skip-tags) | `[workflow.review_skip_tags.<tag>]` lets a tag skip agent review for changes within its paths. | [Workflow tags](https://github.com/constellation-works/orbit/blob/main/docs/config/04-workflow-tags.md) |
| Delivery templates | Templates shape a single-task pull request title and body, commit subject and body, and delivery branch. | [Delivery templates](#delivery-templates) |
| <a id="workspace-build-output"></a>Workspace build output | `workflow.validation_env.build_output_env` points your build's output variable at a host-owned directory. | [Workflow validation](https://github.com/constellation-works/orbit/blob/main/docs/config/05-workflow-validation.md#workspace-build-output) |
| <a id="deprecated-corpus-setting"></a>Corpus mapping | `[workflow.agent_corpus]` still loads with a deprecation warning. Legacy workspace-local pilot audits can use its mapping to locate their issue corpus; it no longer injects corpus guidance into activity prompts. | [Workflow configuration](https://github.com/constellation-works/orbit/blob/main/docs/config/03-workflow.md#deprecated-workflowagent_corpus) |
| <a id="root-override"></a>Root override | The global `--root` option overrides the Orbit root directory. | [Environment variables](https://github.com/constellation-works/orbit/blob/main/docs/config/01-environment.md) |
| <a id="retired-backend-selection"></a>Backend selection | Agent activities always run through the provider's CLI; the backend setting was removed. | [Crews and crew selection](https://github.com/constellation-works/orbit/blob/main/docs/config/06-crews.md) |

### Delivery templates

Set these advanced keys in `config.toml` to customize a single-task delivery.
Workspace values override global ones; `orbit config set <key> <value>` writes
the workspace setting. Unset keys keep Orbit's defaults. Bundles keep Orbit's
batch title, body, commit and branch formats.

```toml
[pr]
title_template = "{{type}}: {{title}} [{{task_id}}]"
body_template = "repo"

[commit]
subject_template = "{{type}}: {{title}} [{{task_id}}]"
body_template = "{{description}}\n\n{{acceptance_criteria}}"
# Optional per-role Git email overrides (unset roles use <role>@orbit.invalid; roles may share an address):
# implementer_email = "270255973+orbit-agent-01@users.noreply.github.com"
# reviewer_email = "reviewer@example.org"
# recovery_email = "recovery@example.org"
# committer_email = "committer@example.org"

[branch]
name_template = "{{prefix}}/{{task_id}}-{{hash}}"
```

`pr.body_template = "repo"` uses the first `pull_request_template.md` found
in `.github/`, the repository root, then `docs/`, at the delivery's base
revision. Use a repository-relative path instead to select a different file;
it must exist at that base and cannot be absolute or contain a backslash (`\`),
a colon, or a `.` or `..` path component. With no matching repository template, Orbit uses
its built-in pull request layout.

Text templates are `pr.title_template`, `pr.body_template`, and both
`commit.*_template` keys. Use `{{name}}` placeholders (spaces inside the braces
are allowed):

| Placeholder | Value |
|---|---|
| `{{task_id}}` | Task ID; also allowed in branch templates. |
| `{{title}}` | Task title. |
| `{{type}}` | Task type as `feat`, `fix`, `refactor` or `chore`. |
| `{{description}}` | Task description. |
| `{{acceptance_criteria}}` | Acceptance criteria as a Markdown checklist. |
| `{{execution_summary}}` | Execution summary, when present. |
| `{{validation}}` | The fixed line `- Not reported`. |
| `{{freshness}}` | Base and head refs with behind and ahead counts; empty in commits. |
| `{{task_url}}` | URL from `pr.task_url_template`, or empty when unset. |
| `{{ext.<system>}}` | Task's external reference ID; empty when the task has none. Also allowed in branch templates. |
| `{{prefix}}` | Branch prefix, defaulting to `orbit`; branch templates only. |
| `{{hash}}` | Eight hex characters of the run ID; branch templates only. |

An unknown or misplaced placeholder is rejected at config load. Placeholders in
a file-backed pull request body are checked when Orbit renders it, and an
unterminated `{{` is rejected. A commit subject template must include
`[{{task_id}}]`; if the rendered subject breaks the commit format or exceeds
72 characters, Orbit warns and uses its built-in subject. A branch template
must include `{{task_id}}` and `{{hash}}`. Orbit rejects a rendered branch name
if it is empty, starts with `-`, ends with `.`, contains whitespace or control
characters, `..`, `@{`, `~`, `^`, `:`, `?`, `*`, `[`, or a backslash, or has an
empty component, a component starting with `.` or ending in `.lock`.

See [Pull requests, commits, and branches](https://github.com/constellation-works/orbit/blob/main/docs/config/12-delivery.md#delivery-templates-pr-commit-and-branch) for full rendering and validation rules.

### Host evidence

Use host evidence for a check that only one OS can run, such as CodeQL on Linux
or a test that needs its own host's sandbox. Orbit then makes the host that can
run it do so, rather than letting a review pass without the run.

```toml
[[review.host_evidence]]
kind = "codeql"
name = "Linux CodeQL (rust)"
paths = ["**/*.rs"]
tags = ["security", "security-review"]
os = "linux"
command = "scripts/codeql-rust-local.sh --ram 16384 codeql/rust-queries:codeql-suites/rust-security-extended.qls"
artifact = "evidence/codeql-rust-linux.json"

[[review.host_evidence]]
kind = "host_sandbox_test"
name = "Linux sandbox tests"
paths = ["src/sandbox/**"]
os = "linux"
command = "cargo test -p app --test sandbox"
artifact = "evidence/sandbox-linux.json"
```

A rule is owed when the candidate changes a path that matches `paths`, or when
the task carries one of its `tags`, whatever the candidate changed.

| Kind | Owed by | Run by |
|---|---|---|
| `codeql` | A host on any other OS | The owner, on `os` |
| `host_sandbox_test` | A host on `os` | That host, outside the agent sandbox, when the review settles |

| Field | Required | Meaning |
|---|---|---|
| `kind` | Yes | `codeql` or `host_sandbox_test`. Any other kind fails the load. |
| `name` | Yes | The check's name in review records. |
| `paths` | Yes | One or more path globs. `*` stays within one path segment and `**` crosses them. |
| `os` | Yes | `linux` or `macos`, the OS the check needs. |
| `command` | Yes | The exact command. |
| `artifact` | Yes | A relative `.json` path for the result. It may not start with `./`, and each rule needs its own. |
| `tags` | No | Task tags that owe the check whatever the paths. They match ignoring case. |
| `hosted_check` | No | `codeql` rules on `linux` only. The name of a pull-request check that runs the same command. Set it only when pull requests really run that exact command in that check. |

- The built-in CodeQL fulfilment runs only `scripts/codeql-rust-local.sh`, with
  optional `--ram` and `--toolchain` and one query selector. A different
  `codeql` command still loads, but the owner does not run it.
- A `host_sandbox_test` command must be `cargo test -p <crate> --test <target>
  [<filter>]` or `cargo test -p <crate> --lib [<filter>]`. It may have one `--`
  before the filter and no other flags. Words may use only letters, digits and
  `._/:@+=-`, so quotes, pipes and variables are refused. Any other command,
  including one of your required validation commands, fails the load.
- Set rules in the global or the workspace config. A workspace list replaces
  the global list whole. To clear the rules a global file sets, write
  `review.host_evidence = []` in the workspace file.
- A rule with `tags` needs every follower to run a build that reads them. An
  older follower refuses to claim the task with `protocol_skew`.
- A rule Orbit could never fulfil fails the load and names its index, such as
  `review.host_evidence[0]`. Claimed deliveries are checked against these rules;
  see [Distributed drain](/how-to/distributed-drain/).

### Tag instructions

Use tag instructions to give every activity of a tagged task guidance from a
file in your repository, such as migration rules for a `data-migration` task.
The tag only selects the file. Orbit reads the text from the file as committed
on the base branch, never from the task.

```toml
[workflow.tag_instructions.data-migration]
implement = "docs/agents/data-migration-implement.md"
review = "docs/agents/data-migration-review.md"
recovery = "docs/agents/data-migration-recovery.md"

[workflow.tag_instructions.ui]
review = false   # turn off Orbit's shipped reviewer default for ui
```

| Role | Activities that receive the file |
|---|---|
| `implement` | `agent_implement`, which also runs QA sweep tasks |
| `review` | `agent_review_repair` and `review_reconciliation_review` |
| `recovery` | `step_failure_recovery`, `final_recovery` and `pr_conflict_recovery` |

- Each value is a path relative to the repository root, with `/` separators. It
  may not be absolute or contain `..`. `false` turns off Orbit's shipped default
  for that tag and role.
- Orbit ships defaults for `no-diff-expected` and `skip-validation` (implement)
  and for `ui` (implement and review). A file for one of those tags and roles
  replaces its default.
- The table merges per tag and role. A workspace `review = false` for `ui`
  leaves a global `implement` file for `ui` in place.
- Tags match ignoring case and surrounding spaces. Two tables that differ only
  by case fail the load. At most 32 tags may be mapped.
- Each file must be UTF-8, non-empty and at most 8 KiB. A missing, empty or
  oversized file refuses that activity before its provider starts, and the
  error names the tag, role and file. The text for one prompt is capped at 16 KiB;
  a prompt over that cap fails the activity.
- Commit each file to the base branch before you use the tag. An uncommitted
  file does not apply.
- Edit `config.toml` by hand. `orbit config set` does not write these keys.
- A mapping adds prompt text only. It never lets a task skip review or validation.

<a id="if-an-instruction-is-refused"></a><a id="inspect-applied-instructions"></a>

To see what applied, run `orbit run show`. It prints a `Tag instructions:` line
for each dispatch that received text, and `--json` lists each tag, role and
source with a SHA-256 hash. The text is never recorded.

### Review-skip tags

Use a review-skip tag to skip agent review for a low-risk change that a script
can check, such as a comment-only edit. Validation still runs.

```toml
[workflow.review_skip_tags.comment-hygiene]
paths = ["src/**"]
guard = "scripts/check-comment-only-diff.sh"

[workflow.review_skip_tags."auto-task:doc-duties"]
paths = ["docs/**", "**/*.md"]
```

Quote a tag that contains a colon, as in the second table.

A candidate skips every agent review layer (before-PR, before-landing and
after-landing sampling) only when all three of these hold:

1. Every task it delivers carries the tag.
2. Every path it changes since its base matches `paths`. The globs use the
   syntax of `workflow.light_delivery_paths`, and `["**"]` matches every path.
   A deletion counts, a rename checks both paths, and an empty diff never
   qualifies.
3. Its `guard`, if set, exits 0.

Any other candidate gets normal review. Required validation, workspace gates
and hosted CI run either way.

| Field | Required | Meaning |
|---|---|---|
| `paths` | Yes | A non-empty list of path globs. |
| `guard` | No | A repository path to an executable. Orbit runs it, never a shell command. |

- A guard is relative to the repository root, with no `..` and no absolute
  path. An empty guard is refused.
- Orbit reads the guard from the delivery's base revision, so a candidate cannot
  weaken its own guard. A guard missing at the base, a nonzero exit or a timeout
  keeps normal review.
- The guard runs in a detached checkout of the candidate's head, under the same
  environment and sandbox rules as required validation. Its first two arguments
  are the base and head commits. It also gets them as `ORBIT_REVIEW_SKIP_BASE`
  and `ORBIT_REVIEW_SKIP_HEAD`, and the tag as `ORBIT_REVIEW_SKIP_TAG`.
- `skip-review` and `skip-validation` are built in and cannot be mapped.
- The table merges field by field per tag. A workspace table's `paths` replaces
  the global one whole, and a `guard` the workspace leaves out stays in force.
  A workspace table cannot clear a global guard.
- Only filing a task, or an operator update, can add a mapped tag to a task. An
  agent cannot.
- Do not map the tags that reviews file fixes under, such as `code-review`,
  `delivery-code-review`, `security-review` or `qa-sweep`. Their fixes need
  normal review.
- At most 32 tags may be mapped.

`orbit config show` lists the effective mappings under `Review skip tags:`. In
`orbit task show`, each decision appears in the history as
`light_delivery_applied` or `light_delivery_ignored`, with the failed condition
when the skip did not apply.

## GitHub quota reserve

Orbit spends the GitHub API quota of the account the host's `gh` CLI signs in
as. The reserves keep part of that quota back for delivery, so agent and
background reads cannot use up the calls a merge needs. Set the reserves in the
global config, then check the host with `orbit tool run github.auth.status`.

### Set the reserves

Sign the host's `gh` CLI in with `gh auth login` first. Without a credential,
Orbit cannot refresh numeric quota readings and reports the quota as `unknown`.
An unknown reading does not trigger a reserve refusal, but an active exhaustion
hold still blocks reads of that resource until its deadline.

The `machine.github_quota` keys live only in the global config, so write them
with `--global`:

```bash
orbit config set --global machine.github_quota.agent_reserve_percent 20
orbit config set --global machine.github_quota.background_reserve_percent 10
orbit config set --global machine.github_quota.delivery_reserve_percent 2
```

Each reserve is a percentage of the resource's limit, from `0` to `100`. A `0`
turns that reserve off. The [This machine](#this-machine) table under Settable
keys lists these keys with their defaults and the refresh interval.

### Caller classes

Each guarded `gh` call belongs to one class, and each class has its own reserve.

| Class | What it covers | Reserve |
|---|---|---|
| Delivery mutation | Merge and auto-merge requests, CI reruns, and the reads that confirm a merge | None. Only an exhaustion hold stops it. |
| Delivery | Other delivery calls: opening pull requests, completion polling and landing | `delivery_reserve_percent` on `core`. None on `graphql`. |
| Background | CI and security-alert sweeps, auto-task sources, and `github.*` calls from deterministic job steps | `background_reserve_percent` |
| Agent | `github.*` tool calls from agents, including attention's CI reads | `agent_reserve_percent` |

### Core and GraphQL thresholds

`core` (REST) and `graphql` each have their own limit and remaining count. A
read is refused locally once the remaining count is at or below its class's
reserve, and it stays refused until GitHub resets the limit. A reserve is its
percentage of the limit, rounded up. With the defaults and a user token's limit
of 5,000 calls an hour per resource:

| Class | `core` refused at or below | `graphql` refused at or below |
|---|---|---|
| Delivery mutation | Never by reserve | Never by reserve |
| Delivery | 100 remaining (2%) | Never by reserve |
| Background | 500 remaining (10%) | 500 remaining (10%) |
| Agent | 1,000 remaining (20%) | 1,000 remaining (20%) |

- On `core`, a nonzero agent or background reserve is never lower than the
  delivery reserve. A `0` reserve turns that class's refusal off, delivery
  reserve included.
- Delivery polling stops at the delivery reserve, so the calls below it stay for
  merge and rerun requests.
- `graphql` has no delivery reserve. Agent and background reads use their own
  reserves there, separately from `core`.

### Exhaustion holds

A hold is stronger than a reserve. When GitHub's authenticated rate-limit answer
shows a resource exhausted, with no calls left or a primary rate-limit error,
Orbit holds every read of that resource on the host until a reset time. The reset
is the one GitHub names, else `Retry-After`, else the recorded reset, else one
refresh interval from now. A later answer never shortens an active hold.

- A hold refuses every class, delivery mutations included. Lowering a reserve
  does not lift it.
- The other resource keeps working. A `core` hold does not stop `graphql` reads.
- Completion and landing wait for the reset under their normal deferral. Sweeps
  defer. An agent's `github.*` call returns an error that names the resource and
  the time reads resume, and the agent should not retry before then.
- An unreadable or unauthenticated answer reports `unknown`. Without a current
  numeric reading, the guard allows reads unless an exhaustion hold is active;
  an unknown refresh can clear a refusal based on the previous reading. An
  active hold survives an unknown refresh and still refuses every caller class
  on that resource until its retained deadline. Status can therefore report
  `unknown` and current refusals together.
- An unclipped probe starts the `machine.github_quota.refresh_interval_seconds`
  interval (default 60), whether it returns a known reading or `unknown`. A
  caller with no remaining budget skips the probe; a probe cut short by the
  caller's deadline records nothing and leaves the previous reading unchanged.
  Neither case consumes the interval, so the next caller may probe immediately.
  A probe that runs to its standard 15-second timeout records `unknown` and
  starts the interval. The rate-limit endpoint does not count against the quota.

### Inspect the host's quota

```bash
orbit tool run github.auth.status
```

The output is JSON. `authenticated` is `true` when the host's `gh` CLI holds a
usable credential. The `quota` object holds the host's quota record:

| Field | Meaning |
|---|---|
| `refreshed_at`, `refresh_error` | When Orbit last read GitHub's rate limits, and why the last read failed |
| `agent_reserve_percent`, `background_reserve_percent`, `delivery_reserve_percent` | The reserves in effect |
| `resources[].state` | `known`, or `unknown` when no current answer exists |
| `resources[].limit`, `remaining`, `reset_at` | Current limit and reset reading; `remaining` is Orbit's host-local estimate after it debits calls admitted through this host, so it can differ from GitHub's account-wide count when other processes use the token |
| `resources[].held_until` | When an exhaustion hold ends, if one is active |
| `resources[].agent_reads_refused`, `background_reads_refused`, `delivery_reads_refused` | Whether that class is refused now |
| `resources[].delivery_mutations_refused` | Whether merge and rerun requests are refused now. True only under a hold. |
| `resources[].calls`, `refused` | Calls and refusals per class in the current window |
| `resources[].consumers` | Calls grouped by caller class and normalized request shape, ranked by count; after 48 distinct consumers, additional groups fold into `other` |
| `resources[].untracked_calls` | Calls GitHub counted that Orbit did not make, such as `gh` run by hand |
| `resources[].last_exhausted_window` | Spend in the last window that ran out. `estimated: true` means Orbit reached zero without GitHub confirming it. |

Orbit keeps one record per host account in the state directory; see
[Where state lives](/reference/scoping/#where-state-lives). The record holds no
token, so read it with the command above.

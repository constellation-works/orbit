---
type: context
summary: "Settings for experiments ([experiments]), workspace seeding and presets ([seeding]), and plugins (.orbit/plugins.yaml, [plugins.<ns>], [plugin_enablement], [run_bindings]), with what each key does."
created_date: 2026-11-27
reader: "an operator configuring experiments, workspace seeding, presets or plugins"
question: "what can I set, and what does each key do?"
---

# Experiments, workspace seeding, and plugins

This page lists the settings for experiments (`[experiments]`), workspace seeding and presets (`[seeding]`), and plugins (`.orbit/plugins.yaml`, `[plugins.<ns>]`, `[plugin_enablement]`, `[run_bindings]`), and explains what each key does.

A *workspace* is a repository registered with Orbit. A *crew* is a named provider and model; see [Crews and crew selection](06-crews.md). *Admission* is when a drain (`orbit run auto`) or `orbit run ship` takes a task and starts a run. A *routine* or *auto-task* is scheduled work Orbit starts for you. A *plugin* is a host-installed add-on that contributes tools, schedules, skills or dashboard panels.

**On this page**

- [Set experiment options](#set-experiment-options)
- [Define, run, and delete experiments](#define-run-and-delete-experiments)
- [How experiment overlays work](#how-experiment-overlays-work)
- [How enrollment and crew overrides work](#how-enrollment-and-crew-overrides-work)
- [How experiment readouts and verdicts work](#how-experiment-readouts-and-verdicts-work)
- [Choose which shipped defaults a workspace seeds](#choose-which-shipped-defaults-a-workspace-seeds)
- [Apply a workspace preset](#apply-a-workspace-preset)
- [Pin plugins for a workspace](#pin-plugins-for-a-workspace)
- [Configure and toggle installed plugins](#configure-and-toggle-installed-plugins)
- [Declare run bindings](#declare-run-bindings)

<a id="experiments--experiments-over-agent-treatments"></a>

## Set experiment options

An experiment compares a control *arm* against one or more treatment arms. Each arm can apply an *overlay* of instructions, skills, tools or a crew pool ([design](../design/experiments/1_overview.md)).

| Key | Default | What it does |
|---|---|---|
| `experiments.enabled` | `false` | Allows experiments to start in this workspace. While false, new assignments stop and `start` refuses. |
| `experiments.config_keys` | `[]` | **Advanced.** Config keys an arm may store for compatibility. Values validate, with no per-run effect. |

```toml
[experiments]
enabled = true
```

While `experiments.enabled` is false, `start` fails with an error naming `experiments.enabled`. Drafts can still be created, edited, shown and abandoned.

`experiments.config_keys` defaults to an empty list, so no config values are allowed. A listed key must also appear on Orbit's typed code allowlist. `start` refuses unknown keys, keys absent from either list, wrong types and out-of-bounds values.

### Fixed experiment limits

At most 3 experiments run at once in a workspace. `start` and `resume` refuse while 3 are running; paused experiments do not count.

A readout gives a verdict only when at least 0.9 of each treatment arm's settled tasks received its treatment. Below 0.9, the verdict is `withheld` with reason `arm <arm> treatment delivered on <n>/<m> runs`.

Both bounds are fixed. `experiments.max_running` and `experiments.min_delivered_rate` are now ordinary unknown settings ([unknown keys](15-validation.md#unknown-keys-and-tables)).

## Define, run, and delete experiments

An operator defines a draft with `orbit experiment add` and edits it only while it is a draft. Lifecycle moves go through `start`, `pause`, `resume`, `reweight`, `conclude` and `abandon`.

Each change appends an event with its actor, time and reason, listed by `orbit experiment show`. Agents can show and list experiments, but cannot change them.

### Use the dashboard

An operator dashboard session can also manage experiments on **Analytics › Experiments**. It calls the same core create, update, start, pause and resume paths as the CLI.

| Action | Route | Notes |
|---|---|---|
| Create a draft | `POST /api/diagnostics/experiments` | Form offers `experiments.config_keys` and configured crews |
| Edit a draft | `PATCH /api/diagnostics/experiments/<id>` | Drafts only |
| Start a draft | `POST /api/diagnostics/experiments/<id>/start` | Returns HTTP 409 if disabled or 3 running |
| Pause or resume | `POST /api/diagnostics/experiments/<id>/pause` or `.../resume` | `resume` returns HTTP 409 if 3 running |
| Conclude | `POST /api/diagnostics/experiments/<id>/conclude` | Operator session only |

Every dashboard write records actor `dashboard` with the submitted reason, and returns core's refusal messages unchanged.

### Assign a task by hand

`orbit experiment assign <experiment> --task <task> --arm <arm>` forces a task into an active arm and records `forced=true`. It works in `shadow` or `live` mode while the experiment is running.

- Draft, paused, concluded and abandoned experiments are refused.
- A task without an assignment, or with an `explicit_crew` exclusion for that experiment, can be forced.
- Existing arm assignments and other exclusions for that experiment stay sticky.
- Overlapping surfaces owned by another experiment still refuse the force.

### Conclude an experiment

`orbit experiment conclude <experiment> [--arm <arm>] --reason <text>` (tool `orbit.experiment.conclude`) concludes a running or paused experiment. Only an operator may conclude.

The conclusion event stores the readout JSON at that moment, which `orbit experiment show` returns. You can read the decision against the numbers it was made on.

Choosing `--arm` files one proposed task in this workspace naming the experiment, arm, readout verdict and overlay. Omitting `--arm` files nothing.

Concluding stops enrollment and changes no config or repository file. Historical assignments stay available to analysis.

Fresh admissions apply no concluded treatment. Already admitted owner runs and *owner-issued claims* (claims pulled by a *follower* in a [distributed drain](../runbooks/RB-37-follower-drain.md)) keep their frozen capture for instructions, skills, tools and crew, including on resume.

### Delete a finished experiment

`orbit experiment remove <experiment> --reason <text>` removes a draft, concluded or abandoned experiment with its arms, event log and assignment rows. It is operator CLI only, and not advertised over MCP.

| State or history | Allowed? | Why |
|---|---|---|
| Draft or abandoned (unapplied) | Yes | Applied no treatment |
| Shadow, concluded without an arm | Yes | Applied nothing and filed no promotion task |
| Running or paused | No | Must finish first |
| Ran `live` and assigned tasks | No | `task.crew` and run captures cite it |
| Concluded with an arm (shadow or live) | No | Its promotion task names it |

Because the event log is deleted with the experiment, the CLI process logs the deletion with its actor and reason.

## How experiment overlays work

A `shadow` experiment records assignments and applies nothing. A `live` experiment applies its arm's instructions, skills, tools and crew pool. Allowlisted config values are validated and stored in the capture for compatibility, with no per-run effect.

At `start`, Orbit checks these preconditions for both `shadow` and `live` experiments:

- Any instruction file or skill bundle exists and is admissible at the workspace's current base. That base is the base branch last fetched from `origin`, else the local branch.
- Skill overlays use a supported provider.
- Every added tool is an exact-named, registered, agent-facing, enabled tool (not run-bound).
- Every removed tool is known and is not required by the agent handoff contract (`orbit.task.show`, `orbit.task.update`, `orbit.task.artifact` action `put`).

### Instructions

An `instructions` entry maps each role (`implement`, `review` or `recovery`) to a repository file or `false`. Each file must be UTF-8 and at most 8 KiB, read at the run's base revision.

Its text follows any [tag instruction](04-workflow-tags.md#give-tagged-tasks-extra-instructions) in the prompt's tag-instruction section. Setting `false` leaves Orbit's shipped default tag instructions out of that role. A role not listed receives nothing.

### Tools

A `tools` entry lists `add` and `remove` for the roles in `roles` (`["implement"]` by default). Orbit applies it after the activity's tool grant.

Adding a tool never overrides the activity's disallow list or claimed-mode denials. Removing a tool never removes a task's `required_tools`.

### Skills and provider isolation

```json
{"skills":{"replace":{"orbit":"experiments/skills/orbit"},"roles":["implement"]}}
```

A `skills` entry replaces each named personal skill for its `roles` (`["implement"]` by default). Orbit reads the bundle directory from the run's base commit, including supporting files and executable bits.

| Requirement | Limit or rule |
|---|---|
| Manifest | Must contain UTF-8 `SKILL.md` with YAML frontmatter |
| Frontmatter | `name` must match the replacement name; `description` must be nonempty; body instructions must be nonempty |
| Skill name | Lowercase ASCII letters, digits and hyphens, at most 64 characters |
| Bundle size | At most 256 regular files, 64 KiB raw content, nested at most 16 directories |
| Unsafe entries | Symlinks, submodules and unsafe paths are refused |
| Capture cap | Serialized bundles must fit the 256 KiB capture budget, so the raw limit does not guarantee admission |

Skill overlays currently support **Claude on Unix only**. Control invocations keep their original environment and discovery roots.

Each treated Claude invocation gets a private `CLAUDE_CONFIG_DIR` under `.orbit/tmp/`, holding the arm's bundles under `skills/<name>`. Orbit deletes this directory when the provider exits.

Other personal skills and existing provider state (settings, credentials, plugins and session directories) stay linked to their original paths. The default `~/.claude.json` sidecar is linked too. `HOME` and authentication variables keep their values. Orbit never edits shared skill directories or their links. Enterprise skills keep Claude's higher discovery precedence.

Codex, Gemini, Grok, Muse, Copilot, Ollama and Antigravity are refused for skill overlays, as is Windows.

- Codex discovers personal skills outside `CODEX_HOME` and allows duplicate names, so a project skill cannot replace one ([Codex skill discovery](https://developers.openai.com/codex/skills#where-codex-loads-local-skills)).
- Claude's `--add-dir` namespaces conflicting skills instead of replacing them ([Claude skill discovery](https://code.claude.com/docs/en/skills#resolve-skills-that-share-a-name)).
- Other providers have no implemented isolation adapter.

For an implementation-only skill overlay with an arm crew pool, `start` checks every crew in that pool. Otherwise it checks every enabled crew, including possible explicit and purpose selections.

Use a Claude-only arm pool on a mixed-provider host. Dispatch checks the actual provider again. A routing change, explicit run override or follower with another provider refuses rather than running without treatment. This check runs at `start` for `shadow` experiments too, even though shadow runs apply no files.

### Crew pool overlays

```json
{"crew":{"pool":[{"crew":"sol","weight":1},{"crew":"astra","weight":2}]}}
```

A `crew` overlay replaces the task's normal admission pool, including a crew assigned at task creation. An arm without a crew overlay keeps ordinary routing.

`start` checks that every member exists and is enabled. Crews have no per-complexity restrictions, so each may run every tier in the population.

At admission, Orbit still filters members by executor host support and run allowlists (`--allow-crew`). [Weekly usage pressure](20-provider-limits.md#spend-capacity-that-is-about-to-reset) still weighs the pool. [Provider holds](07-crew-recovery.md#provider-failure-holds) and [usage limits](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit) still apply, including the complexity-pool fallback.

`crew_selection` records the pool, weights and overlay digest. A changed draw records `deviation` with the intended crew, actual crew and reason.

An explicit run crew stays authoritative, with source `explicit`. When treatment selects the crew, write-back stores the chosen crew on `task.crew` and `experiment:<id>/<arm>` on `task.crew_source`.

An override keeps its own admission provenance rather than being attributed to the experiment. The immutable assignment stays available to intention-to-treat analysis.

Claimed leaves freeze the follower's draw and its evidence in pipeline state's `crew_selection` before dispatch.

### Allowlisted config keys

| Key | JSON type and bounds | Per-run effect |
|---|---|---|
| `workflow.explore.max_calls_per_run` | Integer, `1`–`100` | Compatibility only: retained for historical records; ignored since explorer removal. |
| `visual_review.reviewer` | Boolean | Compatibility only: retained for historical records; ignored since visual review was removed. |

Neither key has a per-run effect today. Values and their overlay digest travel in the task-bound `experiment_capture` on owner runs and in claim receipts. Workspace config is never rewritten.

To opt in another key:

1. Add a variant to `orbit-config`'s `ExperimentConfigKey` and its `ALL` list, and declare its dotted key.
2. Validate its JSON type and bounds.
3. Wire its consumer to the task-bound run capture on owner and claimed paths, applying role filtering where appropriate.
4. Update the table above.

Adding a key to `experiments.config_keys` alone cannot enable it; both code and workspace permission are required at `start`.

### Audit rows and `orbit run show`

Each dispatch changed by a live arm records one `activity.experiment_overlay_applied` audit row holding one record per applied overlay. Each record stores the arm, instruction hash and source, tools added and removed, skill names mapped to bundle digests, and a `sha256:` digest over received surfaces.

A skill bundle digest covers sorted relative paths, file contents and executable bits.

`orbit run show` prints each captured arm as `shadow` or `live` with its overlay digest. It also prints one `Experiment applied:` line per applied overlay, including each skill's digest, after `Tag instructions:`; its JSON includes the same map. A dispatch with two applied overlays therefore produces two `Experiment applied:` lines from its single audit row.

## How enrollment and crew overrides work

At a task's first delivery admission, running experiments (`shadow` or `live`) match complexity, task type, all included tags, no excluded tags and origin.

The draw takes the leading 8 bytes (big-endian) of `sha256("<salt>:<experiment_id>:<task_id>")` modulo the total active arm weight. It walks arms in declaration order.

### Stickiness and re-admission

- Historical arm and segment survive retries, reweights and experiment conclusion.
- Historical enrollment is separate from fresh execution authority: concluded or abandoned experiments apply no overlay to a fresh admission.
- Paused experiments and retired arms keep their existing-assignment behavior.
- Already admitted owner runs and claim receipts keep their captured treatment for supported surfaces (instructions, skills, tools, crew), including on resume.
- Allowlisted config values remain stored in the capture for compatibility with no per-run effect.

Later admissions do not reconsider an initially ineligible task, even if an edit makes it match.

The `v70` store upgrade is the one exception: it reopens every admission-only record once. That includes records from enabled admissions that matched no population, because stored rows cannot tell them from rows written while disabled. Rows with an assignment or exclusion stay final.

An admission while `experiments.enabled` is false records nothing. The task's first admission after enabling becomes its first.

### Exclusions and crew precedence

Overlapping surfaces are reserved across all arms, including control. Later experiments record `surface_conflict` exclusions.

A task with an explicit crew (`crew_source: explicit`) gets `explicit_crew` and no arm in an experiment that overlays `crew`. Otherwise every arm would run its explicit crew.

An operator can force an `explicit_crew` exclusion into an arm with `orbit.experiment.assign`. That replaces only the exclusion; overlapping surfaces from another experiment still refuse the force.

On a fresh admission, crew precedence follows timestamps:

- A force supersedes an older task pin.
- A later audited explicit task crew change, or an explicit run crew, wins over a force.
- On an exact timestamp tie, the force wins.
- A pin without a recoverable timestamp supersedes ordinary enrollment, but does not displace a force.

A crew override suppresses the whole crew-bearing arm for that admission without changing historical rows. The capture records `live: false`, and `crew_selection.experiment_suppressions` records the intended digest and actual crew.

### Task fields and claimed-leaf captures

`orbit task show --fields experiments` shows a task's assignments and exclusions.

Owner claims carry a task-bound overlay capture limited to 256 KiB. It includes each live arm's instruction files and complete skill bundles read at the claim base.

Followers apply those captured bytes and never consult local experiment config or skill bundle files. Missing, malformed or digest-mismatched captures are refused.

A live instruction file the owner cannot read is captured as a refusal that stops the claimed run in that role. An unreadable or oversized skill bundle refuses claim capture itself.

## How experiment readouts and verdicts work

`orbit experiment readout <experiment> [--metric <name>]` (tool `orbit.experiment.readout`, web `GET /api/diagnostics/experiments/<id>/readout?metric=<name>`) computes each arm's outcomes on read from assignments, one task per unit, intention-to-treat.

The JSON includes `schema_version`. An unknown experiment or metric is refused.

| Category | Included in estimates? | Meaning |
|---|---|---|
| Unforced arm assignments | Yes | Analysed intention-to-treat cohort |
| Forced assignments | No | Counted in `forced_excluded` |
| `surface_conflict_excluded` | No | Another experiment already owned a surface |
| `explicit_crew_excluded` | No | Task had an explicit crew on a crew experiment |
| `interactive_excluded` | No | Worked interactively to `review` or `done` with no delivery run |

### Metrics, intervals, and checks

- Mean metrics report per-arm `n`, `mean` and `median`, each with a seeded bootstrap 95% interval. Rate metrics report per-arm `n`, the rate in `mean` with a Wilson 95% interval plus `successes`, and no `median` or `median_interval`. Ratio (per-line) metrics report per-arm `n`, the ratio of summed numerators over summed reviewable lines in `mean` with a paired-task bootstrap 95% interval, and no `median` or `median_interval`.
- Differences from control are reported overall and per complexity. Mean and rate overall differences are post-stratified by complexity; ratio (per-line) overall differences compare the pooled per-arm ratios and ignore complexity weights.
- Sample-ratio chi-square runs over each *segment*'s weights (a period between reweights or arm retirements); `p < 0.001` warns and withholds the verdict.
- A `drift` warning fires when an arm saw more than one overlay digest.
- Lagging counts track open tasks and tasks inside the 14-day regression window.
- *Guardrails* (safety thresholds an arm must not breach) compare each treatment arm against its control threshold.

### Crew mix and delivery checks

When any arm overlays the crew surface, the readout reports crew mix from each task's `task.crew` and checks for mismatches.

- A `crew_mismatch` warning names any task whose crew is outside its arm's pool.
- Arms without a crew overlay (such as control) check against the pool recorded at admission for that delivery, including run-level pool overrides and tier, purpose or type routes.
- Later workspace pool changes or complexity rerates neither invent nor erase historical mismatches.
- When that recorded admission pool is unavailable, `crew_mismatch_unavailable` warns instead of confirming a mismatch.

Crew treatment delivery requires the latest delivery's frozen experiment selection and digest without a deviation or suppression, or an owner-issued active capture joined to the actual crew reported at claim settlement.

An explicit choice of the same crew does not count as delivered treatment. A later suppressed admission cannot borrow an older delivery's evidence. Missing admission evidence leaves crew treatment unconfirmed.

### Verdicts

The horizon is reached when every active arm has `min_sample` settled primary outcomes or `max_days` has passed; a conclusion also counts as reaching it. Conclusion ends enrollment, so a concluded experiment is judged on its collected sample and never reads `collecting`. For an early conclusion that produces a statistical verdict, the reasons name the early conclusion; a `withheld` verdict keeps its withholding reason.

| Verdict | When it occurs |
|---|---|
| `withheld` | Sample ratio failed; a treatment arm has a delivered rate below `0.9` (even before the horizon or when the primary comparison would pass); or, at or after the horizon (including conclusion), assignments exist but a treatment arm has no settled delivery |
| `collecting` | Not withheld and not concluded, while the experiment has not started or has not reached the ordinary horizon (not every active arm has `min_sample` settled primary outcomes and `max_days` has not passed) |
| `winner <arm>` | At or after the horizon (including conclusion), not withheld, a treatment's primary interval excludes zero in the better direction, and all its guardrails are `ok`; the best eligible treatment wins |
| `no difference` | At or after the horizon (including conclusion), every treatment has a primary interval, and none excludes zero in the better direction |
| `inconclusive` | At or after the horizon (including conclusion), no treatment qualifies as a winner, and a primary interval is missing or a treatment with an improving primary interval has a guardrail that is breached, straddles, or has unknown status |

A missing interval includes cases with no settled primary outcomes. For mean and rate comparisons it also includes fewer than two outcomes in either arm of a used complexity cell, or no common measured complexity cell. For ratio (per-line) comparisons the overall interval needs at least two included task pairs in each arm, irrespective of shared complexity cells; a per-complexity ratio interval needs two included pairs on each side within that cell. A treatment with a complete winning comparison and `ok` guardrails can still win even if another arm lacks an interval or has a breached, straddling, or unknown guardrail.

In the dashboard, **Analytics › Experiments** lists experiments with per-arm enrollment and each readout. Its readout endpoint adds a `cumulative` per-arm series of the primary metric. Operator sessions also offer **Conclude** on running or paused experiments, and **New experiment**, **Edit** and **Start** for drafts.

<a id="seeding--which-shipped-defaults-a-workspace-carries"></a>

## Choose which shipped defaults a workspace seeds

Orbit ships default routines (`.orbit/routines/`) and auto-tasks (`.orbit/auto_tasks/`) and seeds all of them into each workspace by default ([design](../design/distributions/1_overview.md)).

| Key | Default | What it does |
|---|---|---|
| `seeding.routines` | `"all"` | `"all"`, `"none"`, or a list of shipped routine file stems (`["worktree_gc", "store_gc"]`). |
| `seeding.auto_tasks` | `"all"` | `"all"`, `"none"`, or a list of shipped auto-task names (`["doc-duties", "qa-sweep"]`). |

```toml
[seeding]
routines = ["worktree_gc", "store_gc"]
auto_tasks = "none"
```

`orbit config keys` lists both keys. Both can be set globally or per workspace.

### How seeding paths apply the policy

| Behavior | Rule |
|---|---|
| Sync paths | `orbit workspace init`, `init --force`, `workspace sync` and post-upgrade `orbit init` seeding all follow the policy |
| Future additions | `"all"` seeds defaults added by later releases; `"none"` and list policies never do |
| Unknown names | Any name Orbit has never shipped fails config load, `orbit config set` and every seeding command, naming key, name and shipped names |
| Retired or demoted names | Names a later release retired or demoted still load and seed nothing; demoted auto-task copies stay as workspace-local definitions |
| Narrowing | Left-out defaults are retired by digest: unedited seeded files are removed; locally edited files move to `.orbit/.retired-managed/` with a warning; unrecorded files stay |
| Widening | Adding a name back, or returning to `"all"`, seeds the shipped file again on the next sync |

For demoted auto-tasks, see [promotion on proven yield](../design/auto-tasks/1_overview.md#promotion-to-the-shipped-defaults).

### Opt-outs and diagnostics

An opt-out recorded with `orbit auto-task remove` survives while `seeding.auto_tasks` leaves that auto-task out. `orbit auto-task restore` refuses a left-out name and names the policy. For routines, a list policy is the durable per-name opt-out.

`orbit workspace show` prints both policies, the defaults they leave out, and the applied preset (JSON fields `seeding` and `preset`). `orbit doctor` does not report a left-out default as missing.

<a id="workspace-presets"></a>

## Apply a workspace preset

`orbit workspace init --preset <file>` applies a TOML preset file shipped by a distribution to set a workspace up in one step. The same flag works with `--force` on a registered workspace.

```toml
name = "graph-distro"            # required: 1-64 of [A-Za-z0-9._-]

[seeding]                        # optional: written as seeding.routines / seeding.auto_tasks
routines = ["worktree_gc"]
auto_tasks = "none"

[enable]                         # optional: plugin-seeded definitions to switch on
routines = ["graph-refresh"]
auto_tasks = ["graph-reindex"]

[config]                         # optional: workspace keys, nested tables or dotted keys
"workflow.crew_selection" = "static"
[config.review]
minutes = 45
```

### Validation before any write

Orbit validates the entire preset before writing or registering anything. It refuses:

- An unknown field in any table, or a file over 256 KiB.
- Any `[config]` key or value that `orbit config set` refuses for this workspace.
- Any `seeding.*` key placed under `[config]`.
- Any blank or unseeded `[enable]` name.
- Any plugin-seeded `[enable]` name whose file is missing or fails to load. A routine's `job:` target must be a shipped default, a job on disk or a job an active plugin supplies.

### Consent boundaries

A preset never grants plugin permissions or enables a plugin. Orbit refuses `grant`, `grants`, `permissions`, `plugin`, `plugins`, `enable_plugins` or `plugin_enablement` at the top level or under `[enable]`, and any `plugin_enablement*` key under `[config]`.

`[enable]` switches on only definitions that an already enabled plugin seeded into this workspace (names shown by `orbit routine list` or `orbit auto-task list`). Run `orbit plugin enable <plugin>` first, then `orbit workspace init --force --preset <file>`.

A preset also never declares or grants a *decision apply tool* (a tool that applies an answered decision). Orbit refuses any key naming `apply_tool` or `apply-tool` (singular or plural, at any depth, including under `[enable]` and `[config]`). Grant that consent locally with `orbit decision apply-tool allow <ns>.<verb>`.

### Application order and provenance

`[seeding]` and `[config]` keys are written to `.orbit/config.toml` in one validated save before defaults are seeded, so initial seeding follows the policy. `[enable]` runs after seeding.

The preset's `name`, `sha256:` byte digest and apply time are saved in `.orbit/state/workspace-preset.json`. `orbit workspace init` prints them with the enabled definitions, and `orbit workspace show` reports them.

<a id="plugins--orbitpluginsyaml-and-pluginsns"></a>

## Pin plugins for a workspace

Plugins install once per machine under `~/.orbit/plugins/<ns>/<version>/`. Enable state and permission grants are host-local.

A checkout keeps only a gitignored `.orbit/plugins.yaml` pin file, and `orbit plugin sync` installs what it names. Linked Git worktrees share the main checkout's `.orbit/plugins.yaml`: runtime loading, `orbit plugin sync` and `orbit plugin doctor` read that file and ignore a worktree-local one.

For installation, grants, source builds and workspace toggles, see the [plugins reference](../../crates/orbit-core/assets/skills/orbit-setup/references/plugins-install.md). For the manifest spec, see the [plugin standard](../design/plugins/2_design.md).

`orbit plugin list` and `orbit plugin show` fail with the pin file's path and cause if workspace pins cannot be read or parsed; repair the file before inspecting pins. `orbit plugin doctor` reports pin-file problems as a finding.

```yaml
# .orbit/plugins.yaml — per-checkout, gitignored
schemaVersion: 1
plugins:
  - name: graph
    version: "^0.4.1"                # optional version or semver range
    source: git+https://github.com/constellation-works/orbit-graph#v0.4.1
    enabled: true
  - name: chart
    source: https://github.com/constellation-works/orbit-chart/releases/download/v1.2.0/orbit-chart-1.2.0.tar.gz
    digest: sha256:0a1b2c3d…         # required for, and only allowed on, https:// archives
    enabled: true
```

### Allowed plugin sources

Sources containing symlinks are refused.

| Source | Rules |
|---|---|
| Local directory | Must sit outside the current repository |
| Git reference | `git+<url>#<ref>` |
| Local archive | `.tar.gz`, `.tgz`, `.tar` or `.zip` |
| Remote archive | `https://` archive pinned by `sha256` `digest` (required; no trust-on-first-use) |

### Grants and install-time builds

Grants and build consent are per invocation, never config:

- A manifest's `spec.permissions` is only a request. Passing `--grant` on `plugin add --enable`, `enable`, `upgrade` or `sync` grants it.
- An ungranted plugin's tools register inactive. An upgrade that widens `spec.permissions` disables the plugin until re-granted.
- A grant covers every file in the plugin's folder. `add` and `upgrade` grant replacement files when permissions do not widen and the previous files were granted. A disabled legacy plugin without a file grant remains ungranted. Files changed any other way make the plugin inactive until `orbit plugin enable <name>`; the dashboard cannot grant files. A changed program outside the folder is only reported, by `orbit doctor`.
- A `git+<url>#<full commit id>` source declaring `spec.build` compiles in an isolated build sandbox (Bubblewrap on Linux, `sandbox-exec` on macOS).
- Building needs `--allow-build` on `orbit plugin add` or `upgrade` (else `build_consent_required`, showing the build plan).
- Consent never comes from pins, `config.toml`, environment variables or MCP. Managed runs and routines cannot give it (`build_consent_unavailable`).

## Configure and toggle installed plugins

`[plugins.<ns>]` holds a plugin's settings, validated against its `spec.config.schema` over its `spec.config.defaults` and layered workspace over global.

| Rule | Behavior |
|---|---|
| Open schemas | `orbit config get`/`set plugins.<ns>.<key>` admits additional keys when open (including omitted `additionalProperties`) or matching `patternProperties` |
| Closed schemas | Unconditional `additionalProperties: false` (including through `$ref` and `allOf`) refuses unmatched keys and suggests named properties or defaults |
| Cross-field rules | Value-dependent and alternative-branch constraints check writes against the full effective section, including defaults |
| Invalid or inactive | An invalid value disables only that plugin. A section for a plugin not installed and enabled on this host warns and is ignored |

`[plugin_enablement]` is workspace-only and switches a host-enabled plugin off for this workspace with `<ns> = false`. Write it with `orbit plugin disable|enable <ns> --scope workspace`.

```toml
# .orbit/config.toml — this workspace only
[plugin_enablement]
graph = false
```

- Values must be booleans keyed by plugin namespace.
- An unset entry inherits the host enable state.
- Setting `true` never enables a plugin that is disabled on the host (`enable --scope workspace` refuses instead).
- `orbit plugin sync` applies a pin's `enabled: false` here, never to the host row.

## Declare run bindings

A *run binding* is a named set of opaque strings the owner lets an authorized dispatcher bind to one run. Calls that run makes to one plugin then receive the binding as `context.binding`, so the plugin can act for that subject. Orbit interprets none of the strings: what a role or mandate allows is the plugin's business. See the [plugin standard](../design/plugins/2_design.md), §4.2 "Run bindings".

`[run_bindings.<name>]` is read from the global `~/.orbit/config.toml` only. A workspace `config.toml` that sets `[run_bindings]` is refused at load. So is a workspace `[plugins.<ns>.roles]` for a plugin any global binding names. `orbit config set` does not write the table; edit the global file.

```toml
# ~/.orbit/config.toml — owner only
[run_bindings.governor]
workspace = "ws_orbit"                          # the workspace ID it may be issued in
plugin = "policy"                               # the one plugin namespace that receives it
subject = "ws_orbit/governor"                   # opaque
role = "governor"                               # opaque; its definition is below
mandate = "steward"                             # opaque
ttl = "8h"                                      # how long an issued binding lasts
dispatchers = ["operator", "routine:policy-cycle", "job:policy_council"]

```

Store the role separately in `~/.orbit/protected/policy/roles.toml`. The owner must own the protected directories and file. Symlinks and group or world write access are refused. The role file is limited to 1 MiB.

```toml
[roles.governor]                 # the role definition, opaque to Orbit
may = ["convene", "vote"]
```

| Key | Values | Meaning |
|---|---|---|
| `workspace` | A workspace ID (`ws_*`) | The binding is issued only to runs in this workspace |
| `plugin` | A plugin namespace | Only this plugin's calls receive `context.binding` |
| `subject`, `role`, `mandate` | Non-empty strings up to 256 bytes, with no surrounding whitespace or control characters | Passed to the plugin unchanged |
| `ttl` | Duration (`30m`, `8h`, `1d`, `1w`) | `expires_at` is `issued_at` plus this |
| `dispatchers` | `operator`, `routine:<name>`, `job:<name>` | Who may issue it; at least one |

The binding name is 1-64 ASCII letters, digits, `-`, `_` or `.`, starting with a letter or digit. An unknown key or a malformed value fails the load and names the key.

**Revision.** Orbit computes each binding's revision as `sha256:<hex>` of the entry together with the role definition it names, read from `[roles.<role>]` in the protected file. Changing any key of the entry, or that role definition, changes the revision. A binding whose role definition is missing cannot be issued.

**Issuing a binding.** Only these dispatches issue one. Any other dispatch is refused with `run_binding_dispatch_unauthorized`, and nothing is submitted:

- `operator`: `orbit run job <job> --binding <name>` from the operator's own terminal. An agent's nested `orbit`, an MCP session and the dashboard are refused.
- `routine:<name>`: a run that routine fires with `binding = "<name>"` in its job input.
- `job:<name>`: a child run that a parent run of job `<name>` dispatches with `binding` in its input.

A `binding` key in the input of any other submission is refused, including `orbit run job --input binding=…`, `orbit.pipeline.invoke` and a foreground run. Admission removes the key before the run is stored, so a resume, replay or child of a bound run is not bound. Other refusals: `run_binding_unknown` (no such binding), `run_binding_missing` (its role definition is missing) and `run_binding_workspace_mismatch` (declared for another workspace).

**Tool limits.** Set `tools = ["policy.memory-show", "policy.memory-note"]` inside the owner binding to restrict calls to these two registered verbs. Each entry is a tool in the selected namespace, an explicit Orbit tool, or one family action such as `orbit.run:show`. Wildcards and bare families are refused. The activity and callback permissions still apply. An empty list grants nothing. Omission preserves the existing activity policy. A scoped run must have a resolved actor and execute on the owner.

**What a bound run records.** The run records the binding's name, revision, workspace, plugin, subject, role, mandate, `issued_at` and `expires_at`. The actor is the run's resolved crew, model and provider, recorded once that crew resolves. `orbit run show` prints a `Binding:` line with its state. `orbit run show --json` carries it as `run.binding` with a `state` of `active`, `expired`, `revision_changed`, `missing` or `run_ended`.

**Calls.** A call from a bound run to the binding's plugin is refused, never served unbound, when:

| Code | When |
|---|---|
| `run_binding_expired` | `expires_at` has passed |
| `run_binding_revision_changed` | The entry or its role definition changed since issue |
| `run_binding_missing` | The entry or its role definition was removed, or the binding record cannot be read |
| `run_binding_run_ended` | The run has ended |

The intended plugin receives the selected role as compact `context.binding.role_json` and the lowercase SHA-256 of those exact UTF-8 bytes as `role_revision`. Orbit sorts object keys recursively, keeps array order and rejects datetimes and non-finite numbers. No path is forwarded. Role bodies stay out of run records and audits.

A bound call to the intended plugin has an audit row that records the binding's name and revision in `plugin_binding`, whether the call was served or refused. Without a `[run_bindings]` table, every plugin call gets `context.binding: null`.

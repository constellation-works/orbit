---
type: context
summary: "Which page documents a setting in Orbit's config.toml, where the config files live, how they layer, and how to read or change them."
reader: "someone setting up or changing Orbit's configuration"
question: "which page documents the setting I want, and how do I read or change it?"
last_validated: 2026-11-22
created_date: 2026-11-27
---

# Orbit configuration

This page points you to the page that documents a setting in Orbit's `config.toml`, and says where the config files live, how they layer, and how to read or change them.

**On this page**

- [Find the page for a setting](#find-the-page-for-a-setting)
- [Where config lives](#where-config-lives)
- [How the global and workspace files combine](#how-the-global-and-workspace-files-combine)
- [What `orbit workspace init` writes](#what-orbit-workspace-init-writes)
- [Inspecting and editing](#inspecting-and-editing)
- [What `orbit config show` prints](#what-orbit-config-show-prints)
- [What `orbit config set` refuses](#what-orbit-config-set-refuses)
- [Allowed values](#allowed-values)
- [Dashboard and API settings rows](#dashboard-and-api-settings-rows)
- [How a removal fallback is predicted](#how-a-removal-fallback-is-predicted)
- [Retired resident settings](#retired-resident-settings)
- [Add a page to this folder](#add-a-page-to-this-folder)

## Find the page for a setting

Pick the subject, then open its page. Every page in this folder is listed once.

| Subject | Page | What you find there |
|---|---|---|
| Environment | [Environment variables](01-environment.md) | The variables Orbit reads, and the ones launchers set for runs |
| This machine | [Machine configuration](02-machine.md) | `[machine]`: identity, dashboard, MCP roles, capability labels, GitHub quota and worker containment |
| This machine | [GitHub authentication](32-github.md) | Select the host login or an installation and check repository access |
| Delivery defaults | [Workflow configuration](03-workflow.md) | `[workflow]`: base branch, crew defaults, task types, merge gates, `orbit init` defaults and removed keys |
| Delivery defaults | [Workflow concurrency, throttling, and drains](22-workflow-concurrency.md) | File overlap (`unlocked_context_paths`, `lock_modes`, `generated_paths`), `[workflow.resource_throttle]` and `[workflow.standing_drain]` |
| Delivery defaults | [Light delivery and diff classification](23-workflow-light-delivery.md) | `light_delivery_paths`, `review_skip_tags`, `test_paths`, `non_code_paths`, `non_reviewable_paths` and `regression_layers` |
| Delivery defaults | [Agent budgets, task piloting, steering, and risk](24-workflow-budgets-and-pilot.md) | `[workflow.task_pilot_freshness]`, `[workflow.activity_timeouts]`, `[workflow.mid_run_steering]` and riskiness scores |
| Delivery defaults | [Workflow tags](04-workflow-tags.md) | Task tags that change how a task is delivered, reviewed or piloted |
| Delivery defaults | [Workflow validation](05-workflow-validation.md) | Required validation, build output, incremental builds, PATH, and post-sync checks |
| Delivery defaults | [Validation holds and failure handling](30-validation-holds.md) | What happens when validation fails, flakes, or hits a hold |
| Delivery defaults | [Review and completion](11-review.md) | Automatic review before landing (`[review]`, `[operation]`) and completion holds |
| Delivery defaults | [Pull requests, commits, and branches](12-delivery.md) | `[pr]`, `[commit]` and `[branch]` settings and their templates |
| Crews and providers | [Crews and crew selection](06-crews.md) | Which crew runs a task and how to change that: how Orbit picks one, how to define crews and pools, and how to name or switch off a crew |
| Crews and providers | [Crew pools for Orbit's own work](16-crew-purposes.md) | Which crew does Orbit's own work, such as task piloting and recovery, and how to choose it |
| Crews and providers | [Crew reasoning effort](17-crew-effort.md) | How hard a crew reasons, and how to set it |
| Crews and providers | [Human crews](18-human-crews.md) | How to track work a person does beside agent work |
| Crews and providers | [Crew accounts](19-crew-accounts.md) | How to give one crew its own provider account |
| Crews and providers | [Provider usage limits](20-provider-limits.md) | What happens as an account nears its limit, and how to set the threshold, usage pressure and budgets |
| Crews and providers | [Crew details](21-crew-details.md) | Exactly what Orbit does in the odd cases of crews, for someone changing Orbit or debugging one |
| Crews and providers | [Provider failure holds and recovery](07-crew-recovery.md) | What happens when a provider or account fails a run, and how holds and recovery route tasks around failed crews and accounts |
| Crews and providers | [Final recovery](26-final-recovery.md) | How to configure final recovery when a task exhausts retries, what a resume carries, and when a task stays blocked |
| Crews and providers | [Pull-request repair](27-pr-repair.md) | How to configure automatic and manual pull-request repair on drains and from the dashboard |
| Crews and providers | [Crew recovery details](28-crew-recovery-details.md) | Exactly what Orbit does in crew-recovery edge cases, for someone changing Orbit or debugging one |
| Crews and providers | [Providers and executors](08-providers.md) | Provider names and how they resolve, provider CLI notes, retired providers, and authentication probes |
| Crews and providers | [Provider capabilities and executor settings](31-provider-capabilities.md) | MCP registration, executor OS targets, pilot source inspection, image input and audit labels |
| Running agents safely | [Sandbox configuration](09-sandbox.md) | What the worker sandboxes allow: shared Cargo caches and macOS pseudo-ttys |
| Running agents safely | [Execution configuration](10-execution.md) | `[execution]`: the agent subprocess, its environment and provider credentials |
| Upkeep and extras | [Operational settings and limits](13-operations.md) | Housekeeping, operator acts (`[acts]`), failing-job warnings, fixed limits, the security sweep and resident consensus |
| Upkeep and extras | [Host-health configuration](29-host-health.md) | The weekly `host-health` auto-task: schedule, collection, service discovery, findings and artifacts |
| Upkeep and extras | [Experiments, workspace seeding, and plugins](14-extensions.md) | Experiments, workspace seeding, plugins and run bindings |
| Errors | [Validation and errors](15-validation.md) | Config load errors, deprecated keys and how to fix each |

The rest of this page explains the parts every page assumes: the two files, how they layer, and the `orbit config` commands.

### Other places to look

- `orbit config keys` prints every fixed key with its type and description.
- [The default template](../../crates/orbit-config/assets/default-config.toml) is what `orbit init` writes. It holds the agent environment allowlist, the Codex sandbox mode, review-skip mappings for shipped auto-task provenance tags, and the `[workflow]` table its crew keys go into.
- The website has a shorter overview under [Reference › Configuration](https://orbit-cli.com/reference/config/).
- To add an execution lane rather than configure a shipped one, see the [executor onboarding runbook](../runbooks/RB-08-executor-onboarding.md).

## Where config lives

A workspace is a repository registered with Orbit. Orbit reads two files.

| Path | Scope | Created by |
|---|---|---|
| `<workspace>/.orbit/config.toml` | Workspace-local (per user, gitignored) | `orbit workspace init`, hand-authored, or `orbit config set --fresh` / `--seed-from-global` |
| `~/.orbit/config.toml` | Global | `orbit init` (only when absent, or under `--force`) |

Settings inherit per key. A workspace value overrides the global one, the global file fills omissions, and built-in defaults fill the rest. Keep a workspace file to genuine overrides.

Two more files under `~/.orbit/` hold settings for this machine only. No workspace file overrides them.

- `clock.env` holds credentials for the runs the clock starts. See [Clock-started runs](10-execution.md#clock-started-runs).
- `hosts.toml` lists the remote Orbit hosts this machine reaches. See [Host registry](02-machine.md#host-registry).

Both files must be regular files. Runtime loads and workspace plugin-toggle polling refuse symlink leaves, including dangling links. They also refuse directories, FIFOs and other non-regular leaves.

- Symlinked parent directories are supported. They are resolved before the file is opened.
- A missing file or parent directory contributes no layer. Global settings and built-in defaults still apply.

`.orbit/config.yaml` (it stores `workspace_id`) is the workspace identity file, not runtime config.

### Schedules are not config keys

Routine and auto-task schedules live in the definitions under `<workspace>/.orbit/routines/` and `<workspace>/.orbit/auto_tasks/`. Both are scheduled work Orbit starts for you. The [routines reference](../../crates/orbit-core/assets/skills/orbit-setup/references/automation-routines.md) describes them.

Change a schedule with one of these:

- `orbit auto-task update`.
- `orbit.routine.control` `set_trigger`.
- The **edit** link on the dashboard's Automation rows. It edits only the schedule or trigger.

See [changing a routine's trigger](../../crates/orbit-core/assets/skills/orbit-setup/references/automation-routines.md#changing-a-routines-trigger).

## How the global and workspace files combine

Each kind of value layers in its own way.

- **Tables** layer down to individual settings.
- **Scalars and arrays** replace the global value.
- **`[consensus.tools]` and `[consensus.decisions]`** are the exception. Their entries layer by selector or decision tag. A workspace assignment replaces that entry's global list, and unrelated entries from both files remain.
- **Named crews** layer by crew name and field. A workspace `[crews.sol]` holding only `model = "gpt-6-astra"` overrides that one field of the global `sol` crew. A crew is a named provider and model; see [Crews and crew selection](06-crews.md).

### Security keys do not inherit

`execution.codex.sandbox`, `execution.codex.approval_policy` and `execution.env.pass` never inherit from the global file once a workspace file exists. An omitted one takes its built-in default.

A workspace file holding only `[plugin_enablement]` does not count as a workspace file here, so those keys keep inheriting. Any other workspace file counts, even an empty or comment-only one.

### Keys that belong to one file

- `[machine]`, `[acts]`, [`[run_bindings]`](14-extensions.md#declare-run-bindings) and each crew's [`env`](19-crew-accounts.md#per-crew-credentials-env) are global-only.
- `[plugin_enablement]` is workspace-only.
- Any of them in the wrong file is refused at load, and the error names the file.

### When the global file holds `[plugin_enablement]`

A `[plugin_enablement]` table in the global file is a typed `host_configuration` error. It names the host and file. It is not the caller's `invalid_input`.

- A follower, a host that runs work pulled from the workspace's owner, has its remote call served by the owner. Final recovery classifies this error as transient infrastructure and requeues once the table is removed.
- `orbit doctor` reports it as the `plugin-enablement` check, with the exact fix. The dashboard's Doctor panel runs the same probes.
- The fix is to remove the table from the global file. Host enablement is `orbit plugin enable|disable <plugin>`. A per-workspace toggle adds `--scope workspace`.

The table stops the runtime from opening. So a plain `orbit doctor` reads the global config directly instead of opening the runtime. Every other command, and doctor's repair flags and subcommands, keep failing closed.

It reads the global config this invocation would load:

- `~/.orbit/config.toml` by default.
- The config under the resolved `--root` or `ORBIT_ROOT` data directory, including an initialized `<checkout>/.orbit` child for `--root <checkout>`.

It then reports the `plugin-enablement` check, plus a `runtime` row saying no other check ran, instead of the bare refusal.

## What `orbit workspace init` writes

`orbit workspace init` seeds missing review keys for the workspace's registered ship mode. The ship mode is how the workspace delivers work, `pr` or `local`. A new registration defaults to `pr`. `--force` keeps the registered mode unless `--ship-mode` changes it.

| Ship mode | `review.timing` | `workflow.purpose_crews.pre_landing_review` |
|---|---|---|
| `pr` | `before_landing`, when at least one of `luna`, `haiku` and `muse-spark` is enabled in the effective host and workspace config | The enabled members of `luna`, `haiku` and `muse-spark` |
| `pr`, with none of the three enabled | `off`, set explicitly | Empty. Init never substitutes a costlier reviewer |
| `local` | `off`, because before-landing review needs the PR route | Not seeded |

Both ship modes also get `review.minutes = 30`, an explicit 30-minute budget. Each seeded key has a short comment explaining the choice.

- Existing workspace values win, including legacy review switches. Repeated init leaves them unchanged.
- Global `orbit init` seeds no review timing. Other workspaces keep the built-in `off` default.
- When init creates the first workspace policy layer, it keeps the sandbox, approval policy and environment allowlist that were in effect.
- It leaves the security settings of an existing workspace policy layer alone.

## Inspecting and editing

| Command | What it does |
|---|---|
| `orbit config show` | Shows the effective merged view. See [What `orbit config show` prints](#what-orbit-config-show-prints). |
| `orbit config get <key>` | Prints one value. |
| `orbit config set <key> <value>` | Writes the workspace file, or the global one with `--global`. The value parses as a TOML literal, else a string. |
| `orbit config keys` | Lists every fixed settable key with type, section, description and allowed values (a fifth, last column). `--json` adds `tier` (`standard` or `advanced`), `detail` (longer guidance, or `null`) and `allowed`. |
| `orbit config path` | Prints the resolved `config.toml` path. |

`orbit config keys` lists the fixed registry, including the read-only `machine.id` and `machine.task_prefix`. It is not everything `config set` accepts:

- Named crew fields, `crews.<name>.<field>`, are settable too. See [Crews and crew selection](06-crews.md).
- Declared settings of installed plugins, `plugins.<ns>.<key>`, are settable too. See [Experiments, workspace seeding, and plugins](14-extensions.md).

Without a workspace file, `config set` needs one of two flags:

- `--fresh` starts an empty file.
- `--seed-from-global` copies the global file without its global-only keys: `[machine]`, `[acts]`, `[run_bindings]` and each `[crews.<name>] env`.

## What `orbit config show` prints

The text view lists these sections in order: Identity (`machine.id` and `machine.task_prefix`), Machine, Delivery (`workflow.*`), Crews, Execution, Review and Housekeeping.

- Each row's description is one sentence. It is followed by the key's allowed values in brackets when it has any. Defaults and interactions are in this reference.
- Unconfigured advanced keys are hidden, with a count per section.
- `--all` (alias `--advanced`) lists every key and expands unset sections. It appends Paths, Crew purposes and Review, which restate rows above.
- `--json` adds `provenance` and always includes `crew_purposes` and `review`.

**Advanced keys.** They are shown whenever any layer sets them, including a global security value that is not inherited. JSON always includes every key. Scoped text views apply the same tier filter to the selected file. The tier affects display only: loading, `config get` and `config set` are unchanged.

### What each row's state means

Each `show` value has one state: `workspace`, `global` or `environment` (the layer that set it), `default` or `unset`.

- `machine.id` and `machine.task_prefix` are not config keys in the text view. They render under Identity with state `identity`. JSON `state` stays `set`, `default` or `unset` for every key, including those two.
- A row names a shadowed layer: `(overrides global: main)`, or `(global sets danger-full-access — not inherited)` for a security key the workspace omits.
- A registered checkout also gets a `Workspace` line with the registry's base branch and ship mode, which delivery uses.

### What each JSON provenance entry holds

In `--json`, each key's provenance has these fields:

- `scope`, `path`, `section` and `description`.
- `tier`: `standard` or `advanced`.
- `allowed`: see [Allowed values](#allowed-values).
- `state`: `set`, `default` or `unset`.
- `shadowed_by`: a list of `{layer, value, reason}`, where `reason` is `overridden` or `not-inherited`.

The top-level `workspace_binding` is the registered base branch and ship mode, or `null`.

### Show one file

`--scope global|workspace` shows one file's values plus built-in defaults, without inheriting the other layer.

- Crew references are still validated against both layers' crews, partial workspace overrides included. This holds here and in the dashboard's Workspace file view. A crew in neither layer is reported by name and key.
- A dashboard file validation error names the file and asks you to fix it before reloading.
- Scoped JSON reports `exists` for `config get` (the key is in that file) and `source.exists` for `config show` (the file exists).

## What `orbit config set` refuses

`config set` checks a registered setting's supplied value type before staging the edit. A type mismatch names the key and supplied value, explains the expected type, and confirms the edit was not saved.

For example, `orbit config set --global review.minutes abc` is refused. Supply an integer such as `30` instead. Full config validation still runs before saving. Errors loading an already invalid config identify its file.

`config get` and `config set` refuse unknown keys. Refused writes leave the configuration unchanged. Removed keys keep their migration guidance.

For a misspelled fixed key such as `workflow.base_branc`:

- Text errors suggest a nearby key and point to `orbit config keys` for the valid-key list.
- JSON errors keep the `invalid_input` code and include up to three nearby keys in `did_you_mean`, closest first. When none is close enough, that field is omitted.

## Allowed values

Every registry key has a description of at most 100 characters. Keys that accept more than their type allows also declare `allowed`.

In `--json` (`config keys`, the `show` provenance, and the dashboard's config rows), `allowed` is `null` for a bool, an unbounded number or a free-form string. Otherwise it is one of these:

- `{"kind": "enum", "values": [...]}`: exactly one of the values.
- `{"kind": "enum_list", "values": [...]}`: a list whose every entry is one of the values.
- `{"kind": "range", "integer": true|false, "min", "max", "unit"}`: a number in `min..=max`. `max` is `null` when only the minimum is bounded.
- `{"kind": "format", "note"}`: a free-form value shaped as the note says.

Each also carries `summary`, the one-line form the tables print (`off | login | interactive`, `1–10 rounds`, `≥ 1`).

Config load and `config set` check the same declaration. A value outside it is refused with `<key> has invalid value <v>; expected …`, naming the declared range or choices. The Settings topic pages show each row's description and allowed values. Editing an enum offers only its values, and a range field refuses a value outside its bounds before saving.

## Dashboard and API settings rows

These facts are for anyone reading the dashboard's Settings payloads: `GET /api/config/effective` and `GET /api/config/file?scope=…`. They add comparison facts to each row.

| Field | What it holds |
|---|---|
| `built_in` | `{state, value}`: the value Orbit ships with. `state` is `unset` with a `null` value when there is none. |
| `fallback` | `{layer, value, state}`: what the key resolves to if the layer that sets it stopped setting it. `null` when nothing can be removed or no admitted fallback can be predicted. |
| `equals` | `{global, built_in}`: whether the row's value restates the global file's value and the built-in default, by plain JSON equality, so `opus` and `opus:100` differ |
| `reach` | On the Global file view only: what a set value does for the bound workspace. One of `{state: "in-effect"}`, `{state: "overridden", workspace_value, equals_global}` or `{state: "not-inherited"}`. |
| `description`, `detail`, `allowed` | The registry's text for the key. |
| `read_only_reason` | The refusal note for a key no write may change, or `null`. |
| `global_only` | Marks a key only the global file may carry, such as `machine.*`. |

`equals.global` is `null` when the global file does not set the key, and on the Global file view itself.

On the file views, `fallback`, `equals` and `reach` are `null` for rows the file does not set. They are also `null` when the two layers do not load together.

The file payload also carries `text`, the file's raw TOML. It is empty when the file does not exist, and Settings › Other shows it.

File views do not build crew rows. They report `crews_enumerated: false` and list the file's `[crews.<name>]` tables in `crew_tables`. An empty `crews` list therefore does not mean no crew is defined.

### Remove a setting from the dashboard

`fallback` is a prediction of the effective value only. The guarded removal behind **Remove all** in Settings › Other makes a separate decision. Its request is `DELETE /api/config/keys/{key}?scope=workspace&preserve_effective=true`. It decides under the file's write lock, from the serialized document that would be saved.

It refuses with `409 effective_value_would_change` in two cases:

- That document would no longer load as a workspace policy layer, such as a file left holding only `[plugin_enablement]`.
- The key's effective value there would differ from the current one, even if the current value equals `fallback.value`.

A `null` fallback is refused as `unknown_fallback`. A matching fallback is therefore a candidate for removal, not a guarantee.

Removing a workspace security key falls to the built-in value, not the global one, while a workspace file exists.

## How a removal fallback is predicted

### Crew fields

For crew fields, the library's `EffectiveConfigValue.fallback` describes removal of one field while its table survives.

- A workspace field inherits a lower global field when the resulting crew can be admitted.
- Otherwise optional fields use the configured entry's defaults: `enabled = true`, empty `tags`, and absent `description` and `effort`. This holds even for a crew with a shipped name.
- Removing `model` or `provider` without a valid lower file value leaves the table invalid, so the prediction is `None`.
- The separate `built_in` value still describes the shipped crew of that name. Shipped crew fields do not fill omissions in configured tables.

### Registered settings

For registered settings, fallback values and global comparisons use the config layer's admitted JSON, in the current workspace's settings and crew context.

- A global `workflow.purpose_crews.review = "sol"` supplies `["sol"]`.
- Complexity pools are compared in canonical crew order, with duplicate bare members collapsed.
- `shadowed_by.value` keeps the raw file projection, including a scalar crew or the written pool order.
- If a shadowed global setting cannot be admitted in that context, its comparison is `null`. Its removal fallback is also `null`, rather than predicting a successful reload.
- Replace-only security settings still fall back to built-in values.

## Retired resident settings

`orbit resident digest --json` reports resident state, escalations, vetoable decisions and metrics. `--since` accepts a span or an RFC 3339 window start, and defaults to 14 days.

The evolution ledger, `orbit evolution` and the `orbit.evolution.*` tools were removed. A checkpoint's `costs[]` is ignored.

The `resident.evolution.*` keys are now ordinary unknown settings, as described in [validation and errors](15-validation.md#validation-and-errors). There are seven: `min_occurrences`, `min_distinct_cycles`, `min_distinct_mandates`, `min_cost_minutes`, `max_proposals`, `window_days` and `decline_suppress_days`.

## Add a page to this folder

Pages use lowercase, hyphenated names prefixed with a two-digit number. Give a new page the next free number, and never reuse a number. This README keeps its name.

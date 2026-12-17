---
type: context
summary: Guide to Orbit configuration, with one row per reference page.
last_validated: 2026-12-10
created_date: 2026-05-17
---

# Orbit configuration

Orbit reads TOML settings from `~/.orbit/config.toml` (this machine) and `<workspace>/.orbit/config.toml` (one workspace).
For an ordinary key, a workspace value overrides the global one, and built-in defaults fill the rest. Some rules qualify this: when a workspace policy layer exists, each replace-only security key (`execution.codex.sandbox`, `execution.codex.approval_policy`, `execution.env.pass`) uses its built-in default only if the workspace omits that key; an explicit workspace value is honored. Named crews layer field by field; `[machine]`, `[acts]` and crew `env` are global-only, and `[plugin_enablement]` is workspace-only; and the environment default `CONSTELLATION_DEFAULT_PROVIDER` supplies the default crew below both files. [Where config lives](config/README.md#where-config-lives) and [Resolution precedence](config/08-providers.md#which-provider-and-crew-does-orbit-use) give the full rules.
`orbit config keys` lists fixed registry keys, including the read-only `machine.id` and `machine.task_prefix`; a listed key is not necessarily writable. `orbit config get <key>` reads a value, and `orbit config set <key> <value>` changes writable fixed keys (`--global` for the machine file). Named crew fields use `crews.<name>.<field>` with supported crew field names; plugin fields use `plugins.<ns>.<key>`. When a registered plugin contract is available, the owner must be an installed plugin and its config schema must admit the key; in a process with no registered plugin contracts, a well-formed key is admitted and the plugin's load reports any schema violation. These dynamic keys do not appear in the fixed-key listing. See [Crews](config/06-crews.md#crewsname--which-provider-model-runs-the-task) and [Extensions](config/14-extensions.md).

| Topic | Covers |
|---|---|
| [Overview](config/README.md) | Where config lives, how layers merge, and the `orbit config` commands |
| [Environment variables](config/01-environment.md) | Variables Orbit reads, and the ones launchers set for runs |
| [Machine](config/02-machine.md) | `[machine]`: identity, dashboard, MCP roles, labels, GitHub quota, worker containment |
| [Workflow](config/03-workflow.md) | `[workflow]`: base branch, crew defaults, task types, merge gates, `orbit init` defaults and retired keys |
| [Workflow concurrency](config/22-workflow-concurrency.md) | File overlap, host resource throttling and clock-started drains |
| [Workflow light delivery](config/23-workflow-light-delivery.md) | Light-delivery exemptions, landed line classification and regression fix layers |
| [Workflow budgets and pilot](config/24-workflow-budgets-and-pilot.md) | Agent time budgets, task-pilot freshness, mid-run steering and riskiness scores |
| [Workflow tags](config/04-workflow-tags.md) | Task tags that change delivery, review and pilot behaviour |
| [Workflow validation](config/05-workflow-validation.md) | Required validation, build output, incremental builds, PATH, and post-sync checks |
| [Validation holds and failure handling](config/30-validation-holds.md) | What happens when validation fails, flakes, or hits a hold |
| [Crews](config/06-crews.md) | `[crews.<name>]`, which crew runs a task and how to change that |
| [Crew purposes](config/16-crew-purposes.md) | Pools for Orbit's own work, such as task piloting and recovery |
| [Crew effort](config/17-crew-effort.md) | How hard a crew reasons, and how to set it |
| [Human crews](config/18-human-crews.md) | Tracking work a person does |
| [Crew accounts](config/19-crew-accounts.md) | A crew's own provider account, with `env` |
| [Provider limits](config/20-provider-limits.md) | Usage limits, usage pressure and budgets |
| [Crew details](config/21-crew-details.md) | What Orbit does in the odd cases of crews |
| [Crew recovery](config/07-crew-recovery.md) | What happens when a provider or account fails a run, and how holds and recovery work |
| [Final recovery](config/26-final-recovery.md) | Final-recovery crew pool, resumes and blocked-task decisions |
| [Pull-request repair](config/27-pr-repair.md) | Automatic `--auto-fix` drain repairs and dashboard Fix PR |
| [Crew recovery details](config/28-crew-recovery-details.md) | What Orbit does in crew-recovery edge cases |
| [Providers and executors](config/08-providers.md) | Provider names, CLI notes and authentication probes |
| [Provider capabilities](config/31-provider-capabilities.md) | MCP registration, executor OS targets, source inspection, images and audit labels |
| [Sandbox](config/09-sandbox.md) | Sandbox write grants for Cargo caches and macOS pseudo-ttys |
| [Execution](config/10-execution.md) | `[execution]`: agent environment and provider credentials |
| [Review and completion](config/11-review.md) | `[review]`, `[operation]` and completion holds |
| [Delivery](config/12-delivery.md) | `[pr]`, `[commit]` and `[branch]` templates |
| [Operations](config/13-operations.md) | Housekeeping, failing-job warnings, fixed limits, the security sweep and resident consensus |
| [Host health](config/29-host-health.md) | Weekly `host-health` auto-task: schedule, collection, service discovery, findings and artifacts |
| [Extensions](config/14-extensions.md) | Experiments, workspace seeding and plugins |
| [Validation and errors](config/15-validation.md) | Load errors and how to fix them |

## Moved sections

- <a id="workflowtag_instructionstag--extra-instructions-for-tagged-tasks"></a>`[workflow.tag_instructions.<tag>]` is now in [Workflow tags](config/04-workflow-tags.md#workflowtag_instructionstag--extra-instructions-for-tagged-tasks). The anchor stays because installed `orbit` skills up to v0.60.0 link to it.

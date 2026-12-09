---
type: context
summary: Guide to Orbit configuration, with one row per reference page.
last_validated: 2026-12-09
---

# Orbit configuration

Orbit reads TOML settings from `~/.orbit/config.toml` (this machine) and `<workspace>/.orbit/config.toml` (one workspace).
For an ordinary key, a workspace value overrides the global one, and built-in defaults fill the rest. Some rules qualify this: the replace-only security keys (`execution.codex.sandbox`, `execution.codex.approval_policy`, `execution.env.pass`) take their built-in default rather than the global value once a workspace policy layer exists; named crews layer field by field; `[machine]` and crew `env` are global-only, and `[plugin_enablement]` is workspace-only; and the environment default `CONSTELLATION_DEFAULT_PROVIDER` supplies the default crew below both files. [Where config lives](config/README.md#where-config-lives) and [Resolution precedence](config/08-providers.md#resolution-precedence) give the full rules.
`orbit config keys` lists every fixed settable key, `orbit config get <key>` shows one value, and `orbit config set <key> <value>` changes it (`--global` for the machine file). It does not list named crew fields (`crews.<name>.<field>`) or plugin settings (`plugins.<ns>.<key>`), which are settable too; see [Crews](config/06-crews.md#crewsname--which-provider-model-runs-the-task) and [Extensions](config/14-extensions.md).

| Topic | Covers |
|---|---|
| [Overview](config/README.md) | Where config lives, how layers merge, and the `orbit config` commands |
| [Environment variables](config/01-environment.md) | Variables Orbit reads, and the ones launchers set for runs |
| [Machine](config/02-machine.md) | `[machine]`: identity, dashboard, MCP roles, labels, GitHub quota, worker containment |
| [Workflow](config/03-workflow.md#path-leases) | `[workflow]`: base branch, crew defaults, locks, throttles, pilot freshness, timeouts, retired path-lease settings |
| [Workflow tags](config/04-workflow-tags.md) | Task tags that change delivery, review and pilot behaviour |
| [Workflow validation](config/05-workflow-validation.md) | Required validation, its toolchain, and how failures are held |
| [Crews](config/06-crews.md) | `[crews.<name>]`, complexity and purpose pools, usage limits |
| [Crew recovery](config/07-crew-recovery.md) | Provider failure holds, final recovery and PR auto-fix crews |
| [Providers and executors](config/08-providers.md) | Provider names, CLI notes, executor probes and inputs |
| [Sandbox](config/09-sandbox.md) | Sandbox write grants, pseudo-ttys and the host-health auto-task |
| [Execution](config/10-execution.md) | `[execution]`: agent environment and provider credentials |
| [Review and completion](config/11-review.md) | `[review]`, `[operation]` and completion holds |
| [Delivery](config/12-delivery.md) | `[pr]`, `[commit]` and `[branch]` templates |
| [Operations](config/13-operations.md) | Housekeeping, failing-job warnings, fixed limits, the security sweep and resident consensus |
| [Extensions](config/14-extensions.md) | Experiments, workspace seeding and plugins |
| [Validation and errors](config/15-validation.md) | Load errors and how to fix them |

## Moved sections

- <a id="workflowtag_instructionstag--extra-instructions-for-tagged-tasks"></a>`[workflow.tag_instructions.<tag>]` is now in [Workflow tags](config/04-workflow-tags.md#workflowtag_instructionstag--extra-instructions-for-tagged-tasks). The anchor stays because installed `orbit` skills up to v0.60.0 link to it.

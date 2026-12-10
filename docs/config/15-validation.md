---
type: context
summary: "Config load errors and how to fix each one, how unknown and deprecated keys behave, and how `orbit doctor --fix-retired-config-keys` repairs a file."
reader: "an operator whose config.toml fails to load or draws a warning"
question: "what does this config error or warning mean, and how do I fix it?"
created_date: 2026-11-27
---

# Validation and errors

This page lists the errors Orbit prints when it loads `config.toml`, says how to fix each, and explains how unknown and deprecated keys behave, for an operator whose config fails to load or warns.

Config is parsed at startup, and invalid entries fail loudly.

**On this page**

- [Fix a load error](#fix-a-load-error)
- [Unknown keys and tables](#unknown-keys-and-tables)
- [Remove unknown and retired keys with doctor](#remove-unknown-and-retired-keys-with-doctor)
- [When the repair refuses](#when-the-repair-refuses)
- [Deprecated keys](#deprecated-keys)
- [Keys that are no longer retired](#keys-that-are-no-longer-retired)

## Fix a load error

| Message | Fix |
|---|---|
| `crew '<x>' is not defined in [crews.*]` | Name a crew that exists |
| `[workflow].default_crew must be set when defining [crews.*]` | Set `default_crew`, or define an `opus` crew |
| `[crews.<name>].<field> must not be empty` | Give the crew a `model` and `provider` |
| ``crew `<x>`, which is disabled ([crews.<x>] enabled = false)`` | Run `orbit config set crews.<x>.enabled true`, or select an enabled crew |
| `invalid type: string "…", expected a boolean` for `enabled` | Write `enabled = true` or `enabled = false`, unquoted |
| `execution.codex.sandbox has invalid value '<x>'` | Use `read-only`, `workspace-write` or `danger-full-access` |
| `operation.review_policy has invalid value '<x>'` | Use a supported legacy value or migrate to `[review]` |

A crew is a named provider and model; see [Crews and crew selection](06-crews.md).

## Unknown keys and tables

An unknown key or table warns and is ignored. Loading names the file and the unknown path, and suggests a nearby known key when one exists. It warns once per process for each file and path.

- An unknown table is reported once as a whole, including when empty.
- Known section headers such as `[runtime]` stay quiet.
- Unknown `[operation]` and `[review]` fields are included. Known values still undergo validation.
- Plugin-owned settings (`[plugins.<ns>]`), workspace plugin toggles and registered table-valued settings keep their own validation.

A `[routines]` table left over from an older release is one such table. It warns and `orbit doctor` lists it. `orbit doctor --fix-retired-config-keys` removes it.

## Remove unknown and retired keys with doctor

`orbit doctor` lists unknown paths alongside retired keys. `orbit doctor --fix-retired-config-keys` backs up each affected file. It then removes unknown keys or whole unknown tables, as well as compatibility keys.

Check the list before repairing a file shared with a newer binary. A setting unknown to this version may belong to that newer version. Known settings, plugin sections and unrelated comments are preserved.

### What the repair does with a deprecated key

A deprecated key is still loaded and warned on every load. `orbit config get` and `orbit config set` refuse it, except `machine.worker_containment`, which stays settable. Only that key's boolean value is deprecated. A later release makes deprecated keys errors.

The repair treats each deprecated key in one of three ways:

- It removes an ignored key directly.
- It rewrites a translated key into its replacement in the same file, then removes the old key. It writes only replacements that file does not already set.
- It keeps a deprecated boolean `machine.worker_containment` and rewrites its value in place as its mode.

Each edited file keeps an original backup. A second successful run writes nothing.

### Which keys are translated

| Deprecated key | The repair makes it |
|---|---|
| `operation.review_policy` (`before-pr` or `none`) and the review booleans | `review.timing` |
| `operation.review_minutes` | `review.minutes` |
| The old pool keys | Their `workflow.purpose_crews.*` replacements |
| The containment pair | `machine.worker_containment` as a mode |

A workspace file is rewritten against the global file beneath it. A workspace that stated one review half gets the mode it already resolved to. Explicit modern values in that file win, which preserves global and workspace precedence.

### Which keys are removed untranslated

The fixed validation-environment switches have no replacement mode, so the repair does not translate them. It removes them as unknown settings:

- `workflow.validation_env.login_shell`
- `workflow.validation_env.interactive`
- `workflow.validation_env.shell_probe`
- `workflow.validation_env.path_mode`
- `workflow.validation_env.cargo_incremental`

The behaviour they once selected is now fixed: the login-shell probe, the PATH prefix and `CARGO_INCREMENTAL=0` for bound host validation.

## When the repair refuses

### A file contains `review_policy = "after-landing"`

If **either file** contains it, even if another layer masks it, the repair refuses. It refuses before changing or backing up either config.

1. Choose the intended consumer state with `orbit auto-task toggle delivery-code-review on` or `off`.
2. Set `review.timing` and `review.minutes` explicitly as needed.
3. Remove the legacy policy manually.
4. Rerun the repair.

Toggling the consumer alone does not make the legacy key safe for automatic removal.

### Removing keys would leave only `[plugin_enablement]`

The repair also refuses, before any write, when removing a workspace file's retired keys would leave it holding only `[plugin_enablement]`. Such a file no longer overrides `execution.codex.approval_policy`, `execution.codex.sandbox` or `execution.env.pass`. They would start inheriting from the global file.

1. Set those keys explicitly in the workspace file with `orbit config set <key> <value>`.
2. Rerun the repair.

## Deprecated keys

These keys still load, warn and translate, or are ignored.

| Deprecated | Translation |
|---|---|
| `workflow.system_crew` | Ignored. System work draws from `workflow.<tier>_complexity_crews` ([old pool keys](21-crew-details.md#old-pool-keys)). Delete the key and set those pools |
| `operation.review_policy` | `before-pr` sets `review.timing = "before_pr"`. See [the review policy values](#the-review-policy-values) |
| `operation.review_minutes` | Becomes `review.minutes`, now one candidate's review limit rather than a lineage total |
| `operation.review_crew` | Becomes `workflow.purpose_crews.review`, the same crew or pool |
| `workflow.final_recovery_crews` | Becomes `workflow.purpose_crews.final_recovery`, the same pool |
| `workflow.purpose_crews.ci_failure_sweep`, `dependabot`, `merged_head_repair` | Become `workflow.purpose_crews.sweep_tasks`. Load fails while one file sets them to different pools |
| `review.before_pr`, `review.before_landing` | Become `review.timing`: `before_pr`, `before_landing` or `off`. Both on fails load |
| `machine.worker_containment_strict` | Becomes `machine.worker_containment`. See [the containment keys](#the-containment-keys). The key is removed |
| `machine.worker_containment = true` or `false` (boolean) | Not removed. Rewritten in place. See [the containment keys](#the-containment-keys). The key stays settable |
| `workflow.crew_performance_types` | Becomes `workflow.task_types`, the same ordered entries. Recognised until 2026-12-07 |
| `crew_memory.enabled` | Ignored, because crew memory was retired. Remove the key |
| `[workflow.agent_corpus]` | Loads with a warning. See [the deprecated corpus table](03-workflow.md#deprecated-workflowagent_corpus) |

The date for `workflow.crew_performance_types` has passed, but the code still translates the key.

### The review policy values

- `before-pr` sets `review.timing = "before_pr"`.
- `after-landing` and `none` turn neither timing on. After-landing review is the `delivery-code-review` auto-task's own `enabled` flag, set with `orbit auto-task toggle delivery-code-review on|off`.
- A `[review]` table in the same file wins.

### The containment keys

- `machine.worker_containment_strict = true` becomes `strict`. It is refused beside a `false` boolean. `false` keeps the boolean's mode.
- A boolean `machine.worker_containment` is rewritten in place to `warn` (`true`) or `off` (`false`). It becomes `strict` when `worker_containment_strict = true` is also set.

## Keys that are no longer retired

**No key is retired at this release.** A key whose window has closed is an ordinary unknown setting, not a retired one. `execution.env.inherit` is one, because inheritance is fixed off.

A `config.toml` that still sets such a key loads with the unknown-key warning. `orbit config get` and `set` report an unknown key. `orbit doctor --fix-retired-config-keys` removes it.

These keys are ordinary unknown settings too. The feature was removed or its value fixed, so delete them:

- The fixed tuning keys under `pr`, `commit`, `workflow`, `machine`, `execution`, `experiments`, `retention`, `automation`, `ci_failure`, `jobs`, `security_alert_sweep` and `worktree`.
- The `[notice]`, `[lease]`, `[assistance]` and `[attention]` tables.
- The browser-session keys: `[machine.web_terminal]` and `[machine.web_session]`.
- The `[visual_review]`, `[ux_rules]` and `[review.selective_before_landing]` tables, and `review.verify_findings`.
- The `[workflow.crew_ladder]`, `[workflow.regression_risk]` and `[workflow.explore_brief]` tables, the `workflow.explore.*` keys, and `workflow.crew_performance` with its `_strength`, `_cap` and `_window_days` keys.
- The `visual_review` and `explorer` purpose pools under `workflow.purpose_crews`.
- The `publication.routine_*` keys and the `[runtime]` log keys.
- The `resident.evolution.*` keys: `min_occurrences`, `min_distinct_cycles`, `min_distinct_mandates`, `min_cost_minutes`, `max_proposals`, `window_days` and `decline_suppress_days`. The evolution ledger, `orbit evolution` and the `orbit.evolution.*` tools were removed.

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
- [When load or repair refuses](#when-load-or-repair-refuses)
- [Removed keys](#removed-keys)
- [Deprecated keys](#deprecated-keys)
- [Keys that are no longer retired](#keys-that-are-no-longer-retired)

## Fix a load error

| Message | Fix |
|---|---|
| `crew '<x>' is not defined in [crews.*]` | Choose a crew from the diagnostic's defined crews, or inspect `[crews.*]` in the global and workspace config files |
| `[workflow].default_crew must be set when defining [crews.*]` | Set `default_crew`, or define an `opus` crew |
| `[crews.<name>].<field> must not be empty` | Give the crew a `model` and `provider` |
| ``crew `<x>`, which is disabled ([crews.<x>] enabled = false)`` | Run `orbit config set crews.<x>.enabled true`, or select an enabled crew |
| `invalid type: string "…", expected a boolean` for `enabled` | Write `enabled = true` or `enabled = false`, unquoted |
| `execution.codex.sandbox has invalid value '<x>'` | Use `read-only`, `workspace-write` or `danger-full-access` |
| `review.timing has invalid value '<x>'; expected one of: off, before_pr, before_landing, none, before-pr, before-landing, after_landing, after-landing` | Use `off`, `before_landing`, or deprecated `before_pr` (older aliases `none`, `after_landing`, `after-landing`, `before-pr`, and `before-landing` also parse on load) |

A crew is a named provider and model; see [Crews and crew selection](06-crews.md).

## Unknown keys and tables

An unknown key or table warns and is ignored. Loading names the file and the unknown path, and suggests a nearby known key when one exists. It warns once per process for each file and path.

- An unknown table is reported once as a whole, including when empty.
- Known section headers such as `[workflow]` stay quiet.
- Unknown fields under a known section such as `[review]` are reported one by one. Known values still undergo validation.
- `[runtime]` and `[operation]` hold no known settings, so each is reported as an unknown table.
- Plugin-owned settings (`[plugins.<ns>]`), workspace plugin toggles and registered table-valued settings keep their own validation.

A `[routines]` table left over from an older release is one such table. It warns and `orbit doctor` lists it. `orbit doctor --fix-retired-config-keys` removes it.

## Remove unknown and retired keys with doctor

`orbit doctor` lists unknown paths alongside retired keys. `orbit doctor --fix-retired-config-keys` backs up each affected file. It then removes unknown keys or whole unknown tables, as well as compatibility keys.

Check the list before repairing a file shared with a newer binary. A setting unknown to this version may belong to that newer version. Known settings, plugin sections and unrelated comments are preserved.

### What the repair does with unknown and retired keys

[Deprecated keys](#deprecated-keys) are still read, with a warning. The [removed keys](#removed-keys) are ignored with a warning. `orbit doctor --fix-retired-config-keys` removes removed keys and unknown keys (including inert `crews.*.backend = "cli"`, empty `[runtime]`/`[operation]` tables, and fixed `workflow.validation_env.*` switches). It writes values in two cases: the exact shared paths in [`[[workflow.lock_modes]]`](#a-file-contains-workflowlock_modes) move to `workflow.unlocked_context_paths`, and global [`[acts]` settings](13-operations.md#configure-operator-acts) that still apply move to `[decision]`.

Each edited file keeps an original backup. A second successful run writes nothing.

### Which keys are removed untranslated

The fixed validation-environment switches have no replacement mode, so the repair does not translate them. It removes them as unknown settings:

- `workflow.validation_env.login_shell`
- `workflow.validation_env.interactive`
- `workflow.validation_env.shell_probe`
- `workflow.validation_env.path_mode`
- `workflow.validation_env.cargo_incremental`

The behaviour they once selected is now fixed: the login-shell probe, the PATH prefix and `CARGO_INCREMENTAL=0` for bound host validation.

## When load or repair refuses

### Retired strict containment or enabled review-gate keys

Config load and `orbit doctor --fix-retired-config-keys` both refuse (per layer, before any backup or write) when a file still sets:

- Boolean `machine.worker_containment` (`true`/`false`): set `machine.worker_containment = "off"`, `"warn"`, or `"strict"` explicitly.
- `operation.review_policy = "before-pr"` (or `"before_pr"`) or `review.before_pr = true` without `review.timing = "before_landing"` (recommended) or `"before_pr"` in the same file.
- `review.before_landing = true` without `review.timing = "before_landing"` in the same file.

`orbit doctor --fix-retired-config-keys` also refuses blind deletion of `machine.worker_containment_strict = true` unless `machine.worker_containment = "strict"` is explicitly set in the same file (config load retains read-time compatibility for `machine.worker_containment_strict` with a deprecation warning).

Set the canonical key explicitly in that file first, then remove the retired key (or rerun `orbit doctor --fix-retired-config-keys`).

### A file contains `review_policy = "after-landing"`

If **either file** contains it, even if another layer masks it, the repair refuses. It refuses before changing or backing up either config.

1. Choose the intended consumer state with `orbit auto-task enable delivery-code-review` or `orbit auto-task disable delivery-code-review`.
2. Set `review.timing` and `review.minutes` explicitly as needed.
3. Remove the legacy policy manually.
4. Rerun the repair.

Toggling the consumer alone does not make the legacy key safe for automatic removal.

### A file contains `[[workflow.lock_modes]]`

The repair moves `shared` entries that name exact paths to `workflow.unlocked_context_paths`. It refuses any other table that shares paths, and changes no file. See [which ones and what to do](22-workflow-concurrency.md#move-workflowlock_modes-to-unlocked-paths).

### Removing keys would leave only `[plugin_enablement]`

The repair also refuses, before any write, when removing a workspace file's retired keys would leave it holding only `[plugin_enablement]`. Such a file no longer overrides `execution.codex.approval_policy`, `execution.codex.sandbox` or `execution.env.pass`. They would start inheriting from the global file.

1. Set those keys explicitly in the workspace file with `orbit config set <key> <value>`.
2. Rerun the repair.

### `tasks.id_start` cannot be saved

The repair refuses, before any write to a config file, when it cannot save the `tasks.id_start` floor in the task registry or the value is not a whole number from 0 to 4294967295. It also refuses on a machine that has no identity and has issued no task IDs, because saving a floor would fix the task prefix; run `orbit init` there first.

1. Fix the reported registry error, or delete an invalid value manually. If this machine needs a floor, run `orbit init --task-id-start <N>`.
2. Rerun the repair.

## Removed keys

These keys load with a removed-key warning and have no effect. `orbit config get` and `set` refuse them with the note below, and `orbit doctor --fix-retired-config-keys` deletes them. A later release treats them as ordinary unknown settings.

| Key | Fixed behavior |
|---|---|
| `machine.github_quota.agent_reserve_percent`, `.background_reserve_percent`, `.delivery_reserve_percent`, `.refresh_interval_seconds` | 20%, 10% and 2% reserves, refreshed at most every 60 seconds. See [host GitHub API quota](02-machine.md#reserve-host-github-api-quota) |
| `machine.script_timeout_max_seconds`, `machine.script_scratch_max_bytes` | 3600 seconds and 1 GiB. See [cap sandboxed scripts](02-machine.md#cap-sandboxed-scripts) |
| `workflow.ci_infrastructure_retry.max_attempts`, `.backoff_seconds` | 3 reruns per PR head, with a delay that starts at 60 seconds and doubles. `handoff_steps` in the same table stays. See [retry budget and backoff](13-operations.md#retry-budget-and-backoff) |
| `workflow.ci_sweep_resolution_runs` | 2 consecutive passing base runs |
| `workflow.final_recovery_wait_hours` | 24 hours |
| `decision_channel.notice_after` | 60 minutes; `"off"` has no replacement |
| `workflow.lock_modes` | Every path locks unless `workflow.unlocked_context_paths` or `workflow.generated_paths` lists it. The repair moves `shared` paths there or refuses. See [moving lock modes](22-workflow-concurrency.md#move-workflowlock_modes-to-unlocked-paths) |
| `pr.publish_held_task_text` | Never published. See [keep a held task's text off the pull request](12-delivery.md#keep-a-held-tasks-text-off-the-pull-request) |
| `tasks.id_start` | No fixed value: the task registry keeps the floor. Opening Orbit no longer applies the key, so new tasks may take lower numbers until you run the repair on that machine. It saves the floor before it deletes the key, and never lowers the next number. Do not delete the key by hand first. To set a new floor, run `orbit init --task-id-start <N>`. See [task ID floor](13-operations.md#task-id-floor) |

## Deprecated keys

`machine.worker_containment_strict` remains deprecated and translated on load with a deprecation warning (`true` sets `machine.worker_containment = "strict"` and `false` sets `"warn"` when `machine.worker_containment` is unset; an explicit string mode wins; non-boolean values fail closed; `orbit config get`/`set` refuse it; `orbit doctor --fix-retired-config-keys` refuses blind deletion of `true` unless `machine.worker_containment = "strict"` is set in the same file).

The `[acts]` table is also deprecated and read for one release; see [configure operator acts](13-operations.md#configure-operator-acts).

All other earlier compatibility shims (`workflow.system_crew`, `operation.review_policy`, `operation.review_minutes`, `operation.review_crew`, `workflow.final_recovery_crews`, `workflow.purpose_crews.{ci_failure_sweep,dependabot,merged_head_repair}`, `review.before_pr`, `review.before_landing`, boolean `machine.worker_containment`, `[workflow.agent_corpus]`, `[consensus]`, `[runtime] backend`, `crews.*.backend`, and the retired backend environment override) have been removed.

Disabled or already-migrated retired keys are ordinary unknown settings, while boolean `machine.worker_containment`, unmigrated enabled review-gate keys (`operation.review_policy = "before-pr"` or `"before_pr"`, `review.before_pr = true`, `review.before_landing = true`), and `agent-invoke` in `machine.mcp.toolsets` fail closed on load. `orbit doctor --fix-retired-config-keys` removes inert `crews.*.backend = "cli"`, empty `[runtime]`/`[operation]` tables, and other safe unknown keys.

Note: `orbit doctor --fix-retired-config-keys` still refuses automatically removing `operation.review_policy = "after-landing"` so the operator chooses `orbit auto-task enable|disable delivery-code-review` explicitly first.

## Keys that are no longer retired

A key whose window has closed is an ordinary unknown setting, not a retired one. `execution.env.inherit` is one, because inheritance is fixed off.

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

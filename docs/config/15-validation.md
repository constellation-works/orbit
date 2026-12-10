---
type: context
summary: "Common config load errors and how to fix each one."
created_date: 2026-11-27
---

# Validation and errors

Config is parsed at startup, and invalid entries fail loud. Common errors:

| Message | Fix |
|---|---|
| `crew '<x>' is not defined in [crews.*]` | Name a crew that exists. |
| `[workflow].default_crew must be set when defining [crews.*]` | Set `default_crew`, or define an `opus` crew. |
| `[crews.<name>].<field> must not be empty` | Give the crew a `model` and `provider`. |
| ``crew `<x>`, which is disabled ([crews.<x>] enabled = false)`` | `orbit config set crews.<x>.enabled true`, or select an enabled crew. |
| `invalid type: string "…", expected a boolean` for `enabled` | Write `enabled = true` or `enabled = false`, unquoted. |
| `execution.codex.sandbox has invalid value '<x>'` | Use `read-only`, `workspace-write` or `danger-full-access`. |
| `operation.review_policy has invalid value '<x>'` | Use a supported legacy value or migrate to `[review]`. |

**Unknown keys and tables warn and are ignored.** Loading names the file and unknown path, suggests a nearby known key when available, and warns once per process for each file and path. An unknown table is reported once as a whole, including when empty; known section headers such as `[runtime]` stay quiet. This includes unknown `[operation]` and `[review]` fields; known values still undergo validation. Plugin-owned settings (`[plugins.<ns>]`), workspace plugin toggles and registered table-valued settings retain their own validation. A `[routines]` table left over from an older release is one such table: it warns, `orbit doctor` lists it, and `orbit doctor --fix-retired-config-keys` removes it.

`orbit doctor` lists unknown paths alongside retired keys. `orbit doctor --fix-retired-config-keys` backs up each affected file, then removes unknown keys or whole unknown tables as well as compatibility keys. Check the list before repairing a file shared with a newer binary: a setting unknown to this version may belong to that newer version. Known settings, plugin sections and unrelated comments are preserved.

**No key is retired at this release.** A key whose window has closed is an ordinary unknown setting, not a retired one: `execution.env.inherit` (inheritance is fixed off) is one, as are the keys in the last paragraph of this page.

**Deprecated keys warn and are translated or ignored.** Still loaded, warned on every load, and refused by `orbit config get`/`set` (except `machine.worker_containment`, which stays settable; only its boolean value is deprecated); a later release makes them errors. `orbit doctor --fix-retired-config-keys` removes ignored keys directly. It rewrites each translated key into its replacement in the same file before removing the old keys, writing only replacements that file does not already set: `operation.review_policy` (`before-pr` or `none`) and the review booleans become `review.timing`, `operation.review_minutes` becomes `review.minutes`, the old pool keys become their `workflow.purpose_crews.*` replacements, and the containment pair becomes its mode. The fixed validation-environment switches (`workflow.validation_env.login_shell`, `interactive`, `shell_probe`, `path_mode` and `cargo_incremental`) have no replacement mode, so the repair does not translate them: it removes them as unknown settings, because the behaviour they once selected (the login-shell probe, the PATH prefix and `CARGO_INCREMENTAL=0` for bound host validation) is fixed. A deprecated boolean `machine.worker_containment` is the exception to removal: the repair rewrites its value in place as its mode and keeps the key. A workspace file is rewritten against the global file beneath it, so a workspace that stated one review half gets the mode it already resolved to. Explicit modern values in that file win, preserving global/workspace precedence. Each edited file keeps an original backup; a second successful run writes nothing.

If **either file** contains `review_policy = "after-landing"`, even if another layer masks it, the repair refuses before changing or backing up either config. First choose the intended consumer state with `orbit auto-task toggle delivery-code-review on` or `off`. Set `review.timing` and `review.minutes` explicitly as needed, then remove the legacy policy manually and rerun the repair. Toggling the consumer alone does not make the legacy key safe for automatic removal.

The repair also refuses, before any write, when removing a workspace file's retired keys would leave it holding only `[plugin_enablement]`. Such a file no longer overrides `execution.codex.approval_policy`, `execution.codex.sandbox` or `execution.env.pass`, so they would start inheriting from the global file. Set those keys explicitly in the workspace file (`orbit config set <key> <value>`), then rerun the repair.

| Deprecated | Translation |
|---|---|
| `workflow.system_crew` | Ignored: system work draws from `workflow.<tier>_complexity_crews` ([system work](06-crews.md#system-work-draws-from-the-complexity-pools)). Delete the key and set those pools. |
| `operation.review_policy` | `before-pr` sets `review.timing = "before_pr"`. `after-landing` and `none` turn neither on: after-landing review is the `delivery-code-review` auto-task's own `enabled` flag (`orbit auto-task toggle delivery-code-review on|off`). A `[review]` table in the same file wins. |
| `operation.review_minutes` | Becomes `review.minutes`, now one candidate's review limit rather than a lineage total. |
| `operation.review_crew` | Becomes `workflow.purpose_crews.review`, the same crew or pool. |
| `workflow.final_recovery_crews` | Becomes `workflow.purpose_crews.final_recovery`, the same pool. |
| `workflow.purpose_crews.ci_failure_sweep`, `dependabot`, `merged_head_repair` | Become `workflow.purpose_crews.sweep_tasks`. Load fails while one file sets them to different pools. |
| `review.before_pr`, `review.before_landing` | Become `review.timing`: `before_pr`, `before_landing` or `off`. Both on fails load. |
| `machine.worker_containment_strict` | Becomes `machine.worker_containment`: `true` is `strict` (refused beside a `false` boolean), and `false` keeps the boolean's mode. The key is removed. |
| `machine.worker_containment = true`/`false` (boolean) | Not removed: rewritten in place to `warn` (`true`) or `off` (`false`), or `strict` when `worker_containment_strict = true` is also set. The key stays settable. |
| `workflow.crew_performance_types` | Becomes `workflow.task_types`, the same ordered entries. Recognised until 2026-12-07. |

Keys retired earlier, such as the fixed tuning keys, the `[notice]`, `[lease]` and `[assistance]` tables and the browser-session keys, are ordinary unknown settings: a `config.toml` that still sets one loads with the unknown-key warning, `orbit config get`/`set` report an unknown key, and `orbit doctor --fix-retired-config-keys` removes it.

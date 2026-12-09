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

**Retired keys warn and are ignored.** Delete them; `orbit config get`/`set` reject them with migration notes. `orbit doctor` lists each one with the file that still sets it, and `orbit doctor --fix-retired-config-keys` backs up that file and removes those keys, preserving translated review settings as described below.

| Retired | Note |
|---|---|
| `execution.env.inherit` | Inheritance is fixed off. |

**Deprecated keys warn and are translated or ignored.** Still loaded, warned on every load, and refused by `orbit config get`/`set` (except `machine.worker_containment`, which stays settable; only its boolean value is deprecated); a later release makes them errors. `orbit doctor --fix-retired-config-keys` removes ignored keys directly. It rewrites each translated key into its replacement in the same file before removing the old keys, writing only replacements that file does not already set: `operation.review_policy` (`before-pr` or `none`) and the review booleans become `review.timing`, `operation.review_minutes` becomes `review.minutes`, the old pool keys become their `workflow.purpose_crews.*` replacements, and the containment and shell-probe pairs become their modes. A deprecated boolean `machine.worker_containment` is the exception to removal: the repair rewrites its value in place as its mode and keeps the key. A workspace file is rewritten against the global file beneath it, so a workspace that stated one review or shell-probe half gets the mode it already resolved to. Explicit modern values in that file win, preserving global/workspace precedence. Each edited file keeps an original backup; a second successful run writes nothing.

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
| `workflow.validation_env.login_shell`, `interactive` | Ignored: required validation always probes the interactive login shell, falling back to a login shell. Delete the keys. Recognised until 2026-12-08. |
| `workflow.crew_performance_types` | Becomes `workflow.task_types`, the same ordered entries. Recognised until 2026-12-07. |
| `machine.web_terminal.enabled`, `machine.web_session.ttl` | Ignored: dashboard browser sessions and `orbit web open` were removed [ORB-22808]. The dashboard opens its plain URL, and operator capability still comes from `orbit web serve --operator`. Delete the `[machine.web_terminal]` and `[machine.web_session]` tables. Recognised until 2026-12-08; after that they are unknown keys. |
| `publication.routine_attachments`, `publication.routine_allow_unscanned_attachments` | Ignored: the scheduled task-publication routine always omits attachments [ORB-22808], the former `omit` default. Publish attachments by hand with `orbit task publication publish --attachments`. Delete the keys. Recognised until 2026-12-08; after that they are unknown keys. |
| `review.selective_before_landing.mode`, `risk_threshold`, `paths`, `unknown_risk` | Ignored: selective before-landing review was removed [ORB-22808], so no candidate is selected for review by risk or changed paths (the former `off` mode). Review before landing with `review.timing = "before_landing"` or `review.before_landing_hosts`. Runs, claims and handoffs recorded with a selective policy or receipt still load; the legacy fields are ignored. A stored claim that captured only that policy (both timing flags false, with the legacy review contract still present) is not a review requirement, so its pull-request handoff is accepted without review evidence. A claim that captured before-PR or before-landing review still requires that evidence. Delete the `[review.selective_before_landing]` table. Recognised until 2026-12-08; after that they are unknown keys. |
| `assistance` | Ignored: decision assistance was removed [ORB-22808]: its model service, the task-quality, delivery-quality and precedent-decision consumers, precedent retrieval and `orbit decision assist`. Nothing calls the OpenAI Decisions endpoint. Delete the global `[assistance]` table. Recognised until 2026-12-08; after that it is an unknown key. |
| `notice.default_expiry_hours.*`, `max_expiry_hours.*`, `max_title_chars`, `max_body_bytes`, `max_evidence`, `max_open_per_workspace`, `max_open_global_per_owner`, `max_open_per_agent_task`, `agent_posts_per_task_per_day`, `orchestrator_posts_per_hour`, `retention_days`, `agent_posting`, `brief_delivery`, `brief_max_items`, `brief_body_chars`, `brief_read_timeout_ms` | Ignored: fleet notice limits are fixed at the former defaults ([fleet notices](13-operations.md#fleet-notices--fixed-limits)); agent posting and brief delivery stay on. Delete the `[notice]` table. Recognised until 2026-12-08; after that they are unknown keys. |
| `pr.close_on_terminal`, `draft`, `freshness_section`, `orchestration_trailer`, `screenshot_section`, `signature`; `commit.orchestrated_by_trailer`, `regression_trailers` | Ignored [ORB-22808]: delivery always closes a task's open Orbit PRs when it ends, opens PRs ready for review (a draft only for a required-section gap), adds the Screenshots table for `ui`-tagged tasks, the Branch Freshness section, the model signature and the `Orchestrated-By` line, and adds the `Orchestrated-By` and regression trailers to commits. Delete the keys. Recognised until 2026-12-08. |
| `workflow.admission_affinity`, `auto_effort.explore_share`, `provider_limit_max_used_pct`, `usage_pressure_cap`, `usage_pressure_strength` | Ignored [ORB-22808]: admission affinity is fixed at `band`, the `@auto` exploration share at `0.1`, the provider-limit threshold at 90% (`workflow.provider_limit_overrides` still sets it per provider or crew), and the usage-pressure cap and strength at 8 and 1 (`workflow.crew_selection` still chooses the draw). Delete the keys. Recognised until 2026-12-08. |
| `workflow.resource_throttle.cpu_light_leaves`, `io_full_high_percent`, `io_full_resume_percent` | Ignored [ORB-22808]: the throttle keeps 2 CPU-light leaves under CPU-only pressure and throttles on Linux disk I/O stalls at 20%, resuming below 10%. Delete the keys. Recognised until 2026-12-08. |
| `workflow.validation_env.shell_probe`, `path_mode`, `cargo_incremental` | Ignored [ORB-22808]: required validation always probes the interactive login shell (falling back to a login shell), prepends `workflow.validation_env.path` to the resolved PATH, and sets `CARGO_INCREMENTAL=0` for bound host validation. Delete the keys. Recognised until 2026-12-08. |
| `attention.cursor_ttl_hours`, `run_window_hours`, `run_stuck_after_minutes`, `ci_cache_seconds`, `source_timeout_seconds`, `fanout_budget_seconds`, `per_workspace_item_cap`, `age_bump_hours` | Ignored [ORB-22808]: the attention feed's bounds are fixed at their former defaults: 24-hour cursors, a 48-hour failed-run window, runs stuck after 120 minutes, a 60-second CI cache, 10-second source reads, a 20-second cross-host budget, 200 candidates per workspace and severity steps at 24 and 72 hours. Delete the `[attention]` table. Recognised until 2026-12-08. |
| `automation.stall_window_minutes`, `ci_failure.operator_suppression_hours`, `jobs.failure_streak_warn`, `security_alert_sweep.min_severity`, `worktree.parked_reclaim_after_hours` | Ignored [ORB-22808]: fixed at 60 minutes, 6 hours, 5 failed runs, `moderate` and 336 hours. A security sweep run's `min_severity` input still overrides its floor. Delete the keys. Recognised until 2026-12-08. |
| `execution.agent_stall_minutes`, `execution.proc_spawn_max_timeout_minutes` | Ignored [ORB-22808]: fixed at 30 and 45 minutes. Delete the keys. Recognised until 2026-12-08. |
| `experiments.max_running`, `experiments.min_delivered_rate` | Ignored [ORB-22808]: fixed at 3 running experiments and a 0.9 delivered rate. Delete the keys. Recognised until 2026-12-08. |
| `machine.application_consent_max_days` | Ignored: application consent was removed. Global only. Delete the key. Recognised until 2026-12-08. |
| `machine.host_shutdown_hold_minutes` | Ignored [ORB-22808]: fixed at 180 minutes. Global only. Delete the key. Recognised until 2026-12-08. |
| `machine.auto_concurrency.admit_memory_percent`, `profile_window`, `horizon_cap_minutes`, `head_max_wait_minutes`, `head_stuck_passes` | Ignored [ORB-22808]: fixed at 75%, 50 deliveries, 120 minutes, 30 minutes and 20 passes. `mode`, `admit_cpu_percent` and `min_profile_deliveries` stay settable. Delete the keys. Recognised until 2026-12-08. |
| `resident.evolution.window_days`, `decline_suppress_days` | Ignored [ORB-22808]: the evolution ledger was removed. Delete the keys. Recognised until 2026-12-08. |
| `retention.journal_days`, `retention.store_warn_bytes` | Ignored [ORB-22808]: fixed at 14 days and 1 GiB. `retention.audit_days` and `runs_days` stay settable. Delete the keys. Recognised until 2026-12-08. |
| `runtime.log_retention_days`, `log_max_total_mb`, `log_max_file_mb` | Ignored [ORB-22808]: the operational log keeps archives 7 days within 500 MiB and rolls past 100 MiB. Delete the `[runtime]` table. Recognised until 2026-12-08. |

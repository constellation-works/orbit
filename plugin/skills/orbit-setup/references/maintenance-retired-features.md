# Maintenance: retired features and their keys

## Contents

- [Retired features and their keys](#retired-features-and-their-keys)
- [Renamed commands](#renamed-commands)
- [Workspace-agent corpus](#workspace-agent-corpus)
- [Retired seeded routines](#retired-seeded-routines)
- [Retired activity backends](#retired-activity-backends)

## Retired features and their keys

A removed feature can leave configuration keys or an MCP toolset name behind; a
removed command simply stops existing. Leftover unknown config keys still load
with a warning and are ignored, whereas the retired `agent-invoke` MCP toolset
name is refused in `machine.mcp.toolsets` and `--toolset`. Delete each
leftover, then verify the load is clean.

Renamed or moved keys have been purged; the retired-key [guide
below](maintenance-deprecated-keys.md#retired-compatibility-keys)
covers what was removed and how to clean up old config files.

| Removed feature | Leftovers to delete | Replacement | Recognized until |
|---|---|---|---|
| Explorer and agent invocation | `[workflow.explore]` table; `workflow.purpose_crews.explorer`; `agent-invoke` in `machine.mcp.toolsets` and any `--toolset`. `orbit run agent` and the `orbit.agent.invoke` tool are gone; stored runs and experiment readouts stay readable. | None in Orbit: use task workflows or a provider CLI. | 2026-12-07 (window closed; now an unknown key) for the config keys; `agent-invoke` is refused in `machine.mcp.toolsets` and `--toolset` |
| Crew ladder | `[workflow.crew_ladder]` table. `orbit agents ladder` is gone. | Route each tier with `workflow.<tier>_complexity_crews`; compare crews with [experiments](configuration-experiments.md#experiments). | 2026-12-07 (window closed; now an unknown key) |
| Regression-risk prompt marks | `[workflow.regression_risk]` table, including `record_sites` | None. Task riskiness scores use fixed defaults: a 30-day window, at least 5 done tasks. | 2026-12-07 (window closed; now an unknown key) |
| Pilot explore brief | `[workflow.explore_brief]` table | None. Existing `explore-brief.json` artifacts stay readable. | 2026-12-07 (window closed; now an unknown key) |
| Visual review | `[visual_review]` table; `workflow.purpose_crews.visual_review`. `orbit visual` and the `orbit.visual.*` tools are gone. | None. `mocks/` and `visual/` are ordinary artifact names. | 2026-12-07 (window closed; now an unknown key) |
| Crew-performance weighting | `workflow.crew_performance`, `crew_performance_strength`, `crew_performance_cap`, `crew_performance_window_days` | None | 2026-12-07 (window closed; now an unknown key) |
| Old name of the task-type list | `workflow.crew_performance_types` | Rename its tables to `[[workflow.task_types]]`; the old name is no longer read. The repair deletes it. | 2026-12-07 (window closed; now an unknown key) |
| Evolution ledger and weekly pass | `resident.evolution.*` keys (`min_occurrences`, `min_distinct_cycles`, `min_distinct_mandates`, `min_cost_minutes`, `max_proposals`, `window_days`, `decline_suppress_days`). `orbit evolution` and the `orbit.evolution.*` tools are gone, and a checkpoint's `costs[]` is ignored. | None. Nothing records capability-gap costs or files evolution proposal tasks. The stored records were exported to a dated archive before the tables were dropped. | Window closed; now an unknown key |
| UX rules | `[ux_rules]` table | None. No routine or installed command runs the rules. | 2026-12-07 (window closed; now an unknown key) |
| Finding verification | `review.verify_findings` | None. The task pilot's `finding_invalid` result and an implementer's `finding-invalid.json` still reject an invalid finding. | 2026-12-07 (window closed; now an unknown key) |
| Agent scoreboard | `[scoring]` table (`scoring.enabled`) | None; nothing records scoreboard metrics. | 2026-11-12 (window closed; now an unknown key) |
| Dashboard browser sessions (old ticket mechanism) | `[machine.web_terminal]` and `[machine.web_session]` tables; `machine.web_terminal.enabled`, `machine.web_session.ttl`. The old browser-session `orbit web open` is gone. | The restored `orbit web open` enrols a browser on this host's `--operator` dashboard: it opens, or with `--no-open` prints, a single-use ticket URL valid five minutes. `orbit web connect` fetches that ticket from the remote host over SSH (skipped with `--no-operator`); opening the plain dashboard URL leaves writes unenrolled. | Window closed; now an unknown key |
| Routine publication attachments | `publication.routine_attachments`, `publication.routine_allow_unscanned_attachments` | None; the scheduled routine always omits attachments. Publish them by hand with `orbit task publication publish --attachments include`, plus `--allow-unscanned-attachments` when no sensitivity scanner is configured. | Window closed; now an unknown key |
| Selective before-landing review | `[review.selective_before_landing]` table; `review.selective_before_landing.mode`, `risk_threshold`, `paths`, `unknown_risk` | `review.timing = "before_landing"` or `review.before_landing_hosts`. | Window closed; now an unknown key |
| Decision assistance | Global `[assistance]` table. `orbit decision assist` is gone. | None. | Window closed; now an unknown key |
| Path leases | `[lease]` table / `lease.*` keys. `orbit lease` and the `orbit.lease.*` tools are gone. | None; path leases were removed. | Window closed; now an unknown key |
| Orchestrator scorecard | `orbit orchestrator`; `--role orchestrators` on `orbit agent scorecard` and `orbit agent show`; the orchestrator scorecard's MCP tool; the `/api/agents/orchestrators` endpoint; any link to the dashboard Orchestrators tab. | None. The Orchestrators tab is replaced by Rank, which ranks implementer models in the dashboard Rank view and at `GET /api/agents/rank`. Compare crews with [experiments](configuration-experiments.md#experiments). | No window stated; removed in 0.48.0. |
| MCP tool-family names | Per-action tool names such as `orbit_friction_add`, `orbit_friction_update`, `orbit_task_artifact_get` and `orbit_task_artifact_put` in scripts, prompts and MCP client allow-lists. Stored names in records migrate on upgrade. | The family tool with an `action` field: `orbit_friction` with `add` or `update`, `orbit_task_artifact` with `get` or `put`. See [tool surface](../../orbit/references/tool-surface-routing.md). | No window stated; removed in 0.48.0. |
| MCP task schema string forms | A bare string where `orbit_task_add`, `orbit_task_update` and `orbit_task_list` expect a list, such as `acceptance_criteria` or `context_files`. | A JSON array for each list field, such as `acceptance_criteria`, `context_files` and `relations`. | No window stated; removed in 0.48.0. |
| Per-call `model` input and task aliases | The `model` input on MCP task calls (no longer in the schema); the `agent` alias of `orbit_task_list`; the `context` alias on `orbit_task_add` and `orbit_task_update`. A sent `model` is still accepted as an unadvertised identity key; the session's own identity takes precedence. | Identity comes from the session's crew configuration or the MCP client's `clientInfo`, not the call. Use `context_files` for `context`. For `agent` on `orbit_task_list`, read field names with `orbit tool show orbit.task.list`. | No window stated; removed in 0.48.0. |
| Retired activity-backend repair | `orbit doctor --fix-retired-activity-backends` is gone. A schemaVersion 2 `agent_loop` activity file declaring scalar `spec.backend: http` or `spec.backend: auto` warns on `orbit doctor`, naming the file and value. | None; see [Retired activity backends](#retired-activity-backends). | No window stated; removed in 0.50.0. |
| Executor type `cli_command` | `spec.executor_type: cli_command` in an Executor definition. Verify the change with `orbit doctor providers` (a subcommand of `orbit doctor`): it lists each executor and fails on a definition that does not load. | `spec.executor_type: local_shell`, the deterministic action; `command`, `args`, `env` and `timeout_seconds` are unchanged. | Not recognized: a definition with this value fails to load until the value changes. |

### Renamed commands

These old command names still run the new command and warn on stderr. They go
away in the next release, so change scripts and scheduled jobs now.

| Old name | Use |
|---|---|
| `orbit job run` | `orbit run job` |
| `orbit routine init --install-clock` | `orbit clock install` |
| `orbit routine init` | `orbit clock install --dry-run` |
| `orbit clock pause` | `orbit clock disable` |
| `orbit experiment create`, `orbit experiment delete` | `orbit experiment add`, `orbit experiment remove` |
| `orbit auto-task delete` | `orbit auto-task remove` |
| `orbit auto-task toggle <name> on`, `orbit auto-task toggle <name> off` | `orbit auto-task enable <name>`, `orbit auto-task disable <name>` |
| `orbit agents` | `orbit agent` |
| `orbit log tail` | `orbit log` |

### Workspace-agent corpus

The workspace-agent corpus runtime is removed. Activity prompts no longer
receive corpus guidance, corpus entries are no longer appended automatically,
and `orbit decision consolidate` is gone. `[workflow.agent_corpus]` is now an
ordinary unknown table: config load warns about it as unknown and ignores it,
and newly prepared task-pilot audits always receive an unset mapping
(`{"set": false}`).

There is no replacement for the removed runtime. See [deprecated-key
cleanup](maintenance-deprecated-keys.md#deprecated-workflowagent_corpus) for
removal and verification steps.

### Retired seeded routines

These retired templates let Orbit recognize routines it seeded earlier.
`orbit workspace sync` retires an unchanged seeded copy and preserves
operator-authored routines; where noted, the retained template is what lets
Orbit tell the two apart.

| Retired routine | Replacement or current behavior | `orbit workspace sync` effect |
|---|---|---|
| `auto_task_scheduler` | Each clock tick evaluates auto-task definitions directly; this routine has no job to fire. | Retires the unchanged seeded copy; the retained template distinguishes it from an operator-authored routine. |
| `blocked_task_triage` | Replaced the retired `blocked-task-triage` auto-task. Final recovery handles blocked tasks; `escalation_triage_pipeline` remains for pilot-warning triage via the dashboard's Triage action or `orbit run job escalation_triage_pipeline`. | Retires the unchanged seeded routine, separately from the predecessor auto-task; does not enable it. |
| `crew_memory_dream` | The dreaming job and activity have been retired. | Sync retires the unchanged seeded routine. Retarget or delete custom schedules for this job. |
| `crew_performance_refresh` | This hourly snapshot routine and crew-performance weighting were removed. Route by task type with `workflow.type_complexity_crews`. | Retires the unchanged seeded copy. |
| `evolution_pass` | Weekly proposal routine removed along with the evolution ledger. | Retires the unchanged seeded copy. |
| `finding_verification` | Removed; the task pilot's `finding_invalid` result and an implementer's `finding-invalid.json` still reject an invalid finding. | Retires the unchanged seeded copy. |
| `pilot_warning_triage` | Retired through its `pilot_warnings_held` state trigger; use the dashboard's Triage action for a task held on pilot warnings. | Retires the unchanged seeded copy; the pipeline remains for dashboard triage. |
| `ship_sweep` | Gone. Dispatch with `orbit run auto` drains or ship on demand with `orbit run ship`; no job to fire. | Retires the unchanged seeded copy; the retained template distinguishes it from an operator-authored routine. |
| `task_triage` | Terminal failed-run triage is gone: failed runs park tasks in `blocked` with the failure attached. The final-recovery backstop (`blocked_task_recovery_pipeline`, see [built-in final recovery](automation-built-in.md#built-in-final-recovery-of-blocked-tasks)) acts once on each eligible block, including one from a failed run outside a delivery pipeline. A `requeue` on a block with no published candidate returns the task to `backlog` without an operator only when the recovery guards permit; the shared bound of two requeues, resumes and CI reruns per 24 hours applies, and an exhausted budget escalates further requeues. An in-pipeline CI rerun under the publishing run's own `run_id`, or the backstop's recheck (inherited base-red checks now green on the pull request's recorded head, or a cleared infrastructure block), can also return it to `backlog` without an operator. When the failed run published a candidate, the backstop escalates both `requeue` and `rerun_ci`, because a separate recovery run cannot preserve another run's published candidate. The 72-hour age limit, a post-block touch by someone outside automation, and a field-only edit with no recorded actor restrict agent dispatch only, not the deterministic recheck. A manual re-backlog is a separate, deliberate human transition. | Retires the unchanged seeded copy; the retained template distinguishes it from an operator-authored routine. |
| `ux-rules` | Routine and installed command removed; nothing runs UX rules on a schedule. | Retires the unchanged seeded copy. |

A routine you wrote targeting one of the three removed jobs
(`finding_verification_pipeline`, `evolution_pass_pipeline`,
`ux_rules_pipeline`) loads as retired and never fires, unless the workspace
defines a job of that name, which resolves first and stays active; otherwise
remove or retarget it.

A routine on the retired `pilot_warnings_held` trigger loads as retired even
though `escalation_triage_pipeline` still ships; a cron routine targeting that
job without the trigger stays active. Triage a task held on pilot warnings from
the dashboard's Triage action.

### Retired activity backends

`orbit doctor --fix-retired-activity-backends` is gone; nothing cleans activity
files for you. A schemaVersion 2 `agent_loop` activity file still declaring the
retired scalar `spec.backend: http` or `spec.backend: auto` warns, naming the
file and rejected value. Delete only that scalar key by hand, then verify with
`orbit doctor`. Keep a plugin manifest's structured `spec.backend` command
backend (timeout and sandbox settings): it is a live plugin field.

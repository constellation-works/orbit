---
name: orbit
description: Creates, executes and reviews Orbit tasks; searches task history and friction records; records evidence. Use for an assigned task or task ID, task authoring, `orbit.task`/`orbit.search` MCP tools, `orbit tool run`, task records under `.orbit/`, or friction. Use orbit-orchestrate for `orbit run` dispatch, drains and failed `jrun-*` runs, and orbit-setup for installing or configuring a machine.
---

# Orbit

Work through the authoritative task record and leave verifiable results.
Read only the reference needed for the current action; this is not a reading
checklist. An injected task snapshot is your starting context.

## Operator attention

Agents start an orchestrator or on-call inspection with the read-only
`orbit_attention` MCP tool (the advertised name; canonical id
`orbit.attention`). `orbit attention --json` is for an operator shell, which
an interactive terminal supplies with the Operator capability. A sandboxed
agent shell holds neither capability and is refused that read — and
`orbit tool run orbit.attention` from such a shell is refused the same way,
so only the `orbit_attention` MCP tool works there.

Task-level kinds cover pilot warnings and holds, human-waiting blocks, open decisions, open act requests (`act_open`), settled reviews, stalled review deliveries and ready backlog tasks held only by `no-drain`.
Runtime kinds report failed or stuck runs, possibly stale claims and stale owner-base deliveries. They require Operator capability or a live resident cycle for its covered workspaces.
Other kinds cover red base CI, open friction records and unhealthy or unreachable hosts.

A pre-approved act whose run failed is `act_failed`.

Read `degraded` before interpreting an empty result. Prefer `view: "short"` (`orbit attention --short` in an operator shell) for routine reads. See [Attention](references/attention-reading.md) for filters, local scopes, suggested actions and the delta cursor.

## Connect and act

- With MCP, discover its tools. In a managed activity, use the injected task
  and inherited workspace binding; `orbit.workspace.list` may be outside the
  activity allowlist. In an unbound session, call `orbit_workspace_list` and
  copy the returned selector, including host qualification when federated.
  For a CLI-only installation, inspect `orbit workspace list/show` on the
  intended host and use that registered workspace. Never substitute another
  host or shadow store.
- Use registered tools: MCP `orbit_task_show`, or the installed CLI's
  `orbit tool run orbit.task.show --input '{"id":"<task-id>"}'`.
  Provenance comes from the session, not a `model` argument. Use `fields` for
  compact reads. The advertised schema decides which inputs and tools are available.
- When a single-task or single-run result includes `url`, format the ID in newly
  authored Markdown prose as `[<id>](https://…)`, leave IDs in commands and code
  as plain text so they stay copyable, and make no claim about rewriting
  earlier transcript rows.
- Update task state through tools, not files under `.orbit/`. Creating a task
  does not authorize dispatch or completion. In a managed activity, implement
  the assigned work; the pipeline owns delivery and lifecycle transitions.
- Verify artifacts, task/run state, diffs and checks. Agent messages are
  advisory. Do not report skipped validation as passing or merged as deployed.
- To check a UI change in a browser, use the host's headless browser kit:
  when it is verified, your environment carries `PLAYWRIGHT_MODULE`,
  `PLAYWRIGHT_BROWSERS_PATH` and `ORBIT_BROWSER_KIT_ENV`. Source
  `"$ORBIT_BROWSER_KIT_ENV"` in the shell that runs the check
  ([Task execution](references/task-execution-ui-checks.md#checking-a-ui-in-a-browser)).
- Use the installed `orbit` binary, never `cargo run -- ...`. Bare
  `orbit task ...` subcommands are the human surface and skip agent
  provenance; agents call `orbit tool run orbit.task.*`. Task IDs come from
  `orbit.task.add`; never invent one. Only a human can force an off-table
  transition (`orbit task update --force` or the dashboard); `orbit.task.update`
  and MCP have no `force`.
- Inside an agent's sandboxed run (`ORBIT_PLUGIN_BROKER` is set), the CLI
  refuses plain `orbit` commands that change state, `orbit audit export`,
  `orbit task export` and `orbit run trace`. Make the `orbit tool run` call the
  refusal names; see [Commands inside an agent run](references/tool-surface-routing.md#commands-inside-an-agent-run).

## Choose the reference

| Need | Read |
|---|---|
| Implement an assigned task: load, plan, start, validate and hand off | [`references/task-execution-steps.md`](references/task-execution-steps.md) |
| Implement and validate an assigned task: the step 4 procedure | [`references/task-execution-validation.md`](references/task-execution-validation.md) |
| Handle an upgrade admission refusal, a verified no-change or invalid-finding handoff, a sanctioned sandbox deferral, or read-only delegation | [`references/task-execution-handoff-cases.md`](references/task-execution-handoff-cases.md) |
| Hand off a criterion the pilot typed `post_deploy` | [`references/task-execution-post-deploy.md`](references/task-execution-post-deploy.md) |
| Prepare configured agent-filled pull request sections | [`references/task-execution-pr-sections.md`](references/task-execution-pr-sections.md) |
| Check a UI change in a browser or attach its screenshots | [`references/task-execution-ui-checks.md`](references/task-execution-ui-checks.md) |
| Read context selectors or listing order; update a task from the human CLI; recover a duplicate | [`references/task-fields-projections.md`](references/task-fields-projections.md) |
| Read task projections (`fields`) and delivery evidence, or mark a partial criterion owed to pipeline evidence | [`references/task-fields-delivery.md`](references/task-fields-delivery.md) |
| Set `context_files`, dependencies, relations, `regression_from` classification or `parent_id`/`source_task_id` | [`references/task-fields-relations.md`](references/task-fields-relations.md) |
| Set `required_tools` or `granted_tools`, propose a mutation, or grant tools as an operator | [`references/task-fields-tools.md`](references/task-fields-tools.md) |
| Set `requires_labels`, `not_before`, `origin` or `covered_by`, or read `rule_fingerprint` | [`references/task-fields-placement.md`](references/task-fields-placement.md) |
| Record a review verdict, rate a severity, or read scorecard weights | [`references/task-fields-review.md`](references/task-fields-review.md) |
| Decide which validation your lane can run, including native host evidence and user-facing UI | [`references/task-fields-validation.md`](references/task-fields-validation.md) |
| Create or revise a task: the contract, friction fixes, revisions and the description template | [`references/task-authoring-contract.md`](references/task-authoring-contract.md) |
| File a task: prepare and create, bound footprint and evidence, human-only work, host OS routing | [`references/task-authoring-create.md`](references/task-authoring-create.md) |
| Choose a new task's `context_files` selectors, or decide to skip the pilot | [`references/task-authoring-footprint.md`](references/task-authoring-footprint.md) |
| File a split, migration or other task that creates files | [`references/task-authoring-new-files.md`](references/task-authoring-new-files.md) |
| File a task that creates or moves a Rust module: declare and check its parent | [`references/task-authoring-new-files-rust.md`](references/task-authoring-new-files-rust.md) |
| Tag a task: `no-drain`, `ui`, tags that carry instructions, light delivery | [`references/task-authoring-tags.md`](references/task-authoring-tags.md) |
| Review a delivered diff | [`references/task-review.md`](references/task-review.md) |
| Review-gate report: judge a hard timing criterion | [`references/review-report-timing.md`](references/review-report-timing.md) |
| Review-gate report: file a non-`required` validation record or a base replay | [`references/review-report-validation-roles.md`](references/review-report-validation-roles.md) |
| Review-gate report: name a `host_sandbox_test` | [`references/review-report-host-checks.md`](references/review-report-host-checks.md) |
| Review-gate report: refresh or judge screenshot evidence | [`references/review-report-screenshots.md`](references/review-report-screenshots.md) |
| Find prior tasks or frictions | [`references/search.md`](references/search.md) |
| Understand Orbit nouns | [`references/concepts.md`](references/concepts.md) |
| Record a concrete recurring obstacle | [`references/friction.md`](references/friction.md) |
| Settle a friction, re-home it to its owning workspace, or read the friction corpus | [`references/friction-lifecycle.md`](references/friction-lifecycle.md) |
| Resolve tool transport, schema shape, store selection, task IDs, host routing, CLI commands refused inside an agent run or common MCP arguments | [`references/tool-surface-routing.md`](references/tool-surface-routing.md) |
| Find the MCP tool or CLI command for a need | [`references/tool-surface-capability-map.md`](references/tool-surface-capability-map.md) |
| Find an operations capability: delivery evidence, routines, decisions, experiments, fleet notices, host commands, distributed drain | [`references/tool-surface-capability-operations.md`](references/tool-surface-capability-operations.md) |
| Look up CLI flag grants, projections, backfills, initialization and decision details | [`references/cli-flag-details.md`](references/cli-flag-details.md) |
| Read what a CLI option does beyond its one help line: tasks, frictions, search, decisions, notices, experiments | [`references/cli-options-tasks.md`](references/cli-options-tasks.md) |
| The same for runs, jobs, scripts, gc, residents, audit, logs, analytics, auto-tasks, routines, clock | [`references/cli-options-runs.md`](references/cli-options-runs.md) |
| The same for init, update, config, workspace, host, migrate, doctor | [`references/cli-options-setup.md`](references/cli-options-setup.md) |
| The same for plugins, tools, MCP and the dashboard | [`references/cli-options-services.md`](references/cli-options-services.md) |
| Read command help details for rebind, readiness, retention and other commands | [`references/cli-command-help-details.md`](references/cli-command-help-details.md) |
| Read the CLI form of lock reservations, automation explain, scorecards, CI failures, analytics, lock contention, run job and run ship, or plugins | [`references/cli-command-details.md`](references/cli-command-details.md) |
| Read GitHub, resident or experiment tool details, model provenance, or operations with no tool | [`references/tool-surface-registry.md`](references/tool-surface-registry.md) |
| Read distributed drain, artifact or recovery tool details | [`references/tool-surface-registry-drain.md`](references/tool-surface-registry-drain.md) |
| Serve MCP or choose its toolsets | [`references/tool-surface-mcp-serve.md`](references/tool-surface-mcp-serve.md) |
| Read codebase risk analytics or path detail | [`references/tool-surface-codebase.md`](references/tool-surface-codebase.md) |
| Handle task-pilot dependencies, retries or pilot warnings | [`references/tool-surface-pilot.md`](references/tool-surface-pilot.md) |
| Raise or read a human decision request | [`references/tool-surface-decisions.md`](references/tool-surface-decisions.md) |
| Put calls on a decision option | [`references/tool-surface-decisions-acts.md`](references/tool-surface-decisions-acts.md) |
| Read agent scorecards or CI failures by cause | [`references/tool-surface-scorecards.md`](references/tool-surface-scorecards.md) |
| Post, read or close a fleet notice | [`references/tool-surface-notices.md`](references/tool-surface-notices.md) |
| Read attention: scope, filters, envelope, cursor, waiting and fixed values | [`references/attention-reading.md`](references/attention-reading.md) |
| Interpret one attention item kind: review waits, friction, runtime kinds | [`references/attention-kinds.md`](references/attention-kinds.md), [`references/attention-kinds-review.md`](references/attention-kinds-review.md) |
| Interpret one red CI attention item: failing runs, degradation and phases | [`references/attention-kinds-ci.md`](references/attention-kinds-ci.md) |
| Interpret one host, fleet, resident, routine, standing-drain, held-task or provider-limit attention kind | [`references/attention-kinds-hosts.md`](references/attention-kinds-hosts.md) |
| Act as a manager: file a mandate and use the operator CLI forms | [`references/manager-mandates.md`](references/manager-mandates.md) |
| Act as a manager: set cadence, relay grants and directions | [`references/manager-cadence-relays.md`](references/manager-cadence-relays.md) |
| Act as a manager: read checkpoints and the digest, control or take over a resident | [`references/manager-oversight.md`](references/manager-oversight.md) |
| Run one resident cycle: check and recover | [`references/resident-cycle-act.md`](references/resident-cycle-act.md) |
| Run one resident cycle: act within authority | [`references/resident-cycle-authority.md`](references/resident-cycle-authority.md) |
| Finish a resident cycle: escalate and record costs | [`references/resident-cycle-escalate.md`](references/resident-cycle-escalate.md) |
| Finish a resident cycle: status line, warns and checkpoint | [`references/resident-cycle-checkpoint.md`](references/resident-cycle-checkpoint.md) |
| Set up a single-owner distributed drain | [`references/setup/distributed-drain-setup.md`](references/setup/distributed-drain-setup.md) |
| Start and verify a follower's pull drain | [`references/setup/distributed-drain-follower.md`](references/setup/distributed-drain-follower.md) |
| Read the owner's claim and settlement surface for a distributed drain | [`references/setup/distributed-drain-owner-surface.md`](references/setup/distributed-drain-owner-surface.md) |
| Recover a claimed attempt or leftover epic and review state | [`references/setup/distributed-drain-recovery.md`](references/setup/distributed-drain-recovery.md) |
| Open the desktop control center or a task/run through `orbit_ui` | [`references/desktop-navigation.md`](references/desktop-navigation.md) |
| Model provenance and missing operations | [`references/tool-surface-registry-provenance.md`](references/tool-surface-registry-provenance.md) |
| Request comment shape and refusal records | [`references/resident-cycle-escalate-requests.md`](references/resident-cycle-escalate-requests.md) |
| Plugin-raised requests | [`references/tool-surface-decisions-plugins.md`](references/tool-surface-decisions-plugins.md) |
| Unmet criteria owed to pipeline evidence | [`references/task-fields-delivery-criteria.md`](references/task-fields-delivery-criteria.md) |
| Landing and jobs | [`references/resident-cycle-authority-operations.md`](references/resident-cycle-authority-operations.md) |

For dispatch, backlog supervision and failed runs, use
[orbit-orchestrate](../orbit-orchestrate/SKILL.md). For machine, repository,
MCP, automation or upgrade configuration, use [orbit-setup](../orbit-setup/SKILL.md).

## Lifecycle essentials

See [Lifecycle essentials](references/lifecycle-essentials.md) for transitions, decisions and direct task ownership.

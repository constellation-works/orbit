# Configuration: MCP roles and toolsets

## MCP roles and toolsets

`machine.mcp.role` and `machine.mcp.toolsets` are global-only host settings
for `orbit mcp serve` and `orbit mcp listen`. A role selects the toolsets the
server advertises and accepts calls for; the `core` toolset, including
workspace discovery, is always present. Roles are presets:

| Role | Included toolsets |
|---|---|
| `operator` | `tasks-read`, `tasks-write`, `task-repair`, `decisions`, `runs`, `dispatch`, `routines`, `search`, `exec`, and `plugins`, plus the tools `orbit_resident_control` from `resident` and `orbit_notice_list`, `orbit_notice_show` and `orbit_notice_close` from `notice` |
| `manager` | Task and run reads, decisions, notices, resident mandates and search |
| `resident` | The manager surface plus task writes, dispatch and `pipelines` |
| `agent` | Task reads and writes, decisions, codebase, search, UI and notices |
| `reader` | Task and run reads, codebase and search |

The `operator` role grants no operator authority.

Ten toolsets are opt-in for the operator profile, via `--toolset` or
`machine.mcp.toolsets`. Five of them hold eight rarely used tools:

- `automation` for `orbit_auto_task` and `orbit_automation_explain`
- `codebase` for `orbit_codebase`
- `pipelines` for `orbit_pipeline_invoke`, `orbit_pipeline_cancel` and `orbit_config_set`
- `task-triage` for `orbit_task_block_triage`
- `ui` for `orbit_ui`

The other five are `experiments`, `analytics`, `decision-channel`, `notice` and
`resident`. `orbit_workflow` (`dispatch`), `orbit_run`
(`runs`/`dispatch`), `orbit_routine_control` (`routines`) and
`orbit_task_recover` (`task-repair`) stay in the default.

`--operator` is a separate server choice; it selects the operator profile when
no `--role` is given. Tools requiring operator capability require it under
every role.

Set and read back the global defaults:

```bash
orbit config set --global machine.mcp.role reader
orbit config set --global machine.mcp.toolsets '["experiments"]'
orbit config get machine.mcp.role
orbit config get machine.mcp.toolsets
orbit config show --scope global
```

Configured toolsets are additions to the role. At startup, `--role <role>`
replaces `machine.mcp.role` and `--toolset <list>` replaces
`machine.mcp.toolsets`, each overriding only its own setting. The requested
toolsets are added to the selected role, or to the core profile when no role
is selected.

The core profile is `core` plus `tasks-read`, `tasks-write` and `search`;
configured or command-line toolsets can extend it. `default` names the core
profile and `all` names every toolset. Restart a long-lived MCP server or
listener after changing host defaults; an open session keeps its starting
selection.

Check `orbit --version` before relying on role support, and inspect `orbit
mcp serve --help`, `orbit mcp listen --help`, `orbit tool list --help` and
`orbit config keys` from that installed version. A source checkout or newer
docs add nothing to an older binary; upgrade to a version with role support
first.

`orbit tool list --role <role>`, from the matching-version binary, shows the
built-in role baseline: tools, count and approximate token size, excluding
configured or command-line additions. For a server's exact surface, connect an
MCP client, initialize the session, send `notifications/initialized`, then
call tools/list; the response is the effective advertised surface,
including additional toolsets.

For a local check, have a disposable foreground stdio client start `orbit mcp
serve` with the intended selection and a short timeout, request tools/list,
and exit after the response. Do not add `--operator` just to inspect the tool
list.

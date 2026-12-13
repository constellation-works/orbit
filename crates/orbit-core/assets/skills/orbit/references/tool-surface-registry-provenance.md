# Model provenance and missing operations

## Model provenance

MCP tool schemas do not accept `model` or `agent`. Attribution comes from the
session: a managed run's `ORBIT_AGENT_NAME` and `ORBIT_AGENT_MODEL`, or the
crew named by `orbit mcp serve --orchestrator`. On task creation, `created_by`
records that family; a full model ID is additionally retained once as
`created_by_model`. The CLI's `--model` is the explicit override on
`orbit tool run` and the human task commands that still take it.

Family
inference on that path is case-insensitive: `gpt-*`, `o1*` and `o3*` identify
codex; `claude-*`, `opus*`, `sonnet*` and `fable*` identify claude; `gemini-*`,
`grok-*`/`grok3*` and `muse-*` identify their respective families. Unknown
values are refused, and trusted runtime identity takes precedence over a
self-reported override. An `agent` input is refused.

Audit `session_model`
ignores tool input. For an MCP call it is the brokered job's resolved crew
model, otherwise a managed run's `ORBIT_AGENT_MODEL`, otherwise the
`--orchestrator` crew's configured model, otherwise `clientInfo.name`.
`clientInfo` stays audit-only: it is `self_reported_actor`, and `session_model`
only in that last position. It is not `created_by` and it is not the
authenticated role.

### Historical agent invocations

Host invocation and explorer delegation have been removed. Dispatch work
through tasks and `orbit run ship`, or use the provider's CLI for a one-off
question. Historical invocation answers remain readable with
`orbit run show <RUN_ID>` and `orbit run logs <RUN_ID>`.

## Missing operations

A CLI-only operation is not a nonexistent product feature. It requires process
access on the owning host, within the user's authority. Where the session
requires all durable operations through a particular MCP connection, stop and
report a missing operation instead of using CLI, SQLite, HTTP, or another MCP
server as a fallback. Read-only source inspection remains separate from durable
control-plane operations.

Drain and recovery tool details are in [tool-surface-registry-drain.md](tool-surface-registry-drain.md).

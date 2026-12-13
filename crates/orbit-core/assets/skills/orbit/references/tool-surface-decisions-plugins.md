# Plugin-raised requests

## Plugin-raised requests

An installed and enabled plugin can call `orbit.decision.plugin_raise` from an
authenticated callback session with `permissions.orbit_tools` consent for that
tool. Granting the callback does not expose it over MCP. The apply tool must
belong to the plugin and declare `execution_kind: mutating`,
`agent_callable: false` and `mcp_scope: none`.

The apply tool must also be on this host's apply-tool allowlist. Only the
operator can add it, from the interactive CLI; agent envelopes and plugin
callbacks are refused:

```
orbit decision apply-tool allow <ns>.<verb>
orbit decision apply-tool revoke <ns>.<verb>
orbit decision apply-tool list [--json]
```

`allow` checks that the installed plugin declares the tool in that shape and
records the plugin's manifest digest, the operator and the time. A raise for a
tool that is not allowed, including before any tool has been allowed, is refused
`caller_not_allowed` and writes nothing.

When a plugin upgrade changes the manifest digest, the entry is suspended:
`list` shows it as `suspended`, and raises are refused `plugin_unavailable`
until the operator allows the tool again. `revoke` takes effect immediately. A
workspace preset can never declare or grant an allowlist entry.

Send `subject`, `summary`, `answers` and `apply`. Each answer has `id`, `label`
and `consequence`. Supply two to four unique ids matching
`[a-z][a-z0-9_]{0,31}`, with a one-line label and consequence of up to 240
characters. Optional `recommended` names an answer id. The gate and all
answers carry the `authority` tier.

`apply` carries `tool`, `revision` and `input`. The revision and subject are
opaque strings of 1–128 printable characters. The input is a JSON object of
at most 8 KiB with the top-level key `decision` reserved. Keep credentials
out of the input because the decision record includes it.

Supply `task_id` for an open task in the callback's workspace or omit it for the
plugin's `someday` holder task. Coordination writes require the owner host. A
repeat raise for the same task, plugin, subject and revision reuses the open
request. A new revision supersedes it. A changed installed manifest digest or a
closed task also supersedes the request.

The workspace holds up to 50 open plugin requests, with up to 20 per plugin. To
withdraw, send `subject` and `withdraw: true`, with the same optional `task_id`.

Read the request and its `plugin_apply` metadata with `orbit.decision` action
`list` or `show`. `orbit attention` folds a task-form request onto an
existing task item when one is present. A standalone item starts at low
severity. An approve-proposed drain holds the task as `decision_pending`
while its plugin request is open.

Only a human answers a plugin request, from `orbit decision answer`, a dashboard
operator session or `orbit.decision.submit`. Precedent and automation writers
are refused. Answering applies in two steps: first the final answer is recorded,
with an `apply` block in state `pending`.

If the plugin is no longer installed and enabled, is turned off in this
workspace, or its apply tool is revoked or suspended, the answer is refused
`plugin_unavailable` and nothing is written. On a host that does not own the
task it is refused `host_not_owner`. Then the apply tool runs once, with the
operator's authority bounded by the plugin's grants.

Its input is the pinned `input` plus a reserved `decision` object: `request_id`,
`answer`, `revision`, `answered_by`, `via` and `note`. The plugin re-checks
`revision` against its live object. Its writes and its audit rows keep the
plugin's provenance, plus a `decision` field `{request_id, answered_by, via}`,
and never the human's label.

The answered request reports `apply_state`: `pending`, `applied`, `failed` (with
the plugin's own error code as `apply_code`) or `unknown`. `unknown` means the
call timed out (recorded at once), its process exited before recording an
outcome, or it stayed pending past the plugin call ceiling plus one minute. The
plugin's one-line `summary` output, or its error, is `apply_summary`.

`show`, `list`, the CLI, the dashboard and the `orbit.decision.submit` response
carry these fields. Nothing retries a `failed` or `unknown` apply: inspect it,
and the plugin may raise a fresh request. Older Orbit binaries do not list
plugin requests in mixed-version fleets.

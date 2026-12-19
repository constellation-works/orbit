# Plugin-raised requests

## Plugin-raised requests

The current task decision raise surface is `orbit.decision` action `raise` (or
`orbit decision raise` in the CLI). It requires a question and options and
creates an ordinary decision on a human-crew task; it does not create a
`plugin_request`, invoke a plugin callback, or run a plugin apply tool. This
reference covers apply and answer behavior only for `plugin_request` records
already persisted by an earlier plugin implementation.

Existing `plugin_request` records and this host's apply-tool allowlist remain
readable and manageable. The apply tool must belong to the plugin and declare
`execution_kind: mutating`, `agent_callable: false` and `mcp_scope: none`.

The apply tool must also be on this host's apply-tool allowlist. Only the
operator can add it, from the interactive CLI; agent envelopes and plugin
callbacks are refused:

```
orbit decision apply-tool allow <ns>.<verb>
orbit decision apply-tool revoke <ns>.<verb>
orbit decision apply-tool list [--json]
```

`allow` checks that the installed plugin declares the tool in that shape and
records the plugin's manifest digest, the operator and the time.

When a plugin upgrade changes the manifest digest, the entry is suspended:
`list` shows it as `suspended` until the operator allows the tool again.
`revoke` takes effect immediately. A workspace preset can never declare or grant
an allowlist entry. Suspension here is the entry's state against the installed
digest; whether an existing request is superseded is judged separately at answer
time (below).

Read an existing request and its `plugin_apply` metadata with `orbit.decision`
action `list` or `show`. `orbit attention` folds a task-form request onto an
existing task item when one is present. A standalone item starts at low
severity. An approve-proposed drain holds the task as `decision_pending`
while its plugin request is open.

Only a human answers a plugin request, from `orbit decision answer`, a dashboard
operator session or `orbit.decision.submit`. Precedent and automation writers
are refused. Answering applies in two steps: first the final answer is recorded,
with an `apply` block in state `pending`.

Answering first re-folds the request: if the installed manifest digest no longer
matches the digest recorded in its plugin binding, the request is superseded and
the answer is refused `request_superseded` before apply admission; re-allowing at
the new digest does not revive it. Only a request still open then reaches apply
admission.

If the plugin is no longer installed and enabled, is turned off in this
workspace, or its apply tool has no current consent there — never allowed, revoked,
or suspended because the allowlist entry is pinned to a different digest than the
request recorded — the answer is refused `plugin_unavailable`, nothing is written,
and the otherwise open request stays open.

On a host that does not own the task it is refused `host_not_owner`. Then the
apply tool runs once, with the operator's authority bounded by the plugin's grants.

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
carry these fields. Nothing retries a `failed` or `unknown` apply. Older Orbit
binaries do not list plugin requests in mixed-version fleets.

# Operator attention: red CI

Red CI, the `ci_red` kind. Review waits are in [attention-kinds-review.md](attention-kinds-review.md); friction and runtime kinds are in [attention-kinds.md](attention-kinds.md); host, fleet and provider kinds are in [attention-kinds-hosts.md](attention-kinds-hosts.md).

## Red CI

`ci_red` reads the provider behind `github.run.list` for the workspace base branch, cached per workspace for 60 seconds under a 10-second source timeout. The current base-branch head is the fetched remote-tracking branch (`origin/<base>`), not the lagging local branch; advancing it invalidates the cache. With no fetched head, the source degrades as `source_unavailable` rather than treating any reported head as current.

Workflows are distinguished by provider workflow id (same-named files decided separately; run numbers count per workflow); `detail.workflow` keeps the display name, with fallback to the name when no id is supplied. A workflow with a completed current-head run is decided by its newest such run.

A workflow whose current-head runs are all pending is decided by its newest completed base-branch run in the 100-run listing, whatever its head: a base that keeps landing while red stays red behind its pending head, and a newer green completion clears it. `detail.reported_head_sha` names the run's head; `detail.base_head_sha` the current head.

When the 100-run listing is full and a workflow pending on the current head has no completed result in it, Orbit issues one filtered follow-up per such workflow — its newest completed base-branch runs by numeric workflow id — within the same 10-second deadline, then re-decides over the combined runs.

A usable recovered completion clears the degradation: newer green clears the item, and `failure`/`timed_out` reports the recovered run. Recovered runs join the cached 60-second listing, so a cached read reuses them without a provider call.

If no usable completion is recovered, the workflow gets a workflow-specific `source_unavailable` degraded entry. Its `subject` reuses the grouping key: `id:<workflow_id>` for any supplied ID (numeric or not), `name:<workflow>` when only the name is present, or `run:<run_id>` when neither is.

A filtered lookup is attempted only for a numeric workflow ID. The degraded entry remains with no numeric ID, on deadline expiry, or when the filtered read fails or returns no qualifying completed run (matching ID and branch, with conclusion, run ID, and timestamp).

A workflow with no run on the current head is not decided: an older head's result is not current, and pending/unknown is never green. A failed/timed-out deciding run is high severity, critical after both age thresholds; its `since` is `updated_at`, or `created_at` when no usable update time is supplied.

`detail.since_source` names the field used (`updated_at`/`created_at`); `detail.since_is_proxy: true` marks it an onset-time proxy, not an exact completion timestamp.

When a CI-sweep repair task already exists for the failing run, `refs.task_id` names it and `next` shows that task.

A task recorded against an earlier run of the same workflow on the base branch counts too: later pushes fail under run ids it never recorded. Otherwise `next` is `github.run.view`.

While a task commit is pending, repair-task lookup is skipped rather than settling it: the red item still reports the failing run with `github.run.view`, and a `source_unavailable` degraded entry for `ci_red` names the pending commit as the reason no association is available.

When that repair task is still `backlog` over an hour after filing, carries an `os:<platform>` tag, and no live host of that OS serves the workspace (this host, or a follower with a live executor census row), no drain can claim it, and the item says so.

- `reason` ends with `repair <id> waits for a macos host (os:macos) and none is
  serving`.
- `detail.os_stranded_repair` carries `task_id`, `required_os`, `age_seconds`
  and `waits_for`.
- `next` is `orbit.workflow` `action: auto` to start a drain (run it on a host
  of that OS), with the task's `orbit.task.show` under `also`.
- A live matching host, a task already `in-progress`, `review`, `done` or
  `archived`, or one inside the hour adds nothing.
- The fingerprint changes when a stranded repair appears or changes, not as its
  age grows.

Missing provider authentication or a timeout yields `degraded` code `source_unavailable` without failing the call.

A sandboxed caller behind a plugin broker (any sandboxed agent, such as a resident cycle) names the workspace's own github.com repository before the read. When the workspace's `origin` is not a recognisable github.com repository (for example, a GitHub Enterprise remote), that read always degrades as `source_unavailable` with `phase=auth` and calls no provider tool.

On the workspace owner, a workspace with no recognisable remote contributes nothing and no degradation; a direct read on a replica degrades before the remote is checked, whether or not it has one; a candidate read (Orbit's fan-out) on a replica contributes nothing and no degradation. `--exclude-kind ci_red` makes no provider call.

One `ci_red` worker runs per workspace (process-wide cap 16). Each phase checks its deadline before the next call, so timed-out polls wait on the in-flight slot instead of overlapping. Host health runs first; the read is clamped in the 12-second workspace deadline (500ms reserve), so slow GitHub reads degrade only `ci_red`.

Provider diagnostics redact secrets and name the stalled phase:

- `phase=auth`: `github.auth.status` timed out, failed, or unauthenticated (`auth_ms`). It also covers the sandboxed case above, with the message `Cannot identify the workspace GitHub repository (phase=auth)`: no provider tool ran, so there is no `auth_ms`.
- `phase=list`: the initial `github.run.list` timed out or failed (`auth_ms`, `list_ms`).
- `phase=history`: listing succeeded; enrichment reports `attempted`/`succeeded`/`failed`/`skipped_deadline`/`timed_out` with `auth_ms`/`list_ms`/`history_ms`. Incomplete history, including a failed request, is not cached, so the next healthy read recovers at once.

Every `ci_red` item reports `detail.freshness`: `live` (fetched this read), `cached` (within the 60-second TTL, with `cached_at`/`cache_age_seconds`), or `stale_cached` (an expired same-`(base_branch, head_sha)` entry kept on failed refresh, with `cached_at`/`cache_age_seconds`, `refresh_incomplete: true`, and `source_unavailable`; resident past-TTL cache-only reads: `false`).

Stale cached runs are never substituted for another branch or head, and unknown CI is never green.

While `ci_red` is degraded, keep watches intact and mutate no subscriptions, credentials, or drains. Read healthy items over MCP with `orbit_attention` and `{"exclude_kind": ["ci_red"]}`; the shell equivalent, `orbit attention --exclude-kind ci_red --json`, assumes an operator shell holding the Operator capability, and a sandboxed agent shell without one is refused with `capability_denied` before filtering.

Isolate a slow phase with `orbit tool run github.auth.status` or `orbit tool run github.run.list --input '{"branch":"<base>","limit":100}'`.

For the `Cannot identify the workspace GitHub repository` message, no provider was called: check the workspace's `origin` remote instead, since `github.auth.status` can succeed and explain nothing.

Orbit never suppresses incomplete status; a consumer failing closed on any `degraded` entry discards healthy items on its own side.

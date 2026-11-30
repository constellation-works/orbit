---
id: RB-01-audit-trail
type: runbook
summary: Query and interpret Orbit invocation, run, step, and activity audit history.
tags: [operations, audit, observability, debugging]
paths: ["crates/orbit-runtime/src/stored/audit/run/trail.rs", "crates/orbit-runtime/src/stored/audit/run/projection.rs", "crates/orbit-types/src/telemetry/audit_event.rs"]
related_features: [auditability, activity-job]
related_artifacts: [ORB-10014, ORB-10227, ORB-10228, ORB-16383]
last_validated: 2026-11-08
---

# Inspect the Audit Trail

Use this runbook to determine which Orbit invocation or pipeline step ran, failed, or was
denied and to correlate that event with a task or job run.

## Storage and durability

Audit events are stored in SQLite, not the JSONL process log. The global store
`~/.orbit/orbit.db` contains:

- `audit_events`: one row per CLI or MCP invocation, written by an RAII guard so even crashes
  record a failure row; and
- `v2_audit_events`: the run → step → activity envelope tree, keyed by `run_id`.

Audit-write handling depends on the boundary. A CLI RAII guard that fails while unwinding
warns without masking the command result. A tool that already failed keeps its implementation
error authoritative. A tool that succeeds has already committed its mutation in its own
store, which is not the global audit database, so the audit row cannot share that
transaction. Dispatch retries the audit insert once through the store's busy timeout when
the failure is a lock (`database is locked`). If the row still cannot be written, a
mutating tool returns success with `audit_warning` naming the committed object
(`committed.tool`, `committed.id`, `code` `audit_row_unpersisted`) instead of `store_error`.
Reporting failure would not hide the committed change, and a caller that retries on the
error creates a duplicate ([ORB-16383]; the earlier fail-closed report was [ORB-10227]).
A read-only tool still returns its value and only logs the missing audit row.

## Query audit events

```sh
orbit audit list --since 1h --status failure     # recent failures
orbit audit list --transport local --capability agent
orbit audit list --origin-session <id> --mcp-call <id>
orbit audit list --workspace-id <ws_*> --caller-machine <id> --process-machine <id>
orbit audit list --run <jrun-id> --lease <lease-id>
orbit audit list --json --limit 100              # full event objects
orbit audit show <id>
orbit audit stats --since 7d
orbit audit export --output audit.json           # JSON or --format csv
orbit audit prune --older-than 90d --confirm
```

The store is host-global and listing is unscoped by default: the global seam records
unknown or unadvertised MCP tool names and workspace setup failures before a workspace
resolves, so those rows carry a NULL `workspace_id`. `--workspace-id` is an equality
filter on the stored workspace ID (`ws_*`) and excludes those NULL rows. It is a
subcommand filter, distinct from the global `--workspace <selector>`, which takes a
registered name, logical ID (`ws_*`), or checkout path and only routes runtime bootstrap.
A registered name is not a stored ID: `orbit audit list --workspace-id <name>` is not
equivalent to `orbit --workspace <name> audit list` and matches no rows.

Per-invocation fields include `id`, `execution_id`, `timestamp`, `command`, `subcommand`,
`tool_name`, `target_type`, `target_id`, `role`, `status` (`success|failure|denied`),
`exit_code`, `duration_ms`, `working_directory`, `arguments_json`, `stdout_truncated`,
`stderr_truncated`, `error_message`, `host`, `pid`, `session_id`, `task_id`, `job_run_id`,
`activity_id`, and `step_index`. MCP rows add optional `workspace_id`, caller/process
`machine_id` and display `machine_name`, `transport`, the complete `effective_capabilities` set,
`origin_session_id`, `mcp_call_id`, and `lease_id`. A tool call refused as invalid input stores
its secret-redacted arguments in `arguments_json`; past 4,096 bytes of redacted JSON the row keeps
only a JSON array of the top-level key names that fit in that limit, in argument order. Each name
that does not fit is left out and counted by a final `+N more` entry, so the row stays valid JSON
within 4,096 bytes even when the names alone are longer than that. Orbit's own system rows, such as
the `pr_merge` rows, store their `arguments_json` after the same secret redaction.

JSON list, show and export include `self_reported_actor` (an unverified caller
claim), `plugin` (name, version, manifest digest and grants), `plugin_secrets`
(delivered secret names), `plugin_secret_updates` (secret names mapped to
`applied` or `refused`), `brokered`, and `peer_pid` (the authenticated broker
peer's host PID). Secret metadata contains names and update outcomes only;
secret values are never exported. Rows without this metadata use `null` for
optional fields, empty arrays/maps for collections, and `false` for `brokered`.

CSV export appends the same columns after the existing ones, plus
`session_model`. `plugin`, `plugin_secrets` and `plugin_secret_updates` are
compact JSON within CSV cells; the CSV writer escapes their quotes and commas.
An absent plugin is `null`, empty secret collections are `[]` and `{}`,
`brokered` is `true` or `false`, and an absent `peer_pid`,
`self_reported_actor` or `session_model` is an empty cell. The
`self_reported_actor` column is unverified attribution, separate from `role`.

`session_model` is the server-derived model on an MCP tool call, and it is
never taken from tool input. The order is the brokered job's resolved crew
model, otherwise a managed worker's `ORBIT_AGENT_MODEL`, otherwise the
`orbit mcp serve --orchestrator` crew's configured model, otherwise the MCP
client's `clientInfo` name. It is not the authenticated `role`. CLI rows and
rows written before the column existed leave it empty; the Tools failure
breakdown then uses the role-derived actor model, then family.

Compatibility matters when interpreting those fields: legacy `host` is always the hostname of
the executing process, not the caller; `session_id` is unchanged; and `job_run_id` remains the
canonical run correlation. `origin_session_id` groups MCP calls while the per-call `trace_id`
identifies one call; `mcp_call_id` is the compatibility identifier federated routed calls may
carry. Ordinary standalone agent MCP rows have role `unverified` and local transport. By
default, the session has only the `agent` capability; a server started with `--operator` also
grants `operator`. Trusted managed-envelope identity may replace `unverified`; client JSON may
not.

## Cost and incident reads

`GET /api/cost` builds the managed-execution cost accounting for one window from
the invocation store and writes nothing. Each dashboard server shares one
computation per live workspace runtime and canonical window for 90 seconds,
including concurrent requests. Omitted `window` and `window=all` share an
entry. A rebuilt workspace runtime starts a fresh cache namespace. The retired `GET /api/scoreboard` alias was removed after its 2026-11-12
sunset and now returns 404. Files left under `state/scoreboard/` are never read.

Cross-run incident grouping tokenizes messages once and incrementally refreshes
only citations affected by a fold. It preserves the existing fold order,
same-class/earlier-root checks, 60-second cascade window, and ambiguous run-ID
handling. `/api/audit/incidents` uses this grouping.
Tool-call aggregates use the command/subcommand/timestamp index added by the
store migration, while retaining their existing host-global scope.

Analytics › Cost does not rank agent families and does not open Events from a
metric cell. Incidents still open Health › Incidents › Events (the audit event
log, `#diagnostics/incidents/events`) through the family drill-down:
`agent_family=<name>` applies the agent-family normalization, including rows
whose recorded role is a model label. The existing `role=<label>` Events filter
still matches the exact stored role. A
failure-incident drill-down adds `status=non_success`, which includes both
`failure` and `denied`; Events shows these filters as removable scope chips.
A tool, execution-id or profile filter is a removable scope chip too; removing
it re-queries without that filter.
The rows are raw evidence, so several rows can belong to one counted incident.

Family and combined-status filters compose with the other Events filters and
apply before `offset`/`limit`. Like execution, profile and free-text filtering,
they scan at most 10,000 source rows per request; a sparse match can return a
short page at that bound. Exact incident-ID drilldowns retain their separate
evidence lookup and do not apply these broader filters.

Run the capped-population timing benchmark explicitly in release mode:

```sh
scripts/build-budget.py -- cargo test -p orbit-store --release --test store capped_scoreboard_population_groups_within_half_a_second -- --ignored --nocapture
```

It groups 10,000 events with 1,200 cross-run citations and asserts a 500 ms
bound. It is excluded from ordinary test runs so debug compilation and competing
CI tests do not turn a wall-clock measurement into a flaky correctness check.

## Find recent failures and causes

The dashboard's **Tool call failures** card, on its **By tool** tab, retains the raw
failed, total and rate columns. Its **By model** tab splits the same calls by model. Failed means `status=failure`, including documented
negative paths such as invalid input and missing records. Total counts only
successful and failed invocations (`command=tool`, `run` or `run-mcp`); denied
rows appear in their own column and are excluded from the rate. Unexpected
counts use the incident classifier, so schema rejections do not look like
unexpected execution errors. Tools with only denials still appear, with zero
comparable calls and a zero rate. Inactive agent-surface calls are policy
denials, including attempts to enable or disable an already-set inactive tool.

The Events view places status immediately after time. Actor is the recorded role;
the column tooltip explains `unverified`, `unknown`, agent names,
`admin`, and `hook`. Tool calls use one tool/command column, with the invocation
command on hover, and leave the target blank when it repeats the tool.

The Events view shows the newest 50 rows and a **Load older events** button that
pages back through the whole selected window. The header reads
`50 of 19,749 in 24h` (rows shown against the window's event count from
`/api/audit/summary`); with a status, search or other filter active the window
count is unfiltered, so it reads `50 shown · 19,749 in 24h`, then `7 matching`
once the filtered list is exhausted. Pages use a keyset cursor: `GET /api/audit`
accepts `before=<id>` and answers `x-audit-next-before` while more may exist,
and every page keeps the active filters. The **hide unconfirmed successes**
chip (`hide_unverified=1` in the URL, `hide_unverified=true` on the API) drops
successful calls from the `unverified` caller, the probe and federated-read
traffic that otherwise fills the list; that caller's failures and denials stay
visible. It is off by default so drill-downs still show every row.

Audit Summary tables fit their card width. Compact cards omit secondary total
and unexpected counts in the tool-failures table; hover the row label to read
all values. Wider cards show those columns. Top duration ranks named tools
only, excluding the synthetic `unknown` bucket and empty names before choosing
the top eight.

The Health rail shows no denial count. The canonical policy-decision count is
still `denials` in `/api/audit/summary` (the sum of `denials_sql`, audit rows,
and `denials_v2`, loop denials). To list denials, open Health › Incidents › Events
with the `status=denied` filter for the window you need. That list holds every
denied audit row, including the lock-contention and settlement refusals the
count excludes, and not the loop denials, so its length can differ from the
count.
`GET /api/diagnostics/denials` still returns the per-denial evidence:
`policy_decisions` (`total`, `sql`, `v2`), `evidence_scan_limit`, the evidence
`total` and `recent_denials`. Evidence scans are capped at 1,000 rows per
source, while the canonical count covers the full window.

To reconcile with the **Events** view, use the same workspace routing and cutoff
(`since` in the summary response), select the tool, and count only its `tool`
`run`/`run-mcp` rows. Count successes plus failures for total, failures for
failed, denied rows separately, and classify failed rows for unexpected. Fetch
all pages; the visible Events page may be smaller than the window. Both views
read host-global audit history: workspace routing selects the runtime, while
the Events API's explicit `workspace_id` equality filter further narrows rows
and is not a filter supported by the summary. Diagnostic lifecycle surfaces
and unnamed tools are excluded from callable-tool rates.

`orbit doctor` exits 1 when a check fails, so its audit row is a `failure`.
A run that completed its checks records `doctor reported findings: <n> failure(s)
(<check names>), <m> warning(s)` as the row's `error_message`, and Incidents
classes it as expected rather than unexpected; a doctor that errors before
finishing records the error itself and stays unexpected.

Typed task-pilot refusals (`task_pilot_already_running`,
`task_pilot_delivery_running`, `task_pilot_replica_checkout`,
`task_pilot_unsupported_status`, `task_pilot_human_crew` and
`task_pilot_no_diff_task`) are documented
guards, so Incidents classes them as expected. The match is on the code at the
start of the message, not on the prose around it: a failure that quotes a code
in its own text, such as a plugin relaying backend stderr, stays unexpected.

Incidents lists deferrals in their own `deferred` class, never as failures:
any row carrying a provider's `[provider_limit]` usage-limit failure, and the
`pipeline.run.deferred` row a run records when it stopped because its work
was deferred. A claimed leaf held on a provider usage limit records one
(`reason: provider_limit`), as does a CI sweep that succeeded as `deferred`
(`reason: deferred`, with the deferred CI run ids under `detail`). The
surface is failure-only, so it never counts toward a tool's failure rate.

```sh
orbit audit export --output /tmp/audit.json
jq -r '.[] | select(.status=="failure")
       | "\(.timestamp[0:19]) \(.command) \(.subcommand // "-") \(.error_message // "-")"' /tmp/audit.json
```

For a single run's tree and event stream, prefer:

```sh
orbit run events <run_id>
orbit run trace <run_id>
```

## Pruning safety

`orbit audit prune` permanently removes audit history older than the requested window. Export
or back up `~/.orbit/orbit.db` first when that history may be needed for incident review.

Related: [Recover stuck job runs](./RB-18-stuck-job-runs.md) ·
[Inventory and protect Orbit state](./RB-17-state-and-backup.md) ·
[Inspect and retain logs](./RB-12-logging.md).

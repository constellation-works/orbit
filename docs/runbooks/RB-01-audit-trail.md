---
id: RB-01-audit-trail
type: runbook
summary: Query and interpret Orbit invocation, run, step, and activity audit history.
reader: "an operator investigating which Orbit command, tool call or pipeline step ran, failed or was denied"
question: "how do I query Orbit's audit trail and interpret failures, denials and run events?"
tags: [operations, audit, observability, debugging]
paths: ["crates/orbit-runtime/src/stored/audit/run/trail.rs", "crates/orbit-runtime/src/stored/audit/run/projection.rs", "crates/orbit-types/src/telemetry/audit_event.rs"]
related_features: [auditability, activity-job]
related_artifacts: [ORB-10014, ORB-10227, ORB-10228, ORB-16383]
last_validated: 2026-11-08
created_date: 2026-07-16
---

# Inspect the Audit Trail

Query `~/.orbit/orbit.db` with `orbit audit` to see which CLI command, MCP tool call or pipeline step ran, failed or was denied. Use this runbook to correlate audit rows with a task or job run, read dashboard failure views, or prune old history safely.

```sh
orbit audit list --since 1h --status failure     # recent failures
```

**On this page**

- [Query audit events](#query-audit-events)
- [Trace a single run or export failures](#trace-a-single-run-or-export-failures)
- [Read audit fields and exports](#read-audit-fields-and-exports)
- [Read dashboard failures, events and denials](#read-dashboard-failures-events-and-denials)
- [Read cost and incident endpoints](#read-cost-and-incident-endpoints)
- [How audit storage handles write failures](#how-audit-storage-handles-write-failures)
- [Prune old audit history](#prune-old-audit-history)
- [Related references](#related-references)

## Query audit events

Run these read-only queries against the host-global audit store. MCP is the Model Context Protocol server agents call, `<jrun-id>` is a job run ID, `<ws_*>` is a stored workspace ID, and `<lease-id>` is a remote-access grant ID.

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
```

### Scope queries by workspace

The audit store is host-global, and listing is unscoped by default. Unknown or unadvertised MCP tool names and workspace setup failures are recorded before workspace resolution, so those rows store `NULL` for `workspace_id`.

`--workspace-id` is a subcommand equality filter on the stored `ws_*` ID and excludes those `NULL` rows. It differs from the global `--workspace <selector>`, which takes a registered name, logical ID (`ws_*`) or checkout path and only routes runtime bootstrap.

A registered name is not a stored ID. `orbit audit list --workspace-id <name>` is not equivalent to `orbit --workspace <name> audit list` and matches no rows.

## Trace a single run or export failures

Export the audit log to JSON and filter failed rows with `jq`:

```sh
orbit audit export --output /tmp/audit.json
jq -r '.[] | select(.status=="failure")
       | "\(.timestamp[0:19]) \(.command) \(.subcommand // "-") \(.error_message // "-")"' /tmp/audit.json
```

For a single job run's parent/child tree and event stream (`<run_id>` is the `jrun-*` ID), prefer:

```sh
orbit run events <run_id>
orbit run trace <run_id>
```

## Read audit fields and exports

### Per-invocation fields

Each CLI or MCP invocation writes one row to `audit_events`.

| Field group | Fields included |
|---|---|
| Core fields | `id`, `execution_id`, `timestamp`, `command`, `subcommand`, `tool_name`, `target_type`, `target_id`, `role`, `status` (`success\|failure\|denied`), `exit_code`, `duration_ms` |
| Process and correlation | `working_directory`, `arguments_json`, `stdout_truncated`, `stderr_truncated`, `error_message`, `host`, `pid`, `session_id`, `task_id`, `job_run_id`, `activity_id`, `step_index` |
| Optional MCP fields | `workspace_id`, caller and process `machine_id`, display `machine_name`, `transport`, complete `effective_capabilities` set, `origin_session_id`, `mcp_call_id`, `lease_id` |

A tool call refused as invalid input stores secret-redacted arguments in `arguments_json`. Past 4,096 bytes of redacted JSON, the row stores only a JSON array of the top-level key names that fit, in argument order.

Each omitted key name is counted in a final `+N more` entry. That keeps the row valid JSON within 4,096 bytes even when the key names alone exceed that limit. System rows, such as `pr_merge`, apply the same secret redaction to `arguments_json`.

### JSON and CSV export metadata

JSON `list`, `show` and `export` add plugin, broker and unverified-actor metadata. CSV `export` appends the same columns after existing ones, plus `session_model`. Secret metadata contains names and update outcomes only; secret values are never exported.

| Field | Meaning | When absent in JSON | When absent in CSV |
|---|---|---|---|
| `self_reported_actor` | Unverified caller claim, separate from `role` | `null` | Empty cell |
| `plugin` | Name, version, manifest digest and grants | `null` | `null` (compact JSON) |
| `plugin_secrets` | Delivered secret names only | `[]` | `[]` (compact JSON) |
| `plugin_secret_updates` | Secret names mapped to `applied` or `refused` | `{}` | `{}` (compact JSON) |
| `brokered` | Whether a broker handled the call | `false` | `true` or `false` |
| `peer_pid` | Authenticated broker peer's host PID | `null` | Empty cell |
| `session_model` | Server-derived MCP model (CSV column too) | `null` | Empty cell |

In CSV, `plugin`, `plugin_secrets` and `plugin_secret_updates` are compact JSON inside cells. The CSV writer escapes their quotes and commas.

### How `session_model` is resolved

`session_model` is the server-derived model on an MCP tool call. It is never taken from tool input and is not the authenticated `role`. Orbit picks the first available value in order:

1. The brokered job's resolved crew model (a crew is a named provider and model).
2. A managed worker's `ORBIT_AGENT_MODEL` environment variable.
3. The `orbit mcp serve --orchestrator` crew's configured model.
4. The MCP client's `clientInfo` name.

CLI rows and rows written before the column existed leave `session_model` empty. The dashboard Tools failure breakdown then falls back to the role-derived actor model, then the agent family.

### Compatibility and caller trust

Keep these distinctions in mind when correlating older and newer fields:

- Legacy `host` is always the executing process's hostname, never the caller's.
- `session_id` is unchanged, and `job_run_id` remains the canonical run correlation.
- `origin_session_id` groups MCP calls, per-call `trace_id` identifies one call, and `mcp_call_id` is the compatibility ID federated routed calls may carry.
- Standalone agent MCP rows carry `role` `unverified` and `local` transport.
- A default MCP session holds only the `agent` capability; starting the server with `--operator` also grants `operator`.
- Trusted managed-envelope identity may replace `unverified`; client JSON may not.

<a id="find-recent-failures-and-causes"></a>

## Read dashboard failures, events and denials

### Tool call failures card

The dashboard's **Tool call failures** card shows **By tool** (raw failed, total and rate columns) and **By model** (the same calls split by model).

- **Failed** counts `status=failure`, including documented negative paths like invalid input and missing records.
- **Total** counts only successful and failed invocations (`command=tool`, `run` or `run-mcp`). Denied rows have their own column and are excluded from the rate.
- **Unexpected** uses the incident classifier, so schema rejections do not appear as unexpected execution errors.
- Tools with only denials still appear, with zero comparable calls and a zero rate.
- Inactive agent-surface calls are policy denials, including attempts to enable or disable an already-set inactive tool.

Audit Summary tables fit their card width. Compact cards omit secondary total and unexpected counts in the tool-failures table; hover the row label to read all values. Wider cards show those columns.

Top duration ranks named tools only. It excludes the synthetic `unknown` bucket and empty names before selecting the top eight.

### Events view and pagination

The Events view places status immediately after time. Actor is the recorded role; its column tooltip explains `unverified`, `unknown`, agent names, `admin` and `hook`. Tool calls share one tool/command column, with the invocation command on hover, and leave target blank when it repeats the tool.

Events loads the newest 50 rows with a **Load older events** button that pages back through the selected window.

| Events view state | Example header | Meaning |
|---|---|---|
| Unfiltered window | `50 of 19,749 in 24h` | Rows shown against window count from `/api/audit/summary` |
| Filtered, more rows remain | `50 shown · 19,749 in 24h` | Window count stays unfiltered while a filter is active |
| Filtered, list exhausted | `7 matching` | All matching rows in the window have been loaded |

Pages use a keyset cursor: `GET /api/audit` accepts `before=<id>`, returns `x-audit-next-before` while more rows may exist, and preserves active filters on every page.

The **hide unconfirmed successes** chip (`hide_unverified=1` in the URL, `hide_unverified=true` on the API) hides successful calls from `unverified`, such as probe and federated-read traffic. That caller's failures and denials stay visible. It is off by default so drill-downs still show every row.

### Reconcile Tool call failures with Events

1. Use the same workspace routing and `since` cutoff from the summary response.
2. Select the tool and count only its `tool` `run` and `run-mcp` rows.
3. Count successes plus failures for total, failures for failed, and denied rows separately, then classify failed rows for unexpected.
4. Fetch all pages, because the visible Events page may be smaller than the window.

Both views read host-global audit history. Workspace routing selects the runtime, while the Events API's explicit `workspace_id` equality filter narrows rows further and is not supported by summary. Diagnostic lifecycle surfaces and unnamed tools are excluded from callable-tool rates.

### Policy denials

The Health rail shows no denial count. The canonical policy-decision count is `denials` in `/api/audit/summary`, which sums `denials_sql` (audit rows) and `denials_v2` (loop denials).

To list denials, open Health › Incidents › Events with `status=denied` for your window. That list includes every denied audit row, including lock-contention and settlement refusals excluded from the count, and omits loop denials, so its length can differ from the count.

`GET /api/diagnostics/denials` returns per-denial evidence: `policy_decisions` (`total`, `sql`, `v2`), `evidence_scan_limit`, evidence `total` and `recent_denials`. Evidence scans cap at 1,000 rows per source, while the canonical count covers the full window.

### How Incidents classifies special failures

| Failure source | Incident class | Matching rule and notes |
|---|---|---|
| `orbit doctor` findings | `expected` (finished) or `unexpected` (errored early) | Completed check exits 1 with `error_message` `doctor reported findings: <n> failure(s) (<check names>), <m> warning(s)`. Early errors stay `unexpected`. |
| Typed task-pilot refusals | `expected` | Matches code at message start only: `task_pilot_already_running`, `task_pilot_delivery_running`, `task_pilot_replica_checkout`, `task_pilot_unsupported_status`, `task_pilot_human_crew`, `task_pilot_no_diff_task`. Mid-prose quotes (such as plugin stderr) stay `unexpected`. |
| Baseline-red validation holds | `expected` | Matches the `[baseline_red]` marker at message start, past the dispatcher's wrappers (``execution failed: v2 job dispatch: deterministic action `candidate_validate` failed: execution failed: [baseline_red] …``). Mid-prose quotes (such as plugin stderr) stay `unexpected`. |
| Provider limits and run deferrals | `deferred` (never failure) | Any row with `[provider_limit]`, or `pipeline.run.deferred` (claimed leaf `reason: provider_limit`, or deferred CI sweep `reason: deferred` with CI run IDs under `detail`). Failure-only surface; never counts toward tool failure rate. |

<a id="cost-and-incident-reads"></a>

## Read cost and incident endpoints

### Cost caching and retired scoreboard

`GET /api/cost` builds managed-execution cost accounting for one window from the invocation store and writes nothing. Each dashboard server shares one computation per live workspace runtime and canonical window for 90 seconds, including concurrent requests.

Omitted `window` and `window=all` share an entry, and a rebuilt workspace runtime starts a fresh cache namespace. The retired `GET /api/scoreboard` alias was removed after its 2026-11-12 sunset and returns 404. Files left under `state/scoreboard/` are never read.

### Incident grouping and Events drill-downs

Cross-run incident grouping in `/api/audit/incidents` tokenizes messages once and refreshes only citations affected by a fold. It preserves fold order, same-class and earlier-root checks, the 60-second cascade window, and ambiguous run-ID handling. Tool-call aggregates use the command/subcommand/timestamp index added by the store migration while keeping host-global scope.

Analytics › Cost does not rank agent families and does not open Events from a metric cell. Incidents opens Health › Incidents › Events (`#diagnostics/incidents/events`) through the family drill-down:

- `agent_family=<name>` applies agent-family normalization, including rows whose recorded role is a model label.
- `role=<label>` matches the exact stored role.
- Failure-incident drill-downs add `status=non_success`, covering both `failure` and `denied`.
- Events shows family, status, tool, execution-id and profile filters as removable scope chips; removing one re-queries without it.
- Rows are raw evidence, so several rows can belong to one counted incident.

Family and combined-status filters compose with other Events filters before `offset` and `limit`. Like execution, profile and free-text filters, they scan at most 10,000 source rows per request, so a sparse match can return a short page at that bound. Exact incident-ID drill-downs use a separate lookup and skip those broader filters.

### Run the incident-grouping benchmark

Run the capped-population timing benchmark explicitly in release mode:

```sh
scripts/build-budget.py -- cargo test -p orbit-store --release --test store capped_scoreboard_population_groups_within_half_a_second -- --ignored --nocapture
```

It groups 10,000 events with 1,200 cross-run citations and asserts a 500 ms bound. It is excluded from ordinary test runs so debug builds and competing CI tests do not make a wall-clock check flaky.

<a id="storage-and-durability"></a>

## How audit storage handles write failures

Audit events live in SQLite (`~/.orbit/orbit.db`), not in the JSONL process log. The global store holds two audit tables:

- `audit_events`: one row per CLI or MCP invocation, written by an RAII guard so even crashes record a failure row.
- `v2_audit_events`: the run → step → activity envelope tree, keyed by `run_id`.

How Orbit handles a failed audit insert depends on the execution boundary:

| Boundary | Behavior when the audit insert fails |
|---|---|
| CLI RAII guard unwinding | Warns without masking the command result. |
| Tool that already failed | Keeps the tool's implementation error authoritative. |
| Read-only tool that succeeded | Returns its value and only logs the missing audit row. |
| Mutating tool that succeeded | Retries once through the store busy timeout on `database is locked`. If it still fails, returns success with `audit_warning` instead of `store_error`. |

A mutating tool commits in its own store, separate from the global audit database, so the audit insert cannot share that transaction. Returning `store_error` would not undo the commit, and a retrying caller would create a duplicate ([ORB-16383]; earlier fail-closed report was [ORB-10227]).

When a mutating tool's audit insert fails after retry, `audit_warning` names the committed object (`committed.tool`, `committed.id`, and `code` `audit_row_unpersisted`).

<a id="pruning-safety"></a>

## Prune old audit history

**Warning:** `orbit audit prune` permanently removes audit history older than the requested window. Export or back up `~/.orbit/orbit.db` first when that history may be needed for incident review.

```sh
orbit audit prune --older-than 90d --confirm
```

## Related references

- [Recover stuck job runs](./RB-18-stuck-job-runs.md)
- [Back up and restore Orbit state](./RB-17-state-and-backup.md)
- [Inspect and retain logs](./RB-12-logging.md)

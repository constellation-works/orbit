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
- `origin_session_id` groups MCP calls, and `trace_id` correlates audit rows. Identify a tool call by its `execution_id`, which linked authorization rows record as `dispatch_execution_id`. Federated routed calls may also carry the compatibility `mcp_call_id`.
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
| Source-inspection fetch timeout holds | `expected` | Matches `source inspection: process timed out after` at message start, past the dispatcher's wrappers. The bounded full-ancestry fetch ran past its deadline, so the run holds (`source_inspection_fetch_timeout`) for a later admission. Mid-prose quotes (such as plugin stderr) stay `unexpected`. |
| Retained-branch source repair holds | `expected` | Matches a `candidate_resume` refusal whose whole reason is `source repair refused: retained local branch moved`, at message start, past the dispatcher's wrappers. The run holds (`delivery_source_repair_decision`) for an operator decision. Other `source repair refused:` integrity or authority refusals, text with extra detail, and mid-prose quotes (such as plugin stderr) stay `unexpected`. |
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

### Audit reservations

Before a mutating tool runs in the process that records it, Orbit reserves its audit record in `audit_reservations`, under the execution id its `audit_events` row will carry. The reservation holds identity and correlation only: tool, entry point, role, workspace, task, run and activity ids, the process id with its start identity, a brokered caller's pid, and the host, plus the call's `target`, and, for a resident's write that names another covered workspace, its `destination_workspace_id`: the workspace the write was resolved to before the call ran, while `workspace` stays the authenticated workspace the call came from. Inside the call the destination is resolved again, and the call is refused if it no longer resolves to the reserved workspace. The `target` is the identifier fields of its input (task, run, decision, reservation, friction, claim, request, session and machine ids, plugin, auto-task or config key names, pull request number, branch and similar) as `field=value` pairs, taken from the parsed input before the tool runs. Only those fields are read; a value that is not a short identifier, or that the shared redaction would change, shows as `(omitted)`. A call whose input names none stores `(no identifier)`. The target is for investigation only: it never decides an outcome or matches a row. The reservation holds no other input, and no output or free text. Read-only tools make no reservation.

- **Reserve.** One short write transaction, committed before the tool runs. A lock that outlasts one busy timeout is retried once. If the reservation still fails, the call is refused before the tool runs, with an error that says nothing was changed and names the audit database. A busy or locked database can clear by itself, so the error says the call can be retried; a read-only or access-denied one must be made writable first, and the error keeps that classification.
- **Keys.** A call brokered for an agent's run carries a key its caller made for it. The reservation claims it in `audit_call_keys` (origin, run, workspace, key, execution id, tool, input digest and time) in the same transaction. A second call under a claimed key is refused before it runs, and writes no row: `call_key_reused` when its tool and input match, `call_key_mismatch` otherwise. Each refusal names the claiming call's execution id and is logged as a warning. Inside the run, `orbit tool call-state --key <key>` shows what became of that call (pending, unresolved, completed, or unsettled while a step it began has no receipt), and `orbit tool call-state` lists the run's newest keyed calls; neither shows another run's calls. A claimed worker's call carries its key to the task's owner, which claims it in its own `audit_call_keys` under origin `claim` and the worker's bound run; for an unsettled call, `orbit tool call-state --key` also shows the owner's answer (`owner: …`, or `unreachable` when the owner could not be asked). A claim stays while its call is reserved, and goes with the call's row when retention prunes it.
- **Complete.** After the tool returns, its row is inserted and its reservation deleted in one transaction. If that fails, the result is as in the table above and the reservation stays.
- **Steps.** While a reserved call runs, each commit it makes on its own thread to the `orbit.db` that holds its reservation records the call's next step in `audit_steps` (execution id, step number, time, kind `store_commit`, and the source location of the write) inside that commit's transaction. A step that cannot be written fails its commit, so a recorded step is a commit that happened. The reservation and the completion are audit bookkeeping, never steps, and a nested call records under its own reservation only. A write to a task bundle (`task.yaml`, its documents and its event and comment logs) records its step before it changes a file, as `prepared`, with kind `task_bundle`, the task as `target`, and the write's `generation`, a number per task that rises with every write and is never reused. The bundle's `.pending-write.yaml` journal names the same step. The write commits when it publishes a changed `task.yaml`, or else when its journal durably says committed. An artifact put is two such writes, each its own step: the first writes the artifact files and commits when it publishes the changed artifact manifest, and the second updates `task.yaml`. If the second fails, the first stays committed and its artifacts stay shown. Still holding the task's write lock, the writer stores the step's receipt (`committed`, or `aborted` after a rollback) and only then removes the journal. A step left `prepared` has no receipt: its outcome is unknown. The next writer of that task settles the journal first, from the journal alone, and stores the receipt; a journal it cannot decide, or a receipt that disagrees with one already stored, is refused, and the journal and the bundle stay as found. Deleting a task, and an import that replaces a task's bundle, settle its journal the same way first. Import does not open the host store, so it refuses to replace a bundle whose journal holds a call's step; any ordinary write to that task settles it, and the import can then be run again. A commit the call makes to the task registry (`tasks/index.sqlite`) or the recovery authority (`authority.db`) records its step in that database's own `audit_steps`, inside the commit's transaction, with kind `registry_commit` or `authority_commit`; each database numbers the steps it keeps. A task's creation commits when it is registered, so its registration is one of these steps. An effect the call starts outside these databases is recorded as its step in the `orbit.db` that holds its reservation before it is attempted, as `prepared`, with the effect as `kind` and what it acts on as `target`, and settled by its receipt, kept in `receipt`: `committed` when the receipt shows the effect was made, `aborted` when it shows it was not. The effects are merging a pull request pinned to its head (`pull_request_merge`, the receipt is the merge commit), refreshing a delivery branch pinned to its previous head (`pull_request_refresh`), closing a pull request (`pull_request_close`), re-requesting failed checks (`check_rerun`), a tool call delivered to a remote owner (`remote_owner_call`, settled by the owner's answer, an error answer included; a read-only tool is no effect), starting a worker run (`worker_run`, named by its run id; the worker's own work stays under its run), a child process of `orbit.command.exec` or `proc.spawn` (`child_process`, whose exit is the only receipt, since what it changed is not known), a plugin tool's call to its backend (`plugin_call`, settled by the backend's answer or exit, naming any secret it stored; a read that got no answer is settled by whether a secret was stored) and pushing a cancelled run's review branch (`branch_push`). A step that cannot be written refuses the effect. An effect without a receipt, such as a forge request or a pushed branch whose answer was lost, a remote call lost after it was sent, or a plugin call that timed out or was cancelled, stays `prepared`: whether it was made is unknown. Nothing is attempted again. Writes to caches derived from other records record none. A reservation made by an Orbit that did not record steps has `records_steps` unset: its call's commits are not known.
- **Resolve.** `orbit gc audit --confirm`, and the `store-gc` routine that runs it, first pass over held reservations. One whose own call already has a row (same execution id, tool, entry point, process and host) is deleted. One whose process has ended on this host, judged by its pid and start identity, is marked unresolved once (`unresolved_at`) and kept. A process that ended proves neither that the change was made nor that it was not, so no row is written for it and nothing runs the tool again. Concurrent passes mark once. A reservation whose process is still alive, or whose liveness cannot be probed, stays pending: a long-lived server can outlast a call that finished without recording its row. Audit retention deletes rows, never reservations; a pruned row's steps go with it, a held call keeps its steps, a row whose call still has a `prepared` step is kept until that step has its receipt or, for an effect, until the operator records a finding on the row, and the audit row that a standing plugin load refusal began with is kept while that refusal stands. The task registry and the recovery authority then delete their steps older than the cutoff whose call `orbit.db` no longer holds, by reservation or row; `orbit audit prune` does the same.
- **Read.** `orbit audit stats` counts pending and unresolved reservations and lists each unresolved call (time, tool, execution id, target, the run's task, and its destination workspace when it has one), with the commits it recorded as steps in every database, in the order they were recorded, each task bundle write with its receipt or `unknown, no receipt`, or a note that its steps were not captured; `--json` adds a `reservations` array with each one's `state`, `target`, `destination_workspace_id`, `records_steps` and `steps` (each with `kind`, `code_path`, `target`, `generation`, `outcome` and `receipt`). It also lists each call that completed while one of its steps has no receipt (time, tool, execution id and status) with its steps, each effect with its target and its receipt (`made: …`, `not made: …`, or `unknown, no receipt`); `--json` adds these as `held_calls`, each with `execution_id`, `timestamp`, `tool_name`, `command`, `status` and `steps`. It computes the state and writes nothing. For an unresolved call, check whether the named tool's change was made on its task or target.
- **Settle.** Once the operator has checked an unresolved call's effect, `orbit audit resolve <execution-id> --finding made|not-made|partial --note <what was checked>` writes its one final row and deletes its reservation in one transaction. The row takes the reservation's identity and correlation, the finding's status (`made` is a success, `not_made` and `partial` failures) and the redacted note, and is marked as the owner's finding (`owner_resolution` in JSON, `Owner's finding` in `orbit audit show`), not an outcome Orbit observed. Only an operator may run it, and the note is required. A pending call, whose process may still be running it, is refused. Repeating it with the same finding changes nothing; a different finding is refused. A completed call that has an effect with no receipt is settled by the same command: its row is marked with the finding and the redacted note, and is no longer held from retention. The step keeps no receipt. It is refused while a task write of the call is still being settled, and for a completed call with no unknown effect, whose row is the outcome Orbit observed. Nothing runs the call again, and its steps stay with the row.

`orbit doctor`'s `audit-reservations` row warns while a call has held its reservation for over 15 minutes or any call is unresolved, with separate counts, naming an unresolved call's destination workspace when it has one. It does not count a reservation of a built-in tool this Orbit declares read-only, unless the call recorded a step: an older Orbit reserved some reads, such as the `github.*` ones. The row says how many it left out. They stay in `orbit audit stats` until `orbit audit resolve <execution-id> --finding not-made --note <why>` settles each one. A run's broker finalizing a stale run a wait is waiting on reserves that as `orbit.run.stale_finalize`, with the run as its target and the waiting run as its run id, and no brokered peer: it is the host's own act, never a caller's, and a caller naming that operation is refused.

### Reports from a run's caller

Inside an agent's run, beside the run's broker, a nested `orbit` writes no audit row of its own: the run's host owns the stores. Each invocation it observed and the host did not run, such as an external tool, a read, a wait, a busy or unreachable broker, a refused plain command, or a command whose runtime did not open, is sent to the host as a report. The host stores it with its own identity for the run (execution id, time, workspace, task, run, activity, role, pid, host and the caller's pid) in its own table, apart from the audit events, and keeps one report per run and caller key: a report resent after its answer was lost is stored once. `orbit audit list --reported` lists them (`--since`, `--tool` and `--limit` apply).

A call that runs in the caller has no reservation; if its process ends first, nothing is reported. A report never reserves, completes or deletes a reservation.

A report says what a caller said, not what happened. No audit listing, export, statistic, dashboard view or recovery path reads it. `orbit audit stats` prints `Caller reports: N (not included above)` (`caller_report_count` in JSON) and the dashboard summary carries `caller_reports`. Pruning audit history prunes reports by the same age. A report that fails prints `warning: audit report not delivered: …` when the host has none, or `warning: audit report delivery unknown: …` when its answer was lost and the host may hold it; an MCP call that succeeded carries the warning in `_meta.orbit.audit_warning`. The command's own result is unchanged.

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

---
id: RB-12-logging
type: runbook
summary: Locate, filter, rotate, and retain Orbit process and routine-sweep logs.
reader: "an operator looking for Orbit process or routine-sweep logs, or checking why logs are missing or growing"
question: "where are Orbit's logs, how do I read and filter them, and how do they rotate?"
tags: [operations, logs, tracing, rotation, routines]
paths: ["crates/orbit-common/src/observability/log_record.rs", "crates/orbit-common/src/observability/log_rotation.rs", "crates/orbit-web/src/request_trace/mod.rs", "crates/orbit-core/src/app/routine/sweep/tick/run.rs"]
related_features: [auditability, routines]
related_artifacts: [ORB-00423]
last_validated: 2027-01-01
created_date: 2026-07-16
---

# Inspect and Retain Logs

Run `orbit log` to read or filter logs, diagnose missing events, or verify process and routine-sweep log retention. Orbit writes structured operational JSONL to `~/.orbit/state/logs/orbit.jsonl` (with `orbit-agent.jsonl` beside it for `orbit run logs --follow`), rotates both by fixed size and age caps, and keeps operational readers (`orbit log`, `/api/log`, `/api/log/stream`, the Log tab and the bottom status bar) on `orbit.jsonl` only.

```sh
orbit log -n 100                        # four-column view of recent events
```

**On this page**

- [Read and filter logs](#read-and-filter-logs)
- [Follow a dashboard request by its trace ID](#follow-a-dashboard-request-by-its-trace-id)
- [Locate the process log feeds](#locate-the-process-log-feeds)
- [Read logs in the dashboard and Errors tab](#read-logs-in-the-dashboard-and-errors-tab)
- [Check rotation, retention and SSE resume](#check-rotation-retention-and-sse-resume)
- [Check routine sweep logs on macOS and Linux](#check-routine-sweep-logs-on-macos-and-linux)
- [Verify active logging and retention](#verify-active-logging-and-retention)
- [Related references](#related-references)

## Read and filter logs

Use `orbit log` to read the active operational JSONL (JSON Lines) feed, or filter the sink directly with `jq`:

```sh
orbit log -n 100                        # four-column view of recent events
orbit log -f --level warn               # follow, warnings and up
orbit log --target orbit.policy --since 1h
orbit log --json                        # raw JSONL lines

# jq directly on the sink:
jq -r 'select(.level=="ERROR")
       | "\(.timestamp) \(.target) \(.message)"' ~/.orbit/state/logs/orbit.jsonl
```

`RUST_LOG` controls the tracing filter for any Orbit process. For example, `RUST_LOG=debug orbit task list` uses standard `EnvFilter` syntax.

Before diagnosing a missing or unexpected log, confirm five things:

- the actual `orbit` binary path;
- the reader path (`--path` or `$ORBIT_LOG_PATH`);
- `RUST_LOG`;
- the selected root (`--root` or `ORBIT_ROOT`); and
- the config file used by the process.

### How `orbit log` reads, follows and caps lines

`orbit log` reads the active operational feed (`orbit.jsonl`) only; it never merges `orbit-agent.jsonl`. Passing `--path` or `$ORBIT_LOG_PATH` reads another single sink. Use `orbit run logs <run_id>` (or `--follow`) for an agent's own output.

When the operational feed does not exist, `orbit log` exits non-zero with `orbit log file not found`, with or without `-f`.

In follow mode (`-f`), `orbit log` handles file replacement and truncation automatically:

- It drains the open file after a rename, waits if the active path is temporarily absent, and follows the replacement from its beginning.
- If the open file shrinks below the read offset, it restarts from the beginning.
- Filters and output mode continue to apply across rotations.
- Incomplete records wait for a newline; unfinished bytes from an archive or truncated file are discarded when switching to new contents.
- Writes to an archive after switching to the replacement are not followed.

`orbit log` admits at most 1 MiB per JSONL record, excluding the newline, in history and follow mode (including `--lines 0`). Larger records are silently skipped through their next newline, like malformed JSON.

An oversized incomplete record stays in discard mode across EOF polls without retaining more bytes. Rotation or truncation resets that state, and later ordinary records still pass through the selected filters and output mode.

## Follow a dashboard request by its trace ID

Every request to the dashboard has one trace ID: `tr_` and 24 lowercase hexadecimal digits. The page draws it for each request that can change something and sends it as `X-Orbit-Trace-Id`. The server draws one for every other request, and in place of a value of another form. The answer carries the ID in the same header, and a refusal also in its body as `trace_id`. On the page, a refusal and a lost answer show the ID with a **Copy** button.

The ID grants no rights, and a second request with the same ID runs again.

1. Copy the ID from the page.
2. Read its log lines on the dashboard's host, and on the host the request was forwarded to:

   ```sh
   jq -c 'select(.trace_id=="tr_0123456789abcdef01234567")' ~/.orbit/state/logs/orbit.jsonl
   ```

   `host` names the machine that wrote a line, and `forward_host` the host the request went on to.

3. Read the audit rows on the host that did the work. They include the write and the calls an approved act ran:

   ```sh
   orbit audit list --since 1h --limit 1000 --json | jq '.[] | select(.trace_id=="tr_0123456789abcdef01234567")'
   ```

### The request line

A dashboard request leaves one line, with target `orbit.http`, when it ends:

| Request | Line |
|---|---|
| One that can change something, and did | `INFO` |
| One that can change something, refused or failed, or whose client left first | `WARN` |
| A read answered with a 5xx status, or one that took over 5 seconds | `WARN` |
| Any other read, and an event stream | None |

`orbit log --target orbit.http` lists them. The message starts with the action in words and the task when it is known, such as `Approve task ORB-1: done`. Its `fields` are these and no others:

| Field | Meaning |
|---|---|
| `action` | Fixed name of the button, such as `approve_task`. The server takes it from the route and the method, and where one route serves several buttons, from a fixed word in the request. `other_write` stands for a write no button makes. Absent for a read. |
| `method`, `route` | The method and the route pattern, such as `/api/tasks/{id}/approve`, or `<unmatched>`. Never the address itself. |
| `status`, `code` | The status answered and a refusal's stable code. |
| `duration_ms` | Time from the request's arrival to its answer. |
| `forward_host` | The registered name of the host the request was forwarded to. |
| `aborted` | `true` when the client left before the answer. Whether the action took effect is then shown by the audit rows, not by this line. |

Addresses, headers, cookies, bodies, press tokens and words typed by the operator are in none of them.

<a id="process-log-feeds"></a>

## Locate the process log feeds

Ordinary Orbit processes append structured tracing events to two home-global JSONL feeds with independent byte budgets. That covers the CLI, `orbit web serve` (the dashboard server) and the MCP (Model Context Protocol) server:

```text
~/.orbit/state/logs/orbit.jsonl        # operational events
~/.orbit/state/logs/orbit-agent.jsonl  # agent stdout/stderr relay
```

| Feed | Contents | Full-queue behavior | Per-file cap | Archive cap | Archive name |
|---|---|---|---|---|---|
| `orbit.jsonl` | Operational tracing events | Drops new lines so a slow disk does not stall tracing | 100 MiB | 500 MiB | `orbit.jsonl.<UTC-timestamp>` |
| `orbit-agent.jsonl` | Agent stdout/stderr relay (`agent_output` field) | Blocks the emitter so a burst cannot discard relay lines | 50 MiB | 200 MiB | `orbit-agent.jsonl.<UTC-timestamp>` |

Relay targets and `RUST_LOG` filters keep their existing behavior; the reserved `agent_output` tracing field routes stdout/stderr records to `orbit-agent.jsonl`.

### Managed-run `--root` and `ORBIT_ROOT` diversion

An Orbit-managed run (a job run executed by Orbit's pipeline) normally uses its inherited registry root for both feeds. If that run starts Orbit with a different explicit `--root` or `ORBIT_ROOT`, both feeds are written and read under that selected root's `state/logs/` directory instead.

That keeps a scratch invocation's startup tracing out of the inherited registry. The diversion requires managed-run context; an unmanaged command's `--root` or `ORBIT_ROOT` keeps the home-global paths above.

### Line format, redaction, 2 KiB cap and expected skip levels

Each line is one JSON object with these keys at its top level. Everything else an event says stands under `fields`.

| Key | Present | Meaning |
|---|---|---|
| `timestamp`, `level`, `target`, `message` | Always | When, how severe, which part of Orbit, and the text |
| `host` | Always | The machine that wrote the line: `[machine] name` from `config.toml`, else its hostname. A process reads it once, so a renamed host shows after a restart. |
| `source` | Always | How the action entered Orbit: `dashboard`, or `unknown` where that is not told. Lines that follow from an action keep its source, also on the host it was forwarded to. What a caller says about itself does not change it. |
| `trace_id`, `workspace_id`, `task_id`, `run_id` | When known | What the line is about |

Only dashboard requests have a source other than `unknown` today. Lines of the CLI, the MCP server, agents, the scheduler, and the dashboard's own start and maintenance say `unknown`.

Lines written by earlier versions have `message` and the IDs under `fields`, the run as `job_run_id`, and neither `host` nor `source`. `orbit log`, the Log view and the Errors tab read both forms. A `jq` filter over old archives needs `(.message // .fields.message)`.

Secret-looking values in both event fields and tracing span attributes are redacted before reaching the sink or stderr:

- environment variables matching `TOKEN`, `SECRET`, `PASSWORD` or `API_KEY`;
- `Authorization`, `x-api-key`, `x-orbit-press-token`, `Cookie` and `Set-Cookie` headers;
- press tickets in an address (`#press-ticket=`, `?press-ticket=`, `&press-ticket=`);
- JSON `claim_token` fields; and
- `sk-…` and other high-confidence provider keys.

Every operational JSONL line (`orbit.jsonl`) is cut to at most 2 KiB (including its trailing newline) after redaction, never before, so a secret crossing the cut cannot survive in part. A cut line stays valid JSON, keeps its top-level keys, preserves reader-queried fields (`event_id`, `step_id`, etc.) by shrinking large string fields first, and adds `"truncated": true`. `orbit-agent.jsonl` keeps its existing relay lines uncut for `orbit run logs --follow`.

Two skip events intentionally log below `WARN` after their first notice:

- Plugin-inactive auto-task skips warn once per workspace, definition, plugin and seeded plugin version. Warned keys persist in the workspace's `state/auto-tasks.json`, so later scheduler passes (including each new clock-tick process) log the skip at `DEBUG`.
- A settlement pass logs `could not settle a task from its merged delivery pull request`, `could not record external-merge settlement refusal`, and `could not land a task's delivered pull request` at `WARN` the first time a task's reason is seen, and again as soon as that reason changes or the refusal ends and later returns. The first line keeps its level and fields. While the reason stays the same, those lines are not repeated. Once an hour, while any tasks are still waiting, the pass logs one `WARN` line, `settlement pass refusals still waiting`, naming the pass (`settle` or `land`), how many tasks are waiting, how many repeats were skipped, and a short reason breakdown. A coded settle refusal is remembered in the task's history. The other refusals, and the time of that hourly line, are persisted in the workspace's `state/auto-tasks.json` under `settlement_refusals` (not kept only in process memory), so a process restart or a new clock-tick process keeps suppressing unchanged refusals and keeps its hourly-summary anchor. Overlapping passes (for example a clock tick running alongside an admission pass or `orbit task settle-merged`) serialize per-key load, decision, merge, and save under `.auto-tasks.json.lock`, so an older overlapping pass does not drop newly observed keys, roll back a concurrent reason update, or move the hourly-summary timestamp backward. Only deleting or corrupting the cursor file, changing the refusal reason, or having the refusal end and later return logs a non-coded refusal again; a missing cursor file logs each current refusal once and is then written so the next tick stays quiet. An unreadable or malformed file is left unchanged: the pass still runs, and every current refusal is logged rather than hidden. Deleting or corrupting the file does not repeat a coded settle refusal whose matching history entry is still in the task's current status.
- A job step skipped because its `when:` guard was false logs `orbit.job.step_skipped` at `INFO`. Other skips, such as a step a resumed run already completed, stay at `WARN`.

## Read logs in the dashboard and Errors tab

### Snapshot and Errors tab scanning

The dashboard log snapshot (`/api/log`), SSE stream (`/api/log/stream`) and Errors tab (`/api/diagnostics/errors`) read the operational feed (`orbit.jsonl`) only; agent output stays in the run's own output and `orbit-agent.jsonl`. Readers skip malformed JSON, non-UTF-8 lines and records larger than 1 MiB excluding the newline, keeping valid records on either side.

Reverse scans use bounded memory and linear work even for oversized records. Recent metrics and friction diagnostics readers use the same record cap. File access and read errors still fail the request.

`/api/log` reads only the active file. The Errors tab also reads rotated archives that reach into its window. It stops at each archive's first record older than the window (with a 60 s margin for out-of-order timestamps) and skips archives last written before the window.

### Errors tab `coverage_since`

`coverage_since` is the start of complete coverage across both sources: the latest of the requested window start, the process-log boundary, and the stderr boundary.

Either boundary moves later than the window start when its source stopped short:

- retention pruned the start of the window;
- the process-log scan hit its match cap; or
- the stderr audit-event scan or the 256-blob stderr read cap stopped early.

Coverage can therefore start inside the last hour even while older process logs remain. The Errors panel body shows "covers since" with that instant, repeated in the count summary tooltip; the single-line header omits it.

### Tasks dock Log view and status bar

The Tasks dock's **Log** view (`#tasks?dock=log`) and the bottom status bar read the operational feed (`orbit.jsonl`) only and put the message before structured context. Agent output does not appear in either view; inspect what an agent printed on its run page or with `orbit run logs <run_id>`.

- Targets show their last segment; hover for the complete target.
- Home paths use `~`, and managed worktree paths show the run and relative path; tooltips keep the full value.
- The status bar holds the newest operational event, so Orbit warnings and errors stay visible across every tab.

<a id="rotation-and-retention"></a>

## Check rotation, retention and SSE resume

### Rotation triggers and fixed caps

Rotation is size-based and implemented in `crates/orbit-common/src/observability/log_rotation.rs`.

- Long-lived commands (`mcp serve`, `mcp listen`, `web serve` and `clock tick`) rotate at startup. A legacy unit that invokes the hidden `orbit sweep` compatibility alias instead of the canonical `orbit clock tick` rotates the same way at startup.
- Short-lived commands check the active file on their first JSONL write and rotate it only if it exceeds the per-file cap.
- Writers recheck size and reopen after each MiB written, so long-lived producers also enforce the cap.
- The active file is renamed to `orbit.jsonl.<UTC-timestamp>` or `orbit-agent.jsonl.<UTC-timestamp>`.
- Archives older than the 7-day retention window are deleted first, then the oldest archives are deleted until the total-size cap holds.

Operational caps are **100 MiB per file, 500 MiB of archives and 7 days retention**. Agent relay has its own **50 MiB per file and 200 MiB of archives**, so transcript volume cannot evict operational events.

Both feeds share the 7-day age limit, and either feed can prune sooner when its size budget fills. These size and age limits are fixed in code and are not tunable.

The former `runtime.log_retention_days`, `runtime.log_max_total_mb` and `runtime.log_max_file_mb` keys are ordinary unknown settings that warn on load. Delete them from `~/.orbit/config.toml` or run `orbit doctor --fix-retired-config-keys`.

### SSE stream cursors and rotation-safe resume

Log snapshots return an opaque `cursor` that binds the operational feed's complete-record byte offset to the identity of the open file scanned by that snapshot (`<offset>@<generation>`). Pass it as `/api/log/stream?cursor=<URL-encoded cursor>`.

Each SSE (Server-Sent Events) event's `id` is the next opaque cursor, and `Last-Event-ID` overrides the query cursor on automatic reconnect. The dashboard saves this full ID when closing a hidden tab's stream and sends it again when the tab becomes visible. Switching hosts clears the cursor and loads that host's snapshot.

| Situation | Stream behavior |
|---|---|
| Same open file | Resumes after complete records without duplicates; incomplete records wait for a newline. |
| Generation mismatch (rotated) | Replays the active operational feed from its beginning, even if the replacement grew past the saved offset. |
| File shrunk below cursor | Resets the feed to its beginning. |
| Truncated and regrown past cursor between polls | Not detectable by file identity. |
| Late writes to an old archive | Not replayed after the reader switches to the replacement. |

Identity and extent come from the same open handle, so rotation between a snapshot and stream open behaves like disconnected rotation. Unix uses device and inode for generation identity; other platforms use file creation time (an unavailable creation time fails the read).

Legacy numeric fields (`offset`), query parameter (`from`) and older numeric `Last-Event-ID` values remain accepted. They keep historical seek and shrink detection, but cannot detect a larger replacement on reconnect.

Clients needing rotation-safe resume must use the opaque snapshot cursor, URL-encode it in the query cursor, and preserve the whole SSE ID rather than parsing it as a number. Malformed IDs fall back to the query cursor, then the byte parameter.

<a id="routine-sweep-log-on-macos"></a>

## Check routine sweep logs on macOS and Linux

On macOS, the `com.orbit.sweep` launchd agent installed by `orbit clock install` redirects `orbit clock tick` stdout and stderr to a separate file, not the JSONL sink:

```text
~/.orbit/logs/sweep.log
```

Four behaviors keep it bounded on an always-on host ([ORB-00423]):

- `orbit clock tick` is quiet by default: it prints noteworthy routine rows (fires, retries, baselines and errors) and noteworthy auto-task rows (baselined rows, mints and errors), any delivery settlement rows (`<task> (<source>): settled — PR #<number>`), and separate deadline-exceeded or lock-held notices when they occur. Settlement rows appear even when no routine was due and without `--verbose`; they are the reason a tick with no due schedules can still print a successful delivery settlement. Workspace load diagnostics are separate from those scheduler report rows and go to stderr (so they reach `sweep.log` together with stdout): a partial failure prints one `load error [<source-workspace>] …: <message>` line per failed load (with the failing path in parentheses when known), while a sweep that discovers workspaces but loads none prints the single aggregate `sweep.no_workspace_loaded: orbit <version> loaded 0/<n> workspaces; first error [<workspace>]: <message>` instead and exits nonzero. Load errors also suppress the idle heartbeats: when any load error is present, a tick prints neither heartbeat below, so one healthy idle workspace beside one failed checkout shows the load-error line(s) and the `clock tick timing:` line, with no heartbeat. When nothing else would print and there are no load errors, an empty sweep prints `clock tick[<machine>]: no schedules configured`; if only non-noteworthy rows remain, it prints the count-based `clock tick[<machine>]: <n> routine(s), <n> auto-task(s), nothing due` heartbeat. A visible auto-task baseline row is noteworthy and therefore takes the place of the idle heartbeat. For example, retired routine rows are suppressed and excluded from the routine count, so a tick with only retired routines prints `0 routine(s), 0 auto-task(s), nothing due`. `--verbose` instead prints every routine and auto-task row, including skipped or not-due ones (`--dry-run` does the same); settlement, deadline and lock-held notices are not verbose-only. In table and plain modes, every finished pass appends one trailing `clock tick timing: …` line alongside the noteworthy rows, idle heartbeats, lock-held/deadline notices, or load-error diagnostics above. A pass that fails before it has a report (for example, on an unreadable scheduler store) prints that line as its only stdout line; in `json` and `ndjson` modes its stdout stays empty and its JSON error object goes to stderr. A pass that exits 1 with a report (no workspace loaded, or the deadline ran out) keeps the report on stdout in every mode, with no JSON error object; its `sweep.no_workspace_loaded` row and load errors stay on stderr. See [Read the pass timing line](./RB-10-health-checks.md#read-the-pass-timing-line).
- Each pass rolls and prunes `sweep.log` using the same rotation machinery and fixed operational caps (100 MiB per file, 500 MiB of archives, 7 days) as `orbit.jsonl`. Archives are named `sweep.log.<UTC-timestamp>`.
- Consecutive clock ticks refused by an older executable generation log one summary line when that generation releases its pin. The line gives UTC start, end, last refusal, refused tick count, and that the executable changed under live Orbit processes. `~/.orbit/.generation-clock-hold.json` holds the active record across tick processes.
- A tick refused outright because a breaking migration cannot run beside live processes is not quiet. Each logs `clock tick refused by upgrade admission` with the run of refused ticks and the refusal. The same hold record keeps the latest refusal for `orbit doctor`'s `clock-unit` row.

On Linux, the sweep unit logs to the journal, which rotates independently.

<a id="verification"></a>

## Verify active logging and retention

1. Confirm that the effective active log path exists and receives a new expected event.
2. Compare the active file and archives against the fixed per-file, total-size and age caps.
3. Check rotation triggers: global JSONL rotation walks archives from long-lived processes (`mcp serve`, `mcp listen`, `clock tick`, `web serve`) and on first write when the active file is over budget. A legacy unit invoking the hidden `orbit sweep` alias triggers the same startup archive rotation as the canonical `orbit clock tick`. Sweep-log rotation runs opportunistically on each pass.
4. Do not expect short-lived commands that never log, including `orbit --help`, to open the JSONL file.

## Related references

- [Inspect the audit trail](./RB-01-audit-trail.md) for durable invocation and pipeline events.

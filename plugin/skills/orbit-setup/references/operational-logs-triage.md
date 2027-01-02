# Operational logs: triage

## Contents

- [Identify the Source](#identify-the-source)
- [Quick Host Triage](#quick-host-triage)
- [Global JSONL Tracing](#global-jsonl-tracing)
- [Audit Event Log](#audit-event-log)
- [One Job Run](#one-job-run)
- [Archive-Pruning Warning](#archive-pruning-warning)
- [Incident Record](#incident-record)

Use for host-level incidents: an `orbit-sweep` service failure, a JSONL tracing
warning, a missing log file, or which evidence to inspect. For a failed job
run, start with [run-debugging-triage.md](../../orbit-orchestrate/references/run-debugging-triage.md); the run bundle usually
beats host logs.

Runtime state is evidence: do not edit `~/.orbit/state/`, `.orbit/state/` or
the system journal to silence a warning. Logs can hold task content and
command output; report only decisive lines.

## Identify the Source

Four evidence sources (plus, on Linux, each run's [worker scope](operational-logs-containment.md#worker-resource-containment)):

| Source | Contents | First inspection |
| --- | --- | --- |
| OS service log | `orbit-sweep` starts, exits, and scheduler output | Linux: `journalctl --user -u orbit-sweep.service`; macOS: the launchd sweep log |
| Global JSONL trace | Structured tracing from Orbit processes | Usually `~/.orbit/state/logs/orbit.jsonl` and rotated archives; in a managed run with a different explicit `--root` or `ORBIT_ROOT`, that root's `state/logs/orbit.jsonl` and archives |
| Audit event store | Persistent CLI invocation metadata | `orbit audit list --since 1h --status failure` |
| Job-run evidence | One pipeline's state, events, stdout/stderr, and blobs | `orbit run show|events|trace|logs <run_id>` |

`orbit-sweep` is short-lived; a journal warning alone does not mean the
scheduler failed. Check its exit status and the next sweep line.

## Quick Host Triage

Set the global root once so every command inspects the same installation:

```bash
orbit_root="$HOME/.orbit"
orbit --version
date -u +'%Y-%m-%dT%H:%M:%SZ'
```

On Linux, inspect the user service and its recent journal:

```bash
systemctl --user status orbit-sweep.timer orbit-sweep.service --no-pager
systemctl --user cat orbit-sweep.service
systemctl --user show orbit-sweep.service -p ActiveState -p Result \
  -p ExecMainStartTimestampMonotonic -p TimeoutStartUSec -p KillMode
journalctl --user -u orbit-sweep.service --since '1 hour ago' --no-pager -o short-iso
journalctl --user -u orbit-sweep.service --since '1 hour ago' --no-pager -o short-iso \
  | rg -n -C 4 'WARN|ERROR|failed|panic|No such file'
```

`orbit clock status` and the doctor's `clock-unit` row flag a tick running
past its five-minute budget, a failed service start, or missing recovery
settings; the row also flags a disabled or inactive systemd timer, and on
macOS an unloaded launchd agent or a `sweep.log` older than the tick
interval. `orbit clock enable` re-arms it. `orbit clock status` still reports
an operator pause as `paused`.

An exhausted cooperative budget exits nonzero and names deferred workspaces
(`deadline_exceeded`, `skipped_workspaces` in JSON). A synchronous operation
that never returns hits systemd's ten-minute startup timeout, which kills the
service group so the timer recovers. Expect a finite `TimeoutStartUSec` and
`KillMode=mixed`; `orbit clock repair` rewrites older units and preserves a
paused clock.

Fetch timeouts kill the command's process group, including `git-remote-http`;
lock waits consume the source pass's 30-second budget.

On macOS the clock installer redirects sweep stdout/stderr to a file:

```bash
launchctl print "gui/$(id -u)/com.orbit.sweep"
tail -n 160 "$orbit_root/logs/sweep.log"
```

If the service is absent, verify the configuration without firing a routine:

```bash
orbit routine list
orbit clock tick --dry-run
```

## Global JSONL Tracing

The JSONL sink is separate from the sweep-service log. Its active file and
rename-based archives are disposable; job/run stores are not. Ordinary processes
write operational tracing to the home-global `~/.orbit/state/logs/orbit.jsonl`
and agent stdout/stderr relay to `orbit-agent.jsonl` beside it.

`orbit log`, `/api/log`, `/api/log/stream`, the dashboard Log tab and the
bottom status bar read `orbit.jsonl` only — they do not merge `orbit-agent.jsonl`.
Inspect what an agent printed with `orbit run logs <run_id>` (or `--follow`,
which still reads `orbit-agent.jsonl` alongside stored run captures).

Operational lines in `orbit.jsonl` are redacted (both event fields and tracing
span attributes, including `x-orbit-press-token`, press tickets, `Cookie` /
`Set-Cookie` headers and JSON `claim_token`) and then cut to at most 2 KiB
while staying valid JSON with their fixed keys and `"truncated": true` when cut.

A line has `timestamp`, `level`, `host` (the machine that wrote it), `source`,
`target` and `message` at its top level, and `trace_id`, `workspace_id`,
`task_id` and `run_id` when known; the rest stands under `fields`. Older lines
keep the message and IDs under `fields`, the run as `job_run_id`.

A dashboard refusal or lost answer shows a trace ID (`tr_…`). The same ID is in
the log lines of every host the request reached and in the audit rows of what
it did:

```bash
orbit log --target orbit.http --since 1h
jq -c 'select(.trace_id=="<trace_id>")' "$orbit_root/state/logs/orbit.jsonl"
orbit audit list --since 1h --limit 1000 --json | jq '.[] | select(.trace_id=="<trace_id>")'
```

An Orbit-managed run uses its inherited registry root, but a different explicit
`--root` or `ORBIT_ROOT` diverts both feeds to that root's `state/logs/`,
keeping scratch startup logs out of the inherited registry. Only managed runs
divert; unmanaged overrides keep the home-global feeds. Check the managed
invocation's root when locating its logs.

```bash
# Preferred public reader: recent events, warnings, or one tracing target.
orbit log -n 120
orbit log --level warn --since 1h
orbit log --target orbit.logging.rotation --since 1h

# Inspect archive files and the raw sink only when filesystem detail is needed.
find "$orbit_root/state/logs" -maxdepth 1 -type f -exec ls -lh {} \;
```

The log opens lazily, on the first emitted record. That write checks the active
file's size and starts roll-and-prune only when it exceeds its budget; the
rolling step may check the size again before renaming. Ordinary `orbit --help`
does not open the file when it emits no file-routed diagnostics. Plugin
discovery can emit a warning while help builds the command surface, and that
record can open `orbit.jsonl`.

Long-lived processes separately run rotation and archive pruning at startup,
even when the active file is within budget: `orbit mcp serve`, `orbit mcp listen`,
`orbit web serve`, and `orbit clock tick`.

Fixed limits, not configurable: seven days of archives, 500 MiB archive budget,
100 MiB active-file threshold. If the directory or file is absent, first ask
whether any process should have created it; a missing optional log is not lost
job history.

## Audit Event Log

`orbit audit` queries the persistent CLI-invocation audit store, separate
from the JSONL trace; use it for host-wide command failures, denials and
history:

```bash
orbit audit list --since 1h --status failure
orbit audit list --json --limit 100
orbit audit stats --since 7d
```

For one invocation, list events as JSON (an array; narrow with `--since` and
`--status`) and take the numeric `id`:

```bash
orbit audit list --json --since 1h --status failure
orbit audit show <event_id> --json
```

Replace `<event_id>` with that `id`; confirm the returned `id` matches, then review command, timestamp, status,
exit code and relevant error or target fields. `show` returns the full
record; the list view is a summary.

Use `orbit log` for trace events, `orbit audit` for invocation metadata,
and the run commands below for one pipeline's audit trail.

## One Job Run

When a warning names a `jrun-*` id, inspect that run before linking it to
host logs:

```bash
orbit run show <run_id> --json
orbit run events <run_id> --json
orbit run trace <run_id>
orbit run logs <run_id> --json
```

For a failed, cancelled or stuck run, continue with
[run-debugging-triage.md](../../orbit-orchestrate/references/run-debugging-triage.md) (run bundle, v2 audit trail, blobs and
live-process checks, in order).

## Archive-Pruning Warning

`failed to prune JSONL log archives` comes from the shared rotation helper,
so it can concern the macOS sweep log as well as the global JSONL file.
Identify the process and platform before assuming `orbit.jsonl` is missing.

| Symptom | Confirm | Interpretation and safe next step |
| --- | --- | --- |
| A process cannot open or prune `$orbit_root/state/logs/orbit.jsonl` | `ls -ld "$orbit_root/state" "$orbit_root/state/logs"`; check the process `HOME` | Confirm the same user initialized the global root and the path is readable/writable. Repair permissions or initialization only with explicit approval. |
| Archive deletion reports permission, read-only filesystem, or I/O errors | `find "$orbit_root/state/logs" -maxdepth 1 -type f -exec ls -l {} \;`; `df -h "$orbit_root"` | Retention may no longer bound disk use. Capture the exact path/error; fix capacity or ownership through normal host operations. |
| Warning from `orbit mcp serve`, `orbit mcp listen`, `orbit web serve`, `orbit clock tick`, or another process that wrote a JSONL record | Correlate the process command and run `orbit log --level warn --since 1h` | Global JSONL rotation: inspect the active path, archives, limits, and any concurrent removal of the directory. |

A missing archive directory is ignored by pruning. Scheduler, job-run records,
audit events and the journal remain useful evidence when investigating warnings.

## Incident Record

Keep a report short and reproducible:

```markdown
Observed: <UTC timestamp, host, Orbit version>
Source: <journal | launchd sweep log | global JSONL | audit event store | run bundle>
Scope: <single process | every sweep | one run id>
Impact: <none | scheduler delayed | run failed | retention not enforced>
Evidence: <service exit status, decisive error, relevant path>
Cause: <confirmed cause or clearly labelled hypothesis>
Next step: <specific safe remediation or code change>
```

A host-log warning followed by a successful sweep is not the root cause of an
unrelated pipeline failure.

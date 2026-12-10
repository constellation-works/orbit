---
type: context
summary: "What the worker sandboxes allow (shared Cargo caches, pseudo-ttys), and how to run and tune the weekly host-health auto-task."
reader: "an operator tuning what workers may touch, or running the weekly host-health check"
question: "what can a worker do inside its sandbox, and how do I run and tune the host-health check?"
created_date: 2026-11-27
---

# Sandbox configuration

This page says what a worker's sandbox allows (shared Cargo caches and pseudo-ttys) and how to run and tune the weekly `host-health` check, for an operator.

A worker is the process Orbit starts to run an agent. Its sandbox is `sandbox-exec` on macOS and Bubblewrap on Linux.

**On this page**

- [Share Cargo caches between workers](#share-cargo-caches-between-workers)
- [Use pseudo-ttys on macOS](#use-pseudo-ttys-on-macos)
- [Turn host-health on, off or on another schedule](#turn-host-health-on-off-or-on-another-schedule)
- [What a host-health pass collects](#what-a-host-health-pass-collects)
- [Where host-health reads service names](#where-host-health-reads-service-names)
- [Check hosts other than the owner](#check-hosts-other-than-the-owner)
- [Where findings go](#where-findings-go)
- [What a pass attaches](#what-a-pass-attaches)

## Share Cargo caches between workers

Both OS sandboxes let workers share one Cargo cache. Inside a worker:

| Path | Access |
|---|---|
| `$CARGO_HOME/registry`, `$CARGO_HOME/git` | Read-write |
| `$CARGO_HOME/.package-cache`, `.package-cache-mutate` | Read-write. These are cargo's download locks, so concurrent workers stay serialized |
| `$CARGO_HOME/bin` | Read and execute, never write |
| `$CARGO_HOME/credentials.toml`, `$CARGO_HOME/credentials` | Read-denied |
| `$CARGO_HOME`, `$CARGO_HOME/.global-cache` | Read-only |

`$CARGO_HOME` is the child's variable if you pass it through [`[execution.env].pass`](10-execution.md#executionenv--the-agent-subprocess-environment). Otherwise it is `~/.cargo`.

A sandbox profile is the set of paths a worker may read and write. The cache grant applies only to profiles that already grant some write, such as `implementer`, `unrestricted` and `docs_writer`. Read-only profiles get none:

- `reviewer` reads the workspace but writes nothing.
- `pure_compute` neither reads nor writes the workspace.

On Linux, a cache path missing on the host is skipped, not created.

## Use pseudo-ttys on macOS

The macOS profile allows `pseudo-tty`. It also allows read, write and ioctl on `/dev/ptmx`, and read, write and ioctl on `/dev/ttys[0-9]+`.

So `openpty` and `posix_openpt` work inside a worker. A test that drives a CLI through a real terminal is one use. Other PTYs remain subject to normal OS checks. Linux needs no equivalent rule.

## Turn host-health on, off or on another schedule

`host-health` is an auto-task, a scheduled job Orbit files or does work from. It reads `orbit doctor --json` and warning and error service logs every week, on Mondays at 07:10 in the scheduler's local timezone.

Like every other shipped definition, it starts disabled in a new workspace. Only the workspace owner mints it. The owner is the host that holds the workspace's tasks.

```sh
orbit auto-task toggle host-health off
orbit auto-task toggle host-health on
orbit auto-task update host-health --cron '10 7 * * 1'
# Or use an interval:
orbit auto-task update host-health --every-minutes 10080
```

Turn it on with `orbit auto-task toggle host-health on`. Once an operator toggles it, or edits the file, that choice decides.

In an existing workspace, `orbit workspace sync` and `orbit workspace init` turn off a `host-health` definition no operator has configured. Such a definition still holds the bytes Orbit wrote, and `orbit auto-task toggle` never set its flag. `orbit init` leaves existing definitions alone.

## What a host-health pass collects

Preparation pins the owner pass with `required_machine`. Collection never repairs doctor checks, restarts services, edits config or reads credentials.

### When a finding qualifies

- Doctor errors and doctor warnings qualify on first sight, except a `provider-limits:*` warning that names a gate deadline: the pass records it in the report and cursor without filing it, and files it only if a later pass still sees the warning after that deadline (or if it carries no deadline).
- Log signatures need three distinct events across two completed collection windows on the same host within fourteen days.
- Signatures remove volatile IDs, SHAs, home paths, ports and times. An update or source-lag signature keeps its target version or commit.

### How the owner files tasks

The owner searches open tasks, tasks closed within 30 days and open frictions. It comments new counts on a covering task and retains rejected mappings without refiling them. It files at most five tasks per pass.

### What else a pass records

The same pass also records the following, still read-only:

- The installed Orbit version and executable identity: path, SHA-256, and the source commit when a local-candidate manifest matches.
- `orbit update --check`, and how far a recorded source commit trails the workspace integration branch.
- `orbit update --preflight`.
- `orbit migrate --dry-run` for each workspace on the host.
- Doctor's `retired-config-keys` findings.

It does not install, apply migrations, adopt generation authority or remove retired keys.

An available update, a lagging source commit, a pending migration and an authority gap become human-crew chores. A human crew is a crew for work a person does; see [human crews](18-human-crews.md#human-crews).

The report's `version` object and `migrations` array hold the owner host's results. A follower on a different build is not one of those chores, because this pass cannot read that host.

## Where host-health reads service names

There is no `host_health.units` config key. The source of service names is the host's installed service-manager configuration.

| Host | Configuration read | Log inputs |
|---|---|---|
| Linux | Installed and loaded systemd **user** services: unit identity, fragment and drop-in paths, executable and subcommand, working directory and output destinations | `journalctl --user -u <discovered-unit> --since <window-start> --until <window-end> --output=json --no-pager`, and selected configured log files |
| macOS | User LaunchAgents plists: `Label`, `Program` or `ProgramArguments`, `WorkingDirectory`, `StandardOutPath` and `StandardErrorPath` | Configured stdout and stderr files, or a bounded platform log query |

The pass discovers Orbit web, drain and run, and clock and sweep launchers from those properties. That includes renamed units and host-wide services.

- Configure or rename services through the host's normal service manager. The next pass reads that configuration.
- It also reads the global `~/.orbit/state/logs/orbit.jsonl` and rotated archives. It reads the workspace's `.orbit/state/logs/` when present.
- It never dumps whole units or plists, environment properties or credential files.
- Missing managers, inaccessible logs, rotation gaps and failed doctor runs are reported as missing coverage.
- Other platforms need equivalent configured service metadata and log access. Unsupported collection is not reported healthy.

## Check hosts other than the owner

Doctor is host-local. Passing a remote workspace does not run it on that host.

- Preparation accepts `required_machine` only for the workspace owner.
- An entry that names a follower is refused. Writing that machine ID into the instructions does not pin the task there.
- Automatically pinned follower collectors are unavailable.
- Do not add a collector definition that asks preparation to set `required_machine` to a follower.
- Do not enable the owner aggregator on a replica.

A follower is a host that pulls tasks from the owner and runs them. The shipped pass covers its owner only. Every other host is missing coverage. The pass reports that gap. It does not treat it as healthy, as zero findings, or as version drift.

## Where findings go

How a finding is filed depends on its cause:

- **An Orbit code or default defect.** It becomes an agent bug, with file and function evidence quoted at the inspected commit.
- **Host, credential, service-unit, OS and operator-only work.** It goes to a configured [human crew](18-human-crews.md#human-crews).

If no human crew can be selected, the pass files a proposed setup chore tagged `needs-operator` and `no-auto-approve`. Such a chore requires human assignment before any promotion. Tags alone do not prevent dispatch, so keep these fallback chores proposed until an operator assigns a human crew.

### What every filing contains

Every filing includes a `## Resolve` section with one of these:

- Exact host- and shell-specific commands.
- An attached `resolve.sh`, with `--dry-run` for a state-changing script.
- Concrete numbered operator steps, when no command exists.

It also gives a verification command and its expected result. The collection pass never executes those repairs.

## What a pass attaches

Every completed pass attaches two artifacts. Empty passes still store both.

- `host-health-report.json` holds signature groups, routes, dispositions, per-host counts and coverage gaps.
- `host-health-cursor.json` holds source positions, 14-day counts, imported windows, rejected mappings and pending evidence.

### Limits and resuming

- Collection stops at 10,000 records or 8 MiB per host.
- A read or filing cap is a successful partial pass, with a fixed window and resume position.
- The next pass drains pending groups before advancing, without recounting events.

### What the artifacts may contain

- Excerpts are limited to three lines and 600 characters per signature.
- Excerpts pass through Orbit's text redaction before entering an artifact. If that route is unavailable, excerpts are omitted.
- Raw logs are never attached.
- Never print `~/.zprofile`, `~/.orbit/clock.env` or credential file contents.

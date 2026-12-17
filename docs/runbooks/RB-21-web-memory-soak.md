---
id: RB-21-web-memory-soak
type: runbook
summary: Measure orbit web serve resident memory under the dashboard polling mix on a large disposable store (Linux).
reader: "a contributor changing the dashboard server who must show it still keeps memory in check"
question: "does `orbit web serve` stay within its memory budgets after my change?"
tags: [operations, performance, dashboard]
paths: ["crates/orbit-web/**", "scripts/dashboard/web-memory-soak.py", "Makefile"]
related_features: [orbit-web]
related_artifacts: [ORB-14723]
last_validated: 2026-11-14
created_date: 2026-10-08
---

# Soak-Test Dashboard Memory

Run the dashboard memory soak on a large disposable store to measure resident memory while the dashboard polls `orbit web serve`. Run it before and after a change that could alter that: a new or heavier `/api` handler, a memo change, or a change to the heap policy in `crates/orbit-web/src/heap.rs`.

```sh
make web-memory-soak
```

The command builds the release binary and runs the soak with default settings.

## Before you run it

- Use a Linux host. The harness reads `/proc/<pid>/status` and `/proc/<pid>/maps`, and exits 2 elsewhere.
- Have `python3` and `git` on `PATH`, and about 1 GB of free disk for the fixture.
- Know that the harness drops inherited `ORBIT_*` and `GIT_*` variables and points `HOME` at the fixture.

## Keep the fixture and a report

Pass harness flags through `SOAK_FLAGS`. This keeps the fixture and a JSON report, so you can compare runs:

```sh
make web-memory-soak SOAK_FLAGS="--work-dir <fixture-dir> --report <report.json>"
```

- `<fixture-dir>` holds the generated store. A directory that already holds one is reused, so a second run against a different binary measures identical data. Generating it takes a few minutes.
- `<report.json>` receives every sample, the fixture counts, and the budget results.

## Compare two binaries

Run the script directly against each binary, with the same fixture:

```sh
python3 scripts/dashboard/web-memory-soak.py --bin <orbit-binary> --work-dir <fixture-dir> --report <report.json>
```

## Choose harness flags

`--server-env` is applied after the harness filters the environment, so it can override the values the harness sets. Use it only for non-authority tuning such as `MALLOC_ARENA_MAX`. Do not pass `ORBIT_*`, `GIT_*`, `HOME` or `XDG_CONFIG_HOME` through it.

| Flag | Default | What it does |
|---|---|---|
| `--rounds` | 20 | Number of soak rounds. At least 3, so drift is measured from round 3 to the last round. |
| `--interval` | 91 | Seconds between rounds. It is past the dashboard's 90 s memo TTL, so every round recomputes. |
| `--task-list-runs` | 9 | Number of `orbit task list` runs behind the CLI-cost median. |
| `--server-env KEY=VALUE` | | Extra environment for the server. Repeatable. A value without `=` is a usage error. |
| `--startup-timeout` | 30 | Seconds each server has to announce its address. A finite positive number. |
| `--report-only` | | Exit 0 even when a budget fails. |

## Read what the run measures

The fixture holds these records:

- 4,000 tasks;
- 25,000 job runs;
- 300,000 audit rows in each audit table;
- 5,000 invocations;
- 750 frictions;
- 11,000 routine fires; and
- a 40,000-line process log.

The run takes three measurements:

1. **Fresh-server growth.** A new server answers two warm-up requests: `/api/workspaces` and the task-lock listing. It then answers one `/api/cost` request. A second new server does the same for `/api/routines`. The delta is VmRSS two seconds after the request, minus VmRSS two seconds after the warm-up.
2. **Soak.** One server answers the whole dashboard GET mix concurrently each round. After each round, two seconds later, the harness samples VmRSS, VmHWM, the thread count, and the number of 64 MiB-aligned anonymous mappings (glibc arena heaps).
3. **CLI cost.** The median wall time of `orbit task list` on the same fixture.

## Check the result against the budgets

The run exits 0 when every budget holds. It prints one `PASS` or `FAIL` line per check:

| Check | Budget |
|---|---|
| `soak_drift_within_15pct` | VmRSS after round 20 within 15% of VmRSS after round 3 |
| `peak_rss_under_512mb` | Peak VmHWM under 512 MB |
| `single_request_under_20mb:<path>` | One request on a fresh server grows VmRSS by under 20 MB |

Budgets use the unrounded measurements. Displayed values can round to the boundary even when the measurement falls just below or above it. The drift limit is inclusive, while the memory limits are strict.

The summary line also prints the range VmRSS spans from round 3 onwards. A ratchet shows in the per-round lines as VmRSS that keeps climbing.

A swing within a steady range is round-to-round variation in what the concurrent requests leave live, such as pooled SQLite readers and memoized payloads. A swing like that can fail the two-sample drift check in either direction.

Compare the `orbit task list` median across binaries yourself. It varies with host load, so interleave runs on a busy host.

## Fix a failure

- **Rising RSS with a rising arena-mapping count.** Memory freed on blocking-pool threads is staying in glibc arenas. Check that `heap::configure` still runs before the server's tokio runtime starts, and that `heap::trim_after_requests` wraps the router.
- **One endpoint's fresh-server growth over budget.** That handler's working set is too large. Look for whole-row hydration or JSON parsing of every record where a narrow projection would do.

## Find out why a server failed to start

Each fresh server and the soak server must announce their address within `--startup-timeout` seconds. These fail startup and exit 1 before measurement:

- a silent backend;
- an incomplete line;
- an early exit; and
- a malformed announcement.

On a startup failure, as after a measurement, the harness terminates the owned backend process group. It escalates to a kill when needed, reaps the server and closes its output pipe. Cleanup has two bounded five-second waits, in addition to the announcement deadline.

## Related references

- [Build budget](RB-02-build-budget.md) — the Makefile target builds through it.
- [`crates/orbit-web/src/heap.rs`](../../crates/orbit-web/src/heap.rs) — the server's arena cap, mmap threshold and post-request trim.

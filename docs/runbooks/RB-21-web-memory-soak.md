---
id: RB-21-web-memory-soak
type: runbook
summary: Measure orbit web serve resident memory under the dashboard polling mix on a large disposable store (Linux).
tags: [operations, performance, dashboard]
paths: ["crates/orbit-web/**", "scripts/dashboard/web-memory-soak.py", "Makefile"]
related_features: [orbit-web]
related_artifacts: [ORB-14723]
last_validated: 2026-11-14
---

# Soak-Test Dashboard Memory

Use this before and after a change that could alter how much memory the dashboard server
keeps resident: a new or heavier `/api` handler, a memo change, or a change to the heap
policy in `crates/orbit-web/src/heap.rs`.

## Prerequisites

- A Linux host. The harness reads `/proc/<pid>/status` and `/proc/<pid>/maps` and exits 2
  elsewhere.
- `python3` and `git` on `PATH`, and about 1 GB free disk for the fixture.
- The harness drops inherited `ORBIT_*` and `GIT_*` variables and points `HOME` at the
  fixture. `--server-env` is applied after that filtering and can override these values, so
  use it only for non-authority tuning such as `MALLOC_ARENA_MAX`; do not pass `ORBIT_*`,
  `GIT_*`, `HOME` or `XDG_CONFIG_HOME` through it.

## Procedure

Build the release binary and run the soak with defaults:

```sh
make web-memory-soak
```

Pass harness flags through `SOAK_FLAGS`. To keep the fixture and a JSON report for a
before/after comparison:

```sh
make web-memory-soak SOAK_FLAGS="--work-dir <fixture-dir> --report <report.json>"
```

- `<fixture-dir>` holds the generated store. A directory that already holds one is reused,
  so a second run against a different binary measures identical data. Generating it takes
  a few minutes.
- `<report.json>` receives every sample, the fixture counts, and the budget results.

To compare two binaries, run the script directly against each with the same fixture:

```sh
python3 scripts/dashboard/web-memory-soak.py --bin <orbit-binary> --work-dir <fixture-dir> --report <report.json>
```

Other flags: `--rounds` (default 20, at least 3 so drift is measured from round 3
to the last round), `--interval` seconds between rounds (default 91,
past the dashboard's 90 s memo TTL so every round recomputes), `--task-list-runs`,
`--server-env KEY=VALUE` (repeatable, extra environment for the server; a value
without `=` is a usage error), and `--report-only` (exit 0 even when a budget fails).

Each fresh server and the soak server must announce their address within
`--startup-timeout` seconds (default 30, a finite positive number). A silent
backend, an incomplete line, early exit or malformed announcement fails startup
and exits 1 before measurement. The harness terminates the owned backend process
group, escalates to a kill when needed, reaps the server and closes its output
pipe on startup failure as well as after measurement. Cleanup has two bounded
five-second waits in addition to the announcement deadline.

## What it measures

The fixture holds 4,000 tasks, 25,000 job runs, 300,000 audit rows in each audit table,
5,000 invocations, 750 frictions, 11,000 routine fires and a 40,000-line process log.

1. **Fresh-server growth.** A new server answers two warm-up requests (`/api/workspaces`
   and the task-lock listing), then one `/api/cost` request; a second new server does the
   same for `/api/routines`. The delta is VmRSS two seconds after the request minus VmRSS
   two seconds after the warm-up.
2. **Soak.** One server answers the whole dashboard GET mix concurrently each round.
   VmRSS, VmHWM, the thread count and the number of 64 MiB-aligned anonymous mappings
   (glibc arena heaps) are sampled two seconds after each round.
3. **CLI cost.** Median wall time of `orbit task list` on the same fixture.

## Verification

The run exits 0 when every budget holds, and prints one `PASS` or `FAIL` line per check:

| Check | Budget |
|---|---|
| `soak_drift_within_15pct` | VmRSS after round 20 within 15% of VmRSS after round 3 |
| `peak_rss_under_512mb` | Peak VmHWM under 512 MB |
| `single_request_under_20mb:<path>` | One request on a fresh server grows VmRSS by under 20 MB |

Budgets use the unrounded measurements; displayed values can round to the
boundary even when the underlying measurement falls just below or above it.
The drift limit is inclusive, while the memory limits are strict.

The summary line also prints the range VmRSS spans from round 3 onwards. A ratchet shows in
the per-round lines as VmRSS that keeps climbing. A swing within a steady range is
round-to-round variation in what the concurrent requests leave live, such as pooled SQLite readers and
memoized payloads. A swing like that can fail the two-sample drift check in either direction.

Compare the `orbit task list` median across binaries yourself; it varies with host load,
so interleave runs on a busy host.

## Interpreting a failure

- **Rising RSS with a rising arena-mapping count.** Memory freed on blocking-pool threads
  is staying in glibc arenas. Check that `heap::configure` still runs before the server's
  tokio runtime starts and that `heap::trim_after_requests` wraps the router.
- **One endpoint's fresh-server growth over budget.** That handler's working set is too
  large: look for whole-row hydration or JSON parsing of every record where a narrow
  projection would do.

## Related references

- [Build budget](RB-02-build-budget.md) — the Makefile target builds through it.
- [`crates/orbit-web/src/heap.rs`](../../crates/orbit-web/src/heap.rs) — the server's
  arena cap, mmap threshold and post-request trim.

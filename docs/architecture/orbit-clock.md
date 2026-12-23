---
type: context
summary: "Architecture map for orbit-clock: what it owns, main modules, dependencies and entry points."
last_validated: 2026-12-23
tags: [architecture, orbit-clock]
created_date: 2026-11-08
---

# orbit-clock

## What it owns

Host sweep clock: `clock.toml`, tick budget `TICK_DEADLINE`, launchd/systemd templates, install/pause/resume/cadence/health. Names only `orbit-common`.

## Main modules and types

`settings` (`ClockSettings`), `install` (`install_clock`), `converge`, `inspect`, `status` (`ClockStatus`), `manager`, `program`. See ``crates/orbit-clock/src/lib.rs``.

## Pass timing line

Each pass the clock starts (`orbit clock tick`) ends by printing one line on standard output (machine modes differ, below), which reaches the journal on Linux and `sweep.log` on macOS. This crate only schedules the pass. `orbit-automation` (`routines::sweep::timing`) collects the times and formats the line, and `orbit-core` names each step it runs. The timer only observes: it changes no order or decision.

It is printed rather than logged because the default log filter is `warn`. `orbit clock tick --json` carries the same values as `timing`, and no separate line. A pass that fails before it has a report, in a machine mode (`--json`, `--format json` or `ndjson`), prints neither: standard output stays empty and the JSON error object goes to standard error. A pass that exits 1 with a report (no workspace loaded, or the deadline ran out) keeps that report on standard output and prints no error object. Each routine row also has `elapsed_ms`. [RB-10](../runbooks/RB-10-health-checks.md#read-the-pass-timing-line) explains how to read it.

## Hourly forecast run

A pass computes no backlog forecast. `orbit-core` checks whether one is due and submits one detached run of the one-step job `backlog_forecast_pipeline`, whose step computes and stores it; the run shows under that name in `orbit run history`.

- A workspace is due when it has open work and, in the past hour, no stored forecast and no submitted forecast run. A failing forecast is therefore submitted again after an hour, not in the next pass.
- A pass submits at most one run, and none while a forecast run is live on the host, in any workspace. A run whose worker is gone is not live.
- Only an owner submits. A follower, a dry run and a pass under a host shutdown hold submit none, and a paused clock has no passes. A hold does not stop a run that is already live.
- The store keeps at most one forecast per workspace per hour, also when a read fills the slot first.

## Dependencies

- Depends on (internal, production): `orbit-common`.
- Depended on by: `orbit-core`.

Enforced by `scripts/architecture/check-dependency-direction.sh`; table in `ARCHITECTURE.md`.

## Entry points

Start reading at `crates/orbit-clock/src/lib.rs`.

Design intent: [docs/design/routines/](../../docs/design/routines/) — this page describes the code as it is; the design folder holds intent.

## Ownership by module

- `cadence`: Transactional cadence updates, preserving a paused unit; imports `clock_settings`, `install`, `manager`, `path`, `status`, and `orbit-common`.
- `clock_settings`: Host-local `clock.toml` schema and sweep cadence persistence; imports `orbit-common`, `serde`, and `toml` only.
- `converge`: Repair of an installed clock unit that has drifted from the running binary; imports sibling clock modules and `orbit-common`.
- `enable`: Pausing and resuming the OS clock through its native manager; imports `inspect`, `install`, `manager`, `path`, `settings`, `status`, and `orbit-common`.
- `inspect`: Inspection of the installed OS sweep-clock unit against the running binary; imports `manager`, `program`, and `orbit-common`.
- `install`: Rendering and installation of the platform clock unit and its sweep log path; imports `clock_settings`, `manager`, `path`, `program`, `status`, and `orbit-common`.
- `manager`: Native unit manager (launchd or systemd) command invocation seam; imports `orbit-common`.
- `path`: Native unit identifiers, paths and reload-pending marker operations.
- `program`: Parsing of the executable program configured in an installed launchd or systemd clock unit; imports `path`, `manager`, and `std` only.
- `settings`: Re-exports the host-local `clock_settings` API.
- `status`: Native manager queries for the clock's loaded, enabled, and health state; imports `inspect`, `manager`, `path`, `settings`, the crate-root `TICK_DEADLINE`, and `orbit-common`.

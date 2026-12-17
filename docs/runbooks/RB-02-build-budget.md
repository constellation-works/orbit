---
id: RB-02-build-budget
type: runbook
summary: Run Cargo builds within Orbit's host-wide cross-worktree admission and compiler-job budget.
reader: "a contributor or agent who builds or tests Orbit in a worktree on a host that several worktrees share"
question: "how do I run a Cargo build inside the host's build budget, and how do I change that budget?"
tags: [operations, performance, rust]
paths: ["Makefile", "scripts/build-budget.py"]
related_artifacts: [ORB-11754, ORB-11760]
last_validated: 2026-12-10
created_date: 2026-09-07
---

# Run Builds Within the Build Budget

Run direct Cargo builds through the host-wide build budget to limit concurrent heavy builds across worktrees and avoid thrashing. Use it when several worktrees validate together, or when a build prints `build-budget: waiting for admission`.

```bash
scripts/build-budget.py -- cargo test -p orbit-core command::job
```

The heavy Make targets already enter the budget, so you rarely need that command. Run it for a direct Cargo command that should take a slot. Each worktree keeps its own private Cargo target directory.

**On this page**

- [Know which commands take a slot](#know-which-commands-take-a-slot)
- [Skip the budget for one command](#skip-the-budget-for-one-command)
- [Set slots, Cargo jobs and test threads](#set-slots-cargo-jobs-and-test-threads)
- [Read the wait messages](#read-the-wait-messages)
- [Read wait time in a managed run](#read-wait-time-in-a-managed-run)
- [Read the drain concurrency warning](#read-the-drain-concurrency-warning)
- [Know the child priority](#know-the-child-priority)
- [Test the wrapper](#test-the-wrapper)
- [Measure the budget](#measure-the-budget)
- [Know the limits](#know-the-limits)

## Know which commands take a slot

A slot is one of the host's simultaneous build places. Each slot is a kernel `flock` file lock (an advisory lock the operating system releases when its holder exits). The heavy Make targets enter the budget themselves:

| Target | How it takes a slot |
|---|---|
| `build`, `release`, `install`, `check`, `test`, `goldens` | One slot around the target's build or test command. |
| `ci` | One slot around the whole CI script. Its nested Cargo commands inherit that admission and do not take another slot. |
| `ci-test-affected` | It selects packages without a slot, then admits each runtime test command. A diff that selects no package takes no slot. It never requests doctests, which are disabled workspace-wide. |
| `ci-lint`, `clippy` | One slot for each check command. |
| `run` | A slot only while it compiles the CLI binary. It then launches the resolved executable without a slot and without `cargo run`. |
| `watch` | No slot while idle. Each `check` and `test` iteration is admitted separately. |
| `dev` | The budget-wrapped `cargo build` in its own recipe. |
| `ci-fast` | One slot for its MSRV (minimum supported Rust version) compile check. |
| `ci-lint-affected` | One slot for each wrapper check, run in sequence, for each changed crate. A diff that changes no workspace crate takes no slot. |
| `check-ci-macos` | One slot around its script. |
| `web-memory-soak` | One slot around its release build of `orbit`. The soak run after it holds no slot. |

Only `ci-test-affected` and `ci-lint-affected` depend on the diff, and each skips its slot only when the diff selects no crate. No other row depends on the diff, so a docs-only diff still takes a slot there. In those two gates a Markdown file selects a crate, and so takes a slot, when it sits under `crates/<crate>/`, or when `ci-test-affected` reads it through a `FILE_READERS` entry in `scripts/ci/ci-test-affected.py`.

Wrapping a whole `cargo run` or `cargo watch` process would starve other worktrees for as long as it lives. That is why `run` and `watch` hold a slot only while they build.

These do not enter a slot:

- formatting, dependency inspection, supply-chain inspection, cleaning and release utilities;
- individual guardrail scripts;
- CI workflow commands, and provider shell commands that call Cargo directly.

## Skip the budget for one command

An ordinary `cargo ...` remains the explicit escape path when admission is inappropriate.

For a Make target, set `ORBIT_BUILD_BUDGET=0`:

```bash
ORBIT_BUILD_BUDGET=0 make check
```

This bypasses only slot admission. It still sets the resolved Cargo job count, the test-thread setting and the child priority policy. `ORBIT_BUILD_BUDGET` must be `0` or `1`. Any other value exits with status 64 before the command runs.

## Set slots, Cargo jobs and test threads

The defaults are two simultaneous build slots and four Cargo jobs for each admitted command. To set them for one command:

```bash
ORBIT_BUILD_SLOTS=2 ORBIT_CARGO_JOBS=4 make ci-lint
```

To set them for the host, write files into the budget directory. It holds the host settings, so an agent command with a cleared environment still reads your limits:

```bash
mkdir -p "$HOME/.orbit/cache/build-budget"
printf '4\n' >"$HOME/.orbit/cache/build-budget/slots"
```

An explicit environment setting always overrides the host file.

| Setting | Environment variable | Host file | Range | Precedence |
|---|---|---|---|---|
| Simultaneous build slots | `ORBIT_BUILD_SLOTS` | `slots` | 1 to 128 | Variable, then file, then the default of 2. |
| Cargo jobs for each command | `ORBIT_CARGO_JOBS` | `cargo-jobs` | 1 to 1024 | `ORBIT_CARGO_JOBS`, `CARGO_BUILD_JOBS`, file, then the default of 4. |
| Test threads for each command | `ORBIT_TEST_THREADS` | `test-threads` | 1 to 1024 | Variable, then file, then unset. |

Every value is a decimal integer. The environment and file settings are deliberate capacity decisions and may exceed the defaults.

`scripts/build-budget.py --cargo-jobs` prints the resolved Cargo job count without taking a slot. `ci-guardrails.sh` sizes its repository-guard pool from it, so guard fan-out stays within the same job count.

### Choose the budget directory

The default lock directory is `$HOME/.orbit/cache/build-budget`. The same user shares it across Orbit worktrees. Tests and isolated operators may set `ORBIT_BUILD_BUDGET_DIR`.

Do not point separate workers at different directories if they are meant to share one budget. When `ORBIT_BUILD_BUDGET_DIR` is set for a command, the files are read from that directory.

Allowlisted commands that receive only `HOME` and `PATH` do not receive `ORBIT_BUILD_BUDGET_DIR`. For those, put the files in the host user's default `$HOME/.orbit/cache/build-budget` directory.

### Set the test-thread count

When a test-thread value resolves, the wrapper exports it as `NEXTEST_TEST_THREADS` and `RUST_TEST_THREADS` for the command. That covers bypassed and nested commands too. A caller's own export of a variable wins for that variable only, so a drain that exports `NEXTEST_TEST_THREADS` keeps its own count until you remove that export.

Unset leaves both variables as the caller provided them. Nextest then defaults to the core count.

Set the count so that slots × test threads ≤ cores. Every admitted gate starts its own test processes, so the product is the number of test threads competing for the CPU.

On the Mac follower (14 cores, 3 slots), an unset count let three concurrent `make ci-test-affected` gates each start 14 test threads. That was about 42 test processes on 14 cores. Timing-bounded fixtures then failed under contention, including on unchanged code.

With `test-threads` set to 4 (3 × 4 = 12 ≤ 14), the host stays within its cores. The file has no effect on that host while its drains export `NEXTEST_TEST_THREADS` and `RUST_TEST_THREADS`. Remove those exports before relying on it.

### Know how a slot is held and released

- Each slot is a kernel `flock` held by the supervising wrapper. The wrapper never passes the lock descriptor to the admitted command.
- The slot is released when that direct command exits, including failure or signal termination. A detached descendant that stays alive does not keep it.
- The wrapper forwards termination signals and waits for the command to finish handling them before it releases admission. It preserves the command's exit status or terminating signal.
- An inherited internal marker stops nested Make or wrapper entry points from reacquiring a slot and deadlocking. Synchronous nested commands stay covered for the lifetime of the direct command.

## Read the wait messages

When every slot is occupied, the wrapper writes these lines to stderr:

| Message | Meaning |
|---|---|
| `build-budget: waiting for admission` | Every slot is taken. It names the configured slot count and the budget directory. |
| `build-budget: still waiting for admission` | Periodic lines that show the elapsed time while the command stays queued. |
| `build-budget: acquired slot` | A slot opened. It reports the slot and the total wait. |

These messages confirm the wrapper is waiting for admission before Cargo starts. A long-running build has already acquired a slot, so it prints none of them. To diagnose a possible hung compile or test, use its process and build logs.

## Read wait time in a managed run

A managed provider invocation is one that Orbit starts and supervises. It exports an invocation-private `ORBIT_ACTIVITY_BUILD_BUDGET_DIR` beneath the checkout's `.orbit/tmp`. The wrapper writes a heartbeat of each admission wait there every 100 ms, whatever the provider's output buffering.

Orbit turns that queue time into extra time on the activity deadline:

- Completed waits keep their measured duration. A killed wrapper stops heartbeating and earns no further credit.
- Orbit adds the union of queued intervals to the activity deadline, capped at the original activity timeout.
- Even a slot that never frees cannot keep the provider alive beyond twice its original timeout. Process teardown follows that deadline.
- Overlapping queued commands earn credit once. Each command still counts toward the wait count and total.
- Wrapper calls outside a managed invocation keep ordinary admission behavior.
- Fresh managed `proc.spawn` calls include accumulated queue credit in the activity's remaining budget. Their configured per-call timeout still applies.

Prefer the provider's native long-running shell transport for build validation.

```bash
orbit run show <RUN_ID>
```

`<RUN_ID>` is the job run's ID. The command prints each invocation's wait count, total and longest seconds, queued wall time and deadline credit.

JSON exposes these millisecond statistics under `provider_processes[].build_budget_waits`. Agent step output also keeps `build_budget_waits`. The audit retains the metrics after a timeout or failed step, when no step output was checkpointed. Live metrics refresh on the provider's 10-second supervision observation interval.

## Read the drain concurrency warning

A drain is Orbit's loop that runs several tasks at once. `orbit run readiness` and `orbit doctor` warn when a running local or pull drain's effective concurrency exceeds the host's build slots. That includes a resized ceiling.

The warning names both counts: `ORBIT_BUILD_SLOTS` and the resolved `slots` file. It does not change capacity or admission. A drain may deliberately run more agents than build slots.

### When the warning appears

- The warning fires only in a checkout that ships `scripts/build-budget.py`, because only that checkout's Make targets wait for a slot.
- The wrapper must resolve to a file inside the checkout. A symbolic link to a file elsewhere does not count as shipped.
- In any other checkout, builds run without admission. No mismatch is reported, whatever `ORBIT_BUILD_SLOTS` or the `slots` file says.
- Disabled admission (`ORBIT_BUILD_BUDGET=0`) produces no mismatch warning.

### When a setting is invalid

An invalid build-budget setting, or an unreadable slots file, does not stop `orbit run readiness` from reporting the snapshot. It shows the failure as an advisory `build_budget_error` field on the capacity object, with `build_budget_warnings: []`, and in the command text. That error is reported in every checkout, including one that does not ship the wrapper.

## Know the child priority

Commands the wrapper launches run at lower CPU and IO priority than Orbit's control processes. A saturated host then favors the store, lock holders and CLI over compilation.

The policy covers both admitted runs and the budget bypass (`ORBIT_BUILD_BUDGET=0`). Cargo invoked directly, outside the wrapper, keeps the caller's priority.

- **CPU:** niceness is raised to at least 10. This is a floor, not a setting. A caller already nicer than 10 keeps its level, and the wrapper never lowers it.
- **IO (Linux only):** the command runs in the best-effort class at level 7, the lowest best-effort level, through `ionice -t -c 2 -n 7`.
- **No idle class:** the idle IO class is not used, because it can starve compilation while Orbit's store keeps issuing IO.
- **`-t` flag:** it makes `ionice` run the command even when it refuses the priority change.
- **No `ionice`:** where `ionice` is not on `PATH`, or refuses the change, the IO class is left unchanged. The command still runs, and the CPU policy still applies.

### Restore the caller's priority

`ORBIT_BUILD_LOW_PRIORITY=0` restores the caller's priority for every wrapped command. The wrapper reads it from the environment only. Any value other than `0` or `1` exits with status 64 before the command runs.

### Know the macOS worker profile

The macOS worker profile grants `system-sched` only for `(target self)`, so a child can raise its own niceness. It does not grant scheduling changes to another process. macOS still refuses priority elevation by an unprivileged process.

A worker already running under an older profile keeps that profile until its next launch. It may still refuse the niceness change.

## Test the wrapper

Run the deterministic process test. It does not compile the workspace:

```bash
scripts/build/test-build-budget.sh
```

It exercises these cases:

- separate worktree paths and a two-slot concurrency ceiling;
- progress after success, failure and termination;
- release despite a surviving detached child;
- signal forwarding and status preservation;
- nested admission;
- job-count and test-thread precedence and export;
- bypass and invalid settings;
- `make run` releasing its slot before application runtime;
- `make watch` admitting each check or test iteration without keeping a slot while idle.

It also asserts child niceness and IO class for admitted and bypassed runs. It asserts that the opt-out, and a caller already nicer than the floor, keep their priority.

Commands expected to run have a 30-second bound, to allow delayed admission or interpreter startup. The wait-reporting case polls for an elapsed-time progress line and limits the number of lines relative to the observation time. A slow first report therefore does not fail the test or weaken its reporting-rate check.

### Test on a macOS host

On a native macOS host, the `orbit-exec` sandbox integration tests run this script under the compiled worker profile. They check the scheduling boundary:

```bash
ORBIT_REQUIRE_SANDBOX_EXEC=1 cargo test -p orbit-exec --test sandbox sandbox_exec_build_budget_self_test_passes_under_worker_profile
ORBIT_REQUIRE_SANDBOX_EXEC=1 cargo test -p orbit-exec --test sandbox sandbox_exec_scheduling_changes_are_self_only_and_unprivileged
```

An apply refusal inside an existing worker defers these integration tests. It does not prove that the new profile's scheduling grant works. The native host commands above require sandbox application and fail on that refusal.

## Measure the budget

Run a bounded comparison with private targets outside the checkout:

```bash
scripts/build/bench-build-budget.sh
```

The default workload starts four cold `cargo check -p orbit-types --offline` commands. Both arms are capped at two Cargo jobs for safe measurement. The current arm admits all four at once, and the budgeted arm admits two.

The output records:

- wall time;
- summed user and system CPU from GNU `time`;
- aggregate resident memory, sampled every 50 ms from the arm's process group. The RSS number is a sampled peak, not an instantaneous kernel high-water mark.

Results depend on host load, filesystem cache, toolchain and package graph. They characterize this workload rather than predict full-workspace Clippy.

### Choose the work directory

The default run claims a unique workdir under `/tmp`. Each run needs a fresh workdir. To choose one, set `ORBIT_BUILD_BUDGET_BENCH_DIR` to a path whose parent already exists and whose final directory does not.

The script creates that directory atomically. It refuses an existing directory or symlink, including an empty directory.

`ORBIT_BUILD_BUDGET_BENCH_RESULT` may name a new result file directly inside that workdir. A relative value is treated as a filename inside it. Existing result paths and paths outside the workdir are refused.

The script removes its owned `trees`, `targets` and `locks` directories on exit. It leaves the result, measurement logs, timing files and ownership marker in the workdir.

Those workdir refusals and the owned-path cleanup run without Cargo in `scripts/build/test-bench-build-budget.py`, which drives the script with command shims. `make build-budget-test` runs it. The repository guard pool runs it in full CI and whenever `scripts/` changes.

### Representative Linux x86-64 14-CPU host result

Measured at `8b26169e91ca9dcf523bbae4d71308a2c82c4075` on 2026-09-08 with Linux 6.8.0 x86-64, 14 logical CPUs, rustc 1.96.0 and Cargo 1.96.0.

The host had 26 GiB RAM. Immediately before the run, 19 GiB was available, 3.7 of 4.0 GiB swap was occupied from earlier activity, and load averages were 14.45/23.13/23.01. No active Cargo or rustc process was visible inside the measurement sandbox.

| Arm | Wall (s) | User CPU (s) | System CPU (s) | Sampled peak RSS (KiB) |
|---|---:|---:|---:|---:|
| Current: four admitted at once, two jobs each | 39.726 | 163.79 | 25.03 | 2,199,416 |
| Budgeted: two slots, two jobs each | 48.762 | 124.07 | 20.11 | 1,197,452 |

For this small cold workload, two-slot admission reduced sampled peak RSS by 45.6% and summed CPU time by 23.6%, at a 22.7% wall-time cost.

Post-run available memory was 18 GiB. The 1-minute load average was 25.02, which shows why you should not treat the result as an idle-host throughput benchmark.

The two-slot default is retained because it materially reduces concurrent memory pressure. Four Cargo jobs per slot is the operational default. At full admission it caps compiler parallelism at eight workers on this 14-CPU host, and leaves capacity for eight agents' non-build work.

The task benchmark intentionally used two jobs per slot, to cap the added validation load. The four-job default is therefore bounded by the deterministic environment test and host-capacity arithmetic, not by a second load run.

## Know the limits

- Admission is cooperative and per user. It covers the documented Make targets and explicit wrapper calls, not arbitrary direct Cargo commands.
- Slot selection is work-conserving but does not promise strict FIFO order.
- Killing the supervising wrapper with `SIGKILL`, or a wrapper crash, releases its lock immediately. The command can still be running, because the wrapper cannot forward a signal or wait after such termination.
- Changing `ORBIT_BUILD_SLOTS` while commands are active changes which lock files new callers scan. Do it only when the queue is idle.
- The lock directory must be on a filesystem that implements advisory `flock` consistently. The default local host cache satisfies that requirement.

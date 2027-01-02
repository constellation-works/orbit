---
type: context
summary: "How to write a test Orbit accepts: which tests may be added, the helpers that keep a test reliable on a loaded host, process and temp-path fixtures, dashboard HTTP fixtures, and coverage."
created_date: 2026-11-27
reader: "a contributor about to add or fix a test"
question: "what must my test do to pass reliably on a loaded host and on every platform?"
---

# Testing

A test must give the same result on a busy host and on every platform: it waits for events instead of time, and it cleans up every process and directory it starts.

Test design (boundary first, unit tests by exception, binary layout) is in [test_strategy.md](../design-patterns/test_strategy.md). This page covers the mechanics. A fixture is the setup a test builds around the code it exercises. A gate is a required check you run before handoff ([Validation and CI](validation-and-ci.md#validation-and-ci)). A drain is Orbit's unattended run through queued tasks.

**On this page**

- [Which tests you may add](#which-tests-you-may-add)
- [Pick the helper your test needs](#pick-the-helper-your-test-needs)
- [Keep a test's outcome independent of host load](#keep-a-tests-outcome-independent-of-host-load)
- [Use scoped clocks for timeouts](#use-scoped-clocks-for-timeouts)
- [Skip durability syncs in test runs](#skip-durability-syncs-in-test-runs)
- [Share the executable image digest](#share-the-executable-image-digest)
- [Seed thousands of tasks](#seed-thousands-of-tasks)
- [Start and clean up processes](#start-and-clean-up-processes)
- [Tests that submit pipeline runs](#tests-that-submit-pipeline-runs)
- [Tests that depend on host process visibility](#tests-that-depend-on-host-process-visibility)
- [Tests and macOS temp paths](#tests-and-macos-temp-paths)
- [Test process environment](#test-process-environment)
- [Contract tables in the task and MCP CLI binaries](#contract-tables-in-the-task-and-mcp-cli-binaries)
- [Authorization coverage](#authorization-coverage)
- [Dashboard HTTP integration fixtures](#dashboard-http-integration-fixtures)
- [Coverage](#coverage)
- [Empty a checkout's scratch directory](#empty-a-checkouts-scratch-directory)
- [Background: what the shared digest cache saved](#background-what-the-shared-digest-cache-saved)

## Which tests you may add

These rules decide whether a test belongs in the repository at all.

- Never add UI tests of the dashboard, web pages, docs site or desktop UI. That covers browser, Playwright and DOM-stub tests. Dashboard JavaScript has no automated test layer. Check UI changes through manual QA and the screenshots described in [Browser checks on a prepared host](browser-checks.md#browser-checks-on-a-prepared-host).
- Put routine dashboard API coverage in `cargo test -p orbit-web --test http_api` ([fixtures](#dashboard-http-integration-fixtures)).
- Keep `orbit-web` unit tests for admitted security safeguards and for deterministic shutdown and cache-publication races.
- The full admission rules, including the 400-second CI budget, are in [test and QA rules](../agents/test-and-qa-rules.md#tests).

## Pick the helper your test needs

Each helper is in `orbit_common::test_env` unless the row says otherwise.

| Your test | Use | Details |
|---|---|---|
| Re-executes itself as a child process | `run_child_test`, then `assert_child_test_passed` | [Child tests](#child-tests) |
| Waits for a condition | `wait_until`, under `FIXTURE_STEP_DEADLINE` | [Waits](#waits) |
| Runs one CLI command or HTTP request | The same deadline, then `assert_step_finished` | [Waits](#waits) |
| Exercises a timeout | A scoped clock, such as `with_supervision_clock` | [Scoped clocks](#use-scoped-clocks-for-timeouts) |
| Starts a dashboard or MCP server | `--port 0`, `BoundServer::spawn`, `ChildGuard` | [Servers](#servers-and-ports), [Processes](#start-and-clean-up-processes) |
| Opens a runtime without testing throttling | `orbit_core::runtime::with_host_resource_probe` | [Admission](#admission-and-the-host-resource-monitor) |
| Seeds thousands of tasks | `bulk_write_temp_dir`, `FixtureProgress` | [Seeding](#seed-thousands-of-tasks) |
| Compares paths Orbit reports with paths it spelled | `canonical_temp_dir` | [Temp paths](#tests-and-macos-temp-paths) |
| Submits a pipeline run | `orbit_core::test_support::install_substitute_pipeline_worker` | [Submitting runs](#tests-that-submit-pipeline-runs) |
| Checks a process-identity token | `start_identity_probe_blocker`, `spawn_unrelated_process` | [Visibility](#tests-that-depend-on-host-process-visibility) |
| Tests a sync, or a crash-recovery path | `require_durable_syncs()` | [Durability](#skip-durability-syncs-in-test-runs) |
| Builds a runtime in a crate that has none yet | `orbit_common::isolate_test_process!()` | [Environment](#test-process-environment) |
| Launches a Seatbelt-confined child | `orbit_exec::macos_sandbox_test_guard(&orbit_common::Env::capture(), test_name)` | [Environment](#test-process-environment) |

<a id="fixtures-on-a-loaded-host"></a>

## Keep a test's outcome independent of host load

Gates often run beside a busy drain, where a fixture's wall-clock time stretches tenfold. Keep the outcome independent of host load. Two settings in `.cargo/config.toml` also keep gates fast on a busy host: [skipped durability syncs](#skip-durability-syncs-in-test-runs) and [shared image digests](#share-the-executable-image-digest).

### Child tests

Re-execute a child test through `run_child_test` and verify it with `assert_child_test_passed`. The child leads its own process group. A watchdog process kills that group if the test process dies first, such as on a nextest interrupt or timeout, so no fixture child outlives its parent.

| Constant | Value | What it bounds |
|---|---|---|
| `CHILD_TEST_DEADLINE` | 300 s | How long a child may print nothing further. The window opens at the child's first byte, so exec and libtest startup do not consume it. A child that reports progress is slow, not hung. |
| `CHILD_TEST_CEILING` | 540 s | A child that never prints, or keeps printing. It stays below nextest's ten-minute kill. |

Either overrun reports the load averages and the child's output.

### Waits

End a wait when its event arrives, and size its ceiling for a saturated host. On expiry, report what the wait saw plus `host_load()`.

- `wait_until` does this for a readiness condition, under `FIXTURE_STEP_DEADLINE` (120 s).
- Bound a single CLI command or HTTP request by the same guard.
- Call `assert_step_finished` before asserting on a command's outcome, so a command killed at the guard does not read as a refusal.
- Wait for observable readiness under a generous ceiling and measure shutdown separately. The SIGINT and SIGTERM ceiling is ten seconds.

### Servers and ports

Dashboard fixtures launch with `--port 0` and read the bound address from their owned child's startup announcement. MCP signal fixtures use `127.0.0.1:0` and enable the existing bind tracing event with a fixture-only `RUST_LOG`.

- Never select a port by binding and dropping a temporary listener.
- Never accept a TCP connection as child readiness.
- The shared announcement reader bounds startup and output, and checks child exit before it accepts readiness. It keeps draining pipes until child cleanup.
- An early exit drains only until the remaining readiness deadline, including partial lines and inherited output pipes.
- Handover needs a nonzero command-line port, because exec reuses argv. Its child claims a candidate directly and retries only a confirmed address-in-use failure. The replacement must announce the original assigned address.

Dashboard handover and shutdown fixtures use a shared TCP helper. One operation deadline covers connect, request writes and response reads, including SSE setup. Each socket call uses the remaining budget, so partial progress cannot reset the deadline. A failure reports the IO stage, peer and budget, and unwinds through `ChildGuard`. The shutdown stopwatch starts at SIGTERM, after connection setup.

### Admission and the host resource monitor

Admission reads the host resource monitor. A fixture that does not test throttling pins a calm sample with `orbit_core::runtime::with_host_resource_probe(rt, probe)` on every runtime it opens, including reopens. A CLI fixture instead sets `workflow.resource_throttle.enabled` to false with `orbit config set` in its disposable config.

Throttling tests drive their own probe. They stamp each sample's age when the probe is read, not at setup, so slow setup cannot make it stale.

### Guards, fallbacks and generation fixtures

- Prefer a deterministic behavioral guard over a timing ceiling. Cold search hydration, for example, uses corrupted payloads and a canonical-read negative control to prove it skips artifact verification, with a bounded seed.
- When a cost guard is necessary, bound work rather than elapsed time, using CPU time where possible.
- A production fallback taken under load, such as a timed-out login probe, may satisfy a fixture only if the result reports the fallback and its reason.
- Synchronize generation fixtures with the updater's admission lock or installation rename before you release held participants. A generation is one installed executable image ([upgrades runbook](../runbooks/RB-46-binary-swap-handover.md#which-update-paths-hand-over)).
- The MCP oversized-request fixture observes structured `orbit.mcp.handover` deferral events before it completes the request. Elapsed time alone does not establish that a lifecycle check ran.

The dashboard handover fixture builds its installation in a way that avoids extra macOS assessments:

- It hard-links the built old image into its private installation, and copies only across volumes. Installation replacement never modifies the old inode.
- It creates its distinct, assessed replacement directly beside the installed executable and renames that inode into place. That avoids a second image copy and a second macOS assessment, and keeps the real installation boundary.
- Its pre-install participant record must still name the old generation.

### Time a freshly written binary only after running it once

macOS assesses every new executable file on its first exec and holds the process meanwhile. For the debug `orbit` image that takes seconds, and it queues behind every other new image on the host. A timer started at spawn therefore includes the wait.

Run a freshly written binary once before anything times it. The generation fixture's `distinct_copy` calls `assess`, which runs and validates `update --contract --json` with inherited authority cleared, before installation. The assessment survives a rename.

When Orbit itself probes a copy it just staged, as `orbit update` does, set `ORBIT_UPDATE_PROBE_TIMEOUT_SECS` to a hang guard. Do not rely on the 30 s default.

## Use scoped clocks for timeouts

A fixture whose assertions concern evidence rather than elapsed execution uses a scoped clock. Freeze time while real commands complete, or advance it only after a child signals readiness to exercise a timeout. The distributed-drain landing and auth fixtures demonstrate both.

| Clock | Controls | Where |
|---|---|---|
| `with_delivery_source_clock` | Command, lookup and whole-pass budgets | `orbit_core::test_support` |
| `with_cli_supervision_clock` | A provider's supervision deadline | `orbit_core::test_support` |
| `orbit_common::test_env::with_supervision_clock` | Fixed deadlines that go through the shared process supervisor | `orbit-common`'s dev-only `test-support` feature |
| `orbit_engine::test_support::with_remote_probe_backoff` | Remote probe backoff, keeping all three attempts and the elapsed and waited diagnostics | `orbit-engine` |
| `orbit_core::test_support::with_task_commit_lock_timeout` | The 30 s lock acquisition deadline at the task-commit boundary | `orbit-store`'s dev-only `test-support` feature |

How each clock behaves:

- `with_supervision_clock` leaves explicit caller clocks and extendable deadlines on their own policy. The proc-spawn, inspection-copy and pre-push probe fixtures advance it only after the intended child signals readiness. Prerequisite commands keep their ordinary budgets.
- `with_task_commit_lock_timeout` shortens the deadline for the sections its thread enters. The lock error, its holder record and the caller's handling stay real.
- Broker request fixtures capture a per-listener request timeout when they start their workers.
- The isolated stdin fixture scales its output-drain allowance with a `cfg(test)` guard. It asks its escaped helper to acknowledge kernel `POLLHUP` after finalization, while that helper still holds the unread pipe.

These thread-local hooks restore prior clocks on unwind, and they require the dev-only `test-support` feature. Cleanup and the outer child-test hang guard keep their real clocks, so a broken handshake still fails and is reaped.

### Clocks for delivery, engine and landing fixtures

Delivery remote-source and provider-attribution fixtures freeze monotonic source-budget time through `ORBIT_TEST_SOURCE_ELAPSED_MS`. Their isolated children and the built CLI inherit it.

Zero elapsed milliseconds removes the assumption that real Git and provider commands finish within their budgets on a busy host. Those are the two-second command budget, the thirty-second source deadline and the twenty-second lookup window.

The runner still waits for command completion and enforces output limits. The isolated child-test guard bounds hangs and reaps the process group.

The existing scoped `with_delivery_source_clock` hook uses the same budget clock for in-process boundary fixtures. An expired injected clock exercises deadline refusal without sleeping or host load. The same clock covers instruction-tree preparation.

This hook exists only with the dev-dependency `test-support` feature. Production builds keep their monotonic wall-clock budgets and recognize no override.

#### Engine scenario families

The engine's integration scenario families keep named assertion bodies under bounded isolated child tests. Pristine Git fixture templates save repeated initialization; each row receives independent repository files and objects.

The isolated Git config sets `maintenance.autoDetach` and `gc.autoDetach` to false. Automatic maintenance still runs with its normal locks and durability, but completes before preparation returns and the seed is copied. This prevents Git 2.55's detached temporary-lock owner from changing a supposedly pristine seed during the copy.

Missing source files remain fixture failures, with source and destination observations. The [scenario mapping](../../crates/orbit-engine/tests/engine/SCENARIOS.md) lists retired nextest names and their surviving rows.

#### PR landing and build-slot fixtures

PR landing fixtures use the engine's dev-only `with_vcs_retry_wait` hook for fixed delays. Poll counts, logical wait budgets and remote mutations still run, while subprocess deadlines and cleanup stay real.

Completion's waited-seconds elapsed term reads the same prerequisite clock as the completion deadline. A fixture that advances that clock by each logical wait does not pick up wall-clock seconds between samples.

Build-slot fixtures use the existing CLI supervision clock only after a real wrapper heartbeat proves the queue interval. This removes host-speed assumptions without extending timeout or cleanup budgets.

### Clocks a debug child reads from its environment

A debug `orbit` or dashboard child does not see the thread-local hooks. Three environment variables reach that child instead.

| Variable | What it changes |
|---|---|
| `ORBIT_TEST_HOST_FORWARD_ATTACH_TIMEOUT_MS` | The host-forward attach budget |
| `ORBIT_TEST_MCP_LIFECYCLE_INTERVAL_MS` | The stdio lifecycle tick |
| `ORBIT_TEST_PIPELINE_WAIT_VIRTUAL=1` | A pipeline wait adds each poll to its elapsed time instead of sleeping, and does not wake on a reaped worker |

Each is honoured only in a debug build with the `test-support` feature, or in a unit-test binary. Any other build, a plain `cargo build` included, ignores all three and uses the production timings.

The quiet-deadline child fixture injects its bound through `run_child_test_within`. The real child and the real reap stay in place.

`ORBIT_TEST_MERGEABILITY_WAIT=virtual` has the same extra condition, for landing's mergeability poll. The external-merge fixtures run that poll in-process rather than in a child, and set it with `test_env::scoped`.

## Skip durability syncs in test runs

Test runs skip durability syncs. Every `File::sync_all` or `sync_data` goes through `orbit_common::fs::io::sync_file` or `sync_file_data`. Every SQLite `synchronous` pragma takes its level from `fs::io::sqlite_synchronous`. With `ORBIT_TEST_RELAXED_DURABILITY=1` the file calls return without flushing and the pragma becomes `OFF`.

This matters on macOS, where each sync is an `F_FULLFSYNC` that flushes the whole drive's write cache (about 20 ms). Concurrent suites queued behind each other's flushes, and Mac gates ran 5-20x slower than Linux.

How the setting reaches your test:

- `.cargo/config.toml` sets the variable in `[env]`. `cargo test`, nextest and every `make` gate get it, and so do the `orbit` children and re-executed child tests they spawn.
- A value already in the environment wins. `ORBIT_TEST_RELAXED_DURABILITY=0 cargo test …` restores real syncs.
- The variable is read once per process, and only a build with `debug_assertions` honors it. A release or installed binary always syncs, which `orbit-common`'s `durability_syncs` tests check.
- A `cargo run` debug build inherits the variable too. Do not point one at state you need to survive a power loss.
- Only a power loss or kernel crash can tell a skipped sync from a real one.

A test whose subject is the sync, or a durability or crash-recovery path that should exercise the real call, opts back in:

- In process, use the `orbit_common::test_env::require_durable_syncs()` guard. It is process-wide while it lives.
- For a child, remove the variable from the child's command, as `orbit-core`'s `upgrade_resume` does.

`make ci-lint` (clippy `disallowed-methods`) and the `check-durability-syncs` guardrail in `make ci-fast` reject a direct sync, and a pragma with a literal level. This deviates from STD-03@3 §R5, which requires the fsyncs, in test runs only. Production durability is unchanged.

## Share the executable image digest

Every `orbit` command joins the executable generation by the SHA-256 of its own image. It remembers that digest per generation root in `.generation-image-digest.json`. A fixture with a fresh `HOME` starts without that cache, so its first command hashes the whole debug binary, about 200 MB.

The first writer, usually `workspace init`, records the digest once its join creates the root. Outside a debug test run, read-only commands before any writer hash every time.

In a debug test run, a process with no entry in its root reads one shared cache first:

- `.cargo/config.toml` sets `ORBIT_TEST_SHARED_IMAGE_DIGESTS` to `target/test-image-digests`.
- That directory holds one cache file per image name. Each test binary and the `orbit` image are hashed about once per build, rather than once per fixture home.
- The shared cache keeps the root cache's identity key and settle rule. A rebuilt or replaced image misses it, and an image whose inode changed less than two seconds ago is hashed without being shared.
- The root's own cache is still read and written exactly as if the image had been hashed, so the first-writer rule above holds in tests too.
- Only a build with `debug_assertions` honors the variable. It must name an absolute directory, and a value already in the environment wins.

When you write a fixture:

- Share one fixture `HOME` across a test's commands. Do not give each command its own.
- Encode a digest with `orbit_types::identity::lower_hex`, since `sha2` 0.11 outputs do not implement `LowerHex`.
- Import `sha2` directly rather than through `rsa::sha2`. The workspace depends on `sha2` 0.11 directly, which selects the SHA-2 instructions at run time on both x86 and Apple silicon. Version 0.10 hashed in software on aarch64.

## Seed thousands of tasks

Seeding pays an fsync per task outside relaxed test runs. A fixture that seeds thousands of tasks:

- Roots itself at `tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())`, which prefers tmpfs on Linux.
- Reports its phases with `orbit_common::test_env::FixtureProgress`, so an overrun names the phase.

`FixtureProgress` bounds the gap between two items with `FIXTURE_STALL_DEADLINE` (270 s), not the fixture's total. Its stderr reports keep an isolated child's quiet deadline from expiring while the fixture advances. `FIXTURE_CEILING` (510 s) bounds the whole fixture.

## Start and clean up processes

Every server or worker your test starts must be reaped on every path, including a failed assertion.

### Launch and guard servers

- Launch dashboard and persistent MCP readiness fixtures with `BoundServer::spawn` ([`bound_server.rs`](../../crates/orbit-cli/tests/support/bound_server.rs)).
- Hand every dashboard and persistent MCP child in `crates/orbit-cli/tests` to `ChildGuard` ([`child_guard.rs`](../../crates/orbit-cli/tests/support/child_guard.rs)) right after spawn, before pipe extraction or readiness checks.
- `ChildGuard` sends SIGTERM, waits two seconds, then kills and reaps. It does this on assertion unwinds and across executable handover, and it never re-signals a reaped PID. Explicit shutdown tests may still signal and wait on the child.

On Unix, `BoundServer::spawn` reserves a process group with a separate unreaped child blocked on an owned stdin pipe. The anchor reserves the group identity even after the server is explicitly reaped. Teardown can then kill inherited-pipe holders without signaling a reused PID or group.

Pipe readers own their nonblocking descriptors. Windows readers inspect available bytes before reading. Cancellation bounds draining and joins every reader without detaching or closing another thread's handle. Assertion teardown shares a two-second reader and child cleanup budget. A descendant that intentionally leaves the owned process group needs its own identity-bound guard.

### Clean up a backend a separate supervisor reaps

A backend reaped by a separate supervisor needs identity-bound cleanup. The [signal fixture guard](../../crates/orbit-cli/tests/process/backend_guard.rs) gets the identity in one of two ways:

- On Linux 6.5 and later, it obtains a pidfd through `SO_PEERPIDFD` on a private Unix connection.
- On macOS, it reads the backend's own PID and version identity from its readiness marker.

Liveness follows that identity, and cleanup signals it atomically. A start-time check followed by `kill(pid, signal)` still races with PID reuse.

The backend re-executes an ignored child entry point from an assessed copy of the integration binary, inside the plugin's existing read and execute grant. It does not exec again after announcing its identity. Linux readiness needs no backend `/proc` access or extra sandbox grant.

### Wait, observe and keep roots alive

- Wait for observable readiness and measure shutdown separately. Readiness waits detect early supervisor exit and keep its output.
- Never add launch retries or relax shutdown assertions to hide startup failures.
- Observe persisted state rather than CLI timing. The registry-lock fixture reads the worker's run through a read-only SQLite connection while it holds the registry writer.
- Before asserting a task's final state after a detached resume, wait for the recorded worker (PID and start identity) to exit, within a deadline. The run turns terminal before coupled-task cleanup finishes.

Keep disposable homes and checkouts alive through detached worker exit, including assertion unwinds. The order is:

1. Arm fixture cleanup before you submit, so a failed command or malformed response still owns any admitted run.
2. Enumerate the private registry, and wait for pending workers to claim, complete or cancel each run.
3. Probe each recorded PID and start identity until it has exited. A terminal row alone does not establish cleanup.
4. If exit cannot be confirmed, retain the roots and fail the fixture. Never delete paths a worker may still use.

The env-pass warning fixture exercises this ordering with a held worker and an unwind.

## Tests that submit pipeline runs

Submitting a run (ship, resume, auto, job) spawns a detached worker by re-executing the current binary. From a test, that binary is the libtest harness, which would rerun the spawning test without bound ([RCA](../agents/records/rca/2026-09-23-cross-crate-test-worker-oom.md)). So only the CLI `main` may act as a worker, and an unsubstituted submission fails with `OrbitError::Execution`.

Install a substitute with `orbit_core::test_support::install_substitute_pipeline_worker`. Inside `orbit-core`, call `crate::test_support`. Enable the orbit-core `test-support` feature from `[dev-dependencies]` only.

- The install is process-wide and the last install wins, so it covers other threads, such as a dashboard's blocking pool.
- Install one argv per test binary, as `crates/orbit-web/tests/http_api/support.rs` does.
- `{run_id}` in the argv becomes the run id.
- CLI tests that run the real `orbit` binary use its production entry point instead.

### Detached workers exit when their directory is deleted

Detached workers monitor their actual working directory throughout admission, execution and resumed work. If that directory is deleted, they terminate themselves. On Unix, SIGTERM first reaches supervised children, with SIGKILL as a bounded fallback.

This protects against a removed checkout or fixture whose cleanup never reached the worker, even with its registry still open. Fixtures still own cancellation and must wait for worker exit before ordinary teardown.

The MCP regression `a_fixture_auto_drain_worker_exits_when_its_cwd_is_deleted` deliberately removes the working directory. It does so both with an intact registry and by dropping the whole fixture.

## Tests that depend on host process visibility

`orbit_common::process::identity` derives Linux v3 tokens from the PID namespace, boot ID and raw start ticks. On each platform it works like this:

- For a persisted Linux v1 or v2 token, it reproduces the UTC/C-locale `ps` format from `/proc`.
- On macOS it uses libproc, or a bounded `ps -o lstart=` fallback.
- On other Unix hosts it uses `ps`.

When the probe is `Unavailable`, production takes its fail-safe branch: an owner it cannot verify is neither finalized nor signalled.

A test whose subject is the token first calls `orbit_common::test_env::start_identity_probe_blocker()`:

- `None`: assert fully.
- `Some(reason)`: return early, or assert the fail-safe branch, and log `reason`. Never weaken the full assertion.

For a live process outside the test, use `orbit_common::test_env::spawn_unrelated_process()`, not pid 1. macOS hides pid 1's start time from unprivileged callers.

## Tests and macOS temp paths

macOS `TMPDIR` is under `/var/folders`, and `/var` is a symlink to `/private/var`. Orbit resolves the roots it is given, so fixtures there have a symlinked ancestor that Linux CI never sees.

- Production code treats a symlinked ancestor above the Orbit or workspace root as ordinary. Compare resolved with resolved, never resolved with unresolved, and police symlinks only inside the tree Orbit controls.
- A fixture that compares Orbit's reported paths with paths it spelled creates its temp dir with `tempfile::tempdir_in(orbit_common::test_env::canonical_temp_dir())`, or canonicalizes its side.
- A bulk-write fixture still needs that resolved spelling. `bulk_write_temp_dir` keeps the tmpfs but returns the spelled path: `/var/...` on macOS, and `/dev/shm` or `/tmp` on Linux when the process temp is not a tmpfs. Canonicalize that parent before `tempdir_in`.
- A test that must hold everywhere builds its own symlink with `std::os::unix::fs::symlink`.
- Root Unix socket fixtures, such as the plugin broker, under `/tmp`. A macOS `sun_path` holds 104 bytes.

### Where scratch and temp files go

On unrestricted hosts keep the default `TMPDIR`. A managed executor is the sandboxed agent session in which Orbit's pipeline runs a task. It keeps scratch, logs, evidence and task-artifact source files in a run subdirectory of the injected `ORBIT_SCRATCH_DIR` (`.orbit/tmp`).

For Cargo test gates, point the test process's `TMPDIR` at a tmpfs the executor sandbox can write, using `/dev/shm` on Linux when present and writable. A file-and-directory fsync probe measured a 1,145.6 ms median on `.orbit/tmp` and 0.0 ms on tmpfs, so fixture temp roots on disk can dominate a gate.

This follows `test_env::bulk_write_temp_dir`. On Linux it prefers the system temp when that is already tmpfs. Otherwise it takes the first writable tmpfs among `/dev/shm` and `/tmp`, and falls back to the system temp.

To put Cargo fixture temp roots on tmpfs too, override `TMPDIR` for the Cargo command after `--`, for example `-- env TMPDIR=/dev/shm cargo test ...`. Use only paths the executor sandbox permits.

For the [cross-revision helper](../runbooks/RB-05-compiler-cache.md#cross-revision-beforeafter-validation), follow its runbook:

- Set the helper's own `TMPDIR` to an existing run directory beneath `ORBIT_SCRATCH_DIR`.
- Keep its workdirs and logs there.
- The helper requires `ORBIT_SCRATCH_DIR` as explicit authorization for workdirs in Orbit state. `TMPDIR` alone does not grant it.

## Test process environment

These rules cover what a test process inherits and which host sandboxes it can run in. To hand off a gate that deferred sandbox tests, see [Hand off a gate that deferred sandbox tests](deferred-sandbox-validation.md).

### Worker binding

A claimed executor exports `ORBIT_WORKER_CONTEXT_REQUIRED`, so Orbit commands its agent runs refuse to start without a worker binding. A claimed executor is a managed executor that runs a task claimed from an owner machine ([claimed leaf](../config/11-review.md)). A test has no binding, so any in-process runtime would fail with `managed worker runtime binding unavailable`.

`make ci-test-affected` drops the marker. Tests of the refusal set it on their own child.

### Focused `cargo test` in a managed run

Every test binary of `orbit-common` and `orbit-core`, and every `orbit-cli` integration target, calls `orbit_common::isolate_test_process!()`. It clears `INHERITED_AUTHORITY_ENV` before `main`. Re-executed children keep what their parent set.

Add the macro to any other crate whose tests build a runtime: under `#[cfg(test)]` in the lib, and at the top of each integration target. The scrub does not isolate process-wide changes a test makes later. Those complete bodies still belong in exact-test children.

### Login-shell fallback fixtures

`validation_env.rs` (`crates/orbit-exec/tests/sandbox/validation_env.rs`) is included in `orbit-exec`'s `sandbox` integration target, which keeps real native bash and profile startup for exit-status and missing-marker fallbacks. It has four rows. Two of them use a 300 ms timeout, on the existing thread-scoped supervisor clock.

- Readiness at the rc stall, or before either startup marker, advances only the failing interactive probe's deadline.
- Healthy login startup does not consume that fixture clock.
- An independent five-second wall bound still expires stuck setup through the supervisor.
- All four rows require successful login tooling, PATH and CARGO_HOME, secret exclusion and cached no-probe reuse.
- The short rows also verify that both attempted children were reaped.
- The separate failing, hanging and SIGTERM-ignoring shell cases keep real wall-clock timeout coverage.

This keeps a successful fallback from depending on native startup fitting within 300 ms. Production deadlines do not change.

### Seatbelt on macOS

Tests that launch Seatbelt-confined children call `orbit_exec::macos_sandbox_test_guard(&orbit_common::Env::capture(), test_name)`. Seatbelt is macOS's sandbox. A probe that exits 71 with the `sandbox_apply` marker (a nested macOS executor) yields a named notice:

```text
SKIP: sandbox-exec cannot apply a profile: <test>: <reason>
```

An implementer's gate may [hand that notice off](deferred-sandbox-validation.md). The test-only seam `ORBIT_TEST_FORCE_SEATBELT_REFUSAL=1` yields the same notice.

- `orbit-core`'s plugin-conformance test harness reads that variable in its spawned test child. It explicitly installs `orbit-exec`'s forced refusal.
- The setter compiles only under `orbit-exec`'s `test-support` feature, enabled solely from `[dev-dependencies]`.
- No production code reads the variable or calls the setter, so it cannot reroute a production `orbit plugin test` run.

A missing binary, spawn error, timeout or other failure fails the test. macOS host coverage sets `ORBIT_REQUIRE_SANDBOX_EXEC=1`, which makes an apply refusal fail too, including in the script-step cancellation rows of `orbit-cli`'s `run_observation` tests, which otherwise name the missing capability in a `test-note:`. A skipped run never satisfies `host_sandbox_test` evidence. Binary-absence tests use `sandbox_exec_available()`.

### `ps` in a macOS agent lane

Process-identity tests that compare Orbit's start-time token against `ps -o lstart=` run `ps` through `orbit_common::test_env::ps_lstart_utc`. Orphaned-fixture tests use `test_env::ps_stat` for process state, and probe their own PID before they spawn fixtures. Both helpers use the same bounded runner and spawn-denial classifier.

Only a `PermissionDenied` spawn lets such a test return early. That is a macOS agent sandbox refusing the setuid `ps`. The test then prints a named notice through `test_env::report_ps_denied`:

```text
DEFERRED: ps denied: <test>: <reason>
```

A claimed leaf's gate may hand that notice off on macOS [ORB-15587]. Any other spawn failure or unexpected `ps` failure fails the test. The state probe accepts exit 1 with empty stdout and stderr for a process that no longer exists.

The provider registration-refusal and registration-panic fixtures use this pre-spawn probe too. Native replay must exercise their leader, group and grandchild cleanup assertions. A denied inspection establishes neither a live process nor successful cleanup. An inspection denied after spawning fails the assertion and leaves fixture cleanup armed.

### Default signal dispositions in re-executed helpers

macOS can retain `SA_SIGINFO` when exec resets a caught signal handler to `SIG_DFL`. This was observed under nextest. The supervisor classifies `SIG_DFL` and `SIG_IGN` by their disposition value, regardless of that flag. The SIGTERM helper exercises this state explicitly. It asserts both the interruption notice and termination by SIGTERM, without a sandbox skip.

### Bubblewrap on Linux

Inside an agent-executor or job-run worktree, live `bwrap` fails with a namespace refusal, because the outer sandbox blocks nested user namespaces. The wording depends on the release:

- `No permissions to create a new namespace` (0.11)
- `No permissions to create new namespace` (0.9)
- `Creating new namespace failed: Operation not permitted`
- `Creating new namespace failed: Permission denied`

That is the environment, not a defect. Replay the live spawn checks (`spawn_under_linux_bwrap`, `--run-ignored`) on the owning Linux host. Never disable `linux-bwrap` or try to make it nest ([runbook](../runbooks/RB-11-linux-sandbox.md#verify-the-bubblewrap-boundary-natively)).

The native plugin-build tests print a `DEFERRED:` notice only while `ORBIT_REQUIRE_PLUGIN_BUILD_SANDBOX` is unset, and only for:

- a nested namespace refusal from the failed capability probe
- the probe's host root refusal (`sandbox host root must be root-owned …`), where the outer sandbox maps `/` to the worker's user

These fail the test instead:

- a missing or unsuitable Bubblewrap
- any other probe that could not execute
- any other probe failure

The hosted `Linux plugin build sandbox gate` sets `ORBIT_REQUIRE_PLUGIN_BUILD_SANDBOX=1`, so every unavailable probe fails there.

A test that cannot reach its assertions inside a worker sandbox, such as one that compiles a Bubblewrap plan, starts with `orbit_exec::defer_in_worker_sandbox("<test>")` and returns when it answers true. It prints the `DEFERRED:` notice and returns early only when both hold:

- the test runs in a managed run (`ORBIT_MANAGED_RUN_CONTEXT`)
- the capability probe reports one of the two refusals listed above

Anywhere else the same refusal fails the test, so hosted checks and a developer's machine keep full coverage.

### The notices a test may print

| Sandbox | Notice | Printed by |
|---|---|---|
| Bubblewrap on Linux | `DEFERRED: agent lane sandbox cannot nest Bubblewrap: …` | Bubblewrap-gated tests |
| Seatbelt on macOS | `SKIP: sandbox-exec cannot apply a profile: …` | The Seatbelt guard |
| `ps` denied on macOS | `DEFERRED: ps denied: …` | Process-identity tests |
| Any sandbox that confines the test process | `DEFERRED: kernel-confined process cannot act as the operator: <test>: run it from an unconfined session` | CLI tests that act as the operator ([below](#tests-that-act-as-the-operator)) |

Each notice passes the test, so `make ci-test-affected` can exit 0 without having run it. Inside the agent sandbox that is expected. [Hand off a gate that deferred sandbox tests](deferred-sandbox-validation.md) says how to hand the gap off [ORB-15287] [ORB-15409] [ORB-15587].

### Git features the installed Git lacks

A test whose assertion needs a Git feature probes the installed `git` itself: `proc_spawn_lockdown`'s `git config get` read and the pilot source's `fsck` ref-name check. When the probe finds the feature missing, the test skips only that assertion and prints one diagnostic line through `test_env::report_git_feature_deferral`:

```text
test-note: git feature unavailable: git version 2.43.0 lacks config get: <test>: <skipped assertion> skipped
```

The line uses `test-note: git feature unavailable:` (`GIT_FEATURE_NOTE_PREFIX`) instead of `DEFERRED:` so required validation (`RequiredCommandRun`), the host test judge (`judge_host_test_output`), and deferred-sandbox handoffs (`DeferralHandoff::derive`) do not reject a host with an older Git as a sandbox deferral. Every other assertion in the test runs. The affected-test gate relays the line from a passing test into `make ci-test-affected` output and archives it in the nextest log, but does not list it in the summary's `notices`. The hosted checks are expected to run a Git that has each feature and print no such line; a line in a hosted log means that runner's Git lacks the feature.

### Tests that act as the operator

Answering a decision refuses a kernel-confined process with `caller_not_allowed`, and a child inherits its parent's confinement. The shared deferral is not decision-only: a confined process also cannot take any other operator step a CLI test runs through the built `orbit` binary.

- A CLI test that runs the built `orbit` calls `defer_confined_answer` (`crates/orbit-cli/tests/support/confined_answer.rs`) just before the first step that must act as the operator, so assertions before it still run. Outside a sandbox it does nothing and returns false. The operations are:
  - answering or submitting a decision, including a plugin decision channel, an act approval, and the default-rights request a resident tick answers;
  - switching off or loosening a shipped review, or waiving a settled batch (`auto-task disable`/`update`, `--waive-batch`/`waive_batch`), from the CLI or an operator MCP session;
  - forced or operator-only task and auto-task writes: `task update --force` and `task archive --force`, proposal approval, discard-candidate, operator comments and post-deploy records, operator tag writes, rescue close, auto-task toggles, and operator artifact `put`.
- Replay a deferred test from an unconfined session with the libtest identity the notice names (`... cannot act as the operator: <test>: run it from an unconfined session`). The waiver row names its bare parent test, `auto_task_lifecycle_cli::auto_task_lifecycle_and_recovery`, with no `(waiver)` annotation, so that identity reruns the waiver row natively. A row whose notice carries a parenthetical annotation names its parent test before the annotation; replay that parent.
- A deferred waiver row earns no scenario pass marker. It returns `RowOutcome::Deferred`, and the parent test records `qa-scenario-pass:` only for `RowOutcome::Passed`, so no `qa-scenario-pass: auto_task_waive_batch_reports_an_unregistered_required_tool_as_a_warning` line appears even though the libtest passes.
- A deferred-sandbox hand-off does not accept this notice. Record the named tests as `not_run`.
- A fixture that opens its own runtime supplies the observation instead, so every assertion runs. `composition::from_roots` does this, and so does the dashboard server child.

## Contract tables in the task and MCP CLI binaries

The task and MCP CLI integration binaries use named contract tables, with four and eight nextest slots respectively. Each row keeps its assertions and disposable state. Rows that share a workspace address independent task IDs.

Exact-child fixtures isolate the complete table once, rather than re-executing removed test entry points. The [MCP and task test budget report](../agents/records/reviews/cli-mcp-task-test-budget.md) records the coverage mapping and the candidate-host before and after measurements.

## Authorization coverage

- `authorization_matrix_matches_live_registry` (CLI `output` binary, `output_goldens` module) generates the operation, capability and caller verdict table from the live registries. `make goldens UPDATE=1` regenerates it. Review every capability diff.
- The `public_tool_surface` module of the `orbit-tools` `tools` binary sends invalid arguments to every registered `orbit.task.*` tool, inactive ones included. Dispatch refuses unknown fields and incompatible types before domain code. Transport wrappers, optional nulls, numeric strings, string booleans and string or list forms stay accepted. Handlers still validate their own required fields and guarded modes.
- `agent_task_deletion_is_denied_through_every_dispatch_path` (CLI `mcp` binary, `mcp_roundtrip` module) covers runtime, CLI and MCP dispatch, and local and remote MCP dispatch.
- A refusal fixture asserts the exact cause: the refusal kind, and the tool, grant or ceiling it names. A bare non-zero exit lets a bootstrap or sandbox failure pass as the policy refusal. For example, a global-scope plugin callback has no workspace root, so reusing the workspace callback path fails before policy runs.

## Dashboard HTTP integration fixtures

`cargo test -p orbit-web --test http_api` drives the public dashboard server over loopback HTTP. Helpers and cases are in `crates/orbit-web/tests/http_api/`. Routine API coverage goes there, as [Which tests you may add](#which-tests-you-may-add) says.

- Each mutable fixture re-executes its exact test with inherited authority cleared. It launches `serve_from_env` against a disposable registry and workspace, under the [shared hang guard](#keep-a-tests-outcome-independent-of-host-load).
- Readiness and each HTTP request are bounded by `FIXTURE_STEP_DEADLINE` (120 s), with host load reported on expiry. Process guards reap servers after a failed assertion.
- Servers bind port zero, and the launcher reads the address from the child's listening announcement. Never reserve and release a port: a concurrent fixture can take it and receive your first request.
- The server child reports itself unconfined to decision answering, so those routes are tested inside an agent sandbox too.
- Submission fixtures use a harmless worker stub. The replay fixture runs the real worker through the ignored `replay_worker_child` entry point. It waits for terminal run state before it drops its roots.
- The security table discovers literal routes from the API router, and their mutating methods from HTTP `Allow` responses. It then checks origin and Host protection on every mutation, and operator admission on governed actions.
- A new mutating route defaults to operator-only. Existing ordinary writes have explicit exceptions.
- The table asserts HTTP behavior, not source text. Never expose a private router API for testing.

How the waiting-count refresh and the chrome endpoint read data, and how to measure a change to either, is in [Dashboard refresh reads](dashboard-refresh-reads.md).

## Coverage

The [`coverage.yml`](../../.github/workflows/coverage.yml) workflow runs `cargo llvm-cov nextest` ([cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov)) on `main` every six hours, once promoted there. It uploads the `coverage-lcov` artifact. Dispatch it with `gh workflow run Coverage --ref main`.

- It never runs on pushes or PRs, and it **never gates a merge**. The host CI failure sweep files a red run like a red push.
- Like the `Check / Clippy / Test` job, it uses nextest test groups and installs ripgrep for the provider inspection fixtures.

Line-coverage **targets** steer test investment. They do not fail CI. Check the CI log, or run `cargo llvm-cov nextest -p <crate> --summary-only`.

| Crate | Target | Why |
|---|---|---|
| `orbit-policy` | > 90% | Policy evaluation is the security decision surface. On Linux it is the only enforcement layer. |
| `orbit-core` | > 80% | Composition root and command handling. Regressions here surface everywhere. |
| `orbit-exec` | > 70% | Process spawning and sandboxing is platform-conditional, so some paths are unreachable on any single CI runner. |

### Coverage and file-size fault injection

File-size fault injection keeps the hard limit and restores the soft `RLIMIT_FSIZE` before the child exits, even on unwind. LLVM writes profiles at exit, and a lowered limit truncates them and fails `cargo llvm-cov report`.

### A truncated profile fails the report

A `.profraw` left truncated, for example by a test process killed while LLVM writes its profile, makes `llvm-profdata merge` reject every profile. It reports `file header is corrupt` and `no profile can be merged`, although all tests passed.

The `Render lcov report` step captures the first render's status under GitHub's `bash -e`. If the log names one to five unreadable profiles, it drops them with a `::warning::` annotation per file and renders again. The retry's result is the step's result.

More than five named profiles, or an error that names no profile, emits `::error::` and fails with the first render's status. A `::warning::` that recurs for the same test is a defect to fix at the process that writes the profile.

<a id="reclaim-workspace-scratch"></a>

## Empty a checkout's scratch directory

Run the dry run first, then confirm:

```sh
orbit gc tmp --workspace my-workspace --dry-run --json   # report .orbit/tmp entries (the default)
orbit gc tmp --workspace my-workspace --confirm          # empty it, keep the directory
```

`--confirm` (alias `--yes`) needs operator or runner authority. It refuses while any job run in the workspace is `pending`, `running` or `retrying`. Finish, cancel or reconcile those runs yourself.

- The report gives `entries_removed`, per-entry and total `bytes_reclaimable`, and `bytes_reclaimed`. Sizes are file and symlink lengths, not disk blocks.
- Symlinks are unlinked, never followed. A symlinked `.orbit` or `tmp` refuses.
- It works on Linux and macOS only.
- It covers only that checkout's scratch, and nothing schedules it.

## Background: what the shared digest cache saved

These measurements explain why the [shared image digest cache](#share-the-executable-image-digest) exists. They are history, not rules.

On a shared 32-core Linux host with the CI test settings, a whole workspace suite ran alternately on in-place builds. The settings were nextest profile `ci`, six threads, `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`. The same 2,502 tests ran on both sides.

| Measure | Two base runs | Two runs with the cache | Ratio |
|---|---|---|---|
| Summed test time (mean) | 1,341 s | 1,005 s | 0.75x |
| Nextest wall time | 229 s | 173 s | 0.76x |

Most of the saving was in binaries that spawn the CLI with fresh fixture homes:

| Binary | Summed test time against base |
|---|---|
| `orbit-cli::output` | 0.58x |
| `orbit-cli::workspace` | 0.61x |
| `orbit-web::http_api` | 0.62x |
| `orbit-engine::engine` | 0.70x |
| `orbit-core::runtime` | 0.76x |

On an M4 Pro, one digest of a 206 MB debug `orbit` took 364 ms with `sha2` 0.10 and 86 ms with 0.11. These are the median of three sequential runs, with the page cache warm. That hash was the main Mac test-time contributor found.

Between a claimed Mac leaf run before the change and one after it, summed test time fell from 3,588 s to 2,925 s. The runs were at different commits, with about 2,650 tests each. Most of the saving was again in binaries that run the CLI with fresh fixture homes: `orbit-cli::output` 0.54x, `orbit-cli::tool` 0.57x and `orbit-cli::task` 0.63x. The largest Mac binaries by summed time remain `orbit-cli::process`, `orbit-core::runtime` and `orbit-engine::engine`.

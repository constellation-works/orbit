---
id: RB-05-compiler-cache
type: runbook
summary: Set up, check, tune and remove the opt-in host Rust compiler cache that managed worktrees share, and keep cached builds out of validation evidence.
reader: "an operator or contributor whose worker worktrees each recompile the same Rust crates"
question: "how do I set up, check, tune or remove the shared Rust compiler cache, and when does it not help?"
tags: [operations, rust, cache, worktrees, sandbox, linux]
paths: ["scripts/build/rustc-compiler-cache.sh", "scripts/build/compiler-cache.sh", "scripts/build/sccache-release.sh", "scripts/build/test-compiler-cache.sh", "scripts/build/test-compiler-cache-namespaces.sh", "scripts/build/bench-compiler-cache.sh", "scripts/dev/cross-revision-check.sh", "scripts/dev/test-cross-revision-check.sh", "scripts/ci/ci-workspace-cache.py", "scripts/ci/ci-rust-dependency-cache-key.py", "scripts/ci/test-ci-workspace-cache.py", ".cargo/config.toml", ".github/workflows/ci.yml"]
related_features: [policy-sandbox, executors]
related_artifacts: [ORB-11259, ORB-11755, ORB-11981]
last_validated: 2026-12-24
created_date: 2026-09-04
---

# Share Rust dependency compilation across worker worktrees

Check the opt-in host compiler cache, which lets managed worktrees share compiled Rust dependencies; this runbook also covers setup, tuning and removal. Use it when worktrees repeatedly recompile the same crates (`tokio`, `regex_automata`, and friends) into private `target/` directories, or to enable, check or remove the cache.

```bash
make compiler-cache-status
# equivalent: scripts/build/compiler-cache.sh status
```

**On this page**

- [What the cache shares](#what-the-cache-shares)
- [Before you change the cache](#before-you-change-the-cache)
- [Check that the cache works](#check-that-the-cache-works)
- [Set up the cache](#set-up-the-cache)
- [Turn the cache off for workers, or change its size](#turn-the-cache-off-for-workers-or-change-its-size)
- [Remove the cache](#remove-the-cache)
- [When sccache is ineffective or slower](#when-sccache-is-ineffective-or-slower)
- [What makes the cache miss](#what-makes-the-cache-miss)
- [Measure the cache](#measure-the-cache)
- [What host builds cost without the cache](#what-host-builds-cost-without-the-cache)
- [Build on native Windows](#build-on-native-windows)
- [Use a custom `CARGO_TARGET_DIR`](#use-a-custom-cargo_target_dir)
- [Compare two revisions with the cache off](#compare-two-revisions-with-the-cache-off)
- [Why host validation builds in its own target](#why-host-validation-builds-in-its-own-target)
- [How hosted CI caches Rust builds](#how-hosted-ci-caches-rust-builds)
- [Where the cache and build output live](#where-the-cache-and-build-output-live)
- [Why each sandbox gets its own sccache daemon](#why-each-sandbox-gets-its-own-sccache-daemon)
- [How the namespace regression reports a failure](#how-the-namespace-regression-reports-a-failure)
- [Related references](#related-references)

## What the cache shares

The cache is **opt-in at the host**. The repository ships a rustc wrapper, `scripts/build/rustc-compiler-cache.sh`, that falls back to ordinary `rustc` whenever sccache is missing or the cache directory is not writable.

Two rules decide where the cache applies:

- **The cache is for worker sandboxes.** Every write-capable worker may write the whole folder `$HOME/.orbit/cache`. A build outside a sandbox therefore takes no compiled output from it: required validation, the post-sync check, the review gate's reruns and your own builds in a worktree run ordinary `rustc`. The wrapper recognises a sandbox by `$HOME/.orbit` being read-only.
- **The program is the host's.** The wrapper takes `sccache` from `$CARGO_HOME/bin` (default `$HOME/.cargo/bin`), which workers may run and not write, or from `ORBIT_COMPILER_CACHE_BIN`. It never starts a program from `$HOME/.orbit/cache`, also not through a link, and does not search `PATH`. A worker's sandbox keeps `$HOME/.orbit/cache/bin` read-only.

[What host builds cost without the cache](#what-host-builds-cost-without-the-cache) gives the measurement.

It does **not** share `CARGO_TARGET_DIR`. Per-worktree test binaries and dirty-source fingerprints stay private.

<a id="safety"></a>

## Before you change the cache

- Do not enable a global host cache until `scripts/build/test-compiler-cache-namespaces.sh` passes on a host that can create Linux mount namespaces.
- Do not point workers at one shared mutable Cargo target directory. That serializes `cargo` on `target/.cargo-lock`.
- Do not install system packages unless the host has no other way to obtain `sccache`. `scripts/build/compiler-cache.sh setup --install` verifies the pinned SHA-256 digest before extracting a user-level binary into `$CARGO_HOME/bin`.
- Do not delete `$HOME/.orbit/cache/compiler` while workers are compiling.
- Do not change live worker processes; new cargo invocations pick up the committed wrapper after the branch is present in their worktree.
- Do not share one TCP sccache daemon across Linux mount namespaces that bind different sources at `/tmp/orbit-workspace`. That daemon compiles through the first namespace's mounts and the second fails with a missing rlib. The wrapper defaults prevent this (see [Daemon ownership](#daemon-ownership)).

<a id="inspect"></a>

## Check that the cache works

Treat the cache as effective only when `effective: enabled` and a subsequent `cargo` build reports sccache hits.

Outside a worker's sandbox, status says `effective: off for builds started here` and tells under `worker sandboxes:` whether workers can use the cache. It asks no daemon there. With `ORBIT_COMPILER_CACHE=0`, status says `effective: disabled by ORBIT_COMPILER_CACHE=0` and asks no daemon either, inside or outside a sandbox. When the cache folder is not usable, status says `effective: sccache present but cache not usable; wrapper falls back to rustc` and asks no daemon either. The steps below run inside a managed worker:

1. Run `make compiler-cache-status`, the first command on this page, and look for `effective: enabled`.
2. Run any cargo check, build or clippy.
3. In the same worker namespace, run status again and look for hits:

   ```bash
   # after any cargo check/build/clippy, in the same worker namespace
   scripts/build/compiler-cache.sh status
   ```

### Read the status

Status resolves the wrapper's cache directory, size and daemon endpoint, including its default `SCCACHE_CACHE_SIZE=5G` and private UDS. A bare `sccache --show-stats` can query the default TCP daemon instead.

The configured wrapper limit is printed separately from the daemon's `Max cache size`: a running daemon retains the size set when it started. After a size change, restart only that daemon when its builds are idle, or start a fresh worker namespace. Status does not restart it.

### What counts as a win

A warm rebuild against unchanged source and identical key-relevant paths should show compile-request hits **and** a wall-clock drop versus an uncached cold build. The bench measures this with a same-path pair; cross-worktree reuse also requires the stable mounts.

Hits with no wall-clock improvement are not evidence of a win. Cache cold fill is often *slower* than an uncached baseline because of wrapper/daemon overhead; do not advertise a blanket speedup.

<a id="setup"></a>

## Set up the cache

Run setup host-side, outside a managed implementer sandbox: those workers must not write the live `~/.orbit/cache` from a task.

1. Create the cache directory and install sccache:

   ```bash
   scripts/build/compiler-cache.sh setup --install
   ```

2. Confirm the Linux implementer profile can write the cache directory. See [Check the sandbox grant](#check-the-sandbox-grant).
3. Run the namespace regression on a host that can create user namespaces, not nested inside an existing Bubblewrap sandbox. It needs Python 3.11+ first on `PATH`:

   ```bash
   scripts/build/test-compiler-cache.sh
   ORBIT_COMPILER_CACHE_REQUIRE_NS=1 scripts/build/test-compiler-cache-namespaces.sh
   ```

4. Only after that regression passes should the orchestrator leave the host cache directory writable for workers.

### What setup installs

Setup creates `$HOME/.orbit/cache/compiler`. With `--install`, it fetches sccache `v0.17.0` and verifies the archive against its SHA-256 digest, using `sha256sum` or macOS `shasum`. The version and digests are pinned in `scripts/build/sccache-release.sh` (`SCCACHE_VERSION` and `sccache_asset`), which `compiler-cache.sh` sources. Then it extracts only the expected binary into `$CARGO_HOME/bin`.

- A mismatch fails without installing or replacing the binary.
- The temporary download directory is removed on success or failure.
- No apt packages.
- Setup refuses to install when `CARGO_HOME` lies in `$HOME/.orbit/cache`.

### Replace a program from an earlier setup

Earlier versions installed the program into `$HOME/.orbit/cache/bin`. This version no longer uses it, and setup and status name it when it is still there. An older checkout or worktree still uses it, and the workers' shared outputs, until you refresh that checkout. Do not move the program to the new place: install a verified copy, then delete the old one.

```bash
scripts/build/compiler-cache.sh setup --install
rm "$HOME/.orbit/cache/bin/sccache"
```

Until then workers build with ordinary `rustc`.

<a id="sandbox"></a>

### Check the sandbox grant

Protected-path rules stay enforced: workspace `.orbit/**` (except the existing auto_tasks/routines/config/resources exceptions), `**/.env`, and dotenv globs. The cache grant is the host global `cache/` directory without its `bin` folder, not a workspace `.orbit/state` path and not a shared target dir. Orbit creates `cache/bin` before a worker starts, so that the rule has a folder to protect. When `bin` is a link or a file, Orbit leaves out the whole grant and logs a warning; the worker then builds with ordinary `rustc`.

Verify a Linux implementer profile can write the cache without widening reviewer. The workspace-relative fsProfile rules are unchanged, which `orbit doctor fs-access` shows (both report `modify: denied`):

```bash
orbit doctor fs-access implementer .orbit/state/x
orbit doctor fs-access reviewer src/lib.rs
```

It cannot show the cache grant itself. It rejects `"$HOME/.orbit/cache/compiler"` as outside the workspace root, because the grant is applied by the Linux runtime write-root appender at spawn.

Confirm the grant empirically with `make compiler-cache-status` inside a managed implementer run. Or use a Bubblewrap smoke that bind-mounts the cache directory writable and leaves `/tmp` private.

### Read the namespace regression's result

The namespace script needs Python 3.11+ first on `PATH`, because its supervisor starts participants with `process_group=`. When the cache and user namespaces are available, it refuses an older `python3` before starting any participant, and names the interpreter and version it found.

If a control fails, see [How the namespace regression reports a failure](#how-the-namespace-regression-reports-a-failure).

#### When the cache is disabled

When the cache is disabled, the namespace script prints one line and exits 0 before probing namespaces:

```text
test-compiler-cache-namespaces: not applicable: host compiler cache is disabled (...)
```

The reason is `ORBIT_COMPILER_CACHE=0`, no usable sccache binary, or an unwritable `SCCACHE_DIR`. **That line is not a validation gap.** No compile on that host uses the shared cache, so there is no namespace hazard to test.

It does not fail under `ORBIT_COMPILER_CACHE_REQUIRE_NS=1` either; the regression applies once the cache is enabled. With the cache enabled and namespaces unavailable, the script still prints `skip:`, or fails under `REQUIRE_NS=1`. A `skip:` line is not a pass.

#### Inside an Orbit agent's sandbox

Inside an Orbit agent's sandbox the probe always fails: a Linux agent lane runs under Bubblewrap, which refuses the nested namespaces this regression creates. There, with the cache enabled, the script prints one line and exits 0:

```text
test-compiler-cache-namespaces: not applicable inside the Orbit agent sandbox, which refuses nested namespaces (bwrap: No permissions to create new namespace, ...); covered outside the sandbox by the owner's candidate_validate or the claim host's claim_validate run of the required commands
```

The parenthesis holds Bubblewrap's own refusal.

**That line is not a validation gap either**, and it is not a deferral to hand off. The regression runs in full outside the agent sandbox, where Bubblewrap can create the namespaces:

- **Hosted CI.** The `CI guardrails` job runs `scripts/ci/ci-guardrails.sh --guards-core` with `ORBIT_COMPILER_CACHE_REQUIRE_NS=1`, so the namespace test must pass there. `Check / Clippy / Test` runs only `--checks-core`, which runs no guard pool, so the test does not run in that job.
- **Managed replay, when configured.** A workspace that lists `scripts/build/test-compiler-cache-namespaces.sh` in `required_validation_commands` gets it replayed: the owner's `candidate_validate`, or the claim host's `claim_validate` for a claimed leaf, runs that list outside any agent sandbox before delivery ([deferred sandbox validation](../development/deferred-sandbox-validation.md#how-orbit-replays-the-gate)). This repository's list is empty (`config/orbit-workspace.toml`), so no managed replay runs it here. `make ci-guards` skips it (`--static`). To run it by hand, use a host that can create user namespaces, as [set up the cache](#set-up-the-cache) step 3 describes.

The script identifies the lane by `ORBIT_SCRATCH_DIR`. Orbit's CLI runner sets it to an existing directory for every agent it dispatches into a worktree, and nothing else in Orbit sets it.

The validation steps run required commands from the worker's own allowlisted environment, which does not hold it. So an owner or claim host that cannot create namespaces still prints `skip:`. An explicit `ORBIT_COMPILER_CACHE_REQUIRE_NS=1` fails in a lane too.

<a id="worker-opt-out-and-size-overrides"></a>

## Turn the cache off for workers, or change its size

### Turn it off by permission

For a host opt-out that needs no environment pass-through, make the default cache directory unwritable before starting new builds:

```bash
chmod a-w "$HOME/.orbit/cache/compiler"
# Re-enable:
chmod u+w "$HOME/.orbit/cache/compiler"
```

The wrapper then uses ordinary rustc, even while the sccache binary remains installed. Apply this to `SCCACHE_DIR` instead if workers use a custom cache directory.

This permission opt-out assumes workers run as the directory's unprivileged owner; root can bypass directory permissions.

### Turn it off or resize it by environment

`ORBIT_COMPILER_CACHE=0` also opts out for commands that receive it. Workers start with a cleared environment: exporting it in your shell alone does not disable their cache.

1. To control workers by environment, add both `ORBIT_COMPILER_CACHE` and `SCCACHE_CACHE_SIZE` to the workspace's `.orbit/config.toml` allowlist. The `pass` list **replaces** the defaults. Preserve all names in your existing list; the example repeats the Linux defaults. On macOS also retain `__CF_USER_TEXT_ENCODING`. This is a workspace security setting; see [execution.env](../config/10-execution.md#change-which-names-reach-agents).

   ```toml
   [execution.env]
   pass = ["HOME", "PATH", "CODEX_HOME", "TMPDIR", "USER", "ORBIT_COMPILER_CACHE", "SCCACHE_CACHE_SIZE"]
   ```

2. Set the values in the process that launches Orbit workers (or its service environment):

   ```bash
   # Worker opt-out:
   export ORBIT_COMPILER_CACHE=0
   # Or enable caching with a larger per-daemon LRU limit:
   unset ORBIT_COMPILER_CACHE
   export SCCACHE_CACHE_SIZE=12G
   ```

3. Launch new runs from that environment.
4. Listing a name does not set its value. Inside the worker, run `scripts/build/compiler-cache.sh status` to confirm the opt-out or configured size arrived.

A fresh private worker daemon uses the new size; an existing daemon needs an idle restart as described under [Check that the cache works](#read-the-status).

### Other host overrides

Other optional host overrides also need their names in `[execution.env].pass` and values on the launching Orbit process:

| Variable | Default |
| --- | --- |
| `SCCACHE_DIR` | `$HOME/.orbit/cache/compiler` |
| `SCCACHE_CACHE_SIZE` | `5G` (sccache LRU) |
| `ORBIT_COMPILER_CACHE_BIN` | `$CARGO_HOME/bin/sccache`. A path in `$HOME/.orbit/cache` is refused |
| `ORBIT_COMPILER_CACHE=0` | Force ordinary rustc when admitted to the worker environment |
| `ORBIT_COMPILER_CACHE=1` | Outside a sandbox: use the cache in `SCCACHE_DIR`, which must be set and lie outside `$HOME/.orbit/cache`. For measurements, with a folder and a daemon you remove afterwards |
| `SCCACHE_CLIENT_SIDE` | Wrapper default `1`: compile in the rustc client; daemon is cache storage only |
| `SCCACHE_SERVER_UDS` | Wrapper default `/tmp/orbit-sccache.sock` in a sandbox (private per Linux sandbox `/tmp`); `$SCCACHE_DIR/sccache.sock` outside |
| `SCCACHE_SERVER_PORT` | Unset. Setting it disables the default UDS and uses TCP on the shared net |
| `SCCACHE_BASEDIRS` | For the pinned sccache `v0.17.0`, inert for rustc. Rust path normalization comes from the wrapper's `STABLE_SRC`/`STABLE_TGT` argv/env rewrite and rustc cwd chdir when Linux Bubblewrap stable mounts alias the checkout |
| `CARGO_INCREMENTAL=0` | Required for cacheable rustc; sccache `cannot_cache` incremental invocations |
| `CARGO_BUILD_JOBS` | Bound concurrency; primary mitigation for Clippy, which sccache does not cache |

<a id="removal"></a>

## Remove the cache

Removal deletes `$HOME/.orbit/cache/compiler` only, leaving the binary in `$CARGO_HOME/bin`. Do not run it while workers are compiling.

```bash
scripts/build/compiler-cache.sh remove --yes
```

While the binary remains, the wrapper in a worker recreates a writable cache directory on its next invocation. Removing only the cache data is a reset, not a durable opt-out.

To keep caching disabled, use the [permission opt-out](#turn-it-off-by-permission). Or remove the installed binary and any `ORBIT_COMPILER_CACHE_BIN` override.

## When sccache is ineffective or slower

| Workload | What sccache 0.17.0 does | What to do |
| --- | --- | --- |
| `cargo clippy` analysis (`clippy-driver`) | 0 cacheable compile requests in a tiny-fixture smoke. See [Clippy](#clippy-and-the-folded-test-build) below. | Keep bounded `CARGO_BUILD_JOBS`. Opt out with `ORBIT_COMPILER_CACHE=0` if wrapper overhead is noise. |
| Incremental (`CARGO_INCREMENTAL=1` / `-C incremental`) | Pinned sccache `0.17.0` **rejects** the invocation (`incremental compilation is prohibited: Unset CARGO_INCREMENTAL to continue`) instead of compiling uncached. | Keep `CARGO_INCREMENTAL=0` on workers. To run incremental rustc, set `ORBIT_COMPILER_CACHE=0`. |
| Cache cold fill | Extra wrapper/daemon/hash work; measured slower than uncached `ORBIT_COMPILER_CACHE=0` on the same crate | Expected. Judge effectiveness on a *warm* second worktree vs uncached, not vs cold fill. |
| Tiny crates | Daemon startup can dominate wall time | Hits without a wall-clock drop are not a win. |
| Crate types other than rlib/staticlib (bins, dylibs, proc-macros) | Non-cacheable `crate-type` | Dependency rlibs can still hit; the final bin still compiles. |

### Clippy and the folded test build

A tiny-fixture smoke of `cargo clippy` made 0 cacheable compile requests; reasons include `missing output_dir` and `multiple input files`. That is the clippy-driver invocation, not every rustc the phase may spawn.

Cargo chains this wrapper in front of `clippy-driver` the same way for the folded workspace test build, so its workspace members never hit ([the folded workspace test build](../development/ci-build-caches.md#the-folded-workspace-test-build)).

- Do not advertise `cargo check` hits as caching clippy-driver itself.
- rustc dependency compilations on a representative graph may still reuse the disk cache during a Clippy run or the folded test build.
- Keep bounded `CARGO_BUILD_JOBS`. Opt out with `ORBIT_COMPILER_CACHE=0` if wrapper overhead is noise.

### Count compiler CPU correctly

`/usr/bin/time` user/sys on the cargo process tree excludes a detached cache daemon's CPU. With the wrapper default `SCCACHE_CLIENT_SIDE=1`, compiler CPU stays in the client tree. Do not advertise command-tree CPU as total compiler CPU when using server-side mode.

For a local command, opt out with `ORBIT_COMPILER_CACHE=0`. For workers, use the permissions or allowlist configuration in [Turn the cache off for workers, or change its size](#worker-opt-out-and-size-overrides).

<a id="invalidation"></a>

## What makes the cache miss

sccache keys on compiler identity, flags, hashed sources, `CARGO_*` env (with a few exclusions), and **rustc cwd**. Expected misses:

- source edits in the crate being compiled
- toolchain upgrades (`rustc --version` changes)
- feature / flag / profile changes (`--release`, extra `--features`, `RUSTFLAGS`)
- original worktree cwd without the wrapper's stable-source chdir
- incremental rustc (`-C incremental`)
- Clippy-driver invocations

The second worktree's private `target/` still rebuilds crates whose fingerprints changed; only identical rustc invocations hit.

<a id="measure"></a>

## Measure the cache

The bench uses the same toolchain, unchanged `HEAD`, private target directories, and an equivalent command (`cargo check -p orbit-types --offline --locked` by default). The isolated arms and their Cargo configuration and wrapper come from the recorded Git revision; a missing archive fails the run. The optional real-mount arm runs only when the tracked checkout matches that revision.

```bash
# Isolated bench (downloads pinned sccache into the bench workdir if needed;
# refuses SCCACHE_DIR outside that workdir):
scripts/build/bench-compiler-cache.sh

# On a host that can create user namespaces, also require the concurrent test:
ORBIT_COMPILER_CACHE_REQUIRE_NS=1 scripts/build/bench-compiler-cache.sh
```

### Read the bench result

With `ORBIT_COMPILER_CACHE_REQUIRE_NS=1` the benchmark exits nonzero and records `cache_concurrent=failed` with the reason in `namespace_probe=` whenever the concurrent arm does not run. That happens with no sccache, no namespaces, or a namespace script that reports itself not applicable or skipped. Without it the same cases record `cache_concurrent=skipped` and exit 0.

Every cache arm and the namespace arm set `ORBIT_COMPILER_CACHE=1` themselves (the result logs `cache_arm_env=`). So an inherited `ORBIT_COMPILER_CACHE=0` cannot time plain `rustc` under a cache label. The baseline arms set `ORBIT_COMPILER_CACHE=0`.

### Give the bench its own workdir

The benchmark requires Python 3 for path admission and ownership claiming.

- Use a dedicated one-run `ORBIT_COMPILER_CACHE_BENCH_DIR`; do not modify it from another process while the benchmark runs.
- Without it, the benchmark allocates a fresh private (`0700`) directory with `mkdtemp` under `$TMPDIR` (`/tmp` when unset).
- A pre-existing workdir must be owned by the invoking user and not writable by group or others. Its ownership marker must be owned by that user. Admission and every re-verification refuse otherwise.
- Delete a claimed workdir yourself before reusing its path.

#### How the bench claims its workdir

Before the cleanup trap, any build, daemon control, write or transport, the harness resolves parent components and symlink ancestors, including for paths that do not yet exist. Then it claims the workdir:

- A missing workdir is created with an atomic `mkdir`.
- A pre-existing workdir is claimed only while it contains no file at all. Empty subdirectories and symlinks resolving inside the workdir, as in private cache layouts, are fine.
- Either way it writes an `.orbit-compiler-cache-bench-owner` marker with `O_EXCL` and a per-run token.
- A workdir that already holds a marker, a result, cache contents, an installed binary or any other file is refused with every pre-existing byte unchanged. An unrelated `a/operator.txt` or an `a-target` sentinel is enough.

Every setup, tree/target reset, cache reset, isolated install, namespace handoff and the EXIT cleanup re-verify that marker and token. A missing or mismatched marker preserves the generated trees instead of deleting them. Signal exits (129/130/143 for HUP/INT/TERM) run the same verified cleanup.

#### Paths the bench refuses

- `SCCACHE_DIR` must resolve strictly below that workdir, separate from generated source trees, targets, the installed binary, socket and output files. The workdir itself is never a cache reset destination.
- Escaping paths and cache aliases of reserved destinations are refused. An ordinary nested private cache, including an alias resolving inside the workdir, is accepted; the canonical path is used by resets and daemon controls.
- `ORBIT_COMPILER_CACHE_BENCH_RESULT` must also resolve below the workdir and stay separate from the cache and reserved destinations. An existing result file is refused rather than truncated, and a new result is created with `noclobber`.
- Existing symlinks at reserved destinations or at the result file are refused.
- Source and target trees are replaced as directory entries before reuse, so old symlinks within them cannot redirect extraction or target clearing.

The claim does not protect against a process that modifies the workdir concurrently after the claim.

### Test the bench without compiling

The disposable public-script regression uses fake build/cache transports and a deletion recorder that never deletes. It covers parent and symlink escapes, literal external caches, workdir equality, and cache/target overlap. It covers refusal of a pre-existing unowned workdir, with `a`, `a-target` and cache sentinels verified unchanged and no recorded transport events. It covers private cache operation without compiling or starting daemons.

It also runs every arm against a recording Cargo and namespace script, to check the cache switch each arm receives and the required-namespace outcomes above:

```bash
python3 scripts/build/test-bench-compiler-cache.py
# Also included in scripts/build/test-compiler-cache.sh and the CI guardrails.
```

### What the bench measures

The harness records these arms:

- sequential no-cache cold builds;
- an unnormalized different-worktree miss control;
- a same-path cache cold fill and warm rebuild;
- Clippy and incremental probes;
- a real-mount custom-target pair when `/tmp/orbit-workspace` aliases the checkout;
- concurrent different-source namespaces when Bubblewrap can create them.

The same-path pair runs sequentially in one checkout with identical `CARGO_TARGET_DIR`, cwd, argv and `CARGO_*` environment, emptying build output before each arm. It zeroes stats before the warm rebuild so the following hits belong to that arm. This measures a warm disk cache with cold Cargo output, rather than a second worktree.

The unnormalized pair retains distinct source and target paths as a miss control; only the stable-mount namespace checks demonstrate cross-worktree normalization. No workers share a mutable target directory.

Nested implementer sandboxes cannot create a second user namespace; the bench's skip there is not a pass. Re-run the namespace script on the host.

## What host builds cost without the cache

Nothing measurable for a new worktree. On a 32-core Linux host, 2026-12-24, sccache 0.17.0, four cold runs of `cargo test -p orbit-cli --no-run` one after the other, each with an empty target directory of its own and a private cache:

| Run | Checkout | Cache | Seconds | One-minute load before and after |
| --- | --- | --- | --- | --- |
| 1 | a | off | 289 | 15, 17 |
| 2 | a | on, empty | 225 | 17, 16 |
| 3 | b | on, filled by run 2 | 230 | 16, 13 |
| 4 | b | off | 225 | 13, 7 |

Runs 2 and 3 together had 0 cache hits in 624 cacheable compiles. The paths of the checkout and its target are part of the key, and only a sandbox has the stable mounts that make them equal. The host was shared, so the times carry its load. A rebuild at the same paths after emptying the target was not measured.

<a id="windows"></a>

## Build on native Windows

`.cargo/config.toml` sets `build.rustc-wrapper` to `scripts/build/rustc-compiler-cache.sh`, a bash script that cargo cannot execute on `x86_64-pc-windows-msvc`. Cargo config has no per-OS wrapper setting. So a native Windows build disables the wrapper with an empty override (native Windows is unsupported with no required CI check; the manually started `windows-check.yml` workflow sets that override — see [Compile for Windows by hand](../development/hosted-ci.md#compile-for-windows-by-hand)):

```powershell
$env:CARGO_BUILD_RUSTC_WRAPPER = ""
cargo check --target x86_64-pc-windows-msvc
```

An empty `CARGO_BUILD_RUSTC_WRAPPER` (or `RUSTC_WRAPPER`) overrides the config value and runs plain `rustc`. The default is unchanged on macOS and Linux hosts and Orbit workers: the wrapper stays configured and keeps its opt-in fallback behaviour.

Windows itself is supported through WSL2, where the Linux workflow applies and no override is needed.

<a id="custom-cargo_target_dir"></a>

## Use a custom `CARGO_TARGET_DIR`

Jobs may set a private target directory that is **not** `<worktree>/target`, so it is not bind-mounted at `/tmp/orbit-build`. The wrapper used to require *both* source and target aliases before rewriting anything. That silently left unique worktree prefixes in argv, `CARGO_*` env, and cwd, so sccache missed.

The wrapper now rewrites source paths and rustc cwd whenever `/tmp/orbit-workspace/Cargo.toml` aliases the checkout, even if the custom target is not aliased. Outputs stay in each private target and relative compiler inputs are left relative.

This removes source/cwd differences but does not guarantee hits. `--out-dir` is excluded from sccache's rustc key, while target paths in `CARGO_*` environment values can still differ. The bench's two unaliased custom targets recorded zero hits with sccache 0.17.0, even with source/cwd normalization.

For consistent target paths in argv and environment (including debuginfo paths), bind each worker's private custom target at `/tmp/orbit-build` inside its sandbox. The namespace test and bench do this for their private targets. The Linux Bubblewrap planner still binds `<cwd>/target` by default and does **not** remap the provider agent cwd.

<a id="cross-revision-beforeafter-validation"></a>

## Compare two revisions with the cache off

Comparing two revisions is the one workflow where the cache must be **off**, and where reused build state is the main source of false evidence. Use the maintained helper instead of hand-rolling `git archive | tar -x`:

```bash
scripts/dev/cross-revision-check.sh \
  --baseline <pre-fix-sha> --candidate <post-fix-sha> \
  --expect-baseline fail --expect-candidate pass \
  --baseline-marker 'test result: FAILED' \
  --candidate-marker 'test result: ok' \
  -- cargo test -p orbit-core --lib
```

### Why hand-rolled comparisons mislead

Recorded observations, all of them ordinary consequences of reusing state across source trees rather than defects in Cargo or sccache:

- An archived baseline compiled under the configured rustc wrapper produced a test binary listing the *current* worktree's newly added tests.
- Two extracts sharing one `CARGO_TARGET_DIR` ran the first extract's embedded fixture paths, so the second arm never exercised the revision it named.
- `git archive` and `tar` write the commit's timestamps, so an extract placed beside an existing build can look up to date and skip the rebuild.
- A build piped into `tail` reported `tail`'s exit status, turning a compile error into a green result.

### What the helper guarantees

| Guarantee | False result it prevents |
| --- | --- |
| A scratch extract and a private `CARGO_TARGET_DIR` per arm | An arm reusing the sibling revision's build output or embedded fixture paths |
| With a reused `--workdir`, each arm's extract and target directories are cleared immediately before that arm runs, after preflight | Files or build artifacts from an earlier revision surviving into that arm's rebuild |
| A non-directory at any of `baseline`, `baseline-target`, `candidate`, or `candidate-target` is preserved; the helper names the path and exits before either arm starts | Caller data being silently deleted or an occupied slot being mistaken for an arm result |
| Every extracted mtime reset to now | A build skipped because archive timestamps predate an existing target dir |
| `ORBIT_COMPILER_CACHE=0`, empty `RUSTC_WRAPPER` / `CARGO_BUILD_RUSTC_WRAPPER`, `CARGO_INCREMENTAL=0` | A baseline compiled through the host cache picking up the other tree's artifacts |
| Producer status captured from a redirect, then `--tail` reads the log file | A filter's success replacing the build's failure |
| `--expect-baseline` / `--expect-candidate` | An unexpected failure reported as an ordinary arm result |
| Per-arm marker required, sibling marker rejected | A stale or foreign test set passing as this revision's |
| Read-only Git access (`rev-parse`, `archive`, `GIT_OPTIONAL_LOCKS=0`) | Writes to a managed read-only `.git`, or a mutated source checkout |
| Git location, index and object overrides scrubbed on helper Git calls and arm commands | Inherited Git authority redirecting `--repo`, scratch-checkout validation or a producer's Git discovery to another repository |
| Explicit and automatic workdirs refused inside the source checkout or Orbit state; only descendants of the declared `ORBIT_SCRATCH_DIR` are allowed beneath `.orbit/` | Scratch trees landing in the state being validated |
| Each arm's log is a regular file the run creates; a symlink, a file with another hard link or any other entry at `<workdir>/<arm>.log` is refused before either arm runs | A reused `--workdir` redirecting an arm's output over a file outside scratch |

If a non-directory occupies one of those four arm slots, move it elsewhere or choose a fresh `--workdir` before rerunning. The helper leaves the entry in place, and because it checks the slots during preflight, neither revision runs.

### Run it in a managed executor

In managed executors, use the injected `ORBIT_SCRATCH_DIR` and set `TMPDIR` to an existing run directory beneath it. The scratch root must resolve to an existing Git checkout's `.orbit/tmp`.

- The helper allows descendants of that root even when its checkout lives beneath `.orbit/state/worktrees`.
- It refuses the root itself, nested `.orbit` directories, sibling state paths and symlink or traversal escapes.
- `TMPDIR` alone does not authorize writing Orbit state.
- Both `--workdir` and automatic workdirs use these checks before creating output.

`GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR`, `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY` and `GIT_ALTERNATE_OBJECT_DIRECTORIES` are removed from each helper Git call and arm command. Revisions come from the explicit source checkout, and scratch authority comes from its declared checkout. Git commands inside an extract cannot inherit the caller's repository through these variables.

The source selected by `--repo` is resolved to its entire Git checkout. That checkout remains immutable, including its own `.orbit/tmp`, even when declared as scratch. Use a separate source repository when the executor's only writable scratch lies inside its checkout, as the throwaway fixture does. The scratch contract does not grant sandbox access.

### Limits to state in a validation summary

- Marker verification is a literal substring match on each arm's log. A marker both revisions can print proves nothing; pick text only one arm can emit.
- The helper compares whatever the two revisions contain. It does not establish that they differ only in the change under test.
- Uncached arms are slower than a warm worktree build. That is the cost of an independent baseline, not a regression; do not re-enable the cache for the baseline arm to speed it up. `--keep-compiler-cache` exists for deliberate cache experiments, not for before/after evidence.
- Arm wall time is not a cache measurement. Use [`scripts/build/bench-compiler-cache.sh`](#measure) for that.
- The helper cannot recover a status you discard inside your own pipeline. Pass the producer directly and let `--tail` do the bounding.

### Test the helper

Regression fixtures for the helper run in CI and locally. They cover arm isolation, mtime normalization, cache opt-out, owned arm logs in a reused workdir, producer exit code through bounded output, and read-only `.git`. They cover workdir containment, including managed scratch authority and protected TMPDIR. They cover inherited Git overrides against a sentinel repository whose HEAD, refs, index, config, objects and dirty worktree must remain unchanged.

```bash
make cross-revision-check-test
# equivalent: scripts/dev/test-cross-revision-check.sh
```

<a id="host-validation-builds-apart"></a>

## Why host validation builds in its own target

Output compiled through the stable mounts is valid only inside the sandbox. When `<worktree>/target` is aliased at `/tmp/orbit-build`, the wrapper also rewrites rustc's environment. So an integration test's `env!("CARGO_BIN_EXE_<bin>")` (and `CARGO_MANIFEST_DIR`) embeds a `/tmp/orbit-*` path.

Cargo's freshness check never sees the rewrite: to it the same `target/` built the same sources. A later host build in that `target/` reused those test binaries. Every test that spawns the crate's binary failed with `No such file or directory` for `/tmp/orbit-build/debug/<bin>`. Step recovery, then the host's post-recovery validation, hit this; any sandboxed build followed by host validation with no source change in between can. [ORB-15870]

Recovery can also build into `<worktree>/target/orbit-host-validation`. That target is still under its writable checkout, and the wrapper normalizes `CARGO_MANIFEST_DIR` even when the target itself is not aliased. Host Cargo then treats the output as fresh, but the compiled manifest path points into the expired sandbox source mount. A directory name alone did not isolate it.

### Where host validation builds

This repository sets `workflow.validation_env.build_output_env = ["CARGO_TARGET_DIR"]` explicitly ([configuration example](../../config/orbit-workspace.toml)). With that binding, required validation and host-evidence execution on every platform replace inherited `CARGO_TARGET_DIR` with `<primary-repository>/.orbit/state/host-validation-targets/<sha256(canonical-source-checkout)>`.

- The primary repository comes from the Git common directory.
- The directory is host-owned state, outside the managed worktree and the sandbox's writable compiler/download cache grants.
- The runner refuses symlink components rather than following a redirect into recovery's writable paths.
- It leaves all old targets and logs intact. Worktree GC reclaims a terminal run's target once its checkout is gone, and a scratch checkout's target under its base-cache lock or lease ([host validation output](RB-24-worktree-reclaim.md#host-validation-output)).

The hash binds build reuse to the exact canonical source path: a host-evidence detached checkout and a candidate checkout cannot reuse each other's embedded fixture paths. Repeated required validation in the same checkout reuses its host target. A detached evidence checkout is recreated for each run, so Cargo may rebuild its timestamp-changed workspace sources.

The effective target appears in `validation_env.build_output.directory`, with the configured variables, canonical source and host execution context beside it. Commands, build-budget admission and candidate/base/tree evidence bindings are unchanged.

### Incremental compilation is off for host validation

Because each target is built once per candidate checkout, its incremental cache would be write-only. When a binding is configured, Orbit sets `CARGO_INCREMENTAL=0` on the validation child, replacing any inherited value. That covers required validation, host evidence, baseline reruns and recovery alike.

That is applied where the command is spawned ([incremental compilation](../config/05-workflow-validation.md#incremental-compilation)), not by this repository's Makefile, and has no opt-out. Keeping incremental off lets sccache cache the rustc invocations this checkout's wrapper forwards. An incremental directory already in a target is not deleted.

### Baseline results and old output

- Baseline results are keyed by schema version, currently 12. Schema 9 added the workspace output bindings to the versioned cache key so earlier results cannot certify the new execution contract. Old records are retained at their earlier keys.
- These targets are rebuildable host state; configuration does not delete old output or shared caches.
- Native Linux and macOS collectors preserve run attribution, base-cache locks and scratch leases. macOS uses readable no-follow directory descriptors and descriptor-bound permission restoration; unreadable or unprovable targets are refused.
- Other platforms retain output for operator maintenance.
- The first validation in each source namespace pays for a fresh build; dependencies still use the compiler cache. Sandboxed builds continue using their own warm targets.

### How the repair is tested

The existing engine validation boundary matrix uses real Cargo/rustc and short-lived source/build symlinks to reproduce the compiled-path mismatch without nested namespaces. It checks both required-validation routes, detached host evidence, preservation of the poisoned target and ordinary host reuse.

For a native mount-namespace replay, use the existing compiler-cache namespace check on a Linux host that can create Bubblewrap namespaces; a sandbox refusal is not passing evidence.

### Replay a retained candidate after deploying the repair

Deployment and submission remain operator actions.

1. Deploy the repaired runtime through the supported upgrade procedure.
2. Confirm the owning worker uses that generation.
3. Keep the original failed logs, target directories, candidate commit and exact original base.
4. On the owning Linux host outside the agent sandbox, replay the regression selector:

   ```bash
   cargo test -p orbit-engine --test engine pr_landing::stable_build_mount -- --nocapture
   ```

5. Validate the retained candidate's unchanged required-command list on its exact base/candidate binding using the repaired runner.
6. Check the new logs' head, base, tree, effective host target, executed test counts and absence of deferrals. An agent-sandbox pass does not replace host evidence.
7. Only once the host evidence passes, requeue the task and submit a new delivery against the integration branch.
8. Confirm its `resume_candidate` decision names the retained candidate rather than a fresh implementation.

A terminal previous run cannot resume its checkpoints. The preserved-candidate route reapplies the patch onto the current base and validates it again; a moved base needs fresh evidence.

<a id="ordinary-linux-ci"></a>

## How hosted CI caches Rust builds

Hosted CI keeps no compiler-object cache. Its Rust build caches are `Swatinem/rust-cache` dependency archives, one per job, plus **Test build**'s content-verified workspace-output cache. **Test build** sets `ORBIT_COMPILER_CACHE=0`, so the wrapper execs `rustc` directly; **CI guardrails** installs the pinned sccache only for the namespace regression.

<a id="earlier-dependency-only-measurements"></a><a id="manifest-change-measurements-orb-25561"></a>

[Rust build caches in hosted CI](../development/ci-build-caches.md) gives the cache keys, who writes each cache, which manifest edits rebuild dependencies, the cache seeders, the folded workspace test build, and the measurements.

<a id="ownership-and-location"></a>

## Where the cache and build output live

| Object | Owner | Path |
| --- | --- | --- |
| Host cache seam | Orbit global registry (`~/.orbit`), language-neutral | `$HOME/.orbit/cache/` |
| Rust compiler cache, for worker sandboxes | Operator opt-in via sccache | `$HOME/.orbit/cache/compiler/` |
| sccache program | Operator; workers run it and cannot write it | `$CARGO_HOME/bin/sccache` |
| Rust CodeQL extractor toolchain and slots | `scripts/codeql-rust-local.sh` ([runbook](RB-04-codeql-local.md#host-toolchain-cache)) | `$HOME/.orbit/cache/codeql-rust-local/` |
| rustc wrapper | Repository | `scripts/build/rustc-compiler-cache.sh` |
| Cargo hook | Repository | `.cargo/config.toml` (`build.rustc-wrapper`); native Windows [overrides it off](#windows) |
| Per-worktree build output | Each managed worktree | `$CARGO_TARGET_DIR` or `<worktree>/target/` |
| Configured host validation output | Primary repository, keyed by canonical source checkout | `.orbit/state/host-validation-targets/<source-path-sha256>/` |

Unavailable cache (missing binary, unwritable directory, a build outside a sandbox, `ORBIT_COMPILER_CACHE=0`) execs `rustc` with the original argv. Compilation stays correct; it is just uncached.

### How Linux sandboxes mount the checkout and target

Linux implementer sandboxes grant `$HOME/.orbit/cache` as a narrow extra write root and mount its `bin` folder read-only. For a managed worktree whose activity cwd lies within a writable policy root, Bubblewrap binds that cwd at `/tmp/orbit-workspace`. This condition selects the workspace alias only.

The build alias is independent. Bubblewrap binds `<cwd>/target` at `/tmp/orbit-build` only when the resolved policy also grants write access to `<cwd>/target` and the target is a real directory.

- If that grant is denied, the build alias is omitted and spawn does not create `<cwd>/target`.
- If the target is missing but writable, spawn creates it before mounting.
- An existing symlink is not followed. A symlink or non-directory target entry omits only the build alias; the workspace alias can still be present.
- A profile granting only a subdirectory below the cwd receives neither alias, preserving read-only access to ungranted source and build paths.

The aliases let sccache keys omit the `jrun-*` path. The mounts live on the sandbox's private `/tmp` tmpfs and do not share a Cargo target directory.

### The mounted target cannot be deleted from inside the sandbox

When `<cwd>/target` is mounted at `/tmp/orbit-build`, the mounted target is a bind-mount root in the worker namespace. So its directory entry cannot be removed from inside the sandbox: emptying it succeeds, but `remove_dir` fails with `EBUSY`.

The target directory is git-ignored, run-local, and reclaimed with the worktree. So agent contracts must not ask an agent to delete it or treat it as a leftover that blocks handoff.

### Which profiles get the cache grant

- Workspace `.orbit/**` protected-path denies are unchanged.
- Reviewer and other read-only profiles do not receive the cache grant.
- macOS already allows `$HOME/Library/Caches`, and also grants `$HOME/.orbit/cache/**` to write-capable profiles so the same default directory works. macOS read-only profiles do not receive it either.
- The stable `/tmp` mounts are Linux Bubblewrap-only.
- Both OS sandboxes skip the host-cache grant when a symlink redirects the cache outside the global Orbit root; an alias within that root remains supported.

### The compiler cwd moves, the agent cwd does not

The provider **agent cwd stays on the real worktree**. Bubblewrap `--chdir` is not mapped onto `/tmp/orbit-workspace`.

The rustc wrapper, and only the rustc wrapper, remaps *compiler* cwd onto the stable source mount so sccache hashes a stable cwd. sccache includes rustc cwd in the rustc cache key and embeds it in rlibs.

- A nested suffix is preserved: rustc invoked from `<worktree>/crates/orbit-types` lands in `/tmp/orbit-workspace/crates/orbit-types`, so relative `src/lib.rs` keeps the same referent.
- A cwd outside the checkout is not moved onto the repo root.
- Relative compiler args stay relative; they are not expanded back to the unique worktree prefix.

<a id="daemon-ownership"></a>

## Why each sandbox gets its own sccache daemon

sccache 0.17.0 defaults to a background daemon on `127.0.0.1:4226`. Managed Linux sandboxes use `--share-net`, so two worktrees would otherwise share that daemon. The daemon then runs rustc against *its* `/tmp/orbit-workspace` bind. A second namespace with different source contents fails with `extern location /tmp/orbit-workspace/target/debug/deps/lib…rlib does not exist`.

The wrapper's default ownership model:

1. `SCCACHE_CLIENT_SIDE=1`: rustc runs in the client process (the calling namespace). The daemon is only a disk-cache gateway.
2. `SCCACHE_SERVER_UDS=/tmp/orbit-sccache.sock`: each sandbox's private `/tmp` tmpfs gets its own daemon. Disk cache (`SCCACHE_DIR`) stays shared.

Honor explicit operator overrides, including `SCCACHE_CLIENT_SIDE=0` plus a shared `SCCACHE_SERVER_PORT`, which is how `scripts/build/test-compiler-cache-namespaces.sh` regresses the missing-artifact failure. Do not use that combination on workers.

## How the namespace regression reports a failure

On a control failure, the namespace script prints the stage, participant names (C/D, or E for warm reuse), exact exit statuses, and each participant's stdout and stderr before removing its temporary files.

- Each stream is limited to 4096 payload bytes: oversized logs retain the first and last 2048 bytes, with an explicit omitted-byte count.
- The labels include original byte counts; successful peers retain their output and cache statistics too.
- The two shared-TCP stages also start their daemon with a per-stage `SCCACHE_ERROR_LOG` under the stage's `logs/` directory, which captures the daemon's stderr (panics and fatal errors).

Do not add `SCCACHE_LOG` to the participants. With any `SCCACHE_LOG` level set, sccache 0.17.0 restored cache hits through the shared daemon's own mount namespace, so the sibling's rlib went missing (exit 101) on every run (ORB-23034).

On failure the same report appends that server log as a `sccache-server-log` stream under the same 4096-byte bound, so an empty-log participant exit still names what the daemon saw. Diagnostics add no compilation or waits to a successful live run.

### What the fixtures cover

The companion `scripts/build/test-compiler-cache.sh` drives deterministic failures through the namespace entrypoint with transport fixtures. Those checks cover diagnostic bounds and cleanup, while the live namespace run remains required for cache isolation.

The fixtures use real offline Cargo lockfile generation for standalone probe workspaces under checkout-local scratch, including the benchmark caller's `TMPDIR=WORKDIR` route. Compilation and cache daemons stay simulated there.

### Participant deadlines

Every namespace participant, including warm reuse and the shared-daemon owner, has a deadline measured from its launch. Set `ORBIT_COMPILER_CACHE_NS_WAIT_SECONDS` to a positive integer to override the 300-second default. Timeout produces participant status 124; it cannot count as the shared-daemon control's expected compilation failure.

In `client-side-shared-tcp`, either participant may start the shared daemon, and the daemon ends with its namespace. So each holds its namespace until both builds have ended, whether they passed or failed. A participant that reaches the deadline can take its waiting peer to status 124 too; the peer's stderr says that its build had ended, and with which status.

### How a participant is stopped and reaped

- Termination allows one second for SIGTERM, escalates to SIGKILL, and allows one more second to reap. Failure cleanup uses the same supervision.
- An owned group anchor ignores SIGTERM and stays unreaped through the final group signal, so transport exit cannot release the group identity early.
- If anchor startup fails, supervision reports the error with participant status 125. It cleans up with the transport leader unreaped until the final group signal.
- The independent Linux fixture watchdog observes exit without reaping its leader until its own last group signal.
- On Linux the supervisor adopts and reaps orphaned descendants, including processes that start new sessions; status 125 reports failure to reap within the grace.

Deterministic API models check both identity lifetimes and failed anchor forks and preexec startup without PID churn or signaling unrelated processes. The public-entrypoint fixtures exercise TERM-ignoring trees, warm reuse, both shared-daemon modes, owner readiness failure and early failure cleanup without real compilation.

## Related references

- [Prepare a Linux Host for Sandboxed Dispatch](./RB-11-linux-sandbox.md)
- [Policy & Sandboxing — Design](../design/policy-sandbox/2_design.md)
- [Configuration](../config/10-execution.md#change-which-names-reach-agents) (`[execution.env].pass`)
- [Rust build caches in hosted CI](../development/ci-build-caches.md)

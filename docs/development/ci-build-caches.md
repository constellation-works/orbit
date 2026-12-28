---
type: context
summary: "How hosted CI caches Rust builds: the rust-cache dependency archives and their keys, the workspace-output cache, the cache seeders, and the measurements behind them."
reader: "a contributor who changes CI, a Cargo manifest or the lock file, or wants to know why a CI build ran cold"
question: "what does hosted CI cache for Rust builds, and which changes make it rebuild?"
created_date: 2026-12-10
---

# Rust build caches in hosted CI

Hosted CI caches third-party Rust dependencies in `Swatinem/rust-cache` archives and, for **Test build**, the workspace's own outputs; it keeps no compiler-object cache. This page says how each cache is keyed, who writes it, which changes make a job rebuild, and what was measured.

The host compiler cache that worker worktrees share is a separate, opt-in tool. Its runbook is [Share Rust dependency compilation across worker worktrees](../runbooks/RB-05-compiler-cache.md).

**On this page**

- [What CI caches](#what-ci-caches)
- [How the dependency cache key is built](#how-the-dependency-cache-key-is-built)
- [Which changes rebuild dependencies](#which-changes-rebuild-dependencies)
- [When a restore hits, and when a save happens](#when-a-restore-hits-and-when-a-save-happens)
- [Dependency edits that keep the exact key](#dependency-edits-that-keep-the-exact-key)
- [Check's extra key files](#checks-extra-key-files)
- [The workspace-output cache](#the-workspace-output-cache)
- [Who writes the caches](#who-writes-the-caches)
- [How a skipped push still seeds the caches](#how-a-skipped-push-still-seeds-the-caches)
- [Other Linux consumers](#other-linux-consumers)
- [When a restore misses or fails](#when-a-restore-misses-or-fails)
- [Where sccache runs in CI](#where-sccache-runs-in-ci)
- [The folded workspace test build](#the-folded-workspace-test-build)
- [Earlier dependency-only measurements](#earlier-dependency-only-measurements)
- [Manifest-change measurements (ORB-25561)](#manifest-change-measurements-orb-25561)

## What CI caches

The Rust build caches in `.github/workflows/ci.yml` are `Swatinem/rust-cache` dependency archives, one shared key per job:

| Job | Shared key |
| --- | --- |
| **Test build** | `rust-1.98.1` |
| **Check / Clippy / Test** | `rust-1.98.1-checks` |
| **Apple target check** | `rust-1.98.1-apple` |
| **CI guardrails** | `rust-1.98.1-guards` |
| MSRV | Its own entry, for its own toolchain |

**Test build** also keeps a separate [workspace-output cache](#the-workspace-output-cache). No job keeps a compiler-object cache: see [where sccache runs in CI](#where-sccache-runs-in-ci).

## How the dependency cache key is built

The pinned action (v2.9.3) tries the exact key first. Then it restores the newest archive whose key starts with `<prefix-key>-<shared-key>-<OS>-<arch>-<environment hash>`, a prefix match.

- The environment hash covers the installed compiler versions and the `CARGO*`/`RUST*`/`CC*` environment.
- Only the exact key adds a hash of part of `Cargo.lock`, the member manifests, and every `.cargo/config.toml` and `rust-toolchain` / `rust-toolchain.toml` below the workspace, hidden directories included.

### The lock hash keeps only registry and git packages

The lock hash is not a hash of the file. The pinned action (`config.ts` at `d1527c8`) keeps only the `[[package]]` entries that carry a `source` or `checksum`: the registry and git packages, with their versions, checksums and dependency edges. It hashes that filtered list.

Workspace members are path packages with neither field. So an edit that changes only their entries leaves the lock hash unchanged. A release version bump is the routine case.

### Member manifests are hashed parsed

The pinned action (`config.ts` at `d1527c8`) parses each member manifest before it hashes it:

- It visits only the top-level `dependencies`, `build-dependencies` and `dev-dependencies` tables. `[target.*]` tables are not visited.
- For an entry containing `path`, it replaces both the `version` and the `path` values. So changing just the path string leaves the parsed hash input unchanged, for example the `orbit-engine` path entry in `crates/orbit-web/Cargo.toml`.
- `package.version` is likewise normalised away, so a member version bump does not move the exact key either.

The action never reads the virtual workspace root, and its `key` input is ignored beside `shared-key`. So the root manifest enters through `prefix-key`.

### The prefix records the root settings

Every producer and seeder step runs `scripts/ci/ci-rust-dependency-cache-key.py` first and takes its `prefix-key` output (`v2-rust-<digest>`). The digest covers the root settings that make restored third-party units unusable, or that no other key part records: build profiles, `[patch]`, `[replace]`, the resolver and any other root setting.

The digest leaves out these settings. TOML formatting and comments do not count either.

- `[workspace]` `members`, `exclude` and `default-members`: the member manifests are in the exact key.
- `[workspace.package]` and `[workspace.lints]`: only members inherit them.
- `[workspace.metadata]`.
- `[workspace.dependencies]`: `Cargo.lock` records each version and source.

## Which changes rebuild dependencies

- **A profile, patch or resolver change** starts a new namespace. Unless an archive for those settings already exists, nothing is restored and every dependency is rebuilt.
- **Adding, removing or upgrading a dependency** usually changes the filtered lock entries above. The exact key misses but the prefix still matches. A pull request restores the newest archive from that namespace. Cargo rebuilds only the units whose version, source, features, profile or environment changed.
- **Before ORB-25561** the whole-root digest also moved the prefix. So PR #9937 restored nothing and compiled for 524/518 s (runs 44236419113 and 44234277166).
- **An edit in `[workspace.dependencies]` whose filtered entries stay identical** keeps the exact key instead. A feature-only change is one; a version switch where the old and new versions both remain in the lock is another. See [dependency edits that keep the exact key](#dependency-edits-that-keep-the-exact-key).
- **A member's own manifest edit.** The member manifest is hashed, so its feature edits and registry version requirements move the exact key even when the lock is unchanged. Only `package.version` and the `version` and `path` of top-level path dependencies are normalised out. Those dependencies are in `dependencies`, `build-dependencies` and `dev-dependencies`; `[target.*]` tables are not visited.
- **A release version bump, lint edit or comment** keeps the exact key. The root version lives in `[workspace.package]`, which the prefix derivation omits. Member versions are normalised out of the member-manifest hash. The lock entries a release bump rewrites are the filtered-out workspace members.

## When a restore hits, and when a save happens

The action prunes `target/` to dependency artifacts before it saves. A prefix-match restore first deletes restored dependency units older than one week, so an archive last saved more than a week earlier restores less.

The *effective key* is the prefix above plus the exact-key inputs: filtered lock entries, normalised member manifests, `.cargo/config.toml` and `rust-toolchain` / `rust-toolchain.toml` files, and the environment hash. Changing that key does not by itself decide a hit or a miss, and it writes no archive.

### An exact hit never writes

The pinned restore (`restore.ts` at `d1527c8`) requests the primary key. It treats the archive the backend returns as an exact hit only when its key compares equal. Both a changed key and an unchanged key hit when an archive for that exact key still exists.

A revert to a retained key is one such hit. A profile, patch or resolver edit from A to B and back to A, with the other inputs held constant, recomputes A's prefix. The Check and Test producers pass that same `prefix-key` into the pinned action (`.github/workflows/ci.yml`). So the primary key is A's again while archive A remains.

The pinned save (`save.ts` at `d1527c8`) then reports the cache up-to-date and writes nothing. An exact hit can never replace the existing archive.

### An exact miss on a protected push may save

On a protected push, an eligible save is attempted on an exact miss, including when a prefix match was restored instead. An exact miss is a requested key that has no archive of its own: the key changed, the earlier run saved nothing, or the archive was evicted.

The post step is eligible only when `save-if` is true and the cache backend is available. Even then `saveCache` can fail, so a key change is not a successful fresh archive.

Cargo's unit fingerprints, not the cache key, decide whether a restored unit is reused. A restored unit built for other features, profile settings, compiler or flags is never linked.

### File touches overstate refresh frequency

Recounting 2026-09-01 to 2026-11-18 under the current derivation: 162 commits touched `Cargo.lock`, but only 118 of them changed the effective key. Those changed the filtered lock list, a normalised member manifest, a config/toolchain file, or the prefix. The other 44, mostly release version bumps such as `eb08b2af1`, left it unchanged.

Neither number is a save count. Not every commit was a protected push, a changed key can hit a retained archive, and the historical environment hash is assumed unchanged.

## Dependency edits that keep the exact key

Any edit in `[workspace.dependencies]` that leaves the filtered lock entries unchanged also keeps the exact key, such as a feature or `default-features` change. The lock file need not be byte-identical, only its hashed entries. When that archive still exists, the protected push gets an exact hit and saves nothing.

If the restored archive lacks the units needed for the new configuration, Cargo rebuilds the affected units and their dependents on every job. Those rebuilt units are not published.

Repeated rebuilds are tied to the units available in the restored archive, not merely the cache key. An exact hit on a retained archive that already contains compatible units avoids those rebuilds without publishing anything.

### What ends the repeated rebuilds

Refresh is the successful production of an archive for a missing key. It is not the next effective-key change, and it is not the next `Cargo.lock` edit.

- A filtered lock-entry, normalised member-manifest, config/toolchain, prefix or environment change can end repeated rebuilding when the restored archive contains the needed compatible units. That does not require publishing a new archive.
- Refreshing a missing key still requires an eligible save to successfully produce its archive.
- An unchanged-key push cannot replace an existing archive while that outdated exact archive remains. A release bump that rewrites the lock file without moving the effective key is such a push.
- Once that archive is evicted, or if an earlier save failed, an unchanged-key protected push misses the exact key. The pinned restore records the miss, and the pinned post step can then save the rebuilt dependencies under that key, ending the residual.

Two of the 98 root-manifest commits from 2026-08-01 to 2026-11-18 were feature edits of this kind (`c05c3103e`, `600a0a711`). Both left the exact key unchanged. The version switch in `b38186846` (2026-11-01) did the same.

## Check's extra key files

The Check job's trusted `.orbit/tmp/dependency-producer` checkout adds that tree's `.cargo/config.toml` and `rust-toolchain` / `rust-toolchain.toml` to Check's exact key. Hosted run 44234785691 lists them under "Lockfiles considered".

The Check seeder makes the same checkout before its lookup. Without that checkout its exact key differed from the Check job's key, so neither could find the other's archive as an exact hit.

## The workspace-output cache

The separate Test build workspace-output cache retains workspace-owned outputs in `target/` and `target/.orbit-source-inputs.json`.

- In v3, a protected push runs `ci-workspace-cache.py pack --exclude-package orbit-cli` to pack only `target/.orbit-source-inputs.json` and non-excluded workspace-member outputs under `target/debug/{deps,.fingerprint,build,examples}` with a 512 MiB Zstandard history before the cache action saves it. Third-party dependency artifacts (already restored one step earlier by `Swatinem/rust-cache`), `orbit-cli` (which always rebuilds per commit because `build.rs` embeds HEAD), and `target/cargo-timings/` are omitted.
- A v3 miss falls back to the previous v2 full-target archive.
- The job unpacks any archive restored from v3 or v2 before verifying the source manifest.

The namespace binds the runner OS, pinned compiler, Cargo manifests/lock/configuration, lint wrapper, and source-manifest helper. Workflow-only edits retain that identity. Cargo still fingerprints changed compiler/profile environment settings, and the source manifest refreshes changed workflow bytes if a build consumes them.

Each executed `Test build` on a protected-branch push saves a new SHA-keyed entry. PRs restore the newest compatible entry and never save one.

The helper runs from the workflow-revision checkout at the run's `github.sha`. On a pull request that is the merge commit, so the PR's own copy runs in its own job, as its other CI code does. Only a protected-branch push writes the cache, and the helper it runs is that branch's.

### How a restore decides which units stay fresh

Before compilation, `ci-workspace-cache.py restore` hashes current regular tracked and non-ignored untracked files.

- Only equal bytes, size and file mode regain the source mtime recorded after the cached build.
- Changed or new inputs receive a fresh mtime even if their original timestamp was old.
- Deleted inputs remain absent.
- Links outside the checkout are never followed for rewriting.
- An incompatible or malformed manifest fails before timestamps change.

Cargo retains its compiler, feature, environment, dependency and missing-input checks; the folded Clippy build and every selected test target still run. `capture` records current inputs after a successful build. Each runner owns its extracted target directory; workers never share a mutable target.

### Costs and limits

Missing both formats performs the ordinary cold workspace build. The v3 format needs an executed protected-push `Test build` before PRs can benefit (PRs fall back to v2 until then). The [skip-only seeders](#how-a-skipped-push-still-seeds-the-caches) populate the dependency-only caches.

Source changes below core can invalidate most cached units, and the workspace archive uses repository cache quota and download time. For v3 and v2 hits, the hosted handoff includes both the cache action and the `workspace_cache_unpack_seconds` line.

## Who writes the caches

Every producer rust-cache step has `save-if: ${{ github.event_name == 'push' }}`. Only a push to `main` or `agent-main` saves, after the job's work.

- Check, Apple target check and Test build also save on failure (`cache-on-failure`); MSRV saves on success.
- Only a miss or prefix hit allows a save; an exact hit cannot replace an existing archive.
- A PR run restores and never writes, so no PR-built entry exists for another PR or an `agent-main` run to restore.
- A PR can restore the base branch's entries ([GitHub cache scope](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching)).

`python3 scripts/ci/test-pr-state-workflows.py` evaluates every cache writer's condition for each event. It fails on an `actions/cache` step, whose implicit post-job save runs on every event.

## How a skipped push still seeds the caches

`ci.yml` keeps its original two-step `Change scope` proof: identical merged PR-head tree, that head's successful full-workspace Check and a full-selection notice from the same suite. Its required jobs, skip decisions and deadlines are unchanged.

The separate push-only `.github/workflows/ci-cache-seed.yml` classifies once with the same script and admits three bounded Linux producers only for `skip`. It never handles PRs or writes PR caches. Full/docs pushes use existing CI without duplicate seed builds; scope errors or an empty mode admit full CI and no seeders.

### What a seeder does

- Each seeder uses its corresponding Check, Apple target check or Test build toolchain, `prefix-key` helper, extra key-file checkouts, compiler environment and shared key.
- A read-only `lookup-only` action avoids downloads; an exact hit skips restore, cleanup and compilation.
- Prefix/missing/error/empty results run the bounded producer and a push-only rust-cache save on success.
- Check produces the existing production Clippy and documentation dependency units.
- Apple target check produces the `aarch64-apple-darwin` dependency units, and the host build scripts and proc macros they need.
- Test build compiles through the folded lint wrapper with `cargo test --no-run`, without executing tests, making archives or waiting for shards.
- Seeders disable the unused compiler-object cache. They retain job limits of 45 minutes (Check) and 30 minutes (the other two) and 32 GiB disk admission.
- A failed seed stays visible and saves no partial archive; a later normal push can recover.
- An exact cache hit proves key presence, not complete warm artifacts or a measured speedup.

### Superseded and delayed pushes

Active seeders are not cancelled by newer pushes. A superseded pending push cannot strand the namespace: its replacement checks actual cache presence, independently of `BEFORE`. A delayed writer checks out its triggering SHA. The same path covers a single-PR merge and a literal fast-forward. No cache deletion, permission expansion or extra validation is required.

Hosted writer/reuse outcomes and rolling full Check p90 still need collection after normal publication. Local fixtures do not establish the at-most-400 s p90 budget.

## Other Linux consumers

- The coverage workflow caches only registry/git data (`cache-targets: false`), so it holds no compiled profile artifacts.
- Desktop check/bundle caches use `desktop/`, whose root is a real package manifest already included by the action.
- Neither consumes these virtual-root target archives.
- MSRV uses its own compiler identity and is seeded by ordinary full pushes. The optional seeders do not warm the independent MSRV archive; an MSRV miss still rebuilds on its next full run.

## When a restore misses or fails

A missed key restores the newest entry that shares its root-settings, toolchain and environment prefix, or nothing. Cargo rebuilds every dependency the restored `target/` lacks or holds stale. A restore error is logged and the job continues uncached. Either way the result is an ordinary cold build.

## Where sccache runs in CI

- **Test build** sets `ORBIT_COMPILER_CACHE=0`. The repository wrapper (`.cargo/config.toml`) then execs `rustc` directly, and no sccache is installed.
- **Check / Clippy / Test** sets `ORBIT_COMPILER_CACHE=0` too: its production Clippy and documentation builds chain through `clippy-driver`, which sccache cannot cache. **Apple target check** sets it as well: rust-cache restores its dependencies, and it installs no sccache.
- **CI guardrails** installs the pinned sccache, because the guardrails' live enabled-cache namespace regression needs a real binary. That regression is `scripts/build/test-compiler-cache-namespaces.sh` with `ORBIT_COMPILER_CACHE_REQUIRE_NS=1`.
- That job's own compiles run outside a worker sandbox, so the wrapper keeps them on ordinary `rustc`. `SCCACHE_IGNORE_SERVER_IO_ERROR=1` compiles locally if the regression's sccache server fails.
- If the installation fails, the job exports `ORBIT_COMPILER_CACHE=0` and the regression reports itself not applicable.

## The folded workspace test build

The workspace test build (`scripts/ci/check-ci-macos.sh --workspace-build`) compiles `--bins --tests --examples` with `RUSTC_WORKSPACE_WRAPPER=clippy-driver` through `scripts/ci/with-test-build-lint.sh --check-json`.

- That wrapper's `CLIPPY_ARGS` allows `clippy::disallowed_methods` and does not pass `-D warnings`. Crate-root `deny` attributes still reject it in production code.
- The `--check-json` warning gate pipes Cargo's JSON output through `scripts/rust-style/check-rust-source-order.py`, which fails on warnings outside the recorded source-order baseline.
- `clippy-driver` splits `CLIPPY_ARGS` on `__CLIPPY_HACKERY__`, which is how `cargo clippy` joins those arguments. So a space-separated value is one rustc argument and does not apply the flags. `scripts/ci/with-test-build-lint.sh` holds that environment.

The nextest listing and archive and the Linux sandbox gate run through it too. Cargo fingerprints `RUSTC_WORKSPACE_WRAPPER` and the `CLIPPY_ARGS` value `clippy-driver` tracks, so under any other environment each would recompile every workspace member.

Workspace doctests are disabled (`[lib] doctest = false`), so no doctest command runs. `scripts/docs/check-doctest-fences.sh` statically fails any doc fence that rustdoc would run unless it is tagged `ignore`.

`make ci-lint` runs the checked lint passes: `cargo check --lib --bins` and `cargo check --all-targets` plus `cargo doc`. Each runs through `scripts/ci/with-test-build-lint.sh --check`, and rustdoc additionally under `RUSTDOCFLAGS="-D warnings"`. The hosted required PR checks, `Check / Clippy / Test` and `Test shard 1/3` through `Test shard 3/3`, cover this lint pass on each PR. This repository's `required_validation_commands` is empty, and agents do not run `make ci-lint` as a blanket gate; a change runs the focused lint for the crates it touches, `make ci-lint-affected` ([validation and CI](validation-and-ci.md#lint-the-crates-you-changed)).

## Earlier dependency-only measurements

The dependency-only policy preceded the content-verified workspace layer. Its original measurements on 2026-10-19 covered the 100 successful `ci.yml` runs created from 2026-10-18 17:13 to 2026-10-19 05:03 UTC (78 PR and 22 push runs).

### Where Test build time goes

In full-mode PR runs the `Build and archive workspace tests` step took median 186 s (p90 213 s, 62 runs), and 142 s (p90 174 s, 16 runs) in `affected:` runs. Almost all of it is the `workflow-test-list-build` phase: the workspace compile (median 175 s in full mode), against 7 s for `workspace-test-archive`. The partition guard (median 27 s) runs after the upload, beside the shards. rust-cache hit fully in every run.

A local `cargo --timings` of the same build at `-j4`, with dependencies fresh and every workspace source touched, compiled 68 workspace units for 288 CPU-seconds in 85 s of wall time. `orbit-core` alone took 86 CPU-seconds: 25 s for its library and 34 s for its library test. The library test waits for the library because of the crate's `test-support` self dev-dependency.

The critical path runs `orbit-types` → `orbit-common` → `orbit-store` → `orbit-engine` → `orbit-core` → the `orbit-core` library test. The build is CPU-bound at four jobs. Without the folded Clippy lint it took 81 s instead of 85 s.

### Why sccache did nothing

The removed `orbit-ci-compiler-v1` archive held 4 KiB, and every sampled run reported 0 compile requests. A full Test build made 72 non-cacheable calls (68 `multiple input files`), an `affected:` one 40–72, and the Check job 40.

rust-cache already restores every dependency, so Cargo runs the compiler only for workspace members. For those it runs `<RUSTC_WRAPPER> <RUSTC_WORKSPACE_WRAPPER> rustc <args>`, so sccache receives `clippy-driver rustc … src/lib.rs` and reads `rustc` as a second input file.

The rest are Cargo's target-information probes: `rustc - --print …` (`-`) and `rustc -vV` (`missing input`, `missing output_dir`). The heaviest units are test executables, which sccache never caches (see [When sccache is ineffective or slower](../runbooks/RB-05-compiler-cache.md#when-sccache-is-ineffective-or-slower)).

### Original workspace-member cache tradeoff

Caching the workspace's own artifacts per `agent-main` tip would take about 0.5 GiB (zstd) of cache quota per push. A PR would restore it and reset the mtimes of files unchanged since that tip, so that Cargo keeps those units fresh.

Simulated locally, a PR that changes only `orbit-cli` rebuilt in 22 s, `orbit-web` in 31 s, `orbit-engine` or `orbit-core` in 77 s and `orbit-store` in about 100 s, against 85–118 s from scratch.

For the 39 sampled PRs, the newest layer an `agent-main` push had saved before each PR built differed from the PR head in `orbit-types`, `orbit-common` or `orbit-store` for the median PR. That PR then rebuilds everything (mean −14%). Even a layer at each PR's own merge base saves a median 23%, short of 30%, because most PRs change `orbit-core` or a crate below it.

## Manifest-change measurements (ORB-25561)

Hosted baseline, 2026-11-18, Test build on 4-vCPU `ubuntu26/20261111.196.1` runners (AMD EPYC 7763), Rust 1.98.1, full scope:

- The two revisions of PR #9937 (root `Cargo.toml` and `Cargo.lock` changed; runs 44236419113 and 44234277166) logged `No cache found.` for the dependency archive and missed the workspace outputs. Their `Build and archive workspace tests` step took 524 s and 518 s (job build 585/580 s).
- Matching-runner control 44234785691 hit both caches. It restored a 299 MB dependency archive in about 5 s (download 3.5 s, extract 1.9 s), and compile-and-archive took 311 s (build 407 s). Over the 17 double-hit jobs of that window, medians were 216 s and 304 s.

### Local reproduction

The local reproduction ran on 2026-11-18 with Rust 1.98.1 under the `ci.yml` Test build environment: `CARGO_INCREMENTAL=0`, dev/test debuginfo off and stripped, `ORBIT_COMPILER_CACHE=0`, and the folded lint wrapper. It used 4 Cargo jobs under `scripts/build-budget.py` on a 32-core Linux host.

It went from base 72698e68d (the parent of #9937) to #9937's 70125bf5f, with one fixed source path. rust-cache's save-time pruning and prefix-match pre-clean were ported from the pinned action source. The command was:

```sh
scripts/ci/with-test-build-lint.sh cargo test --no-run --locked --workspace --lib --bins --tests --examples
```

| Phase | Dependency cache state | Wall | Third-party units fresh / total |
| --- | --- | --- | --- |
| Base, cold | none | 243.2 s | 0 / 349 |
| #9937, cold (old key: nothing restored) | none | 234.5 s | 0 / 351 |
| #9937, prefix match on the base archive | 223 MB zstd, pruned | 139.1 s | 349 / 351 |
| Base, exact hit (unchanged-manifest control) | same archive | 137.0 s | 349 / 349 |

With the prefix match, only the two added crates (`tz`, `tzdb_data`) were compiled. The rebuilt `orbit-agent` library's fingerprint depends on `tz` and `tzdb_data` and no longer on `chrono_tz`, and its DST reset tests pass. The same checks ran on the `orbit-agent` lib and test scope:

- Removing the dependency (#9937's archive restored onto the base) kept 172 of 172 units fresh, and `orbit-agent` linked `chrono_tz` again.
- Adding `std` to `tz`'s features rebuilt `tz` and `tzdb_data` only.
- A `[profile.dev.package."*"]` opt-level change rebuilt all 169 units (59.2 s against 48.6 s cold), which is why profiles stay in the prefix.

### Limits

Workspace members still rebuild cold, because the workspace-output cache keeps its manifest/lock partition. Hosted transfer, runner model and pruning age are not reproduced locally. The first runs after the key change find no `v2-rust` archive until a protected push saves one. Neither the hosted reduction nor the 400 s p90 budget is established until the operator measures a 20-PR window after merge.

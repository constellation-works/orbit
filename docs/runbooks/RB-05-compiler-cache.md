---
id: RB-05-compiler-cache
type: runbook
summary: Manage the opt-in host Rust compiler cache and understand hosted dependency and content-verified workspace-output caches.
tags: [operations, rust, cache, worktrees, sandbox, linux]
paths: ["scripts/build/rustc-compiler-cache.sh", "scripts/build/compiler-cache.sh", "scripts/build/test-compiler-cache.sh", "scripts/build/test-compiler-cache-namespaces.sh", "scripts/build/bench-compiler-cache.sh", "scripts/dev/cross-revision-check.sh", "scripts/dev/test-cross-revision-check.sh", "scripts/ci/ci-workspace-cache.py", "scripts/ci/ci-rust-dependency-cache-key.py", "scripts/ci/test-ci-workspace-cache.py", ".cargo/config.toml", ".github/workflows/ci.yml"]
related_features: [policy-sandbox, executors]
related_artifacts: [ORB-11259, ORB-11755, ORB-11981]
last_validated: 2026-11-12
---

# Share Rust dependency compilation across worker worktrees

Use this runbook when managed worktrees recompile the same crates (`tokio`,
`regex_automata`, and friends) into a private `target/` on every task, or when
enabling, checking, or removing the opt-in host compiler cache.

The cache is **opt-in at the host**: the repository ships a rustc wrapper that
falls back to ordinary `rustc` whenever sccache is missing or the cache
directory is not writable. It does **not** share `CARGO_TARGET_DIR`. Per-worktree
test binaries and dirty-source fingerprints stay private. Do not enable a
global host cache until `scripts/build/test-compiler-cache-namespaces.sh` passes on
a host that can create Linux mount namespaces.

## Safety

- Do not point workers at one shared mutable Cargo target directory. That
  serializes `cargo` on `target/.cargo-lock`.
- Do not install system packages unless the host has no other way to obtain
  `sccache`. `scripts/build/compiler-cache.sh setup --install` verifies the pinned
  SHA-256 digest before extracting a user-level binary into `$HOME/.orbit/cache/bin`.
- Do not delete `$HOME/.orbit/cache/compiler` while workers are compiling.
- Do not change live worker processes; new cargo invocations pick up the
  committed wrapper after the branch is present in their worktree.
- Do not share one TCP sccache daemon across Linux mount namespaces that bind
  different sources at `/tmp/orbit-workspace`. That daemon compiles through
  the first namespace's mounts and the second fails with a missing rlib.
  The wrapper defaults prevent this (see [Daemon ownership](#daemon-ownership)).

## Ordinary Linux CI

Hosted CI keeps no compiler-object cache. The Rust build caches in
`.github/workflows/ci.yml` are the `Swatinem/rust-cache` dependency archives:
`rust-1.98.1` for **Test build**, `rust-1.98.1-checks` for **Check / Clippy /
Test**, `rust-1.98.1-guards` for **CI guardrails**, and the MSRV job's entry
for its own toolchain.

The pinned action (v2.9.3) tries the exact key first. It then restores the
newest archive whose key starts with
`<prefix-key>-<shared-key>-<OS>-<arch>-<environment hash>`, a prefix match.
The environment hash covers the installed compiler versions and the
`CARGO*`/`RUST*`/`CC*` environment. Only the exact key adds a hash of part of
`Cargo.lock`, the member manifests and every
`.cargo/config.toml` and `rust-toolchain` / `rust-toolchain.toml` below the
workspace, hidden directories included. The lock hash is not a hash of the
file: the pinned
action (`config.ts` at `d1527c8`) keeps only the `[[package]]` entries that
carry a `source` or `checksum` — the registry and git packages, with their
versions, checksums and dependency edges — and hashes that filtered list.
Workspace members are path packages with neither field, so an edit that
changes only their entries (a release version bump is the routine case)
leaves the lock hash unchanged. Member manifests are hashed parsed: the pinned
action (`config.ts` at `d1527c8`) visits only the top-level `dependencies`,
`build-dependencies` and `dev-dependencies` tables — `[target.*]` tables are
not visited — and for an entry containing `path` it replaces both the `version`
and the `path` values, so changing just the path string (for example the
`orbit-engine` path entry in `crates/orbit-web/Cargo.toml`) leaves the parsed
hash input unchanged. `package.version` is likewise normalised away, so a member
version bump does not move the exact key either. The action never reads the
virtual workspace root, and its `key` input is ignored beside `shared-key`,
so the root manifest enters through `prefix-key`.

Every producer and seeder step runs `scripts/ci/ci-rust-dependency-cache-key.py`
first and takes its `prefix-key` output (`v2-rust-<digest>`). The digest covers
the root settings that make restored third-party units unusable, or that no
other key part records: build profiles, `[patch]`, `[replace]`, the resolver
and any other root setting. It leaves out `[workspace]` `members`, `exclude`
and `default-members` (the member manifests are in the exact key),
`[workspace.package]` and `[workspace.lints]` (inherited by members only),
`[workspace.metadata]`, and `[workspace.dependencies]` (`Cargo.lock` records
each version and source). TOML formatting and comments do not count.

- A profile, patch or resolver change starts a new namespace. Unless an
  archive for those settings already exists, nothing is restored and every
  dependency is rebuilt.
- Adding, removing or upgrading a dependency usually changes the filtered
  lock entries above, so the exact key misses but the prefix still matches. A
  pull request restores the newest archive from that namespace, and Cargo
  rebuilds only the units whose version, source, features, profile or
  environment changed. Before ORB-25561 the whole-root digest also moved the
  prefix, so PR #9937 restored nothing and compiled for 524/518 s (runs
  44236419113 and 44234277166). An edit in `[workspace.dependencies]` whose
  filtered entries stay identical — a feature-only change, or a version switch
  where the old and new versions both remain in the lock — keeps the exact
  key instead; see the residual below. A member's own manifest is hashed, so
  its feature edits and registry version requirements move the exact key even
  when the lock is unchanged; only `package.version` and the `version` and
  `path` of top-level path dependencies (in `dependencies`,
  `build-dependencies` and `dev-dependencies`; `[target.*]` tables are not
  visited) are normalised out.
- A release version bump, lint edit or comment keeps the exact key: the root
  version lives in `[workspace.package]`, which the prefix derivation omits,
  member versions are normalised out of the member-manifest hash, and the
  lock entries a release bump rewrites are the filtered-out workspace
  members.

The action prunes `target/` to dependency artifacts before it saves. A
prefix-match restore first deletes restored dependency units older than
one week, so an archive last saved more than a week earlier restores less.
The *effective key* is the prefix above plus the exact-key inputs (filtered
lock entries, normalised member manifests, `.cargo/config.toml` and
`rust-toolchain` / `rust-toolchain.toml` files, and the environment
hash). Changing that key does not by itself decide a hit or a miss, and
it writes no archive. The pinned
restore (`restore.ts` at `d1527c8`) requests the primary key and treats the
archive the backend returns as an exact hit only when its key compares
equal. Both a changed key and an unchanged key hit when an archive for that
exact key still exists. A revert to a retained key is one such hit: a
profile, patch or resolver edit from A to B and back to A, with the other
inputs held constant, recomputes A's prefix. The Check and Test producers
pass that same `prefix-key` into the pinned action
(`.github/workflows/ci.yml`), so the primary key is A's again while archive
A remains. The pinned save (`save.ts` at `d1527c8`) then reports the cache
up-to-date and writes nothing; an exact hit can never replace the existing
archive. On a protected push, an eligible save is attempted on an exact
miss, including when a prefix match was restored instead. An exact miss is
a requested key that has no archive of its own, whether the key changed,
the earlier run saved nothing, or the archive was evicted. The post step is
eligible only when `save-if` is true and the cache backend is available.
Even then `saveCache` can fail, so a key change is not a successful fresh
archive. File touches therefore overstate
refresh frequency. Recounting 2026-09-01 to 2026-11-18 under the current
derivation: 162 commits touched `Cargo.lock`, but only 118 of them changed
the effective key (the filtered lock list, a normalised member manifest, a
config/toolchain file, or the prefix); the other 44 — mostly release
version bumps, such as `eb08b2af1` — left it unchanged. Neither number is a
save count: not every commit was a protected push, a changed key can hit a
retained archive, and the historical environment hash is assumed unchanged.
Cargo's unit fingerprints, not the cache key, decide whether a restored
unit is reused. A restored unit built for other features, profile settings,
compiler or flags is never linked.

Residual: any edit in `[workspace.dependencies]` that leaves the filtered
lock entries unchanged, such as a feature or `default-features` change,
also keeps the exact key — the lock file need not be byte-identical, only
its hashed entries. When that archive still exists, the protected push gets
an exact hit and saves nothing. If the restored archive lacks the units
needed for the new configuration, Cargo rebuilds the affected units and
their dependents on every job, and those rebuilt units are not published.
Repeated rebuilds are tied to the units available in the restored archive,
not merely the cache key: an exact hit on a retained archive that already
contains compatible units avoids those rebuilds without publishing anything.
Refresh is the successful production of an archive for a missing key. It is
not the next effective-key change, and it is not the next `Cargo.lock` edit.
A filtered lock-entry, normalised member-manifest, config/toolchain, prefix
or environment change can end repeated rebuilding when the restored archive
contains the needed compatible units; that does not require publishing a new
archive. Refreshing a missing key still requires an eligible save to
successfully produce its archive. An unchanged-key push — such as a release
bump that rewrites the lock file without moving the effective key — cannot
replace an existing archive while that outdated exact archive remains. But
once that archive is evicted or if an earlier save failed, an unchanged-key
protected push misses the exact key: the pinned restore records the miss,
and the pinned post step can then save the rebuilt dependencies under that
key, ending the residual. Two of the 98 root-manifest commits from 2026-08-01
to 2026-11-18 were feature edits of this kind (`c05c3103e`, `600a0a711`);
both left the exact key unchanged. The version switch in `b38186846`
(2026-11-01) did the same.

The Check job's trusted `.orbit/tmp/dependency-producer` checkout adds that
tree's `.cargo/config.toml` and `rust-toolchain` / `rust-toolchain.toml` to
Check's exact key.
Hosted run 44234785691 lists them under "Lockfiles considered". The Check
seeder makes the same checkout before its lookup. Without that checkout its
exact key differed from the Check job's key, so neither could find the
other's archive as an exact hit.
The separate Test build workspace-output cache retains `target/`, including
workspace units and `target/.orbit-source-inputs.json`. In v2, a protected push
packs the directory with a 512 MiB Zstandard history before the cache action
saves it. A v2 miss tries the legacy v1 target cache. The job unpacks any
file restored from v2 before verifying the source manifest. The namespace
binds the runner OS, pinned compiler, Cargo manifests/lock/configuration,
lint wrapper, and source-manifest helper. Workflow-only edits retain that
identity. Cargo still fingerprints changed compiler/profile environment
settings, and the source manifest refreshes changed workflow bytes if a
build consumes them.
Each executed `Test build` on a protected-branch push saves a new SHA-keyed
entry; PRs restore the newest compatible entry and never save one.
The helper runs from the workflow-revision checkout at the run's `github.sha`.
On a pull request that is the merge commit, so the PR's own copy runs in its
own job, as its other CI code does. Only a protected-branch push writes the
cache, and the helper it runs is that branch's.

Before compilation, `ci-workspace-cache.py restore` hashes current regular
tracked and non-ignored untracked files. Only equal bytes, size and file mode
regain the source mtime recorded after the cached build. Changed or new inputs
receive a fresh mtime even if their original timestamp was old. Deleted inputs
remain absent. Links outside the checkout are never followed for rewriting,
and an incompatible or malformed manifest fails before timestamps change.
Cargo retains its compiler, feature, environment, dependency and missing-input
checks; the folded Clippy build and every selected test target still run.
`capture` records current inputs after a successful build. Each runner owns
its extracted target directory; workers never share a mutable target.

Missing both formats performs the ordinary cold workspace build. The v2
format needs an executed protected-push `Test build` before PRs can benefit.
The skip-only seeders below populate the dependency-only caches. Source
changes below core can invalidate most cached units, and the workspace archive
uses repository cache quota and download time. For v2 hits, the hosted handoff
includes both the cache action and the `workspace_cache_unpack_seconds` line.

- **Who writes.** Every producer rust-cache step has
  `save-if: ${{ github.event_name == 'push' }}`. Only a push to `main` or
  `agent-main` saves, after the job's work. Check and Test build also save on
  failure (`cache-on-failure`); MSRV saves on success. Only a miss or prefix
  hit allows a save; an exact hit cannot replace an existing archive. A PR run
  restores and never writes, so no PR-built entry exists for another PR or an
  `agent-main` run to restore. A PR can restore the base branch's entries
  ([GitHub cache scope](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching)).
  `python3 scripts/ci/test-pr-state-workflows.py` evaluates every cache writer's
  condition for each event and fails on an `actions/cache` step, whose
  implicit post-job save runs on every event.
- **Reseeding a validated merge.** `ci.yml` keeps its original two-step
  `Change scope` proof: identical merged PR-head tree, that head's successful
  full-workspace Check and a full-selection notice from the same suite. Its
  required jobs, skip decisions and deadlines are unchanged. The separate
  push-only `.github/workflows/ci-cache-seed.yml` classifies once with the
  same script and admits two bounded Linux producers only for `skip`.
  It never handles PRs or writes PR caches. Full/docs pushes use existing CI
  without duplicate seed builds; scope errors or an empty mode admit full CI
  and no seeders.

  Each seeder uses its corresponding Check/Test build toolchain, `prefix-key`
  helper, extra key-file checkouts, compiler environment and shared key. A read-only `lookup-only` action
  avoids downloads; an exact hit skips restore, cleanup and compilation.
  Prefix/missing/error/empty results run the bounded producer and a push-only
  rust-cache save on success. Check produces the existing production Clippy
  and documentation dependency units; Test build compiles through the folded
  lint wrapper with `cargo test --no-run`, without executing tests, making
  archives or waiting for shards. Seeders disable the unused compiler-object
  cache. They retain the corresponding 45/30 minute job limits and 32 GiB
  disk admission. A failed seed stays visible and saves no partial archive;
  a later normal push can recover. An exact cache hit proves key presence,
  not complete warm artifacts or a measured speedup.

  Active seeders are not cancelled by newer pushes. A superseded pending push
  cannot strand the namespace: its replacement checks actual cache presence,
  independently of `BEFORE`. A delayed writer checks out its triggering SHA.
  The same path covers a single-PR merge and a literal fast-forward. No cache
  deletion, permission expansion or extra validation is required. Hosted
  writer/reuse outcomes and rolling full Check p90 still need collection
  after normal publication; local fixtures do not establish the at-most-400 s
  p90 budget.
- **Other Linux consumers.** The coverage workflow caches only registry/git
  data (`cache-targets: false`), so it holds no compiled profile artifacts.
  Desktop check/bundle caches use `desktop/`, whose root is a real package
  manifest already included by the action. Neither consumes these three
  virtual-root target archives. MSRV uses its own compiler identity and is
  seeded by ordinary full pushes. The two optional seeders do not warm the
  independent MSRV archive; an MSRV miss still rebuilds on its next full run.
- **Misses and failures.** A missed key restores the newest entry that shares
  its root-settings, toolchain and environment prefix, or nothing, and Cargo
  rebuilds every dependency the restored `target/` lacks or holds stale. A restore error is
  logged and the job continues uncached. Either way the result is an ordinary
  cold build.
- **Test build** sets `ORBIT_COMPILER_CACHE=0`. The repository wrapper
  (`.cargo/config.toml`) then execs `rustc` directly, and no sccache is
  installed.
- **CI guardrails** installs the pinned sccache because the
  guardrails' live enabled-cache namespace regression
  (`scripts/build/test-compiler-cache-namespaces.sh` with
  `ORBIT_COMPILER_CACHE_REQUIRE_NS=1`) needs a real binary. While it is
  installed, the wrapper is enabled for that job's compiles too, through a
  fresh `$HOME/.orbit/cache/compiler` that nothing restores or saves.
  `SCCACHE_IGNORE_SERVER_IO_ERROR=1` compiles locally if the sccache server
  fails. If the installation fails, the job exports `ORBIT_COMPILER_CACHE=0`
  and the regression reports itself not applicable.

The workspace test build (`scripts/ci/check-ci-macos.sh --workspace-build`)
compiles `--bins --tests --examples` with
`RUSTC_WORKSPACE_WRAPPER=clippy-driver` through
`scripts/ci/with-test-build-lint.sh --check-json`. That wrapper's `CLIPPY_ARGS`
allows `clippy::disallowed_methods` (crate-root `deny` attributes still reject
it in production code) and does not pass `-D warnings`. The `--check-json`
warning gate pipes Cargo's JSON output through
`scripts/rust-style/check-rust-source-order.py`, which fails on warnings outside the
recorded source-order baseline. `clippy-driver` splits
`CLIPPY_ARGS` on `__CLIPPY_HACKERY__`, which is how `cargo clippy` joins those
arguments, so a space-separated value is one rustc argument and does not apply
the flags. `scripts/ci/with-test-build-lint.sh` holds that environment. The
nextest listing and archive and the Linux sandbox gate run
through it too: Cargo fingerprints `RUSTC_WORKSPACE_WRAPPER` and the
`CLIPPY_ARGS` value `clippy-driver` tracks, so under any other environment
each would recompile every workspace member. Workspace doctests are disabled
(`[lib] doctest = false`), so no doctest command runs;
`scripts/docs/check-doctest-fences.sh` statically fails any doc fence that rustdoc
would run unless it is tagged `ignore`. `make ci-lint` runs the checked lint
passes -- `cargo check --lib --bins` and `cargo check --all-targets` plus
`cargo doc`, each through `scripts/ci/with-test-build-lint.sh --check` (rustdoc
additionally under `RUSTDOCFLAGS="-D warnings"`). Keep the four native
delivery gates (`make ci-fast`, `make ci-lint`, `make goldens`,
`make ci-test-affected`) and the ordinary hosted required checks.

### Earlier dependency-only measurements

The dependency-only policy preceded the content-verified workspace layer.
Its original measurements on 2026-10-19 covered the 100 successful `ci.yml` runs created from
2026-10-18 17:13 to 2026-10-19 05:03 UTC (78 PR and 22 push runs):

- **Where Test build time goes.** In full-mode PR runs the
  `Build and archive workspace tests` step took median 186 s (p90 213 s, 62
  runs), and 142 s (p90 174 s, 16 runs) in `affected:` runs. Almost all of it is the
  `workflow-test-list-build` phase: the workspace compile (median 175 s in
  full mode), against 7 s for `workspace-test-archive`. The partition guard
  (median 27 s) runs after the upload, beside the shards. rust-cache hit fully
  in every run. A local `cargo --timings` of the same build at `-j4`, with
  dependencies fresh and every workspace source touched, compiled 68
  workspace units for 288 CPU-seconds in 85 s of wall time. `orbit-core`
  alone took 86 CPU-seconds: 25 s for its library and 34 s for its library
  test, which waits for the library because of the crate's
  `test-support` self dev-dependency. The critical path runs
  `orbit-types` → `orbit-common` → `orbit-store` → `orbit-engine` →
  `orbit-core` → the `orbit-core` library test. The build is CPU-bound at
  four jobs. Without the folded Clippy lint it took 81 s instead of 85 s.
- **Why sccache did nothing.** The removed `orbit-ci-compiler-v1` archive held
  4 KiB, and every sampled run reported 0 compile requests. A full Test build
  made 72 non-cacheable calls (68 `multiple input files`), an `affected:` one
  40–72, and the Check job 40. rust-cache already restores every dependency,
  so Cargo runs the compiler only for workspace members. For those it runs
  `<RUSTC_WRAPPER> <RUSTC_WORKSPACE_WRAPPER> rustc <args>`, so sccache
  receives `clippy-driver rustc … src/lib.rs` and reads `rustc` as a second
  input file. The rest are Cargo's target-information probes:
  `rustc - --print …` (`-`) and `rustc -vV` (`missing input`,
  `missing output_dir`). The heaviest units are test executables, which
  sccache never caches (see [When sccache is ineffective or slower](#when-sccache-is-ineffective-or-slower)).
- **Original workspace-member cache tradeoff.** Caching the workspace's own
  artifacts per `agent-main` tip would take about 0.5 GiB (zstd) of cache
  quota per push. A PR would restore it and reset the mtimes of files
  unchanged since that tip, so that Cargo keeps those units fresh. Simulated
  locally, a PR that changes only `orbit-cli` rebuilt in 22 s, `orbit-web` in
  31 s, `orbit-engine` or `orbit-core` in 77 s and `orbit-store` in about
  100 s, against 85–118 s from scratch. For the 39 sampled PRs, the newest
  layer an `agent-main` push had saved before each PR built differed from
  the PR head in `orbit-types`, `orbit-common` or `orbit-store` for the median
  PR, which then rebuilds everything (mean −14%). Even a layer at each PR's
  own merge base saves a median 23%, short of 30%, because most PRs change
  `orbit-core` or a crate below it.

### Manifest-change measurements (ORB-25561)

Hosted baseline, 2026-11-18, Test build on 4-vCPU `ubuntu26/20261111.196.1`
runners (AMD EPYC 7763), Rust 1.98.1, full scope:

- The two revisions of PR #9937 (root `Cargo.toml` and `Cargo.lock` changed;
  runs 44236419113 and 44234277166) logged `No cache found.` for the
  dependency archive and missed the workspace outputs. Their
  `Build and archive workspace tests` step took 524 s and 518 s (job
  build 585/580 s).
- Matching-runner control 44234785691 hit both caches. It restored a 299 MB
  dependency archive in about 5 s (download 3.5 s, extract 1.9 s), and
  compile-and-archive took 311 s (build 407 s). Over the 17 double-hit jobs
  of that window, medians were 216 s and 304 s.

The local reproduction ran on 2026-11-18 with Rust 1.98.1 under the
`ci.yml` Test build environment (`CARGO_INCREMENTAL=0`, dev/test debuginfo
off and stripped, `ORBIT_COMPILER_CACHE=0`, folded lint wrapper). It used
4 Cargo jobs under `scripts/build-budget.py` on a 32-core Linux host. The
command was `scripts/ci/with-test-build-lint.sh cargo test --no-run --locked
--workspace --lib --bins --tests --examples`, with one fixed source path. It
went from base 72698e68d (the parent of #9937) to #9937's 70125bf5f.
rust-cache's save-time pruning and prefix-match pre-clean were ported from
the pinned action source.

| Phase | Dependency cache state | Wall | Third-party units fresh / total |
| --- | --- | --- | --- |
| Base, cold | none | 243.2 s | 0 / 349 |
| #9937, cold (old key: nothing restored) | none | 234.5 s | 0 / 351 |
| #9937, prefix match on the base archive | 223 MB zstd, pruned | 139.1 s | 349 / 351 |
| Base, exact hit (unchanged-manifest control) | same archive | 137.0 s | 349 / 349 |

With the prefix match, only the two added crates (`tz`, `tzdb_data`) were
compiled. The rebuilt `orbit-agent` library's fingerprint depends on `tz`
and `tzdb_data` and no longer on `chrono_tz`, and its DST reset tests pass.
The same checks ran on the `orbit-agent` lib and test scope:

- Removing the dependency (#9937's archive restored onto the base) kept
  172 of 172 units fresh, and `orbit-agent` linked `chrono_tz` again.
- Adding `std` to `tz`'s features rebuilt `tz` and `tzdb_data` only.
- A `[profile.dev.package."*"]` opt-level change rebuilt all 169 units
  (59.2 s against 48.6 s cold), which is why profiles stay in the prefix.

Limits: workspace members still rebuild cold, because the workspace-output
cache keeps its manifest/lock partition. Hosted transfer, runner model and
pruning age are not reproduced locally. The first runs after the key change
find no `v2-rust` archive until a protected push saves one. Neither the
hosted reduction nor the 400 s p90 budget is established until the operator
measures a 20-PR window after merge.

## Ownership and location

| Object | Owner | Path |
| --- | --- | --- |
| Host cache seam | Orbit global registry (`~/.orbit`), language-neutral | `$HOME/.orbit/cache/` |
| Rust compiler cache | Operator opt-in via sccache | `$HOME/.orbit/cache/compiler/` |
| Rust CodeQL extractor toolchain and slots | `scripts/codeql-rust-local.sh` ([runbook](RB-04-codeql-local.md#host-toolchain-cache)) | `$HOME/.orbit/cache/codeql-rust-local/` |
| rustc wrapper | Repository | `scripts/build/rustc-compiler-cache.sh` |
| Cargo hook | Repository | `.cargo/config.toml` (`build.rustc-wrapper`); native Windows [overrides it off](#windows) |
| Per-worktree build output | Each managed worktree | `$CARGO_TARGET_DIR` or `<worktree>/target/` |
| Configured host validation output | Primary repository, keyed by canonical source checkout | `.orbit/state/host-validation-targets/<source-path-sha256>/` |

Linux implementer sandboxes grant `$HOME/.orbit/cache` as a narrow extra write
root. For a managed worktree whose activity cwd lies within a writable policy
root, Bubblewrap binds that cwd at `/tmp/orbit-workspace`. This condition
selects the workspace alias only. The build alias is independent: Bubblewrap
binds `<cwd>/target` at `/tmp/orbit-build` only when the resolved policy also
grants write access to `<cwd>/target` and the target is a real directory. If
that grant is denied, the build alias is omitted and spawn does not create
`<cwd>/target`. If the target is missing but writable, spawn creates it before
mounting. An existing symlink is not followed, and a symlink or non-directory
target entry omits only the build alias; the workspace alias can still be
present. A profile granting only a subdirectory below the cwd receives
neither alias, preserving
read-only access to ungranted source and build paths. The aliases let sccache
keys omit the `jrun-*` path; the mounts live on the sandbox's private `/tmp`
tmpfs and do not share a Cargo target directory. When `<cwd>/target` is
mounted at `/tmp/orbit-build`, the mounted target is a bind-mount root in the
worker namespace, so its directory entry cannot be removed from inside the
sandbox: emptying it succeeds, but `remove_dir` fails with `EBUSY`. The target
directory is git-ignored, run-local, and reclaimed with the worktree, so agent
contracts must not ask an agent to delete it or treat it as a leftover that
blocks handoff. Workspace
`.orbit/**` protected-path denies are unchanged. Reviewer and other read-only
profiles do not receive the cache grant. macOS already allows
`$HOME/Library/Caches` and also grants `$HOME/.orbit/cache/**` to write-capable
profiles so the same default directory works; macOS read-only profiles do not
receive it either. The stable `/tmp` mounts are Linux Bubblewrap-only. Both OS
sandboxes skip the host-cache grant when a symlink redirects the cache outside
the global Orbit root; an alias within that root remains supported.

The provider **agent cwd stays on the real worktree**. Bubblewrap `--chdir` is
not mapped onto `/tmp/orbit-workspace`. The rustc wrapper, and only the rustc
wrapper, remaps *compiler* cwd onto the stable source mount so sccache hashes a
stable cwd (sccache includes rustc cwd in the rustc cache key and embeds it in
rlibs). A nested suffix is preserved: rustc invoked from
`<worktree>/crates/orbit-types` lands in `/tmp/orbit-workspace/crates/orbit-types`,
so relative `src/lib.rs` keeps the same referent. A cwd outside the checkout is
not moved onto the repo root. Relative compiler args stay relative; they are
not expanded back to the unique worktree prefix.

Unavailable cache (missing binary, unwritable directory, `ORBIT_COMPILER_CACHE=0`)
execs `rustc` with the original argv. Compilation stays correct; it is just
uncached.

## Windows

`.cargo/config.toml` sets `build.rustc-wrapper` to `scripts/build/rustc-compiler-cache.sh`,
a bash script that cargo cannot execute on `x86_64-pc-windows-msvc`. Cargo
config has no per-OS wrapper setting, so a native Windows build (not supported
or checked in CI) disables the wrapper with an empty override:

```powershell
$env:CARGO_BUILD_RUSTC_WRAPPER = ""
cargo check --target x86_64-pc-windows-msvc
```

An empty `CARGO_BUILD_RUSTC_WRAPPER` (or `RUSTC_WRAPPER`) overrides the config
value and runs plain `rustc`. The default is unchanged on macOS and Linux
hosts and Orbit workers: the wrapper stays configured and keeps its opt-in
fallback behaviour. Windows itself is supported through WSL2, where the
Linux workflow applies and no override is needed.

## Inspect

```bash
make compiler-cache-status
# equivalent: scripts/build/compiler-cache.sh status
```

Treat the cache as effective only when `effective: enabled` and a subsequent
`cargo` build reports sccache hits:

```bash
# after any cargo check/build/clippy, in the same worker namespace
scripts/build/compiler-cache.sh status
```

Status resolves the wrapper's cache directory, size and daemon endpoint,
including its default `SCCACHE_CACHE_SIZE=5G` and private UDS. A bare
`sccache --show-stats` can query the default TCP daemon instead. The configured
wrapper limit is printed separately from the daemon's `Max cache size`: a
running daemon retains the size set when it started. After a size change,
restart only that daemon when its builds are idle, or start a fresh worker
namespace. Status does not restart it.

A warm rebuild against unchanged source and identical key-relevant paths
should show compile-request hits **and** a wall-clock drop versus an uncached
cold build. The bench measures this with a same-path pair; cross-worktree
reuse also requires the stable mounts. Hits with
no wall-clock improvement are not evidence of a win. Cache cold fill is often
*slower* than an uncached baseline because of wrapper/daemon overhead; do not
advertise a blanket speedup.

## Setup

Host-side, outside a managed implementer sandbox (those workers must not write
the live `~/.orbit/cache` from a task):

```bash
scripts/build/compiler-cache.sh setup --install
```

This creates `$HOME/.orbit/cache/compiler` and, with `--install`, fetches sccache
`v0.17.0`, verifies the archive against its SHA-256 digest pinned in the script
(using `sha256sum` or macOS `shasum`), and extracts only the expected binary
into `$HOME/.orbit/cache/bin`. A mismatch fails without installing or replacing
the binary. The temporary download directory is removed on success or failure.
No apt packages. The committed
wrapper looks there before `PATH`. The binary lives beside the cache data, not
inside `SCCACHE_DIR`.

Confirm the Linux implementer profile can write the cache directory, then run
the namespace regression on a host that can create user namespaces (not nested
inside an existing Bubblewrap sandbox):

```bash
scripts/build/test-compiler-cache.sh
ORBIT_COMPILER_CACHE_REQUIRE_NS=1 scripts/build/test-compiler-cache-namespaces.sh
```

The namespace script needs Python 3.11+ first on `PATH`, because its supervisor
starts participants with `process_group=`. When the cache and user namespaces are
available, it refuses an older `python3` before starting any participant and
names the interpreter and version it found.

On a control failure, the namespace script prints the stage, participant names
(C/D, or E for warm reuse), exact exit statuses, and each participant's stdout
and stderr before removing its temporary files. Each stream is limited to
4096 payload bytes: oversized logs retain the first and last 2048 bytes, with
an explicit omitted-byte count. The labels include original byte counts;
successful peers retain their output and cache statistics too. The two
shared-TCP stages also start their daemon with a per-stage
`SCCACHE_ERROR_LOG` under the stage's `logs/` directory, which captures the
daemon's stderr (panics and fatal errors). Do not add `SCCACHE_LOG` to the
participants: with any `SCCACHE_LOG` level set, sccache 0.17.0 restored cache
hits through the shared daemon's own mount namespace, so the sibling's rlib went
missing (exit 101) on every run (ORB-23034). On failure the same report appends that server log as a
`sccache-server-log` stream under the same 4096-byte bound, so an empty-log
participant exit still names what the daemon saw. Diagnostics
add no compilation or waits to a successful live run. The companion
`scripts/build/test-compiler-cache.sh` drives deterministic failures through the namespace
entrypoint with transport fixtures; those checks cover diagnostic bounds and
cleanup, while the live namespace run remains required for cache isolation.
The fixtures use real offline Cargo lockfile generation for standalone probe
workspaces under checkout-local scratch, including the benchmark caller's
`TMPDIR=WORKDIR` route. Compilation and cache daemons stay simulated there.

Every namespace participant, including warm reuse and the shared-daemon owner,
has a deadline measured from its launch. Set
`ORBIT_COMPILER_CACHE_NS_WAIT_SECONDS` to a positive integer to override the
300-second default. Timeout produces participant status 124; it cannot count
as the shared-daemon control's expected compilation failure. Termination allows
one second for SIGTERM, escalates to SIGKILL, and allows one more second to
reap. Failure cleanup uses the same supervision. An owned group anchor ignores
SIGTERM and stays unreaped through the final group signal, so transport exit
cannot release the group identity early. If anchor startup fails, supervision
reports the error with participant status 125 and cleans up with the transport
leader unreaped until the final group signal. The independent Linux fixture
watchdog observes exit without reaping its leader until its own last group signal.
Deterministic API models check both identity lifetimes and failed anchor forks
and preexec startup without PID churn or signaling unrelated processes. On Linux
the supervisor adopts and reaps orphaned descendants, including processes that start new sessions;
status 125 reports failure to reap within the grace. The public-entrypoint
fixtures exercise TERM-ignoring trees, warm reuse, both shared-daemon modes,
owner readiness failure and early failure cleanup without real compilation.

When the cache is disabled, that namespace script prints one line,
`test-compiler-cache-namespaces: not applicable: host compiler cache is disabled (...)`,
and exits 0 before probing namespaces. The reason is `ORBIT_COMPILER_CACHE=0`,
no sccache binary, or an unwritable `SCCACHE_DIR`. **That line is not a
validation gap.** No compile on that host uses the shared cache, so there is no
namespace hazard to test. It does not fail under `ORBIT_COMPILER_CACHE_REQUIRE_NS=1`
either; the regression applies once the cache is enabled. With the cache enabled
and namespaces unavailable, the script still prints `skip:`, or fails under
`REQUIRE_NS=1`. A `skip:` line is not a pass.

Inside an Orbit agent's sandbox the probe always fails: a Linux agent lane runs
under Bubblewrap, which refuses the nested namespaces this regression creates.
There, with the cache enabled, the script prints one line and exits 0:

```text
test-compiler-cache-namespaces: not applicable inside the Orbit agent sandbox, which refuses nested namespaces (bwrap: No permissions to create new namespace, ...); covered outside the sandbox by the owner's candidate_validate or the claim host's claim_validate run of the required commands
```

The parenthesis holds Bubblewrap's own refusal.

**That line is not a validation gap either**, and it is not a deferral to
hand off. `make ci-fast` is a required command, so the owner's
`candidate_validate`, or the claim host's `claim_validate` for a claimed leaf,
runs it again outside any agent sandbox before delivery, where Bubblewrap
creates the namespaces and this regression runs in full
([deferred sandbox validation](../development/testing.md#test-process-environment)).
The script identifies the lane by `ORBIT_SCRATCH_DIR`: Orbit's CLI runner sets
it to an existing directory for every agent it dispatches into a worktree, and
nothing else in Orbit sets it. The validation steps run required commands
from the worker's own allowlisted environment, which does not hold it, so an
owner or claim host that cannot create namespaces still prints `skip:`. An
explicit `ORBIT_COMPILER_CACHE_REQUIRE_NS=1` fails in a lane too.

Only after that regression passes should the orchestrator leave the host cache
directory writable for workers.

## Worker opt-out and size overrides

For a host opt-out that needs no environment pass-through, make the default
cache directory unwritable before starting new builds:

```bash
chmod a-w "$HOME/.orbit/cache/compiler"
# Re-enable:
chmod u+w "$HOME/.orbit/cache/compiler"
```

The wrapper then uses ordinary rustc, even while the sccache binary remains
installed. Apply this to `SCCACHE_DIR` instead if workers use a custom cache
directory. This permission opt-out assumes workers run as the directory's
unprivileged owner; root can bypass directory permissions.

`ORBIT_COMPILER_CACHE=0` also opts out for commands that receive it. Workers
start with a cleared environment: exporting it in your shell alone does not
disable their cache. To control workers by environment, add both it and
`SCCACHE_CACHE_SIZE` to the workspace's `.orbit/config.toml` allowlist:

```toml
[execution.env]
pass = ["HOME", "PATH", "CODEX_HOME", "TMPDIR", "USER", "ORBIT_COMPILER_CACHE", "SCCACHE_CACHE_SIZE"]
```

The `pass` list **replaces** the defaults. Preserve all names in your existing
list; the example repeats the Linux defaults. On macOS also retain
`__CF_USER_TEXT_ENCODING`. This is a workspace security setting; see
[execution.env](../config/10-execution.md#executionenv--the-agent-subprocess-environment).

Set the values in the process that launches Orbit workers (or its service
environment), then launch new runs from that environment:

```bash
# Worker opt-out:
export ORBIT_COMPILER_CACHE=0
# Or enable caching with a larger per-daemon LRU limit:
unset ORBIT_COMPILER_CACHE
export SCCACHE_CACHE_SIZE=12G
```

Listing a name does not set its value. Inside the worker, run
`scripts/build/compiler-cache.sh status` to confirm the opt-out or configured size
arrived. A fresh private worker daemon uses the new size; an existing daemon
needs an idle restart as described under [Inspect](#inspect).

Other optional host overrides also need their names in `[execution.env].pass`
and values on the launching Orbit process:

| Variable | Default |
| --- | --- |
| `SCCACHE_DIR` | `$HOME/.orbit/cache/compiler` |
| `SCCACHE_CACHE_SIZE` | `5G` (sccache LRU) |
| `ORBIT_COMPILER_CACHE_BIN` | `$HOME/.orbit/cache/bin/sccache`, else `sccache` on `PATH` |
| `ORBIT_COMPILER_CACHE=0` | Force ordinary rustc when admitted to the worker environment |
| `SCCACHE_CLIENT_SIDE` | Wrapper default `1`: compile in the rustc client; daemon is cache storage only |
| `SCCACHE_SERVER_UDS` | Wrapper default `/tmp/orbit-sccache.sock` (private per Linux sandbox `/tmp`) |
| `SCCACHE_SERVER_PORT` | Unset. Setting it disables the default UDS and uses TCP on the shared net |
| `SCCACHE_BASEDIRS` | For the pinned sccache `v0.17.0`, inert for rustc; Rust path normalization comes from the wrapper's `STABLE_SRC`/`STABLE_TGT` argv/env rewrite and rustc cwd chdir when Linux Bubblewrap stable mounts alias the checkout |
| `CARGO_INCREMENTAL=0` | Required for cacheable rustc; sccache `cannot_cache` incremental invocations |
| `CARGO_BUILD_JOBS` | Bound concurrency; primary mitigation for Clippy, which sccache does not cache |

## Daemon ownership

sccache 0.17.0 defaults to a background daemon on `127.0.0.1:4226`. Managed
Linux sandboxes use `--share-net`, so two worktrees would otherwise share that
daemon. The daemon then runs rustc against *its* `/tmp/orbit-workspace` bind.
A second namespace with different source contents fails with
`extern location /tmp/orbit-workspace/target/debug/deps/lib…rlib does not exist`.

The wrapper's default ownership model:

1. `SCCACHE_CLIENT_SIDE=1` — rustc runs in the client process (the calling
   namespace). The daemon is only a disk-cache gateway.
2. `SCCACHE_SERVER_UDS=/tmp/orbit-sccache.sock` — each sandbox's private `/tmp`
   tmpfs gets its own daemon. Disk cache (`SCCACHE_DIR`) stays shared.

Honor explicit operator overrides, including `SCCACHE_CLIENT_SIDE=0` plus a
shared `SCCACHE_SERVER_PORT`, which is how
`scripts/build/test-compiler-cache-namespaces.sh` regresses the missing-artifact
failure. Do not use that combination on workers.

## Host validation builds apart

Output compiled through the stable mounts is valid only inside the sandbox.
When `<worktree>/target` is aliased at `/tmp/orbit-build`, the wrapper also
rewrites rustc's environment, so an integration test's
`env!("CARGO_BIN_EXE_<bin>")` (and `CARGO_MANIFEST_DIR`) embeds a
`/tmp/orbit-*` path. Cargo's freshness check never sees the rewrite: to it
the same `target/` built the same sources. A later host build in that
`target/` reused those test binaries, and every test that spawns the crate's
binary failed with `No such file or directory` for
`/tmp/orbit-build/debug/<bin>`. Step recovery, then the host's
post-recovery validation, hit this; any sandboxed build followed by host
validation with no source change in between can. [ORB-15870]

Recovery can also build into `<worktree>/target/orbit-host-validation`.
That target is still under its writable checkout, and the wrapper normalizes
`CARGO_MANIFEST_DIR` even when the target itself is not aliased. Host Cargo
then treats the output as fresh but the compiled manifest path points into the
expired sandbox source mount. A directory name alone did not isolate it.

With this repository's explicit `workflow.validation_env.build_output_env = ["CARGO_TARGET_DIR"]`
binding ([configuration example](../../config/orbit-workspace.toml)), required validation
and host-evidence execution on every platform replace inherited `CARGO_TARGET_DIR` with
`<primary-repository>/.orbit/state/host-validation-targets/<sha256(canonical-source-checkout)>`.
The primary repository comes from the Git common directory. The directory is
host-owned state, outside the managed worktree and the sandbox's writable
compiler/download cache grants. The runner refuses symlink components rather
than following a redirect into recovery's writable paths. It leaves all old
targets and logs intact; worktree GC reclaims a terminal run's target once its
checkout is gone, and a scratch checkout's target under its base-cache lock or
lease ([host validation output](RB-24-worktree-reclaim.md#host-validation-output)). The hash binds build reuse to the exact canonical
source path: a host-evidence detached checkout and a candidate checkout cannot
reuse each other's embedded fixture paths. Repeated required validation in the
same checkout reuses its host target. A detached evidence checkout is recreated
for each run, so Cargo may rebuild its timestamp-changed workspace sources.

The effective target appears in `validation_env.build_output.directory`, with the
configured variables, canonical source and host execution context beside it. Commands,
build-budget admission and candidate/base/tree evidence bindings are unchanged.
Because each target is built once per candidate checkout,
its incremental cache would be write-only. When a binding is configured, Orbit
sets `CARGO_INCREMENTAL=0` on the validation child — required validation, host
evidence, baseline reruns and recovery alike — replacing any inherited value.
That is applied where the command is spawned
([incremental compilation](../config/05-workflow-validation.md#incremental-compilation)),
not by this repository's Makefile, and has no opt-out: keeping incremental off
lets sccache cache the rustc invocations this checkout's wrapper forwards. An incremental directory already
in a target is not deleted. Baseline results are keyed by schema version,
currently 10. Schema 9 added the workspace output bindings to the versioned
cache key so earlier results cannot certify the new execution contract; old
records are retained at their earlier keys. These targets are rebuildable host state;
configuration does not delete old output or shared caches. Native Linux and macOS
collectors preserve run attribution, base-cache locks and scratch leases. macOS
uses readable no-follow directory descriptors and descriptor-bound permission
restoration; unreadable or unprovable targets are refused. Other platforms retain
output for operator maintenance. The first validation
in each source namespace pays for a fresh build; dependencies still use the
compiler cache. Sandboxed builds continue using their own warm targets.

The existing engine validation boundary matrix uses real Cargo/rustc and
short-lived source/build symlinks to reproduce the compiled-path mismatch
without nested namespaces. It checks both required-validation routes, detached
host evidence, preservation of the poisoned target and ordinary host reuse.
For a native mount-namespace replay, use the existing compiler-cache namespace
check on a Linux host that can create Bubblewrap namespaces; a sandbox refusal
is not passing evidence.

### Replay a retained candidate after deploying the repair

Deploy the repaired runtime through the supported upgrade procedure and
confirm the owning worker uses that generation. Keep the original failed
logs, target directories, candidate commit and exact original base. On the
owning Linux host outside the agent sandbox, replay the regression selector:

```bash
cargo test -p orbit-engine --test engine pr_landing::stable_build_mount -- --nocapture
```

Then validate the retained candidate's unchanged required-command list on its
exact base/candidate binding using the repaired runner. Check the new logs'
head, base, tree, effective host target, executed test counts and absence of
deferrals. An agent-sandbox pass does not replace host evidence. Only once the
host evidence passes, requeue the task and submit a new delivery against the
integration branch. A terminal previous run cannot resume its checkpoints.
The preserved-candidate route reapplies the patch onto the current base and
validates it again; a moved base needs fresh evidence. Confirm its
`resume_candidate` decision names the retained candidate rather than a fresh
implementation. Deployment and submission remain operator actions.

## Custom `CARGO_TARGET_DIR`

Jobs may set a private target directory that is **not** `<worktree>/target`, so
it is not bind-mounted at `/tmp/orbit-build`. The wrapper used to require
*both* source and target aliases before rewriting anything; that silently
left unique worktree prefixes in argv, `CARGO_*` env, and cwd, so sccache
missed.

The wrapper now rewrites source paths and rustc cwd whenever
`/tmp/orbit-workspace/Cargo.toml` aliases the checkout, even if the custom
target is not aliased. Outputs stay in each private target and relative
compiler inputs are left relative. This removes source/cwd differences but
does not guarantee hits: `--out-dir` is excluded from sccache's rustc key,
while target paths in `CARGO_*` environment values can still differ. The
bench's two unaliased custom targets recorded zero hits with sccache 0.17.0,
even with source/cwd normalization.

For consistent target paths in argv and environment (including debuginfo
paths), bind each worker's private custom target at `/tmp/orbit-build` inside
its sandbox. The
namespace test and bench do this for their private targets. The Linux
Bubblewrap planner still binds `<cwd>/target` by default and does **not**
remap the provider agent cwd.

## When sccache is ineffective or slower

| Workload | What sccache 0.17.0 does | What to do |
| --- | --- | --- |
| `cargo clippy` analysis (`clippy-driver`) | Tiny-fixture smoke: 0 cacheable compile requests; reasons include `missing output_dir` and `multiple input files`. That is the clippy-driver invocation, not every rustc the phase may spawn. Cargo chains this wrapper in front of `clippy-driver` the same way for the folded workspace test build, so its workspace members never hit ([Ordinary Linux CI](#ordinary-linux-ci)). | Do not advertise `cargo check` hits as caching clippy-driver itself. rustc dependency compilations on a representative graph may still reuse the disk cache during a Clippy run or the folded test build. Keep bounded `CARGO_BUILD_JOBS`. Opt out with `ORBIT_COMPILER_CACHE=0` if wrapper overhead is noise. |
| Incremental (`CARGO_INCREMENTAL=1` / `-C incremental`) | Pinned sccache `0.17.0` **rejects** the invocation (`incremental compilation is prohibited: Unset CARGO_INCREMENTAL to continue`) instead of compiling uncached. | Keep `CARGO_INCREMENTAL=0` on workers. To run incremental rustc, set `ORBIT_COMPILER_CACHE=0`. |
| Cache cold fill | Extra wrapper/daemon/hash work; measured slower than uncached `ORBIT_COMPILER_CACHE=0` on the same crate | Expected. Judge effectiveness on a *warm* second worktree vs uncached, not vs cold fill. |
| Tiny crates | Daemon startup can dominate wall time | Hits without a wall-clock drop are not a win. |
| Crate types other than rlib/staticlib (bins, dylibs, proc-macros) | Non-cacheable `crate-type` | Dependency rlibs can still hit; the final bin still compiles. |

`/usr/bin/time` user/sys on the cargo process tree excludes a detached cache
daemon's CPU. With the wrapper default `SCCACHE_CLIENT_SIDE=1`, compiler CPU
stays in the client tree. Do not advertise command-tree CPU as total compiler
CPU when using server-side mode.

For a local command, opt out with `ORBIT_COMPILER_CACHE=0`. For workers, use
the permissions or allowlist configuration in [Worker opt-out and size overrides](#worker-opt-out-and-size-overrides).

## Cross-revision before/after validation

Comparing two revisions is the one workflow where the cache must be **off**, and
where reused build state is the main source of false evidence. Recorded
observations, all of them ordinary consequences of reusing state across source
trees rather than defects in Cargo or sccache:

- An archived baseline compiled under the configured rustc wrapper produced a
  test binary listing the *current* worktree's newly added tests.
- Two extracts sharing one `CARGO_TARGET_DIR` ran the first extract's embedded
  fixture paths, so the second arm never exercised the revision it named.
- `git archive` and `tar` write the commit's timestamps, so an extract placed
  beside an existing build can look up to date and skip the rebuild.
- A build piped into `tail` reported `tail`'s exit status, turning a compile
  error into a green result.

Use the maintained helper instead of hand-rolling `git archive | tar -x`:

```bash
scripts/dev/cross-revision-check.sh \
  --baseline <pre-fix-sha> --candidate <post-fix-sha> \
  --expect-baseline fail --expect-candidate pass \
  --baseline-marker 'test result: FAILED' \
  --candidate-marker 'test result: ok' \
  -- cargo test -p orbit-core --lib
```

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

If a non-directory occupies one of those four arm slots, move it elsewhere or
choose a fresh `--workdir` before rerunning. The helper leaves the entry in
place, and because it checks the slots during preflight, neither revision runs.

In managed executors, use the injected `ORBIT_SCRATCH_DIR` and set `TMPDIR` to
an existing run directory beneath it. The scratch root must resolve to an
existing Git checkout's `.orbit/tmp`. The helper allows descendants of that
root even when its checkout lives beneath `.orbit/state/worktrees`; it refuses
the root itself, nested `.orbit` directories, sibling state paths and symlink
or traversal escapes. `TMPDIR` alone does not authorize writing Orbit state.
Both `--workdir` and automatic workdirs use these checks before creating output.

`GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR`, `GIT_INDEX_FILE`,
`GIT_OBJECT_DIRECTORY` and `GIT_ALTERNATE_OBJECT_DIRECTORIES` are removed from
each helper Git call and arm command. Revisions come from the explicit source
checkout, scratch authority comes from its declared checkout, and Git commands
inside an extract cannot inherit the caller's repository through these variables.

The source selected by `--repo` is resolved to its entire Git checkout. That
checkout remains immutable, including its own `.orbit/tmp`, even when declared
as scratch. Use a separate source repository
when the executor's only writable scratch lies inside its checkout, as the
throwaway fixture does. The scratch contract does not grant sandbox access.

Limits worth stating in a validation summary:

- Marker verification is a literal substring match on each arm's log. A marker
  both revisions can print proves nothing; pick text only one arm can emit.
- The helper compares whatever the two revisions contain. It does not establish
  that they differ only in the change under test.
- Uncached arms are slower than a warm worktree build. That is the cost of an
  independent baseline, not a regression; do not re-enable the cache for the
  baseline arm to speed it up. `--keep-compiler-cache` exists for deliberate
  cache experiments, not for before/after evidence.
- Arm wall time is not a cache measurement. Use
  [`scripts/build/bench-compiler-cache.sh`](#measure) for that.
- The helper cannot recover a status you discard inside your own pipeline. Pass
  the producer directly and let `--tail` do the bounding.

Regression fixtures for the helper — arm isolation, mtime normalization, cache
opt-out, owned arm logs in a reused workdir, producer exit code through bounded
output, read-only `.git`, and
workdir containment (including managed scratch authority and protected TMPDIR),
and inherited Git overrides against a sentinel repository whose HEAD, refs,
index, config, objects and dirty worktree must remain unchanged
— run in CI and locally:

```bash
make cross-revision-check-test
# equivalent: scripts/dev/test-cross-revision-check.sh
```

## Measure

Same toolchain, unchanged `HEAD`, private target directories, equivalent
command (`cargo check -p orbit-types --offline --locked` by default):
The isolated arms and their Cargo configuration and wrapper come from the
recorded Git revision; a missing archive fails the run. The optional real-mount
arm runs only when the tracked checkout matches that revision.

```bash
# Isolated bench (downloads pinned sccache into the bench workdir if needed;
# refuses SCCACHE_DIR outside that workdir):
scripts/build/bench-compiler-cache.sh

# On a host that can create user namespaces, also require the concurrent test:
ORBIT_COMPILER_CACHE_REQUIRE_NS=1 scripts/build/bench-compiler-cache.sh
```

With `ORBIT_COMPILER_CACHE_REQUIRE_NS=1` the benchmark exits nonzero and
records `cache_concurrent=failed` with the reason in `namespace_probe=`
whenever the concurrent arm does not run: no sccache, no namespaces, or a
namespace script that reports itself not applicable or skipped. Without it
the same cases record `cache_concurrent=skipped` and exit 0. Every cache arm
and the namespace arm set `ORBIT_COMPILER_CACHE=1` themselves (the result
logs `cache_arm_env=`), so an inherited `ORBIT_COMPILER_CACHE=0` cannot
time plain `rustc` under a cache label; the baseline arms set
`ORBIT_COMPILER_CACHE=0`.

The benchmark requires Python 3 for path admission and ownership claiming.
Use a dedicated one-run `ORBIT_COMPILER_CACHE_BENCH_DIR`; do not modify it
from another process while the benchmark runs. Without it the benchmark
allocates a fresh private (`0700`) directory with `mkdtemp` under `$TMPDIR`
(`/tmp` when unset). A pre-existing workdir must be owned by the invoking user
and not writable by group or others, and its ownership marker must be owned by
that user; admission and every re-verification refuse otherwise. Before the cleanup trap, any
build, daemon control, write or transport, the harness resolves parent
components and symlink ancestors, including for paths that do not yet exist,
and claims the workdir: a missing workdir is created with an atomic `mkdir`,
and a pre-existing workdir is claimed only while it contains no file at all
(empty subdirectories and symlinks resolving inside the workdir, as in
private cache layouts, are fine). Either way it writes an
`.orbit-compiler-cache-bench-owner` marker with `O_EXCL` and a per-run token;
a workdir that already holds a marker, a result, cache contents, an installed
binary or any other file — for example an unrelated `a/operator.txt` or an
`a-target` sentinel — is refused with every pre-existing byte unchanged.
Delete a claimed workdir yourself before reusing its path. Every setup,
tree/target reset, cache reset, isolated install, namespace handoff and the
EXIT cleanup re-verify that marker and token; a missing or mismatched marker
preserves the generated trees instead of deleting them. Signal exits
(129/130/143 for HUP/INT/TERM) run the same verified cleanup. `SCCACHE_DIR`
must resolve strictly below that workdir, separate from generated source
trees, targets, the installed binary, socket and output files. The workdir
itself is never a cache reset destination. Escaping paths and cache aliases
of reserved destinations are refused. An ordinary nested private cache,
including an alias resolving inside the workdir, is accepted; the canonical
path is used by resets and daemon controls.
`ORBIT_COMPILER_CACHE_BENCH_RESULT` must also resolve below the workdir and
stay separate from the cache and reserved destinations; an existing result
file is refused rather than truncated, and a new result is created with
`noclobber`. Existing symlinks at reserved destinations or at the result
file are refused. Source and target trees are replaced as directory entries
before reuse so old symlinks within them cannot redirect extraction or
target clearing. The claim does not protect against a process that modifies
the workdir concurrently after the claim.

The disposable public-script regression uses fake build/cache transports and
a deletion recorder that never deletes. It covers parent and symlink escapes,
literal external caches, workdir equality, cache/target overlap, refusal of
a pre-existing unowned workdir (with `a`, `a-target` and cache sentinels
verified unchanged and no recorded transport events) and private cache
operation without compiling or starting daemons. It also runs every arm
against a recording Cargo and namespace script to check the cache switch each
arm receives and the required-namespace outcomes above:

```bash
python3 scripts/build/test-bench-compiler-cache.py
# Also included in scripts/build/test-compiler-cache.sh and the CI guardrails.
```

The harness records sequential no-cache cold builds, an unnormalized
different-worktree miss control, a same-path cache cold fill and warm rebuild,
Clippy and incremental probes, a real-mount custom-target
pair when `/tmp/orbit-workspace` aliases the checkout, and concurrent
different-source namespaces when Bubblewrap can create them. The same-path
pair runs sequentially in one checkout with identical `CARGO_TARGET_DIR`,
cwd, argv and `CARGO_*` environment, emptying build output before each arm.
It zeroes stats before the warm rebuild so the following hits belong to that
arm. This measures a warm disk cache with cold Cargo output, rather than a
second worktree. The unnormalized pair retains distinct source and target
paths as a miss control; only the stable-mount namespace checks demonstrate
cross-worktree normalization. No workers share a mutable target directory.
Nested implementer sandboxes cannot create a second
user namespace; the bench's skip there is not a pass. Re-run the namespace
script on the host.

## Invalidation

sccache keys on compiler identity, flags, hashed sources, `CARGO_*` env
(with a few exclusions), and **rustc cwd**. Expected misses:

- source edits in the crate being compiled
- toolchain upgrades (`rustc --version` changes)
- feature / flag / profile changes (`--release`, extra `--features`, `RUSTFLAGS`)
- original worktree cwd without the wrapper's stable-source chdir
- incremental rustc (`-C incremental`)
- Clippy-driver invocations

The second worktree's private `target/` still rebuilds crates whose fingerprints
changed; only identical rustc invocations hit.

## Removal

```bash
scripts/build/compiler-cache.sh remove --yes
```

Deletes `$HOME/.orbit/cache/compiler` only, leaving the binary in
`$HOME/.orbit/cache/bin` and any `sccache` on `PATH`. If either binary remains,
the wrapper can recreate a writable cache directory on its next invocation.
Use the [permission opt-out](#worker-opt-out-and-size-overrides) to keep caching
disabled, or remove the installed binary, any `ORBIT_COMPILER_CACHE_BIN`
override, and every `sccache` reachable on workers' `PATH`. Removing only the
cache data is a reset, not a durable opt-out.

## Sandbox

Protected-path rules stay enforced: workspace `.orbit/**` (except the existing
auto_tasks/routines/config/resources exceptions), `**/.env`, and dotenv globs.
The cache grant is the host global `cache/` directory, not a workspace
`.orbit/state` path and not a shared target dir.

Verify a Linux implementer profile can write the cache without widening
reviewer. The workspace-relative fsProfile rules are unchanged, which
`orbit doctor fs-access` shows (both report `modify: denied`):

```bash
orbit doctor fs-access implementer .orbit/state/x
orbit doctor fs-access reviewer src/lib.rs
```

It cannot show the cache grant itself: it rejects
`"$HOME/.orbit/cache/compiler"` as outside the workspace root, because the
grant is applied by the Linux runtime write-root appender at spawn.
Confirm empirically with `make compiler-cache-status` inside a managed
implementer run, or with a Bubblewrap smoke that bind-mounts the cache
directory writable and leaves `/tmp` private.

## Related references

- [Prepare a Linux Host for Sandboxed Dispatch](./RB-11-linux-sandbox.md)
- [Policy & Sandboxing — Design](../design/policy-sandbox/2_design.md)
- [Configuration](../config/10-execution.md#executionenv--the-agent-subprocess-environment) (`[execution.env].pass`)

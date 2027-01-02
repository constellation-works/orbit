---
id: RB-04-codeql-local
type: runbook
summary: Run local Rust CodeQL once per release, and once per delivery for code-scanning repairs and CodeQL setup changes, with a verified host toolchain cache, bounded concurrency, threaded evaluation and exact-input reuse, and reject incomplete semantic extraction.
reader: "a release operator, a contributor or agent whose task requires a local Rust CodeQL run before handoff, or an owner whose held review waits for one"
question: "how do I run local Rust CodeQL, and how do I tell whether the result counts as evidence?"
tags: [rust, codeql, security, validation]
paths: ["scripts/codeql-rust-local.sh", ".github/codeql/**"]
last_validated: 2026-11-14
created_date: 2026-10-05
---

# Run local Rust CodeQL for releases and code-scanning repairs

Run Rust CodeQL (GitHub's code-scanning engine) once on the final candidate to get a results file to inspect. Run it only when the agent guide (`AGENTS.md`, "Local Rust CodeQL") requires it.

```bash
codeql version
scripts/codeql-rust-local.sh --ram 16384 \
  codeql/rust-queries:codeql-suites/rust-security-extended.qls
```

This example runs the bundled Rust security suite. A targeted query may replace the selector with a `.ql` path or a pack selector. Run it on Linux, from the checkout you are validating, in the foreground, with a timeout of at least 45 minutes.

**On this page**

- [Decide whether you must run it](#decide-whether-you-must-run-it)
- [Check what you need first](#check-what-you-need-first)
- [Run the query for a release or repair](#run-the-query-for-a-release-or-repair)
- [Read the result and the failures](#read-the-result-and-the-failures)
- [Reuse an earlier passing run](#reuse-an-earlier-passing-run)
- [Know what counts as a source](#know-what-counts-as-a-source)
- [Check the host toolchain cache](#check-the-host-toolchain-cache)
- [Share the host with other runs](#share-the-host-with-other-runs)
- [Reuse an implementer's evidence as a reviewer](#reuse-an-implementers-evidence-as-a-reviewer)
- [Handle a non-Linux host](#handle-a-non-linux-host)
- [Fulfil CodeQL evidence as the owner](#fulfil-codeql-evidence-as-the-owner)
- [Write a validation barrier model](#write-a-validation-barrier-model)
- [Test the runner script](#test-the-runner-script)

## Decide whether you must run it

Hosted CodeQL analyses `main` pushes and runs daily on `agent-main`, the branch that task pull requests target. It does not run on pull requests.

A docs-only push skips the analysis jobs when its parent already has a successful completed run of that workflow. A non-docs path, a parent without that proof, `workflow_dispatch` and the daily schedule still run every analysis job.

Run CodeQL locally in these cases only:

- once per release, on the final candidate, with the full suite above ([RELEASING.md §9b](../../RELEASING.md#9b-confirm-the-test-jobs-ran-on-the-release-commit));
- before handoff of a code-scanning or CodeQL repair;
- before handoff of a change to `.github/codeql/**` or `scripts/codeql-rust-local.sh`.

For a code-scanning repair, check the identified rule at every affected location. For a setup change, run a relevant Rust query or suite.

A `security` or `security-review` tag alone owes no run. List Linux CodeQL as not run in the handoff, never as passed. The security review of such a task is still required.

## Check what you need first

Use an existing CodeQL bundle, which is the CodeQL CLI plus its Rust query packs. You also need `rustup` and Cargo proxies on `PATH`. The script does not install CodeQL or global toolchains.

Rust downloads and any Cargo dependency fetches use only the executor's granted network access. Start in the checkout being validated.

Run it on Linux, the platform of the hosted CodeQL job. Other hosts cannot produce a complete run. See [Handle a non-Linux host](#handle-a-non-linux-host).

Owner-side fulfilment also requires a working Bubblewrap installation that can create its Linux namespaces. The owner is the host that holds a task and lands its delivery. Bubblewrap is the Linux sandbox tool Orbit runs candidate code under; see [Set up the Linux sandbox](RB-11-linux-sandbox.md). For the owner run, see [Fulfil CodeQL evidence as the owner](#fulfil-codeql-evidence-as-the-owner).

That run executes candidate-controlled scripts inside Bubblewrap. The detached evidence checkout is the only writable task-controlled path.

### Match the hosted bundle version

When you validate a hosted alert, use the same CodeQL bundle version as the hosted analysis when possible. Record the local version from `codeql version`, and the hosted analysis version shown with the alert or its analysis metadata.

If they differ, record both versions in the evidence. Treat the local result as limited evidence for that hosted alert.

A rule the local bundle does not offer cannot be confirmed at all. The code-scanning sweep holds such a repair behind a proposed prerequisite, `CodeQL bundle <version> needed on <host>`, and an open drift friction record. See the [configuration reference](../config/13-operations.md#local-codeql-bundle-checks). Install that bundle on the host, then mark the prerequisite done.

### Pick the extractor toolchain

The script selects **Rust 1.97.0 plus rust-src** for CodeQL **2.27.1**, and **Rust 1.99.0 plus rust-src** for **2.27.5**. It is separate from the repository's build toolchain.

For an unknown bundle, the script stops before extraction; inspect its extractor's requested version and pass `--toolchain <version>`. An explicit toolchain always takes precedence. Do not substitute the host's installed stable version.

## Run the query for a release or repair

For a release, run the full suite once on the final release commit before tagging. For a code-scanning repair, run the targeted query after the last Rust change; for a CodeQL setup change, run a relevant Rust query or suite. In both cases, use the final candidate. A run takes minutes, plus any wait for a [slot](#share-the-host-with-other-runs).

1. Run it in the foreground with a timeout of at least 45 minutes. On a busy host the full suite exceeded one hour, reaching 12 of 39 queries after about 51 minutes. Allow more time. An interrupted run leaves no SARIF (the results file CodeQL writes) and must start over.
2. Read the `results.sarif` of that run. Do not run again to read it.
3. For a release, run again if the release commit changes. For a repair or setup change, run again only when Rust sources, the CodeQL configuration or model extensions change, the run failed, or the review needs another query.
4. An identical invocation [reuses](#reuse-an-earlier-passing-run) the passing run instead of repeating it.

### Set the memory limit

`--ram` is in MiB and applies to extraction and analysis. The requested default is 16384.

- On Linux, the effective value is `min(requested, floor(MemTotal * 0.6 / slots))`. `MemTotal` comes from `/proc/meminfo`, converted from KiB to MiB. The slot count is the [resolved slot count](#share-the-host-with-other-runs). This reserves 40% of host memory for the OS and other work.
- The script prints a note when it clamps.
- The script refuses before extraction if the effective value is below the minimum **2048 MiB**. Reduce the slot count or use a host with more memory in that case.
- Unreadable or invalid meminfo keeps the requested value.
- Non-Linux hosts retain their exit-3 refusal without reading meminfo.

A previous targeted query exhausted the heap at 4096, so the minimum is only an admission floor. It does not guarantee that every query fits. Choose a requested value appropriate to the query and executor. The clamp cannot account for other processes' actual memory use.

The behavior harness overrides the meminfo path with `_ORBIT_CODEQL_MEMINFO_PATH` to exercise budgets deterministically.

### Find the run directory

Each run creates a fresh `codeql-rust-local.*` directory under `$ORBIT_SCRATCH_DIR`, or `<checkout>/.orbit/tmp` when that is unset. It isolates `CARGO_HOME`, Cargo build output, temporary files and CodeQL caches there. The run directory is printed before preparation.

| File | What it holds |
|---|---|
| `toolchain.log` | Preparation of the pinned toolchain and rust-src (cached, fallback, or `--run-scoped-toolchain`), or the line recording that the verified host cache was used and no rustup install ran. |
| `codeql-config.yml` | The effective configuration used for extraction. |
| `extraction.log`, `extraction-problems.log`, `codeql-logs/`, `database/log/` | Extraction evidence, including extractor-only warnings. |
| `database/src.zip` | Every extracted source file. |
| `analysis.log`, `results.sarif` | Query execution and results. |
| `inputs.sha256` | The reuse key. A passing run with a reusable selector writes it. See [Reuse an earlier passing run](#reuse-an-earlier-passing-run). |

A run that fails keeps everything for diagnosis. That includes the database dataset (`database/db-rust/`), `cargo/`, `target/`, `tmp/` and CodeQL caches.

A passing run removes those after the SARIF is written. It keeps only the evidence in the table, about 40 MB instead of 1.5 GB for this repository.

## Read the result and the failures

**An extractor can exit zero after losing semantic analysis. A clean query against that database is invalid evidence.**

Exit zero means these all completed, in this run or in the passing run it reused:

- preparation;
- extraction-log checks;
- query execution;
- the [source identity](#check-that-the-sources-held-still) checks.

**It does not mean the rule is clean.** Inspect `results.sarif` for the findings relevant to the selected query and change. For an identified repair, inspect that rule and each affected location.

### Keep and attach the evidence

1. Retain the full logs and `src.zip` locally under `.orbit/tmp/`.
2. Attach a compact JSON record. It holds the query selector, CodeQL version, validated source tree, extraction checks, SARIF findings, and SHA-256 digests of the retained logs and source archive.
3. Attach only bounded log or listing excerpts (gzip when useful). Each must be within the artifact tool's 1 MiB limit.
4. Never attach `src.zip`, another archive or a full source listing.
5. When practical, run the same query on the baseline to confirm it detects the finding.

If that baseline run does not report the hosted alert, the local result is non-confirming evidence. It cannot confirm a repair. Record that no baseline finding was reported, together with the local and hosted CodeQL versions. Rely on a hosted rescan to confirm the repair.

Source-side confirmation does not close hosted alerts. Closure requires a hosted rescan.

### Recognize a refused or failed run

The script exits nonzero before querying if installation fails, extraction fails, or the console or detailed logs report any of these:

- unavailable semantic analysis;
- skipped macro expansion;
- any extraction warning or error.

Diagnostics include the prepared version and the matching log lines. They preserve the requested toolchain and the underlying rustup error when the extractor reports them.

- If a bundle needs a different version, rerun with that pinned `--toolchain` value.
- If scratch is unwritable or downloads are refused, record the denial as a validation blocker.
- A failed query's partial SARIF is also unusable.

Do not treat the incomplete database as confirmation. Do not install into global rustup storage. Do not delete residue to make a run pass. A warning for a file outside the intended sources is a source-selection defect.

A source file pulled into another module with `include!` is not a module of its own. The extractor skips its semantic analysis and the run refuses. Declare it with `mod` instead of excluding it.

### Check that the sources held still

The script digests the sources of the checkout, plus the files of a local query or suite path. It takes the digest before preparing anything, again after extraction and again after analysis, for every selector.

This digest is separate from [reuse](#reuse-an-earlier-passing-run). A run that cannot be reused must still analyze sources that held still.

| When | What the script does |
|---|---|
| An input cannot be read at the start. | Exits 1 before it creates a run directory. No extraction or query ran. |
| The digest differs or cannot be taken after extraction. | Exits 1 without running the query. |
| The digest differs or cannot be taken after analysis. | Moves the SARIF to `results.source-unstable.sarif` and exits 1. |

In the last two cases the final `codeql-rust-local:` line says whether the checkout changed or could not be read again. The run prints no `analysis completed` line. It writes no `results.sarif` or `inputs.sha256`, so neither a reader of this runbook nor owner fulfilment can take it for analysis evidence.

Like any failed run, it keeps its logs, database and build scratch. Run again while nothing edits the checkout.

## Reuse an earlier passing run

Before preparing anything, the script builds the run's reuse key from:

- the [source identity](#know-what-counts-as-a-source);
- the effective configuration;
- the query selector string;
- the toolchain version, the requested toolchain mode (default or `--run-scoped-toolchain`), and `codeql version`;
- the `CODEQL_*`, `RUSTFLAGS`, `RUSTDOCFLAGS` and Cargo build, profile and target variables, other than those the script overrides.

For a reusable selector, a passing run writes the key to `inputs.sha256`. A run whose checkout changed while it was active [fails](#check-that-the-sources-held-still), so it is never reused.

When a run directory under the same scratch has a matching key and a `results.sarif`, the script does three things:

1. It prints that directory as its run directory.
2. It says it is reusing it.
3. It exits zero without extracting or querying.

The evidence there is the evidence of that invocation. It is as trustworthy as the scratch that holds it, like any retained evidence. Owner fulfilment always runs fresh.

`--fresh` runs again regardless, and the new passing run can itself be reused when its selector is supported. A failed run is never reused. Any input change, including an edit to a document, starts a fresh run.

When the script cannot read `codeql version` or the build environment, it says so and runs without reuse. That does not fail the run.

### Know which selectors are reusable

A selector that names an existing local path, including a `.ql` query or `.qls` suite, is not reusable. The script cannot fingerprint its complete dependency closure. A suite may reference queries outside the checkout, and a query may import `.qll` libraries outside the selected path.

Such selectors run analysis every time, so edits to those dependencies cannot return stale SARIF. The script writes no `inputs.sha256` for those runs.

Use a pack selector when you want reuse. For non-path selectors, the key includes the selector string, CodeQL version and checkout inputs. It does not hash pack files CodeQL resolves from an installation or package cache.

Reuse is supported when that pack content is fixed by the pinned CodeQL installation. Pass `--fresh` if it can change independently.

## Know what counts as a source

CodeQL extracts every `.rs` file under the checkout that the configuration does not exclude. The shared `.github/codeql/codeql-config.yml` excludes:

- tests;
- test-only helpers named `test_support.rs`, including those under `src/`;
- examples and benches;
- the macOS-only `crates/orbit-common/src/process/identity/darwin.rs`, by exact path;
- Orbit state (`.orbit/`) and Cargo output (`target/`).

Neither `.orbit/` nor `target/` exists in a hosted checkout, so hosted selection is unchanged. Locally they hold worktrees, earlier runs' toolchains and generated code.

The separate Darwin module is inactive on Linux, so its semantic analysis is
unavailable there. The shared exclusion also applies to hosted CodeQL: this
file is outside its analysis coverage. Other non-Linux-only production files
are not automatically excluded; if extraction skips one, the warning scan
still refuses the run. Review any new exclusion by exact path and document its
coverage impact, or keep the platform-specific code in an active module.

### Know how the digest counts sources

- In a Git work tree, the sources are the tracked files and the untracked files Git does not ignore, as the working tree holds them. That means content, symlink target, or absence of a tracked path.
- Outside a Git work tree, such as an exported tree, every file and symlink is a source.
- `.git/`, `.orbit/`, `target/`, the scratch directory and earlier run directories never count.

Files Git ignores are not sources. Extraction runs the workspace's build scripts, which write generated files into ignored paths of the checkout. In this repository, `desktop/build.rs` writes `desktop/gen/schemas/` and `desktop/permissions/autogenerated/` through tauri-build when the `native` feature is on.

Those files follow from the sources, so writing them is not a source change. An ignored file edited by hand changes neither the digest nor the reuse key. Pass `--fresh` after such an edit.

### Know what the script adds to the exclusions

The script writes the run's `codeql-config.yml` as the shared configuration. It adds run-specific entries to the front of `paths-ignore`:

- The scratch directory, when it is inside the checkout, as the default `.orbit/tmp` is. This excludes the run's own rust-src and Cargo output, earlier runs and other residue in the same scratch.
- Every earlier run directory elsewhere in the checkout, left by a run whose scratch was a different directory inside the checkout.

The script recognizes an earlier run directory by two things: its `codeql-rust-local.XXXXXX` name (six letters or digits), and the `codeql-config.yml` each run writes first. The search skips `.git/` and the already excluded `.orbit/` and `target/`. A directory with that name but no configuration is not excluded.

Nothing needs to be cleaned first. The script refuses to start, before preparing anything, in any of these cases:

- the scratch directory is the checkout;
- the scratch directory or a recognized earlier run directory contains tracked files;
- the scratch directory or a recognized earlier run directory has characters that cannot be matched exactly;
- `paths-ignore` is not a single top-level block list.

### Confirm the selection

Excluded files are not repository inputs. For semantic analysis, the extractor still loads these as libraries:

- the prepared rust-src;
- the dependency sources Cargo fetches into the run's `CARGO_HOME`;
- its own build-script output.

CodeQL uses the repository's `.github/codeql/extensions` model packs during analysis. Other untracked files outside these exclusions are still extracted.

1. Rerun the `codeql resolve files` command recorded in `database/log/database-index-files-*.log`. It lists the primary inputs, which must be production sources only.
2. In `src.zip`, check that every checkout path outside the run directory is one of those inputs.
3. Keep the full listings locally under the run directory for inspection.
4. In task evidence, put their SHA-256 digests, entry counts and bounded excerpts that identify the checked production paths. Never attach archives or full listings.

<a id="host-toolchain-cache"></a>

## Check the host toolchain cache

The pinned toolchain is installed once per host, not once per run. It goes into `$ORBIT_CODEQL_CACHE_DIR/rust-<version>/rustup`. The default cache is `~/.orbit/cache/codeql-rust-local`, the host cache that Linux implementer sandboxes may write. See the [compiler cache](RB-05-compiler-cache.md).

The script points `RUSTUP_HOME` at it. `CARGO_HOME`, `TMPDIR` and Cargo output stay per run. Installation uses `--profile minimal --component rust-src --no-self-update` and never writes to the user's `~/.rustup`.

The minimal profile is required. A default-profile install writes rust-docs this script does not need, so `--profile minimal` avoids downloading them; it also avoids refusal under a customized or strict policy that still denies `macro.env.html`. Under the shipped policy the page is outside the stock `**/*.env.*` deny for write-capable profiles (see [default environment file denials](../config/09-sandbox.md#default-environment-file-denials)).

### Know how the cache is verified

Every run verifies the cached toolchain before using it:

- exactly one toolchain is present;
- its `rustc --version` names the pinned version;
- rust-src is present;
- the SHA-256 digests of every file match the `manifest.sha256` written at install.

A missing or failing install is reinstalled in three steps. It goes under an exclusive lock into a staging directory, is sealed read-only, and is swapped in whole. No run sees a partial toolchain.

Each run holds a shared lock on the toolchain until it exits, so a reinstall never replaces a toolchain in use. The manifest detects corruption, not tampering. It sits in the same writable cache, so the cache carries the same trust as the compiler cache beside it.

### Know the fallback

The cache may not be creatable or writable, and may hold no valid toolchain. That happens with a reviewer profile without the cache grant, or [owner fulfilment](#fulfil-codeql-evidence-as-the-owner) on a cold host.

The run says so and installs into its own `rustup/`, as every run did before the cache. A valid cached toolchain is used read-only in those sandboxes.

### Choose a run-scoped toolchain

Pass `--run-scoped-toolchain` to skip reading, verifying, and writing `$ORBIT_CODEQL_CACHE_DIR/rust-<version>/` even when the host cache is cold and writable. The script installs the pinned toolchain and `rust-src` into `<run_dir>/rustup` and records the choice in `toolchain.log`.

- **Permissions:** Use this mode when a managed worker is not authorized to mutate the shared host toolchain cache but may install into its own run scratch. It never writes to `~/.rustup` or any global toolchain storage. If the run-scoped install fails or `rustup` is unavailable, the command fails clearly before running any query and never falls back to the shared cache or reports valid evidence.
- **Concurrency:** Host slot lock coordination under `$ORBIT_CODEQL_CACHE_DIR/slots/` (including reading `$ORBIT_CODEQL_CACHE_DIR/slot-count` and migrating a legacy count file) stays active. If the slot locks cannot be opened, the run warns and proceeds without one as usual. Run-scoped installs run outside the slot and do not share the toolchain cache lock, so concurrent runs each pay the install cost in their own scratch.
- **Reuse:** The reuse key includes the requested toolchain mode (`default` vs `run-scoped`). A passing default-mode run in the same scratch directory is not reused by `--run-scoped-toolchain` (and vice versa), so an explicit run-scoped invocation still prepares its run-scoped toolchain and fails clearly with no passing evidence if installation is unavailable. A matching passing run in the same mode is reused unless `--fresh` is passed.
- **Cleanup and requirements:** A passing run removes `<run_dir>/rustup` with the other build scratch; a failing run keeps it for diagnosis. The local CodeQL requirement itself is unchanged. Built-in [owner fulfilment](#fulfil-codeql-evidence-as-the-owner) keeps its existing admitted command shape (`--ram`, `--toolchain`, and one query selector) and does not pass `--run-scoped-toolchain`; it already mounts the host cache read-only.

## Share the host with other runs

Extraction and analysis saturate the disk long before the CPUs. They therefore run under a host-wide counted lock. The slot count is one of these, in order:

1. `ORBIT_CODEQL_SLOTS`;
2. the number in the regular file `$ORBIT_CODEQL_CACHE_DIR/slot-count`;
3. 2.

Set that file to an integer from 1 through 128. `ORBIT_CODEQL_SLOTS` takes precedence. The locks stay in the distinct directory `$ORBIT_CODEQL_CACHE_DIR/slots/`, as `slot-NNN.lock` files. The count file works before the first run and with an already populated cache. For example:

```bash
codeql_cache="${ORBIT_CODEQL_CACHE_DIR:-$HOME/.orbit/cache/codeql-rust-local}"
mkdir -p "$codeql_cache"
printf '1\n' > "$codeql_cache/slot-count"
```

Every run reports `acquired CodeQL slot N of M after queueing X.Ys`. A run that has to wait first prints `waiting for a CodeQL slot` and repeats a progress line every 45 seconds.

Toolchain verification and installation are outside the slot. If the slot locks cannot be opened, the run warns and proceeds without one.

### Migrate an older slot file

Older instructions used a regular `slots` file for the count, which collided with the lock directory. The script migrates that regular file to `slot-count` under an exclusive lock before admission.

The migration preserves the count. It leaves an existing `slots/` directory and its lock files untouched, so runs using the older lock paths still exclude new runs.

If migration fails, or both count files exist, the script stops before extraction. Reconcile the files or make the cache writable before retrying.

### Set the thread count

CodeQL imports and evaluates on one thread unless told otherwise. The script passes `--threads` to extraction (TRAP import, and a hint to the extractor) and to analysis. TRAP is CodeQL's database import format.

The value is `ORBIT_CODEQL_THREADS` when set (1 through 1024). Otherwise it is the processors available divided by the slot count, so full slots share the host without oversubscribing it. The thread count does not change results.

Each run reports `extraction took Xs` and `query analysis took Ys` with the thread count.

### Expect these run times

These figures come from the 32-processor Linux box with two slots. They are examples, not promises.

- Nine completed single-threaded runs of `rust-security-extended` spent 3.5 to 9.8 minutes extracting. The extractor itself took 2.7 to 6.7, then TRAP import 0.8 to 3.0.
- The same runs spent 11.2 to 15.8 minutes evaluating.
- With 16 threads, evaluation took 6.0 minutes and TRAP import 1.2.
- Query compilation took 2 to 5 seconds, because the bundle ships the suite's queries precompiled (`.qlx`). A shared compiled-query cache would save nothing, so each run keeps its private one.

The extractor's cost is loading the Cargo workspace and extracting library and crate sources. Loading means fetching dependencies into the run's `CARGO_HOME` and building build scripts and proc macros in its own target directory.

Sharing those across runs would break the per-run isolation above. A run on this repository therefore still takes about 12 minutes when the host is busy.

## Reuse an implementer's evidence as a reviewer

A reviewer working in the implementer's checkout and scratch, with nothing changed, gets the implementer's run back from the script. See [Reuse an earlier passing run](#reuse-an-earlier-passing-run).

Otherwise, inspect the implementer's local CodeQL evidence before you start a fresh extraction. You may reuse the retained evidence and its results when the extraction checks passed and the source verification matches the candidate being reviewed.

A passing run removes the database dataset, so running a different query needs a fresh run. To reuse the evidence:

1. Verify the query selector and the CodeQL version.
2. Review the extraction logs for skipped analysis or warnings.
3. Compare the `codeql resolve files` listing, and the paths and contents in `database/src.zip`, with the candidate's production Rust sources and effective configuration.
4. Inspect the retained `results.sarif` and record the evidence used.

The database does not cover the candidate in any of these cases:

- the evidence is missing;
- extraction is incomplete;
- the verified source tree or configuration differs from the candidate;
- the reviewer changes Rust sources, CodeQL configuration or model extensions.

Then run the procedure again against the final candidate tree. On a non-Linux host, follow [Handle a non-Linux host](#handle-a-non-linux-host) for Linux external evidence.

<a id="non-linux-hosts"></a>

## Handle a non-Linux host

On a host whose `uname -s` is not `Linux`, the script exits 3 before preparing anything. It prepares no toolchain, database or query.

Production modules gated on `#[cfg(target_os = "linux")]` are outside the active cfg on any other host. Examples are the Linux sandbox, Landlock (the Linux kernel's file-access sandbox) and runtime modules. A macOS extractor therefore always skips their semantic analysis, and a run there could never pass the extraction checks above.

Exit 3 is neither a failed check nor confirmation. A Linux run of the same command owes the check.

1. Record the exact command as a `required` validation with outcome `not_run`. Note the exit-3 platform refusal.
2. As an implementer, report it as not run for that reason.
3. As a reviewer whose remaining work is only this check, return `incomplete` with an `external_evidence` entry. Its kind is `codeql`, its name is `Linux CodeQL (rust)`, and it carries that exact command and the result artifact `evidence/codeql-rust-linux.json`.

Settlement, the review gate's final decision step (see the [review gate runbook](RB-16-review-gate.md)), then holds the review for evidence instead of ending it incomplete. See the [review gate design §4](../design/review-gate/2_design.md).

This repository's hosted `CodeQL / Analyze (rust)` job runs on pushes to `main` and on the daily schedule for `agent-main`, never for a pull request. It cannot supply evidence for a candidate before its PR opens or lands.

### Keep production modules compiled on Linux

Linux is the coverage host. Every production Rust file must be a module the Linux build compiles. A file that only another platform compiles triggers the exit-1 refusal on Linux too, with no platform exclusion.

[check-codeql-production-paths.py](../../scripts/codeql/check-codeql-production-paths.py) checks this in `make ci-guards`, before any CodeQL run. It reports each production `.rs` file under `crates/` or `desktop/` that only a `cfg` Linux rules out reaches, whether the gate is on the `mod` declaration, a parent module or the file itself. Test-only modules pass, and so does the named `darwin.rs` exclusion. The check is lexical: it counts an unknown `cfg`, such as a feature, as possibly enabled, so a passing guard does not replace a complete extraction.

Code that runs only on macOS therefore keeps its module compiled on Linux. It gates only what it cannot build there, such as a macOS system call or the call site that starts it.

For example, the worker's resource watchdog (`usage/watchdog.rs`) and its per-process tree levels compile on Linux, where the worker's systemd scope enforces limits instead. Only macOS starts the watchdog, passing it the macOS session-tree reader.

An item gated on a different platform inside an included module does not trigger the refusal. The extractor skips only modules it cannot place in the build. Before you gate a whole production module on a non-Linux `cfg`, keep it compiled on Linux instead. Otherwise the next local run refuses extraction.

### Declare the owed Linux evidence

A claimed leaf does not depend on its reviewer to name the check. A claimed leaf is a follower's delivery run for a task the owner holds. Where a workspace wants the run for each delivery, its owner declares a rule like this one. This repository runs the suite once per release instead, so it needs no such rule:

```toml
[[review.host_evidence]]
kind = "codeql"
name = "Linux CodeQL (rust)"
paths = ["**/*.rs"]
tags = ["security", "security-review"]
os = "linux"
command = "scripts/codeql-rust-local.sh --ram 16384 codeql/rust-queries:codeql-suites/rust-security-extended.qls"
artifact = "evidence/codeql-rust-linux.json"
```

With that rule, a non-Linux follower owes the requirement in either case:

- a candidate changes a matching path;
- a task is tagged `security` or `security-review`, whatever it changed, such as an npm-only dependency update.

A Linux follower owes nothing. Nor does a candidate that changes no matching path on a task carrying no listed tag. See the [design](../design/review-gate/2_design.md#4-what-the-validation-records-establish-orb-11528-orb-11545).

On a non-Linux follower that owes it, the roles divide as follows:

- The implementer records the command `not_run` with the exit-3 refusal and hands off. It does not fail for the missing Linux run.
- The reviewer's manifest names the requirement in `owed_external_evidence`. The reviewer records the command `not_run` and never attempts it.
- Settlement adds the requirement whatever the report says, so the review holds for the owner's run.
- Settlement neither blocks on an `incomplete` verdict whose only gap this is, nor ships a pass the host could not have run.

### Decide whether to set `hosted_check`

This repository declares no `hosted_check`. Its hosted CodeQL emits no pull request check. A before-landing review that owes this requirement therefore holds for the owner's Linux run described in [Fulfil CodeQL evidence as the owner](#fulfil-codeql-evidence-as-the-owner).

A before-landing review is the exception only in a workspace whose pull requests really emit a check that runs the rule's exact command, such as a workflow with a `pull_request` trigger. There the rule may set `hosted_check` to that check's name as the forge reports it. For example, `hosted_check = "CodeQL / Analyze (rust)"` for a job named so.

The requirement is then owed to the owner and that check (`owner_owed_evidence`), and does not hold the review. The owner's landing merges only after the check passed. See the [review gate runbook](RB-16-review-gate.md#how-the-owner-lands-a-pull-request-owed-hosted-checks).

Orbit compares the check's name, not the queries it runs. Declaring it for a job that runs the default query suite instead of `rust-security-extended.qls` is the operator's judgement that the run is equivalent enough.

Leave `hosted_check` unset for a custom query (`queries/company-policy.ql`) or a workspace without an equivalent pull request check. The requirement then holds the before-landing review for the owner's Linux run, as it holds a before-PR review.

<a id="owner-fulfilment"></a>

## Fulfil CodeQL evidence as the owner

A Linux owner fulfils such a hold without an operator. The owner is the host that holds the task and lands its delivery. A hold is a review that waits for evidence. See the [review gate runbook](RB-16-review-gate.md) for how holds arise.

The owner's clock sweep dispatches `review_evidence_fulfilment_pipeline` for each in-progress task. It does so when the task's latest decision is a hold with only `codeql` (and Linux `host_sandbox_test`) requirements and no result yet. It runs one at a time.

A held sandbox test is admitted, run and judged as the [review gate runbook](RB-16-review-gate.md#linux-owner-fulfilment-runs) describes.

A claimed leaf's hold reaches the owner too. The leaf pushes the held candidate to `orbit-evidence/<branch>` on `origin`, and its settlement keeps the owner's task in progress under the hold.

The owner run requires working Bubblewrap namespaces. Its sweep defers when Bubblewrap is unavailable, so the hold does not spend an attempt. Within the Bubblewrap namespace, the host filesystem is read-only and `/tmp` is private. The evidence checkout is the only writable task-controlled path.

### Know the steps of an owner run

1. It re-checks that the hold is current.
2. It admits only this script, with nothing but `--ram`, `--toolchain` and one query selector, made of characters with no shell meaning. A hold can never make the owner run another command.
3. It defers while the state directory's filesystem has less than the job's `min_free_mib` free (30 GiB by default).
4. It fetches the held commit from `origin` when needed and checks its tree.
5. It runs the script without a shell, through Bubblewrap, in a standalone shallow checkout of the held commit fetched from the owner's repository, with `ORBIT_SCRATCH_DIR` inside that checkout.

The checkout in step 5 keeps its own Git metadata, so the script's `git` calls resolve without the owner's `.git`. The sandbox never writes that `.git`, and does not show it at all when the repository is under `/tmp`.

Inside that sandbox:

- Host Cargo download caches are read-only, because the script uses a run-local `CARGO_HOME`.
- `codeql` and `rustup` come from the same login-shell `PATH` as required validation.
- The [host toolchain cache](#check-the-host-toolchain-cache) is read-only too. A valid cached toolchain and existing slot locks are used as is, and a cold cache falls back to a per-run install inside the checkout.
- A fresh checkout holds no earlier run, so nothing is reused.
- The checkout is removed afterwards, run directory included.

### Read a passing result

The result is `passed` only when the script exits zero, reports completed analysis, and its `results.sarif` has runs and no results. The run then attaches two artifacts:

- `evidence/<name>.json`;
- its log, `evidence/<name>.log.json`, which records the exit, SARIF summary and output tails.

Receipt of every result moves the task to the backlog. The next run queues a fresh review that verifies the results, unless the held certificate settles instead.

When a host-evidence rule owed every held check, an owner-local run resumes the held candidate (`resumed_held`) without the implementer. A follower claim still runs the implementer in continuation mode on the kept candidate. In both, the held certificate settles without a reviewer only when the candidate rebuilds to the same tree on the same base, the hold is evidence-only and the certificate has no repair commits. Any other tree gets the fresh review, and a patch-identical rebase carries the evidence onto it without skipping that review ([distributed drain inspection](RB-36-distributed-drain-inspection.md), Before-PR review). Delivery then continues to the pull request.

### Read a result with findings

A complete run whose SARIF has results is no evidence, but it is a verdict on the candidate, so it does not wait under the hold. The run attaches its log, whose `sarif` records the run, result and rule counts. It also attaches `review-evidence-findings.json`.

That file lists each result's check, rule, message, file and line, and the steps of its first data flow, source first. The SARIF lives in the run's checkout, which is removed, so this artifact is the only record.

- Each check summarizes at most 50 results, with eight flow steps per result (the first ones and the sink). It cuts each message and path to 512 bytes after redaction.
- The combined artifact keeps at most 50 results across all requirements, in requirement and result order.
- It drops trailing results until its serialized JSON, including escaping and metadata, fits the 1 MiB public artifact read limit.
- Its `omitted` count includes results dropped by either the per-check cap or either combined budget.

The task is then queued to `backlog` with the history event `review_evidence_findings`, and a comment repeats the findings. The task's next run resumes the held candidate for its implementer (`resumed_repaired`, trigger `review`), with the findings as the repair's output.

A claimed leaf's implementer always runs on a kept candidate. It sees the findings in the task's comment, which keeps only the first 4 KiB. It reads the whole artifact through its run's coordinator.

The coordinator answers that read for the claimed leaf only when the artifact is the system's findings on the held run and commit the claim was offered to resume. See the [claimed-review artifacts runbook](RB-03-claimed-review-artifacts.md#2-refusals-and-recovery).

The repaired candidate has a new tree, so its review needs CodeQL on it again. When another check of the same hold failed for a different reason, the findings are still attached, but the hold stays for that decision.

```bash
orbit tool run orbit.task.artifact --input '{"action":"get","id":"<task-id>","path":"review-evidence-findings.json"}' \
  | jq '.content | fromjson | .results[] | {rule, file, line}'
```

### Read a refusal

A refused requirement attaches only its `evidence/<name>.log.json` and leaves the hold in place with a typed reason. Each of these creates one `EvidenceRun` per refused requirement, so the log artifact exists and the run is commented on the task:

| Reason | Cause |
| --- | --- |
| `analysis_incomplete` | Incomplete extraction, or no completed analysis or SARIF. |
| `tool_missing` | `codeql` or `rustup` is missing. |
| `platform_refused` | The script exited 3. |
| `command_failed` | The script failed for another reason. |
| `timed_out` | The run exceeded three hours. |
| `results_unreadable` | The SARIF could not be read. |
| `command_not_allowed` | The command is not this script with admitted options. |

A pre-run hold/host/disk/fetch refusal comments on the task and keeps the hold in place without attaching a log artifact, because no command ran and no `EvidenceRun` exists:

| Reason | Cause |
| --- | --- |
| `artifact_not_allowed` | An evidence or log path is invalid or canonicalizes to a reserved review artifact. |
| `not_owner` | This process is a claimed worker or replica, not the task owner. |
| `host_not_linux` | The host is not Linux, so no run here can be complete. |
| `sandbox_unavailable` | Bubblewrap could not provide the required Linux namespace. |
| `disk_insufficient` | The free space is below `min_free_mib`. |
| `candidate_unreachable` | The held commit could not be fetched, or its tree differs. |

`hold_not_current` — the hold was superseded before the run — records only the `review.evidence_fulfilment` audit event: it attaches no log artifact, writes no task comment, and leaves no current hold.

`disk_insufficient` and `candidate_unreachable` are retried on later ticks, as is a run that ended without an outcome (an interrupted worker). Each hold gets at most three runs. Every other refusal needs a new decision.

The owner's attempt decision reads the task's full fulfilment history for that hold. Newer runs for other holds cannot reset its budget or reopen a final refusal.

Every attempt is audited as `review.evidence_fulfilment`. Every refusal except `hold_not_current` is also commented on the task. To lower or raise the disk gate, override `min_free_mib` in a workspace copy of the job.

## Write a validation barrier model

A barrier model tells CodeQL that a function validates its input, so taint stops there. For a source-available validator, use `ReturnValue` in `barrierModel`. This holds when it returns `Result<PathBuf, E>` or `Result<Option<PathBuf>, E>`:

```yaml
- ["orbit_crate::module::validated_path", "ReturnValue", "path-injection", "manual"]
```

On Linux with CodeQL 2.27.1 (rust-all 0.2.22) and 2.27.5 (rust-all 0.2.26), the real-CodeQL fixture below reports `rust/path-injection` through `ReturnValue.Field[core::result::Result::Ok(0)]`. It also reports it through the nested `.Field[core::option::Option::Some(0)]` form. The SARIF path traverses the source-defined body, the returned `[Ok]` value and the caller's `TryExpr`.

Whole-call `ReturnValue` barriers stop both flows. An `Option<PathBuf>` validator with `ReturnValue` also stops flow. Loading an extension without schema errors does not establish that its access path blocks taint.

The bundled Rust barrier implementation (`DataFlowImpl.qll`, `barrierNode`) selects a reporting expression using `stack.headOfSingleton()`. A field-bearing summary stack does not identify the whole-call barrier that body flow needs.

This is a barrier limitation. Do not mechanically change `Result::Ok` access paths in source, sink or summary models, which have different interpretations. Rerun the fixture when upgrading the bundle, because this result is version-specific.

### Know when a whole-return barrier is safe

A whole-return barrier also covers the error variant. Use it only for a narrow validator that meets all of these conditions:

- its success payload is checked;
- its other success variants carry no unsafe value;
- its error payload is used only for diagnostics or propagation.

Error text may contain rejected input. It must never be reused as a filesystem path. For other barrier kinds, it must never be reused as argv or a request URL.

If that contract does not hold, isolate validation into a helper returning only the admitted value, such as `Option<PathBuf>`. Do not mark the aggregate result safe.

Models must name the function's current defining module, including private submodules. A stale path silently matches no calls.

### Run the barrier fixture

Run the opt-in behavior fixture with the same prerequisites as the local runner:

```bash
python3 scripts/codeql/test-codeql-path-barriers.py
```

It generates a separate Cargo workspace under `.orbit/tmp/`, copies the local runner, and runs `rust-security-extended` with complete Linux extraction.

The validators intentionally perform no validation, so only the model can stop taint. An explicit `remote` source model keeps the fixture independent of the suite's disabled-by-default command-argument threat model.

| Case | Expected result |
|---|---|
| The unmodelled control | Alerts. |
| The Result-field cases using `?`, explicit `Ok` matching, and nested Result/Option extraction | Alert. |
| The Result whole-return, nested whole-return and Option whole-return cases | No alert. |
| `reexport_stale`, which names only the re-exporting module and matches no call | Alerts. |

Each validator sits in a private submodule, and its model names that defining module. The fixture checks SARIF locations. It retains its generated sources, models, runner log, `report.json` and the runner's extraction and SARIF evidence in that scratch tree. It never executes the deliberately unsafe Rust program or adds its models to production scanning.

### Know the extension schema gate

The extension schema gate refuses the known ineffective Result-field barrier form in repository path models. It also rejects double-quoted scalars with escapes PyYAML's safe loader rejects, including an unknown `\:`, and reports the file and line.

Supported double-quoted escapes remain `\n`, `\t`, `\r`, `\"` and `\\`. This guard supplements the opt-in flow test. Schema validation alone cannot prove barrier behavior.

## Test the runner script

The behavior tests use stubbed CodeQL, rustup and host platform, without downloads. The stubbed CodeQL enumerates a fixture checkout's sources with the effective configuration. That includes build, scratch and toolchain residue, and an earlier run under another scratch.

```bash
python3 scripts/codeql/test-codeql-rust-local.py
```

They also cover these cases:

- toolchain cache reuse, reinstall and fallback;
- explicit `--run-scoped-toolchain` on a cold writable cache (unchanged shared toolchain cache, retained host slot coordination, default-mode cache reuse, failure without evidence when run-scoped install is unavailable, and cross-mode reuse separation between default and run-scoped runs);
- a third run queueing for two slots;
- the thread count;
- pack selector reuse;
- local suite or query dependency edits that force analysis;
- sources edited or made unreadable before, during and after extraction, for pack and local selectors;
- ignored files that extraction generates;
- a tracked file removed during a run;
- a checkout without Git metadata;
- an unreadable reuse key;
- what passing and failing runs keep.

Off Linux, the cases supply each missing Linux command (`flock`, GNU `mv -T`, GNU `nproc`) as a shim and say so on stderr. A Linux host always runs its own.

### Read more

- GitHub's [directories to scan](https://docs.github.com/en/code-security/reference/code-scanning/workflow-configuration-options#specifying-directories-to-scan) covers `paths-ignore`.
- GitHub's [database analyze reference](https://docs.github.com/en/code-security/reference/code-scanning/codeql/codeql-cli-manual/database-analyze) covers query selectors, SARIF, RAM and cache options.
- The [CodeQL system requirements](https://codeql.github.com/docs/codeql-overview/system-requirements/) cover Rust prerequisites.

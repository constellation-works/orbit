---
id: RB-04-codeql-local
type: runbook
summary: Run local Rust CodeQL once per delivery for code-scanning repairs, security-tagged tasks and CodeQL setup changes, with a verified host toolchain cache, bounded concurrency, threaded evaluation and exact-input reuse, and reject incomplete semantic extraction.
tags: [rust, codeql, security, validation]
paths: ["scripts/codeql-rust-local.sh", ".github/codeql/**"]
last_validated: 2026-11-14
---

# Run local Rust CodeQL for code-scanning repairs and security changes

Hosted CodeQL analyses `main` pushes and runs daily on `agent-main` (not pull
requests). A docs-only push whose parent already has a successful completed
run of that workflow skips the analysis jobs; a non-docs path, a parent
without that proof, `workflow_dispatch` and the daily schedule still run every
analysis job. Use this
procedure before handoff only when the agent guide (`AGENTS.md`, "Local Rust
CodeQL") requires it: a code-scanning or CodeQL repair, a task tagged
`security` or `security-review`, or a change to `.github/codeql/**` or
`scripts/codeql-rust-local.sh`. For a code-scanning repair, check the
identified rule at every affected location; in the other cases, run a relevant
Rust query or suite. An extractor can exit zero after losing semantic analysis;
a clean query against that database is invalid evidence.

## Prerequisites

For a local run, use an existing CodeQL bundle (CLI plus Rust query packs),
`rustup`, and Cargo proxies on `PATH`. Owner-side fulfilment also requires a
working Bubblewrap installation that can create its Linux namespaces; see
[Owner fulfilment](#owner-fulfilment). That run executes candidate-controlled
scripts inside Bubblewrap, with the detached evidence checkout as the only
writable task-controlled path. The script does not install CodeQL or global
toolchains. Rust downloads and any Cargo dependency fetches use only the
executor's granted network access. Start in the checkout being validated.

When validating a hosted alert, use the same CodeQL bundle version as the
hosted analysis when possible. Record the local version from `codeql version`
and the hosted analysis version shown with the alert or its analysis metadata.
If they differ, record both versions in the evidence and treat the local result
as limited evidence for that hosted alert. A rule the local bundle does not
offer cannot be confirmed at all: the code-scanning sweep holds such a repair
behind a proposed `CodeQL bundle <version> needed on <host>` prerequisite and
an open drift friction record ([configuration reference](../config/13-operations.md#security_alert_sweep--security-finding-severity)).
Install that bundle on the host, then mark the prerequisite done.

The default extractor toolchain is **Rust 1.99.0 plus rust-src**, confirmed for
CodeQL **2.27.5**. This is separate from the repository's build toolchain. For
another bundle, inspect its extractor's requested version and pass
`--toolchain <version>`; do not substitute the host's installed stable version.

Run it on Linux, the platform of the hosted CodeQL job. Other hosts cannot
produce a complete run; see [Non-Linux hosts](#non-linux-hosts).

## Procedure

Run a named query or suite appropriate to the Rust change. This example runs
the bundled Rust security suite; a targeted query may replace the selector
with a `.ql` path or pack selector.

```bash
codeql version
scripts/codeql-rust-local.sh --ram 16384 \
  codeql/rust-queries:codeql-suites/rust-security-extended.qls
```

`--ram` is in MiB and applies to extraction and analysis. The requested default
is 16384. On Linux, the effective value is
`min(requested, floor(MemTotal * 0.6 / slots))`, with `/proc/meminfo`'s
`MemTotal` converted from KiB to MiB and the [resolved slot count](#concurrent-runs).
This reserves 40% of host memory for the OS and other work. The script prints a
note when it clamps, and refuses before extraction if the effective value is
below the minimum **2048 MiB**. Reduce the slot count or use a host with more
memory in that case. Unreadable or invalid meminfo keeps the requested value;
non-Linux hosts retain their exit-3 refusal without reading meminfo.
A previous targeted query exhausted the heap at 4096, so the minimum is only
an admission floor, not a guarantee that every query fits. Choose a requested
value appropriate to the query and executor; the clamp cannot account for
other processes' actual memory use. The behavior harness overrides the meminfo
path with `_ORBIT_CODEQL_MEMINFO_PATH` to exercise budgets deterministically.

Run it once per delivery, after the last Rust change, against the final
candidate. A run takes minutes, plus any wait for a [slot](#concurrent-runs),
so run it in the foreground with a timeout of at least 45 minutes: an
interrupted run leaves no SARIF and must start over. Read the `results.sarif`
of that run rather than running again. Run again only when Rust sources, the
CodeQL configuration or model extensions change, the run failed, or the review
needs another query. An identical invocation [reuses](#reusing-a-passing-run)
the passing run instead of repeating it.

Each run creates a fresh `codeql-rust-local.*` directory under
`$ORBIT_SCRATCH_DIR` (or `<checkout>/.orbit/tmp` when unset). It isolates
`CARGO_HOME`, Cargo build output, temporary files, and CodeQL caches there.
The run directory is printed before preparation. It contains:

- `toolchain.log`: preparation of the pinned toolchain and rust-src, or the
  line recording that the verified host cache was used and no rustup install
  ran.
- `codeql-config.yml`: the effective configuration used for extraction.
- `extraction.log`, `extraction-problems.log`, `codeql-logs/`, and
  `database/log/`: extraction evidence, including extractor-only warnings.
  `database/src.zip` holds every extracted source file.
- `analysis.log` and `results.sarif`: query execution and results.
- `inputs.sha256`: the reuse key, written by a passing run with a reusable
  selector; see [Reusing a passing run](#reusing-a-passing-run).

A run that fails keeps everything, including the database dataset
(`database/db-rust/`), `cargo/`, `target/`, `tmp/` and CodeQL caches, for
diagnosis. A passing run removes those after the SARIF is written and keeps
only the evidence listed above, about 40 MB instead of 1.5 GB for this
repository.

### Source identity

The script digests the sources of the checkout, plus the files of a local query
or suite path. In a Git work tree the sources are the tracked files and the
untracked files Git does not ignore, as the working tree holds them (content,
symlink target, or absence of a tracked path). Outside a Git work tree, such as
an exported tree, every file and symlink is a source. `.git/`, `.orbit/`,
`target/`, the scratch directory and earlier run directories never count.

Files Git ignores are not sources. Extraction runs the workspace's build
scripts, which write generated files into ignored paths of the checkout (for
this repository, `desktop/build.rs` writes `desktop/gen/schemas/` and
`desktop/permissions/autogenerated/` through tauri-build when the `native`
feature is on); they follow from the sources, so writing them is not a source
change. An ignored file edited by hand therefore changes neither this digest
nor the reuse key; pass `--fresh` after such an edit.

The script takes the digest before preparing anything, again after extraction
and again after analysis, for every selector. The digest is separate from
[reuse](#reusing-a-passing-run): a run that cannot be reused must still analyze
sources that held still.

- When an input cannot be read at the start, the script exits 1 before it
  creates a run directory: no extraction or query was run.
- When the digest differs or cannot be taken after extraction, the script
  exits 1 without running the query.
- When it differs or cannot be taken after analysis, the script moves the SARIF
  to `results.source-unstable.sarif` and exits 1.

In the last two cases the final `codeql-rust-local:` line says whether the
checkout changed or could not be read again. The run prints no
`analysis completed` line and writes no `results.sarif` or `inputs.sha256`, so
neither a reader of this runbook nor owner fulfilment can take it for analysis
evidence. Like any failed run it keeps its logs, database and build scratch.
Run again while nothing edits the checkout.

### Host toolchain cache

The pinned toolchain is installed once per host, not once per run, into
`$ORBIT_CODEQL_CACHE_DIR/rust-<version>/rustup` (default
`~/.orbit/cache/codeql-rust-local`, the host cache that Linux implementer
sandboxes may write; see [compiler cache](RB-05-compiler-cache.md)). The script
points `RUSTUP_HOME` at it; `CARGO_HOME`, `TMPDIR` and Cargo output stay per
run. Installation uses `--profile minimal --component rust-src
--no-self-update` and never writes to the user's `~/.rustup`. The minimal
profile is required: a default-profile install writes rust-docs, and
`macro.env.html` matches denyModify `**/*.env.*`.

Every run verifies the cached toolchain before using it: exactly one
toolchain, its `rustc --version` naming the pinned version, rust-src present,
and the SHA-256 digests of every file matching the `manifest.sha256` written
at install. A missing or failing install is reinstalled under an exclusive
lock into a staging directory, sealed read-only, and swapped in whole, so no
run sees a partial toolchain. Each run holds a shared lock on it until it
exits, so a reinstall never replaces a toolchain in use. The manifest detects
corruption, not tampering: it sits in the same writable cache, so the cache
carries the same trust as the compiler cache beside it.

When the cache cannot be created or written and holds no valid toolchain (a
reviewer profile without the cache grant, or [owner fulfilment](#owner-fulfilment)
on a cold host), the run says so and installs into its own `rustup/`, as
every run did before the cache. A valid cached toolchain is used read-only
in those sandboxes.

### Concurrent runs

Extraction and analysis saturate the disk long before the CPUs, so they run
under a host-wide counted lock: one of `ORBIT_CODEQL_SLOTS` slots, else the
number in the regular file `$ORBIT_CODEQL_CACHE_DIR/slot-count`, else 2.
Set that file to an integer from 1 through 128; `ORBIT_CODEQL_SLOTS` takes
precedence. The locks stay in the distinct directory
`$ORBIT_CODEQL_CACHE_DIR/slots/`, as `slot-NNN.lock` files. The count file
works before the first run and with an already populated cache. For example:

```bash
codeql_cache="${ORBIT_CODEQL_CACHE_DIR:-$HOME/.orbit/cache/codeql-rust-local}"
mkdir -p "$codeql_cache"
printf '1\n' > "$codeql_cache/slot-count"
```

Older instructions used a regular `slots` file for the count, colliding with
the lock directory. The script migrates that regular file to `slot-count`
under an exclusive lock before admission. It preserves the count and leaves
an existing `slots/` directory and its lock files untouched, so runs using
the older lock paths still exclude new runs. If migration fails, or both
count files exist, the script stops before extraction; reconcile the files
or make the cache writable before retrying.

Every run reports
`acquired CodeQL slot N of M after queueing X.Ys`; a run that has to wait
first prints `waiting for a CodeQL slot` and repeats a progress line every
45 seconds. Toolchain verification and installation are outside the slot. If
the slot locks cannot be opened, the run warns and proceeds without one.

### Threads and run time

CodeQL imports and evaluates on one thread unless told otherwise. The script
passes `--threads` to extraction (TRAP import, and a hint to the extractor)
and to analysis: `ORBIT_CODEQL_THREADS` when set (1 through 1024), else the
processors available divided by the slot count, so full slots share the host
without oversubscribing it. The thread count does not change results. Each
run reports `extraction took Xs` and `query analysis took Ys` with the thread
count.

On the 32-processor Linux box with two slots, nine completed single-threaded
runs of `rust-security-extended` spent 3.5–9.8 minutes extracting (the
extractor itself 2.7–6.7, then TRAP import 0.8–3.0) and 11.2–15.8 minutes
evaluating. Query compilation took 2–5 seconds, because the bundle ships the
suite's queries precompiled (`.qlx`), so a shared compiled-query cache would
save nothing and each run keeps its private one. With 16 threads, evaluation
took 6.0 minutes and TRAP import 1.2. The extractor's cost is loading the Cargo
workspace (fetching dependencies into the run's `CARGO_HOME` and building
build scripts and proc macros in its own target directory) and extracting
library and crate sources. Sharing those across runs would break the
per-run isolation above, so a run on this repository still takes about
12 minutes when the host is busy.

### Reusing a passing run

Before preparing anything, the script builds the run's reuse key from:

- the [source identity](#source-identity)
- the effective configuration
- the query selector string
- the toolchain version and `codeql version`
- the `CODEQL_*`, `RUSTFLAGS`, `RUSTDOCFLAGS` and Cargo build, profile and
  target variables, other than those the script overrides

A selector that names an existing local path, including a `.ql` query or
`.qls` suite, is not reusable: the script cannot fingerprint its complete
dependency closure. A suite may reference queries outside the checkout, and a
query may import `.qll` libraries outside the selected path. Such selectors run
analysis every time, so edits to those dependencies cannot return stale SARIF.
The script writes no `inputs.sha256` for those runs. Use a pack selector when
you want reuse; for non-path selectors, the key includes the selector string,
CodeQL version and checkout inputs, but does not hash pack files CodeQL
resolves from an installation or package cache. Reuse is supported when that
pack content is fixed by the pinned CodeQL installation; pass `--fresh` if it
can change independently.

When the script cannot read `codeql version` or the build environment, it says
so and runs without reuse; that does not fail the run.

For a reusable selector, a passing run writes the key to `inputs.sha256`. A run
whose checkout changed while it was active [fails](#source-identity), so it is
never reused. When a run directory under the same scratch has a matching key and
a `results.sarif`, the script prints that directory as its run directory, says
it is reusing it, and exits zero without extracting or querying. The evidence
there is the evidence of that invocation, and is as trustworthy as the scratch
that holds it, like any retained evidence; owner fulfilment always runs fresh.
`--fresh` runs again regardless, and the new passing run can itself be reused
when its selector is supported. A failed run is never reused. Any input change,
including an edit to a document, starts a fresh run.

## Source selection

CodeQL extracts every `.rs` file under the checkout that the configuration does
not exclude. The shared `.github/codeql/codeql-config.yml` excludes tests,
test-only helpers named `test_support.rs` (including those under `src/`),
examples and benches, and also Orbit state (`.orbit/`) and Cargo output
(`target/`). Neither exists in a hosted checkout, so hosted selection is
unchanged, but locally they hold worktrees, earlier runs' toolchains and
generated code.

The script writes the run's `codeql-config.yml` as the shared configuration
with run-specific entries added to the front of `paths-ignore`:

- The scratch directory, when it is inside the checkout, as the default
  `.orbit/tmp` is. This excludes the run's own rust-src and Cargo output as
  well as earlier runs and other residue in the same scratch.
- Every earlier run directory elsewhere in the checkout, left by a run whose
  scratch was a different directory inside the checkout. One is recognized by
  its `codeql-rust-local.XXXXXX` name (six letters or digits) and the
  `codeql-config.yml` each run writes first. The search skips `.git/` and the
  already excluded `.orbit/` and `target/`. A directory with that name but no
  configuration is not excluded.

Nothing needs to be cleaned first. The script refuses to start, before
preparing anything, if the scratch directory is the checkout, or if the
scratch directory or a recognized earlier run directory contains tracked files
or has characters that cannot be matched exactly, or if `paths-ignore` is not a
single top-level block list.

Excluded files are not repository inputs. For semantic analysis, the extractor
still loads, as libraries, the prepared rust-src, the dependency sources Cargo
fetches into the run's `CARGO_HOME`, and its own build-script output. CodeQL
uses the repository's `.github/codeql/extensions` model packs during analysis.
Other untracked files outside these exclusions are still extracted. To confirm
selection, rerun the `codeql resolve files` command recorded in
`database/log/database-index-files-*.log`. It lists the primary inputs, which
must be production sources only. In `src.zip`, every checkout path outside the
run directory must be one of those inputs. Keep the full listings locally
under the run directory for inspection. Task evidence should contain their
SHA-256 digests, entry counts, and bounded excerpts that identify the checked
production paths; never attach archives or full listings.

## Verification and failures

Exit zero means preparation, extraction-log checks, query execution and the
[source identity](#source-identity) checks completed, in this run or in the
passing run it reused. **It does not mean
the rule is clean.** Inspect `results.sarif` for the findings relevant to the
selected query and change; for an identified
repair, inspect that rule and each affected location. Retain the full logs
and `src.zip` locally under `.orbit/tmp/`. Attach a compact JSON record
with the query selector, CodeQL version, validated source tree, extraction
checks, SARIF findings, and SHA-256 digests of the retained logs and source
archive. Attach only bounded log/listing excerpts (gzip when useful), each
within the artifact tool's 1 MiB limit; never attach `src.zip`, another archive,
or a full source listing. When practical, run the same query on the baseline to confirm it
detects the finding.
If that baseline run does not report the hosted alert, the local result is
non-confirming evidence and cannot confirm a repair. Record that no baseline
finding was reported along with the local and hosted CodeQL versions, and rely
on a hosted rescan to confirm the repair.
Source-side confirmation does not close hosted alerts; closure requires a
hosted rescan.

The script exits nonzero before querying if installation fails, extraction
fails, or console/detailed logs report unavailable semantic analysis, skipped
macro expansion, or any extraction warning/error. Diagnostics include the
prepared version and matching log lines, preserving the requested toolchain and
underlying rustup error when the extractor reports them. If a bundle needs a
different version, rerun with that pinned `--toolchain` value. If scratch is
unwritable or downloads are refused, record the denial as a validation blocker.
Do not treat the incomplete database as confirmation, install into global
rustup storage, or delete residue to make a run pass: a warning for a file
outside the intended sources is a source-selection defect. A source file
pulled into another module with `include!` is not a module of its own, so the
extractor skips its semantic analysis and the run refuses; declare it with
`mod` instead of excluding it. A failed query's partial SARIF is also unusable.

### Source-defined validation barriers

For a source-available validator, use `ReturnValue` in `barrierModel`, including
when it returns `Result<PathBuf, E>` or `Result<Option<PathBuf>, E>`:

```yaml
- ["orbit_crate::module::validated_path", "ReturnValue", "path-injection", "manual"]
```

On Linux with CodeQL 2.27.1 (rust-all 0.2.22) and 2.27.5 (rust-all 0.2.26), the real-CodeQL fixture below
reports `rust/path-injection` through
`ReturnValue.Field[core::result::Result::Ok(0)]` and through its nested
`.Field[core::option::Option::Some(0)]` form. The SARIF path traverses the
source-defined body, the returned `[Ok]` value and the caller's `TryExpr`.
Whole-call `ReturnValue` barriers stop both flows; an `Option<PathBuf>`
validator with `ReturnValue` also stops flow. Loading an extension without
schema errors does not establish that its access path blocks taint.

The bundled Rust barrier implementation (`DataFlowImpl.qll`, `barrierNode`)
selects a reporting expression using `stack.headOfSingleton()`. A field-bearing
summary stack does not identify the whole-call barrier that body flow needs.
This is a barrier limitation: do not mechanically change `Result::Ok` access
paths in source, sink or summary models, which have different interpretations.
Rerun the fixture when upgrading the bundle; this result is version-specific.

A whole-return barrier also covers the error variant. Use it only for a narrow
validator whose success payload is checked, whose other success variants carry
no unsafe value, and whose error payload is used only for diagnostics or
propagation. Error text may contain rejected input; it must never be reused as
a filesystem path (or, for other barrier kinds, argv or a request URL). If that
contract does not hold, isolate validation into a helper returning only the
admitted value, such as `Option<PathBuf>`, instead of marking the aggregate
result safe. Models must name the function's current defining module, including
private submodules; a stale path silently matches no calls.

Run the opt-in behavior fixture with the same prerequisites as the local runner:

```bash
python3 scripts/codeql/test-codeql-path-barriers.py
```

It generates a separate Cargo workspace under `.orbit/tmp/`, copies the local
runner, and runs `rust-security-extended` with complete Linux extraction. The
validators intentionally perform no validation, so only the model can stop
taint. An explicit `remote` source model keeps the fixture independent of the
suite's disabled-by-default command-argument threat model. Its unmodelled
control must alert, as must the Result-field cases using `?`, explicit `Ok`
matching, and nested Result/Option extraction. The Result whole-return, nested
whole-return and Option whole-return cases must have no alert. Each validator
sits in a private submodule and its model names that defining module. The
`reexport_stale` control names only the re-exporting module, matches no call,
and must alert. The fixture checks SARIF locations and retains its generated
sources, models, runner log, `report.json` and the runner's extraction/SARIF
evidence in that scratch tree. It never executes the deliberately unsafe Rust
program or adds its models to production scanning.

The extension schema gate refuses the known ineffective Result-field barrier
form in repository path models. It also rejects double-quoted scalars with
escapes PyYAML's safe loader rejects, including an unknown `\:`, and reports
the file and line. Supported double-quoted escapes remain `\n`, `\t`, `\r`,
`\"` and `\\`. This guard supplements the opt-in flow test; schema validation
alone cannot prove barrier behavior.

## Reusing a verified implementer database

A reviewer working in the implementer's checkout and scratch, with nothing
changed, gets the implementer's run back from the script (see
[Reusing a passing run](#reusing-a-passing-run)). Otherwise, before a
reviewer starts a fresh extraction, inspect the implementer's local
CodeQL evidence. The reviewer may reuse the retained evidence and its results
when the extraction checks passed and the source verification matches the
candidate being reviewed. A passing run removes the database dataset, so
running a different query needs a fresh run. Verify the query selector and CodeQL version, review
the extraction logs for skipped analysis or warnings, and compare the
`codeql resolve files` listing and the paths and contents in `database/src.zip`
with the candidate's production Rust sources and effective configuration.
Inspect the retained `results.sarif` and record the evidence used.

If the evidence is missing, extraction is incomplete, the verified source
tree or configuration differs from the candidate, or the reviewer changes
Rust sources, CodeQL configuration, or model extensions, the database does not
cover the candidate. Run the procedure again against the final candidate tree;
on a non-Linux host, follow [Non-Linux hosts](#non-linux-hosts) for Linux
external evidence.

## Non-Linux hosts

Production modules gated on `#[cfg(target_os = "linux")]`, such as the Linux
sandbox, Landlock and runtime modules, are outside the active cfg on any other
host. A macOS extractor therefore always skips their semantic analysis, and a
run there could never pass the extraction checks above. On a host whose
`uname -s` is not `Linux`, the script exits 3 before preparing anything: no
toolchain, database or query.

Linux is the coverage host: every production Rust file must be a module the
Linux build compiles. A file that only another platform compiles triggers the
refusal above (exit 1) on Linux too, with no platform exclusion. Code that
runs only on macOS therefore keeps its module compiled on Linux and gates only
what it cannot build there, such as a macOS system call or the call site
that starts it. For example, the worker's resource watchdog (`usage/watchdog.rs`)
and its per-process tree levels compile on Linux, where the worker's systemd
scope enforces limits instead. Only macOS starts the watchdog, passing it the
macOS session-tree reader. An item gated on a different platform inside an
included module does not trigger the refusal; the extractor skips only modules
it cannot place in the build. Before gating a whole production module on a
non-Linux `cfg`, keep it compiled on Linux instead, or the next local run
refuses extraction.

Exit 3 is neither a failed check nor confirmation; the check is owed by a Linux
run of the same command. Record the exact command as a `required` validation
with outcome `not_run`, noting the exit-3 platform refusal. An implementer
reports it as not run for that reason. A reviewer whose remaining work is only
this check returns `incomplete` with an `external_evidence` entry of kind
`codeql`, name `Linux CodeQL (rust)`, that exact command, and the result
artifact `evidence/codeql-rust-linux.json`. Settlement then holds the review
for evidence instead of ending it incomplete ([review gate design §4](../design/review-gate/2_design.md)). This repository's hosted `CodeQL / Analyze (rust)`
job runs on pushes to `main` and on the daily schedule for `agent-main`, never
for a pull request, so it cannot supply evidence for a candidate before its PR
opens or lands.

A claimed leaf does not depend on its reviewer to name the check. The owner
declares a workspace rule that a Rust change owes it:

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

On a non-Linux follower, a candidate that changes a matching path, or a task
tagged `security` or `security-review` whatever it changed (such as an
npm-only dependency update), owes this requirement. The implementer records
the command `not_run` with the exit-3 refusal and hands off; it does not fail
for the missing Linux run. The reviewer's manifest names it in `owed_external_evidence`. It records the
command `not_run` and never attempts it. Settlement adds the requirement
whatever the report says, so the review holds for the owner's run. It neither
blocks on an `incomplete` verdict whose only gap this is, nor ships a pass the
host could not have run. A Linux follower, or a candidate that changes no
matching path on a task carrying no listed tag, owes nothing
([design](../design/review-gate/2_design.md#4-what-the-validation-records-establish-orb-11528-orb-11545)).
This repository declares no `hosted_check`: its hosted CodeQL emits no pull
request check, so a before-landing review that owes this requirement holds for
the owner's Linux run described below. A before-landing review is the exception
only in a workspace whose pull requests really emit a check that runs the rule's
exact command, such as a workflow with a `pull_request` trigger. There the rule
may set `hosted_check` to that check's name as the forge reports it (for
example `hosted_check = "CodeQL / Analyze (rust)"` for a job named so). The
requirement is then owed to the owner and that check (`owner_owed_evidence`)
and does not hold the review; the owner's landing merges only after the check
passed ([runbook](RB-16-review-gate.md#how-the-owner-lands-a-pull-request-owed-hosted-checks)). Orbit
compares the check's name, not the queries it runs, so declaring it for a job
that runs the default query suite instead of `rust-security-extended.qls` is
the operator's judgement that the run is equivalent enough. Leave `hosted_check`
unset for a custom query (`queries/company-policy.ql`) or a workspace without
an equivalent pull request check: the requirement then holds the
before-landing review for the owner's Linux run, as it holds a before-PR
review.

### Owner fulfilment

A Linux owner fulfils such a hold without an operator. Its clock sweep
dispatches `review_evidence_fulfilment_pipeline` for each in-progress task
whose latest decision is a hold with only `codeql` (and Linux
`host_sandbox_test`) requirements and no result yet, one run at a time. A
held sandbox test is admitted, run and judged as the
[review gate runbook](RB-16-review-gate.md#linux-owner-fulfilment-runs) describes. A claimed leaf's hold reaches the owner too: the leaf
pushes the held candidate to `orbit-evidence/<branch>` on `origin`, and its
settlement keeps the owner's task in progress under the hold.

The owner run requires working Bubblewrap namespaces. Its sweep defers when
Bubblewrap is unavailable, so the hold does not spend an attempt. Within the
Bubblewrap namespace, the host filesystem is read-only, `/tmp` is private,
and the evidence checkout is the only writable task-controlled path. The run takes
these steps:

1. It re-checks that the hold is current.
2. It admits only this script, with nothing but `--ram`, `--toolchain` and one
   query selector, made of characters with no shell meaning. A hold can never
   make the owner run another command.
3. It defers while the state directory's filesystem has less than the job's
   `min_free_mib` free (30 GiB by default).
4. It fetches the held commit from `origin` when needed and checks its tree.
5. It runs the script without a shell, through Bubblewrap, in a standalone
   shallow checkout of the held commit fetched from the owner's repository,
   with `ORBIT_SCRATCH_DIR` inside that checkout. The checkout keeps its own
   Git metadata, so the script's `git` calls resolve without the owner's
   `.git`. The sandbox never writes that `.git`, and does not show it at all
   when the repository is under `/tmp`. Host Cargo download caches are
   read-only because the script uses a run-local `CARGO_HOME`, and `codeql`
   and `rustup` come from the same login-shell `PATH` as required validation.
   The [host toolchain cache](#host-toolchain-cache) is read-only too: a
   valid cached toolchain and existing slot locks are used as is, and a cold
   cache falls back to a per-run install inside the checkout.
   A fresh checkout holds no earlier run, so nothing is reused. The
   checkout is removed afterwards, run directory included.

The result is `passed` only when the script exits zero, reports completed
analysis, and its `results.sarif` has runs and no results. The run then
attaches `evidence/<name>.json` and its log `evidence/<name>.log.json`, which
records the exit, SARIF summary and output tails. Receipt of every result
moves the task to the backlog for a fresh review, which verifies them. When a
host-evidence rule owed every held check, the owner's next run resumes the
held candidate (`resumed_held`). It settles the held review without a
reviewer, as long as the candidate rebuilds to the same tree on the same base.
Delivery then continues to the pull request.

A complete run whose SARIF has results is no evidence, but it is a verdict on
the candidate, so it does not wait under the hold. The run attaches its log,
whose `sarif` records the run, result and rule counts, and
`review-evidence-findings.json`, which lists each result's check, rule,
message, file and line and the steps of its first data flow, source first.
The SARIF lives in the run's checkout, which is removed, so this artifact is
the only record. Each check summarizes at most 50 results, with eight flow
steps per result (the first ones and the sink), and cuts each message and path
to 512 bytes after redaction. The combined artifact keeps at most 50 results
across all requirements, in requirement and result order, and drops trailing
results until its serialized JSON, including escaping and metadata, fits the
1 MiB public artifact read limit. Its `omitted` count includes results dropped
by either the per-check cap or either combined budget. The task is
then queued to `backlog` with the history event `review_evidence_findings`,
and a comment repeats the findings. The task's next run resumes the held
candidate for its implementer (`resumed_repaired`, trigger `review`), with
the findings as the repair's output. A claimed leaf's implementer, which
always runs on a kept candidate, sees them in the task's comment, which keeps
only the first 4 KiB, and reads the whole artifact through its run's
coordinator: the coordinator answers that read for the claimed leaf only when
the artifact is the system's findings on the held run and commit the claim
was offered to resume
([claimed-review artifacts runbook](RB-03-claimed-review-artifacts.md#2-refusals-and-recovery)). The
repaired candidate has a new tree, so its review needs CodeQL on it again. When another
check of the same hold failed for a different reason, the findings are still
attached, but the hold stays for that decision.

```bash
orbit tool run orbit.task.artifact --input '{"action":"get","id":"<task-id>","path":"review-evidence-findings.json"}' \
  | jq '.content | fromjson | .results[] | {rule, file, line}'
```

Any other run attaches only the log and leaves the hold in place with a typed
reason:

| Reason | Cause |
| --- | --- |
| `analysis_incomplete` | Incomplete extraction, or no completed analysis or SARIF. |
| `tool_missing` | `codeql` or `rustup` is missing. |
| `platform_refused` | The script exited 3. |
| `command_failed` | The script failed for another reason. |
| `timed_out` | The run exceeded three hours. |
| `results_unreadable` | The SARIF could not be read. |
| `command_not_allowed` | The command is not this script with admitted options. |
| `artifact_not_allowed` | An evidence or log path is invalid or canonicalizes to a reserved review artifact. |
| `candidate_unreachable` | The held commit could not be fetched, or its tree differs. |
| `disk_insufficient` | The free space is below `min_free_mib`. |
| `sandbox_unavailable` | Bubblewrap could not provide the required Linux namespace. |
| `not_owner` | This process is a claimed worker or replica, not the task owner. |
| `hold_not_current` | The hold was superseded before the run. |

`disk_insufficient` and `candidate_unreachable` are retried on later ticks, as
is a run that ended without an outcome (an interrupted worker). Each hold gets
at most three runs. Every other refusal needs a new decision. The owner's
attempt decision reads the task's full fulfilment history for that hold;
newer runs for other holds cannot reset its budget or reopen a final refusal.
Every attempt is audited as `review.evidence_fulfilment` and commented on the task.
To lower or raise the disk gate, override `min_free_mib` in a workspace copy
of the job.

## Behavior tests

The behavior tests use stubbed CodeQL, rustup and host platform without downloads. The
stubbed CodeQL enumerates a fixture checkout's sources with the effective
configuration, including build, scratch, and toolchain residue, and an earlier
run under another scratch. They also cover toolchain cache reuse, reinstall
and fallback, a third run queueing for two slots, the thread count, pack
selector reuse, local suite/query dependency edits that force analysis,
sources edited or made unreadable before, during and after extraction for pack
and local selectors, ignored files that extraction generates, a tracked file
removed during a run, a checkout without Git metadata, an unreadable reuse key,
and what passing and failing runs keep. Off Linux, the cases supply each missing
Linux command (`flock`, GNU `mv -T`, GNU `nproc`) as a shim and say so on
stderr; a Linux host always runs its own:

```bash
python3 scripts/codeql/test-codeql-rust-local.py
```

See GitHub's [directories to scan](https://docs.github.com/en/code-security/reference/code-scanning/workflow-configuration-options#specifying-directories-to-scan)
for `paths-ignore`, its [database analyze reference](https://docs.github.com/en/code-security/reference/code-scanning/codeql/codeql-cli-manual/database-analyze)
for query selectors, SARIF, RAM, and cache options, and the
[CodeQL system requirements](https://codeql.github.com/docs/codeql-overview/system-requirements/)
for Rust prerequisites.

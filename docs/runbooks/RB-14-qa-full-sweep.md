---
id: RB-14-qa-full-sweep
type: runbook
summary: Mint, execute, and judge the workspace-local complete pre-release Orbit QA sign-off.
tags: [operations, qa, release, automation]
paths: [".orbit/auto_tasks/qa-full-sweep.yaml", "scripts/qa-full-sweep*", "crates/orbit-core/assets/auto_tasks/qa-full-sweep.yaml"]
related_features: [auto-tasks, activity-job, dashboard, task-publication]
related_artifacts: [ORB-12010, ORB-15327, ORB-25434, ORB-25557, F2026-11-348]
last_validated: 2026-12-04
---

# Full pre-release QA sweep

`qa-full-sweep` is the intentional, workspace-local sign-off for Orbit. It
complements the recent-change `qa-sweep`. Its enablement, schedule and crew are
live owner settings, so read them with `orbit auto-task show qa-full-sweep`
rather than from this page.

Orbit also ships a generic, product-agnostic `qa-full-sweep` default that
coordinates per-area surface-QA chores and a roll-up release decision
([auto-task overview](../design/auto-tasks/1_overview.md#embedded-default-catalog)).
That roll-up's description and acceptance criteria require the owning
machine: preparation records `required_machine` because area status and
`qa-progress.json` reads are owner-task-store evidence, and the coordinator
wires dependencies with `orbit.task.update` or a
`qa_rollup_dependencies_unwired` handoff. Area tasks in that default stay
portable. This runbook does not change the generic default.
This workspace's own `.orbit/auto_tasks/qa-full-sweep.yaml` predates it and
takes its name. The file is ignored by Git, owner-managed and not a managed
asset, so `orbit workspace sync` and `orbit update` keep it byte for byte and
never retire it, and sync warns that it occupies the bundled default's name.
That warning is expected here; do not move, rename or overwrite the file.
The rest of this runbook describes this workspace's definition and harness.
The generic default's area brief names this workspace's runbooks only as guarded
examples: workers use them only when the checkout provides this harness and its
workspace guide permits it, discovering the repository's own permitted recipe
otherwise, and retaining `NOT_RUN` with the capability probe when neither a
usable host kit nor an applicable permitted recipe exists.

## Release-readiness evidence

The native definition is also the full-QA target of a release-readiness job
step, once its owner opts in. [`docs/development/examples/release-readiness`](../development/examples/release-readiness/README.md)
holds the disabled security and preparation examples, the adapter manifest and
the `completion` block to add to the native file. There is no duplicate QA
definition and no change to the harness or inventory.

The adapter treats `scripts/qa/qa-full-sweep-inventory.json` as a read-only coverage
contract. A step accepts only complete evidence for the job's pinned revision: the
report's clean candidate and inventory hash, every required scenario with exactly
its assertions, the four supplemental forecast scenarios, matching macOS and Linux
evidence, and a discharge for every required capability gap. The report's
`INCOMPLETE` decision is accepted only when each remaining finding is a required
capability gap discharged that way. Required local command rows must name the
executed command, carry its exit and verified cleanup, and include the harness's
executed-test evidence where applicable. Retired checks have their own command
rows; browser rows also need retained proof. Builtin refusal probes must show the
expected nonzero exit. Anything else leaves the step unavailable.
A `qa-full-sweep` task that is merely `done`, whatever its message says, is not
accepted.

### Compact backlog-forecast presentation

The owner-minted supplemental rendered scenario follows the approved Tasks
compact forecast and Analytics presentation in the [user-interface design,
§8](../design/user-interface/2_design.md#8-task-count-filters-and-the-taskslog-layout)
and [Analytics › Forecast, §5b2](../design/user-interface/2_design.md#5b2-analytics--forecast).
When adjusted totals are unavailable, the Tasks link visibly names
`Backlog forecast unavailable` and its specific reason; any muted baseline
figures carry the visible `Pre-regression baseline` label. The tooltip and
accessible text carry the full reason, freshness, and the qualification that
the baseline excludes unsupported regression follow-up work. Unknown
percentiles and metrics stay unknown; baseline figures do not establish that
the adjusted forecast is supported. With no drawable baseline or after a
failed read, the link shows the unavailable state without figures. The link
remains keyboard and touch navigable to Analytics › Forecast.

The workspace-local `.orbit/auto_tasks/qa-full-sweep.yaml` is owner-managed, so
keep its rendered forecast scenario aligned with this current design authority
whenever the UI contract changes. Preserve the Analytics explanation,
uncertainty, baseline qualification, and evidence requirements, including
dark 1440px and 375px screenshots and keyboard navigation checks. A required
`FAIL`, `BLOCKED`, or `NOT_RUN` still leaves release sign-off incomplete.

## Mint and run

From the registered `ws_orbit` owner checkout, inspect the definition before
creating work:

```bash
orbit auto-task show qa-full-sweep --format json
orbit auto-task mint qa-full-sweep --json
```

Manual minting intentionally ignores `enabled`, the schedule, and open-instance
dedupe. Record the returned task ID, then run that task through the normal
authorized delivery workflow. Do not enable the definition merely to perform a
release check. `skip_if_open` prevents periodic duplicates if an operator later
chooses to enable it.

The executor runs the harness from the repository root. Both the shell wrapper
and the Python entrypoint default to
`.orbit/tmp/qa-full-sweep/qa-full-sweep-report.json` beneath the repository root
and create its parent directory. Use `--output` to override that location; keep
reports in ignored scratch storage and attach them as task artifacts:

```bash
./scripts/qa/qa-full-sweep.sh --build-candidate \
  --output .orbit/tmp/qa-full-sweep/qa-full-sweep-report.json --run-commands
orbit tool run orbit.task.artifact --input \
  '{"action":"put","id":"<TASK_ID>","source_path":".orbit/tmp/qa-full-sweep/qa-full-sweep-report.json","path":"qa-full-sweep-report.json","model":"codex"}'
```

`orbit.task.artifact` action `put` is intentionally fail-closed: its `source_path`
must resolve beneath `workspace_root`, so ORB-11694 makes it refuse files
that are still in `/tmp` (and symlinks inside the workspace that resolve
outside it). Stage retained evidence under `.orbit/tmp/` (`$ORBIT_SCRATCH_DIR`;
gitignored, so it does not appear in `git status`) and attach from there:

```bash
stage_dir=.orbit/tmp/qa-full-sweep
mkdir -p "$stage_dir/browser"

# Attach each staged evidence file; this example attaches the browser result.
orbit tool run orbit.task.artifact --input \
  '{"action":"put","id":"<TASK_ID>","source_path":".orbit/tmp/qa-full-sweep/browser/result.json","path":"browser/result.json","model":"codex"}'
```

Retained evidence must be inside the checkout (under `.orbit/tmp/`) before
`artifact put` runs. Do not stage into a tracked or untracked-visible path;
leftover copies outside `.orbit/` (or a generated report that is untracked)
are delivery-boundary failures. If the retained evidence is represented
by a file hash manifest instead of individual files, stage and attach that
manifest by the same sequence.

`--build-candidate` compiles the executable from the checkout into a disposable
target directory. The harness snapshots HEAD, the tracked diff, and untracked
inputs before the build, verifies that identity is unchanged after every local
scenario, and binds every result to the resulting candidate ID. Each untracked
entry is identified the way Git records a deliverable: its path, entry kind and
mode (`100644`, `100755` or `120000`), and its bytes or, for a symlink, its
link text, which is never followed and so covers dangling links. A change to
any of these between producers fails source stability. The declared report and
browser-evidence outputs are excluded. Supplying an
installed binary without that build attestation intentionally makes provenance
FAIL, even when `--version` exits zero. The harness constructs a clean child
environment and disposable Orbit root and Git repositories for mutations.
Built-in scenarios run only after source-build provenance passes. A failed
build or unavailable executable still produces the requested report, retains
the failed command evidence, and leaves built-in scenarios `NOT_RUN`.
Its disposable `orbit init` calls pass `--skip-host-prerequisites`, so they
never install packages or change security policy and need no supported Linux
distribution; the built-in scenarios do not exercise native sandbox dispatch,
which stays fail-closed until `orbit doctor providers` reports it ready. If a
disposable init or another prerequisite step fails, the report keeps that FAIL
and marks every scenario it blocked `NOT_RUN` with the reason in `stderr`.

For the browser leg, prefer the prepared host kit. Orbit hands a worker
`ORBIT_BROWSER_KIT_ENV` once `orbit config browser-kit install` (or `verify`) has
passed on the host. Source it when set, then pass its module, browser
directory and optional Linux loader/font inputs explicitly. macOS needs only
the module and browsers; a loader search path may contain multiple directories
separated by colons. The harness forwards these declared inputs into its clean
browser child environment. The report records the launched Chromium version,
the capability probe and the declared paths, and retains screenshots and JSON
results in the output-side evidence directory.

The worker sandbox permits reads of `~/.local/chromium-deps` on both Linux
(`linux-bwrap`) and macOS (`sandbox-exec`). The plugin build sandbox is a
different boundary and is not used by this sweep. See the
[browser kit reference](../../crates/orbit-core/assets/skills/orbit-setup/references/browser-checks.md)
for host preparation and sandbox checks. Do not install into or modify the
shared kit during a sweep; the generic default's brief tells workers never to run `orbit config browser-kit`.

```bash
browser_args=()
if [ -n "${ORBIT_BROWSER_KIT_ENV:-}" ]; then
  . "$ORBIT_BROWSER_KIT_ENV"
  browser_args+=(--playwright-module "$PLAYWRIGHT_MODULE"
    --playwright-browsers-path "$PLAYWRIGHT_BROWSERS_PATH")
  if [ -n "${LD_LIBRARY_PATH:-}" ]; then
    browser_args+=(--browser-ld-library-path "$LD_LIBRARY_PATH")
  fi
  if [ -n "${FONTCONFIG_FILE:-}" ]; then
    browser_args+=(--browser-fontconfig-file "$FONTCONFIG_FILE")
  fi
else
  # Prepare the disposable kit first using website-validation.md's rootless
  # Playwright recipe with SANDBOX_ROOT="$PWD/.orbit/tmp/orbit-browser-check".
  browser_args+=(--playwright-module .orbit/tmp/orbit-browser-check/playwright/node_modules/playwright/index.mjs
    --playwright-browsers-path .orbit/tmp/orbit-browser-check/playwright/browsers)
  # On Linux, add --browser-ld-library-path with the extracted libs search
  # path, and --browser-fontconfig-file if a font configuration was prepared.
fi

./scripts/qa/qa-full-sweep.sh --build-candidate --run-commands --website-build \
  --output .orbit/tmp/qa-full-sweep/qa-full-sweep-report.json \
  "${browser_args[@]}" --browser-evidence-dir .orbit/tmp/qa-full-sweep/browser
```

When the host kit is absent, keep the disposable recipe under `.orbit/tmp/`:
follow [website validation](RB-22-website-validation.md#stage-playwright-and-chromium-without-root)
to install Playwright/Chromium and unpack missing Linux libraries without root.
Pass the resulting paths, for example:

```bash
./scripts/qa/qa-full-sweep.sh --build-candidate --run-commands \
  --output .orbit/tmp/qa-full-sweep/qa-full-sweep-report.json \
  --playwright-module .orbit/tmp/orbit-browser-check/playwright/node_modules/playwright/index.mjs \
  --playwright-browsers-path .orbit/tmp/orbit-browser-check/playwright/browsers \
  --browser-ld-library-path .orbit/tmp/orbit-browser-check/libs/usr/lib/x86_64-linux-gnu \
  --browser-evidence-dir .orbit/tmp/qa-full-sweep/browser
```

Attach both the JSON report and its retained evidence directory (or its file
hash manifest in `results[].retained_evidence`) to the task. If any prepared
path is absent or Chromium cannot launch, the browser scenario remains
`NOT_RUN` rather than passing; retain its capability probe in the report for
operator-owned post-merge verification.

Include `--website-build` for a complete sweep. It prepares dependencies and
builds through the [isolated build-only procedure](RB-22-website-validation.md#isolated-build-only-sweep)
in a scratch copy of the candidate website and its imported changelog, using
the worker's Node/npm toolchain and a private npm cache. The website row's
`preparation` attributes the `npm ci` step on its own: start time, duration,
the hard timeout (1800 seconds), `timed_out`, exit code and outcome. It also
keeps the step's capability notices, the last lines of its stdout and stderr,
and the last progress of npm's debug log (when that log last changed and how
long it had been idle when the step ended). URLs, including their userinfo and
query strings, IP addresses and credential-bearing lines are redacted before any
report field is built, including the capability notices and the cleanup
diagnostics of an unverified install, and raw install output is not retained. The build working directory is also retained on
the row. A failed install or build is `FAIL`; omitting the flag remains `NOT_RUN`.
Candidate dependencies and generated files are preserved. This flag never deploys.

Hosted evidence can be combined with `--platform-evidence <report.json>`. A
schema-version 2 full-sweep report must name the exact candidate ID and exact
inventory command. An unchanged report can be imported again: harness
bookkeeping rows are ignored, declared local scenarios are not imported, and
unknown behavioral scenarios are rejected. Browser commands are compared after
expanding only the inventory's `{playwright_module}` and `{evidence_dir}`
placeholders from the report's browser module and retained evidence directory.
All other arguments and assertion sets must match exactly, and retained browser
files must still exist with their recorded hashes. The macOS workflow also uploads a bounded
`macos-platform-evidence-<run>-<attempt>` artifact after all of its required
tests pass. That report records the physical checkout commit, exact required
command, assertion set, workflow/run identity, and hashes of the workflow,
checker, inventory, and importer. Import accepts it only against a clean
checkout of that exact commit;
stale revisions, dirty candidates, wrong commands, missing assertions, failed
or unrun outcomes, missing GitHub Actions producer fields, and changed source
hashes are rejected. Those checks cover the certificate's content only: its
producer fields, transcripts and source hashes are all writable by whoever
wrote the file, and a source hash proves content, not execution origin. So the
sweep never credits an imported certificate. Its row stays `NOT_RUN` with no
assertions, as a `native-certificate-claim` that retains the certificate, the
assertions it claims (`certificate_assertions`) and its exact digest
(`native_certificate_sha256`); the report decision stays `INCOMPLETE` on that
row alone. Re-importing a schema-version 2 report keeps the claim and its
original digest, and a macOS `PASS` row without a certificate is refused. Each required workflow Cargo command now runs through the sweep's
`--record-native-command` transport, which retains the executed arguments,
checkout revision, exit status and complete output under
`.orbit/tmp/macos-native-execution/`. A timeout, lost supervisor result or
unverified cleanup keeps `FAIL` with a null exit status in that evidence and
returns shell status 1; numeric command statuses are returned unchanged.
Built-in negative controls likewise require a completed, nonzero command status:
a timeout, lost result or unverified cleanup stays `FAIL` with no refusal
assertions. A completed refusal can earn its assertions only after its additional
checks, such as unchanged configuration bytes, succeed.
The emitter and importer both require
all exact workflow commands, nonzero completed test counts, and no skip or
deferral notices. Artifacts emitted by the older listing-only contract lack
that execution record and must be regenerated by the current workflow.
This permits the hosted runner to contribute its actual macOS check
without describing a Linux run as macOS or requiring an executor to access a
manual Mac.

After the candidate lands, an operator must select the successful hosted
`macOS Platform` run for the landed commit, download its evidence artifact
through the authenticated GitHub Actions interface (for example
`gh run download <run-id> --name macos-platform-evidence-<run>-<attempt>`), and
run from a clean checkout of that same commit. That download is the
authentication; the file itself carries none. The readiness adapter credits the
claim only when the readiness task holds an artifact with exactly the claim's
`native_certificate_sha256` that the owner stamped with a trusted writer class:
the operator attaches the downloaded file, unmodified, with
`orbit task artifact put` from a bare operator shell (not inside an agent run),
or Orbit's own machinery wrote it. The task's evidence manifest lists that
artifact. A certificate an agent attached, or any other bytes, earns nothing. A newer `agent-main` push can replace a landed
commit's waiting run before it starts, so that commit may have no
`macOS Platform` run and the sweep cannot import hosted evidence for it. The
newest landed commit always has one:

```bash
./scripts/qa/qa-full-sweep.sh --build-candidate --run-commands \
  --platform-evidence /absolute/path/to/macos-platform-evidence.json \
  --output .orbit/tmp/qa-full-sweep/qa-full-sweep-report.json
```

The workflow creates the bounded report with
`./scripts/ci/check-ci-macos.sh --evidence-output macos-platform-evidence.json`.
That emission mode deliberately refuses non-Darwin and non-GitHub-Actions
environments. The ordinary `./scripts/ci/check-ci-macos.sh` command remains the
inventory contract and can be run locally to validate workflow paths and test
filters. On every OS, including Darwin, this listing remains inventory evidence:
the row is `NOT_RUN` until actual matching-candidate native execution is imported.
OS identity and a `matched N tests` line cannot earn native execution assertions. It lists each filter
with `cargo test -p <crate>`, which reuses the macOS job's per-crate builds;
`ci-guardrails.sh` passes `--workspace-build` instead so the Linux `ci` job
lists from the workspace test build its nextest pass already made rather than
compiling the crates a second time under per-crate feature resolution.

## Interrupted candidate builds and verified recovery

When executing `--build-candidate` in the foreground, external signals or supervisor timeouts
can terminate the compilation process before any test scenario executes. This section documents
how to distinguish such interruptions from genuine scenario failures, retain attempt evidence,
execute the bounded recovery route, handle stripped browser environments, and verify cleanup.

### Distinguishing interrupted builds from failed scenarios

An interrupted foreground build and a scenario failure differ in the last completed phase and
the evidence available:

- **Interrupted attempt**: The supervising command result or retained log records a signal or
  timeout during candidate compilation or harness initialization (for example, the last observed
  phase is `isolated cargo build, orbit-core compilation`). A shell often reports SIGTERM as status
  143; a process wait result may report signal 15 instead. No scenario assertions have run if the
  attempt stopped before scenario execution. The report may be absent if the harness itself was
  terminated before finalization. If only the supervised build command exited by signal, the
  harness can still emit a report with a failed build/provenance row and scenarios `NOT_RUN`.
  Record whether a report was produced and inspect its build and result rows; neither an absent
  report nor a build failure is, by itself, a scenario failure or evidence of a candidate defect.
- **Failed scenario**: The candidate build and source provenance passed, and the affected scenario
  actually ran under harness supervision. Its report row records the scenario outcome and command
  evidence, with logs under `sweep-logs/`. A report can also be missing if the whole harness was
  interrupted during scenario execution, so use the last completed phase and command logs to tell
  whether the scenario ran.

When an interrupted build occurs:
1. Retain the attempt execution logs (for example `sweep-command.log` and `sweep-retry.log`) under
   `.orbit/tmp/` (`$ORBIT_SCRATCH_DIR`).
2. Record the attempt metadata in a task artifact, such as `interrupted-attempts.json`, capturing
   the exact command, `source_revision`, `candidate_id` (if available), the process result (signal
   or exit status), `report_produced` and the report path if present, the last observed phase, and
   retained scratch directories under `.orbit/tmp/` (for example
   `.orbit/tmp/orbit-qa-full-<unique>`).
3. If the signal sender or trigger cannot be definitively determined, record the cause honestly as
   unknown or unconfirmed (for example `"Unconfirmed external SIGTERM; not evidence of a product defect"`).
   Never invent an unverified cause, culprit daemon, or false bug finding.
4. Inspect the post-exit process table for processes owned by this attempt, using its process group,
   supervisor result and retained scratch roots to identify them. A command-name search such as
   `pgrep -fa cargo` can find candidates, but a match alone does not establish ownership on a shared
   host. Do not treat or terminate unrelated build processes as leftovers.

### Bounded permitted foreground route

When native shell foreground executions are subject to external signal termination, the permitted
recovery route is to run the candidate build and sweep through the Orbit `proc.spawn` tool:

- **Bounded timeout**: `proc.spawn` accepts an explicit `timeout_ms` parameter. Inside a managed
  activity, the timeout ceiling is clamped to the activity's remaining wall-clock budget (reported
  as `timeout_ceiling_ms`), up to a 45-minute ceiling (2,700,000 ms). Set an explicit timeout
  sufficient for a clean build and full sweep (for example `timeout_ms: 1800000`, 30 minutes; a typical
  full build and sweep takes 600–700 seconds).
- **Build-budget admission**: The command must remain admitted through the repository build budget.
  Prepend `scripts/build-budget.py --` to the command line:
  ```bash
  scripts/build-budget.py -- ./scripts/qa/qa-full-sweep.sh --build-candidate \
    --run-commands --website-build \
    --output .orbit/tmp/qa-full-sweep/qa-full-sweep-report.json
  ```
- **Tool invocation**: Dispatch `proc.spawn` via `orbit tool run proc.spawn --input-file <file>`
  using structured JSON inputs:
  ```json
  {
    "program": "bash",
    "args": [
      "/absolute/path/to/.orbit/tmp/qa-full-sweep/run-sweep-budgeted.sh"
    ],
    "timeout_ms": 1800000
  }
  ```
  The runner script under `.orbit/tmp/` sets `PYTHONUNBUFFERED=1`, invokes the admitted command,
  captures exit status, and preserves output logs.

### Browser kit inputs under sanitized process execution

`proc.spawn` launches child processes with a sanitized environment that does not inherit caller
environment variables. In particular, `ORBIT_BROWSER_KIT_ENV`, `PLAYWRIGHT_MODULE`,
`PLAYWRIGHT_BROWSERS_PATH`, and `LD_LIBRARY_PATH` are stripped unless explicitly handled. If
`qa-full-sweep.sh` runs without browser kit arguments, `ux-measurement-browser` cannot discover
Chromium and reports `NOT_RUN`.

Two recovery approaches are permitted:

1. **Explicit argument declaration in runner**: Resolve the kit values before calling
   `proc.spawn`, then put them in the runner script or pass them as runner arguments and forward
   them as explicit CLI arguments to `qa-full-sweep.sh`. If the runner sources the kit file, give it
   the file path explicitly (for example as a script argument); `proc.spawn` does not pass the
   caller's `ORBIT_BROWSER_KIT_ENV` variable through:
   - `--playwright-module "$PLAYWRIGHT_MODULE"`
   - `--playwright-browsers-path "$PLAYWRIGHT_BROWSERS_PATH"`
   - `--browser-ld-library-path "$LD_LIBRARY_PATH"` (on Linux)
   - `--browser-fontconfig-file "$FONTCONFIG_FILE"` (if configured)
   - `--browser-evidence-dir .orbit/tmp/qa-full-sweep/browser`
2. **Targeted follow-up fulfillment**: If the initial budgeted sweep ran with a sanitized
   environment and produced a complete report where `ux-measurement-browser` remained `NOT_RUN`
   solely due to missing kit environment:
   - Preserve the initial report as an artifact (e.g. `qa-full-sweep-original.json.gz`).
   - Execute a foreground follow-up script with the declared kit sourced:
     ```bash
     source "$ORBIT_BROWSER_KIT_ENV"
     python3 .orbit/tmp/qa-full-sweep/run-browser-inventory.py
     ```
   - The follow-up script imports `scripts/qa/test-qa-full-sweep.py`, inspects browser capability with
     `inspect_browser_capability()`, runs the exact inventory command expanded with `{playwright_module}`
     and `{evidence_dir}`, validates TAP results with `validate_node_test_evidence()`, verifies
     source candidate continuity (`candidate_source()['candidate_id'] == report['candidate']['id']`),
     and records `harness-result.json` and file digests in `retained_evidence`.
   - Update `results[]` for `ux-measurement-browser`, update `browser` capability metadata, and
     recalculate `decision` (`PASS` if full else `INCOMPLETE`).
   - Document the replacement in `evidence_updates` in `qa-full-sweep-report.json`, recording the
     scenario ID, exact follow-up command, reason, log artifact (`browser-inventory.log`), scratch
     root, and `cleanup_verified`.

### Verification of report and cleanup

Before handoff, verify both report integrity and complete process cleanup without relaxing scenario
or cleanup requirements:

- **Report integrity**:
  - Reopen `qa-full-sweep-report.json` and confirm `candidate.source_revision` matches the recorded
    Git revision. `candidate.id` is a separate digest of that revision, the tracked diff, and
    relevant untracked inputs; confirm result rows use that same candidate ID rather than comparing
    it directly with the Git revision hash.
  - Check `managed_assets`: `status` `resolved` lists each owner-managed manifest path under `.orbit/`
    with its SHA256 under `manifests`, skipping `.orbit/state` and `.orbit/tmp`; `status` `unavailable`
    names the `searched_root` and records no manifests. A sweep from a managed worktree or candidate
    clone is expected to report `unavailable`.
  - Check that all inventory scenarios are accounted for in `results[]` (78+ PASS, declared capability
    gaps recorded as NOT_RUN/BLOCKED).
  - Verify that `decision` is `INCOMPLETE` whenever required capability gaps (such as macOS on Linux or
    unprivileged user namespaces) remain; follow-up execution must not convert genuine host gaps to PASS.
  - If `evidence_updates` is present, confirm that each updated scenario names its exact command,
    log artifact, and reason.
  - Verify that every referenced log in `sweep-logs/` and `retained_evidence` exists under `.orbit/tmp/`
    and matches its recorded SHA256 digest.
- **Cleanup verification**:
  - Confirm `cleanup_verified` is true on all executed scenario rows and follow-up executions.
  - Check the report's `scratch_cleanup`: verify that `detached_workers` is empty, `unverified_commands`
    is empty, and `observation_complete` is true.
  - Confirm no candidate binary, Node process, Chromium instance, or Cargo build process owned by
    this sweep remains, using the supervisor's process records and the attempt's process group and
    scratch roots. Unrelated processes on a shared host are not sweep leftovers.
  - Scratch roots from earlier interrupted attempts (e.g. `.orbit/tmp/orbit-qa-full-*`) remain ignored
    under `.orbit/tmp/` as audit evidence; verify they hold no live processes.
  - Never execute destructive cleanup (such as raw `rm -rf` on workspace paths or untracked directories);
    rely on the harness supervisor's process-group settlement and isolated scratch roots.

## Executed cases and retained evidence

A source-bound `--run-commands` sweep first compiles and lists every exact Rust
selection. `--check --check-cargo-selections` runs the same inventory guard
without executing behavior. The review-evidence fulfilment fixture compiles only
on Linux; other hosts retain that selection as `NOT_RUN` and require matching
Linux execution rather than treating the absent native case as stale. A zero selection or absent required case fails the
guard before sign-off. Discovery also fails if command output is incomplete or
worker cleanup is unverified; in the latter case its scratch directory is
retained and named in the diagnostic. Listing does not earn the scenario's assertions.

`required_tests` names current executable cases. For consolidated fixtures,
`required_rows` preserves the original behavioral row names: the fixture emits
`qa-scenario-pass: <row>` only after that row's assertions return, and isolated
child fixtures forward those records to the public command output. The sweep
requires both the wrapper's passing test and every required row completion;
an unrelated aggregate pass cannot substitute for them. A `retired_cases`
command is listed and executed the same way, as a second row of that scenario
with no assertions of its own. Commands retain
successful output with `--show-output`. A `SKIP:`, `DEFERRED:` or `skipping`
notice across built-in, command, Cargo, browser, website or imported execution
records the missing capability and keeps the raw output. An exit-zero command
whose evidence is otherwise valid stays `NOT_RUN`. A nonzero exit, a failing
outer suite, truncated output, or another validation failure stays `FAIL` and
still keeps those notices. Required `NOT_RUN` or `FAIL` coverage makes sign-off
`INCOMPLETE`.

The browser scenario `ux-measurement-browser` runs
`node --test --test-reporter=tap` over the four existing UX measurement
regression files (`scripts/ux-rules/tests/text-occlusion.test.mjs`,
`text-overflow.test.mjs`, `undersized-text.test.mjs` and
`aligned-starts-browser.test.mjs`). It is an ordinary reporting scenario in
this sweep: it adds no required status check, merge gate or human-only step.
The runner passes the verified kit to the Node child through
`PLAYWRIGHT_MODULE`, `PLAYWRIGHT_BROWSERS_PATH` and the declared loader/font
inputs (`browser_env`), so the cases measure against real Chromium rather
than the stubbed `page.evaluate` contexts in the same files. Those mock cases
still run, but they are reporting-only: only the TAP cases named in the
scenario's `required_cases` are measurement evidence. The row retains
`executed_cases`, `skipped_cases`, `failed_cases` and `node_test_counts`
alongside the retained browser evidence directory. A skipped required case
(including a Chromium launch failure a test converts to a skip) stays
`NOT_RUN`; an absent or renamed required case, a failing case, a timeout or
a nonzero child stays `FAIL`; missing kit stays `NOT_RUN`. None of these
earns `PASS`. The named cases include the genuine-failure controls (for
example a displaced start or an opaque overlay still fails), the
byte-identical whole-line-scroll equivalence case, and the explicit
unavailable-geometry cases.

Rust execution evidence requires an outer libtest frame for each Cargo target
announcement, complete named result rows, and matching suite counts. Captured
`--show-output` diagnostics belong to an identified outer test and close at the
complete outer successes/failures table. A child summary inside that diagnostic
does not count as an executed target or override its parent's result. The raw
transcript remains intact for behavioral rows and capability notices. Unframed
or interleaved reports, absent targets, incomplete rows, and any failing outer
suite are refused, including a failure before a later successful target.
The native recorder records both requested and executed arguments, replacing
`--nocapture` with `--show-output` to preserve diagnostics in owned blocks.
Prefixes such as `sandbox-exec -p '<profile>'` or `./scripts/build-budget.py --`
are preserved. The recorder inserts or uses the libtest `--` separator after
`cargo test` and its Cargo arguments, independently of any prefix delimiter;
other existing libtest arguments remain intact. For example:

```bash
python3 scripts/qa/test-qa-full-sweep.py \
  --native-execution-dir .orbit/tmp/qa-native \
  --record-native-command ./scripts/build-budget.py -- \
  cargo test -p orbit-common --test common --locked
```

Fixture forwarders that bypass libtest capture frame their complete child stdout
with `qa-child-output-begin/end: <owner>` under one stdout lock. Every frame must
close and its owner must appear as a passing outer case. The child bytes remain
in the transcript, and genuine notices still invalidate coverage.
With one libtest thread, the begin marker may follow `test <owner> ... ` on
the same line. The parser retains that pending case prefix across its child
frames and requires the matching outer result after the final frame closes.
The public regression compiles a miniature libtest executable and records its
actual one-thread and two-thread output, including genuine outer failures.
The public recorder/import regression replays the retained hosted `test_env`
transcript, including its intentional failed-child control, alongside contrasting
outer failures. This parser check does not establish native release readiness;
the committed candidate still needs fresh hosted execution and independent review.

The apply-probe negative control injects a refusal without probing Seatbelt.
Its parent asserts the exact named optional skip and strict required failure,
then excludes only that simulated notice from child-output forwarding. Real
child skips and deferrals still reach the command output and invalidate coverage;
the sweep classifier has no exception for test names or injected refusal text.

Unresolved `coverage_gaps` still block their scenario. A passing suite cannot
earn sign-off while a retired identity has no verified equivalent, and the
scenario's original assertions stay intact. A scenario may instead record
`retired_cases`. Each entry names the retired identity, the observable
guarantee, and a disposition of `verified-equivalent` or `standards-excluded`.
The harness accepts it only when every named test or row is one the sweep
actually runs. The same identity cannot be both a gap and a disposition.
`standards-excluded` is only for a contract AGENTS.md forbids pinning, such as
prose or a policy asset, and the reason must cite AGENTS.md. It still names
the surviving behavioral selections. A disposition command is a separate
`cargo test` with `--test` or `--lib`, and it must not filter on the retired
identity. Entries naming `command_tests` or `command_rows` require a valid
executable `command`; dispositions without a separate command may only
reference `required_tests` or `required_rows` selected by the primary scenario.
Its result is another row of the same scenario. A failure, a missing
name, or a `SKIP:`, `DEFERRED:`, or `skipping` notice fails that scenario.
Bubblewrap and other sandbox deferrals on an otherwise successful command stay
`NOT_RUN`. A failed command that also prints a deferral stays `FAIL`, with the
notice retained. A macOS-only capability stays `NOT_RUN` in this harness, and
Linux evidence never verifies macOS.

`mcp_task_eligible_is_advertised_read_only_and_answers_over_stdio` is a row of
`mcp_roundtrip::task_projection_search_and_audit`. Over stdio, tools/list
advertises `orbit_task_eligible` as read-only with status, path, limit, and
explain; a proposed task with no context is returned under `explain`; and
`status: review` or an unknown filter is `invalid_input`. Lock overlap stays
on the CLI eligibility test and is not this row.

The pending breaking-switch contract is split across two current boundaries.
`a_breaking_upgrade_refuses_ordinary_joins_until_live_participants_yield` in
`orbit-common` refuses an old-generation join until the live participant drops
its guard. `a_replaced_mcp_server_defers_handover_until_a_large_partial_request_completes`
waits for an in-flight MCP request before binary handover. Together they are
the verified equivalent. They do not re-prove a live drain worker recording
`upgrade_quiesce`, an idle dashboard exit, or `mcp serve` exiting for a
generation switch. Clock resume of an already recorded interruption is
`upgrade_resume` and is not selected by this scenario.

The shipped final-recovery activity document pin stays retired. AGENTS.md
forbids prose-matching and policy-asset tests, which is why ORB-15844 removed
the schema and instruction assertions. Authority remains on the runtime rows
that enforce the shipped disallow list, and crew routing remains on the
workflow resume input `crew_config_key` of `workflow.final_recovery_crews`.

Browser producers receive a unique run directory and a separate directory per
scenario. Each row retains its candidate-bound `harness-result.json`, screenshots,
and producer results there. Earlier runs and scenarios are never overwritten.
Before the report's final decision, the sweep reopens every retained reference
and verifies its path and hash; a missing or changed byte fails that row.
`python3 scripts/qa/test-qa-full-sweep.py --self-test` exercises the public sweep
entrypoint with deterministic producers, including a later producer that
corrupts or removes an earlier log. These checks use generated command output,
not source-text matching.

## Capability-bound legs

The inventory is the checklist. Local commands may run automatically; browser,
provider, macOS, Linux-only runtime, and website-build legs require explicit operator capability.
Each must retain its exact command, output/log reference, and PASS, FAIL,
BLOCKED, or NOT_RUN outcome in the attached report. Provider execution must be
bounded in advance and may not recursively dispatch agents or jobs from the
sweep. Browser setup uses the host kit when available and the documented
disposable Playwright recipe otherwise; an
unavailable browser is NOT_RUN, not a clean dashboard result.

On macOS, the harness probes nested Seatbelt application before running
`definition-policy-boundary`, and protected fixture writes before
`distributed-drain-owner-roundtrip` and `workflow-process-boundary`. The
write probe uses synthetic environment and `.orbit` files under the same
disposable `TMPDIR` as the Cargo fixtures. A nested `sandbox_apply` EPERM or
a protected-write EPERM/EACCES makes the affected scenario `NOT_RUN`, with
no earned assertions. Each row retains `capability_probe` (exact command,
exit status, stdout and stderr), and the report lists it in `capability_gaps`.
These gaps keep the release decision `INCOMPLETE`; they never count as PASS.
Probe failures other than the recognized permission refusals, including
timeouts, truncated output or unverified cleanup, stay FAIL. If the probe
passes, an EPERM from the scenario itself also stays FAIL: the harness never
reclassifies scenario failures by matching permission-error text. Non-macOS
execution and the inventory's capability keys are unchanged.

The local `npm-package` row runs
`./scripts/release/smoke-npm-install.sh --local-package-check` from the candidate root.
It checks the Cargo workspace, npm, server and registry-package versions and
identities, then runs `npm pack ./npm --ignore-scripts --offline --json
--pack-destination <candidate>/.orbit/tmp/npm-package-<unique>`.
Lifecycle scripts are disabled, so this builds the proxy archive without
downloading a release binary or publishing. It inspects the actual tarball for
`package.json`, `bin/orbit.js`, the packaged installer at
`./scripts/install-binary.js` inside the tarball (source:
`npm/scripts/install-binary.js` in the checkout),
`release-signing.pub`, `README.md`, and `LICENSE`, checking nonempty files,
candidate contents, identity and the npm-reported file inventory.
The JSON output retains the pack command/output, input hashes, versions, packed
file hashes and archive hash/path. The harness rechecks that evidence against
the candidate before earning either npm assertion; retain and attach the
tarball named by `results[].retained_evidence` alongside the sweep report.
Malformed metadata, version drift or missing/excluded runtime files fail the
row. `python3 scripts/qa/test-qa-full-sweep.py --self-test` exercises these isolated
controls with real local packs. The older `--dry-run-version-assertion` only
tests a narrow version predicate and cannot earn candidate packaging assertions.
The no-argument smoke still exercises the published npm install chain and is
reserved for the existing post-release workflow.

Website deployment and npm publication are user-owned post-release handoffs.
The pre-release sweep validates source builds, packaging, installers, and
dry-run/version contracts but never deploys or publishes. Live website/npm
freshness is reported as `PENDING` and is deliberately excluded from the
pre-release decision, so it cannot create a version/tag cycle. Linux evidence
does not verify the required macOS leg. Post-merge hosted execution and
exact-commit artifact import remain explicit operator verification; a
pre-merge run for an earlier commit is stale by design.

## Sign-off decision and findings

`PASS` is allowed only when every required inventory scenario supplies its
complete, exact assertion set for one candidate. An exit-zero command with
empty or wrong structured output, missing assertions, duplicate mixed-candidate
evidence, a declared capability gap, or any required FAIL, BLOCKED, or NOT_RUN
makes the decision `INCOMPLETE`. Cargo test scenarios also require completed
test-suite summaries with at least one passing test; a renamed filter that
selects zero tests cannot earn the scenario's assertions. The report retains
passing, failing, ignored, and suite counts for these checks.
Reviewed scenarios can declare `required_tests`: each named behavioral case
must appear as passing in the Rust harness output. An unrelated passing test,
or a required case that was skipped, renamed, or filtered out, cannot satisfy
that scenario. The report retains the observed passing case names. Suite and
surface mappings identify the selected boundary checks; they do not establish
that every workflow asset or every subcommand has been executed.
All Cargo rows require named behavioral cases and an explicit `--test` target
or `--lib`. The inventory guard checks targets through `cargo metadata`
without compiling. To compile and list each exact selection, retaining its
selected names without claiming execution, run:

```bash
python3 scripts/qa/test-qa-full-sweep.py --check --check-cargo-selections
```

That listing includes each `retired_cases` command. A zero selection or a
missing `command_tests` name fails the guard the same way a scenario selection
does. Listing still does not earn the scenario's assertions.

The consolidated CLI targets are `mcp`, `output`, `process`, `task`, `tool`,
and `workspace`; core runtime and fake-provider cases use `runtime` and
`provider`. MCP case names start with `mcp_roundtrip::`, including nested
`desktop::`, `transport_operations::`, and `internal_drain::` cases. HTTP
boundary checks run in `orbit-web --test http_api`, and workflow boundary
checks run in `orbit-engine --test engine`. Keep filters and `required_tests`
module-qualified, especially when using `--exact`.

A retired case without equivalent admitted boundary coverage stays in the
inventory as `kind: coverage-gap` with a concrete `coverage_gap` explanation
and its original assertions. That scenario has no executable command or passing
cases. A non-empty `coverage_gaps` map on a scenario that still has a command
is the same sign-off failure: the harness emits `BLOCKED` and clears the
scenario's assertions. Unrelated PASS evidence cannot earn release sign-off.
A `retired_cases` disposition does not weaken that rule. Browser page
navigation does not replace HTTP contracts.

`task-list-pagination` runs `cargo test -p orbit-web --test http_api pagination::
-- --nocapture`. Its two required cases exercise both `/api/tasks` and
`/api/tasks/all` through a real server in isolated child processes:

- `pagination::filtered_pages_reach_every_match_and_continue_stably_on_both_endpoints`
  traverses multiple pages with combined status, tag, type, and search filters,
  verifies exhaustive ordered results without duplicates across interleaved
  workspaces, replays continuations, and confirms a newer matching insert does
  not shift an existing continuation but appears on a fresh traversal.
- `pagination::invalid_filter_workspace_and_endpoint_cursors_are_refused_without_state_changes`
  verifies malformed and oversized cursors, changed filters or page size,
  another workspace, the other endpoint, and a different aggregate workspace
  set are refused with a structured HTTP client error. Refusals preserve task
  records, history, comments, artifacts, and valid continuations.

The row retains `pagination-reaches-every-match`, `invalid-cursor-refused`, and
`cross-workspace-cursor-refused`; only passing named cases on the matching
candidate earn those assertions.

The command harness requires a POSIX host. It drains stdout and stderr while
retaining at most one MiB per stream and marks truncated output. A disposable
supervisor owns each command's process group. On Linux it is a child
subreaper, so a worker that starts its own session stays in the supervisor's
tree. macOS has no subreaper: such a worker is reparented to PID 1, so the
supervisor and the harness find it by a working directory under the command's
private temp root, read through `/proc` or libproc. After the command leaves,
the supervisor records that worker's process id, process group, working
directory and command line, and waits until the process has exited before
publishing the command result. Timeout, normal completion, owner loss and
unwind all wait for that exit. Individual worker signals are identity-bound:
on Linux both the supervisor and the harness open a pidfd for the observed
incarnation, re-verify its start time, and signal only through that pidfd,
never by numeric pid, so a process that exits and is replaced cannot be
signalled in its place. There is no identity-bound handle in this harness
on macOS or without pidfd support, so no numeric fallback is used there: a
found worker stays recorded as not exited and cleanup stays unverified.
The process self-test (`process_self_test`, reached from `--check` and
`--self-test`) asserts that contract on both hosts: a replaced identity is
left unsignalled, an unchanged Linux identity is signalled only through the
pidfd, and a non-Linux host, including macOS, records the identity signal as
unsupported and sends nothing. The same audit covers the direct harness, the
embedded supervisor, and the detached-worker settlement that follows.
`--check --static` skips those fixtures. The macOS workflow's
`--record-native-command` lane does not run this self-test; macOS workers
reach it through `make ci-fast` when script inputs change. A
host with neither a subreaper nor a working-directory source cannot find a
detached worker, so the run reports
`cleanup_verified` false with `detached worker cleanup NOT_RUN` in its output,
and the report's `scratch_cleanup.warning` says the same. On macOS a worker
whose working directory is outside that root is not found. The report records
whether cleanup was verified. Verification requires a complete, readable supervisor
record with explicit descendant counts and worker exit observations. A missing,
malformed or unfinished record leaves descendant facts `null` and cleanup unverified,
even when the group sweep succeeds and a working-directory scan finds no workers.
Process observation is three-valued: a process is alive, gone, or unknown. A
process listing, identity read or working-directory read the host denies or
cannot parse is unknown, never gone. The supervisor record and the settlement
both carry `observation_complete` and `observation_errors`. An incomplete
observation, whether the first scan was denied or visibility was lost after a
worker was found, signals nothing it could not identify. It keeps a known worker
recorded as not exited, adds `observation incomplete` to the command's stderr,
leaves cleanup unverified and retains the root. `scratch_cleanup.observation_complete`
and its warning record the reason. The `dashboard-api-boundary` builtin runs its
`web serve` probe under the same supervisor. The server, its pipes and its
descendants share that wait and sweep, so a descendant holding an output pipe
cannot stall the sweep. A refused teardown fails the row with unverified
cleanup, and the health, workspace and task assertions still apply. Each is judged
alone: `/healthz` must answer 200 with the body `ok`, one `/api/workspaces` row's
`root` must be the bound checkout, and a `/api/tasks` `items` row must carry the
persisted task ID. An identifier in any other field earns nothing.
The bounded result reader allows the supervisor's command wait, ten-second TERM
window and five-second KILL grace, plus time to publish its record; it also bounds
partial-record reads. A refused group signal or expired reap deadline fails
with an explicit unverified cleanup outcome; timeout and lost-supervisor
outcomes also fail. The harness scratch directory is removed only after every
command the sweep ran under that root has verified cleanup and a final
working-directory scan confirms its known workers have exited. That includes
commands that never become a result row: the browser preflight, sandbox capability
probes, the built candidate's `--version`, website preparation, builtin setup and
cargo inventory listings. Unknown cleanup retains the root and evidence, named by
`scratch_cleanup.root` and `scratch_cleanup.retained`; `scratch_cleanup.unverified_commands`
lists each such command with its argv, exit code and stderr. Retention is a
warning and does not change `decision` by itself: a scenario row whose own command
has unverified cleanup still fails.
Removal still ignores ordinary cleanup errors, so a late fixture write during
removal cannot lose the report. Leftover paths and any detached worker that
is still alive are recorded on the report's `scratch_cleanup` field
(`detached_workers`); a survivor is a warning rather than a clean cleanup.
`python3 scripts/qa/test-qa-full-sweep.py
--self-test` exercises those fail-closed rules. Logs and the JSON report are
task artifacts, not a parallel results store.
Before task handoff, report `make ci-fast`, `make ci-test-affected`,
`make ci-lint`, and `make goldens` as passed, failed, or not run with reasons.
`make ci-fast` runs no Rust tests; the affected-test gate covers complete
test targets of changed crates and their workspace dependents
([validation and CI](../development/validation-and-ci.md#validation-and-ci)). Full `make ci`
runs on PRs.

For a subcommand grammar audit, run
`python3 scripts/qa/test-qa-full-sweep.py --orbit-bin target/debug/orbit --list-cli-paths`.
This traverses executable help in a disposable environment and returns command
paths. Its output explicitly records `behavioral_coverage: false`: reaching help
does not verify command execution, persistence, errors, or every argument.

For direct command-path evidence from the disposable task administration and
run observation fixtures, run
`ORBIT_QA_TRACE_CLI=1 cargo test -p orbit-cli --test task --test process -- task_admin_cli:: run_observation:: --nocapture`.
After a successful JSON command completes, these fixtures emit a `QA_CLI`
record containing its argv, exit code, and named test. Compare those records
with the passing harness cases. Help-only paths and source references inside
other tests remain separate evidence; a passing suite alone does not prove
every discovered path.

For a failure, search open and closed `ws_orbit` tasks using the scenario ID,
exact error, and boundary. Reuse an open task only when its reproducer covers
the same defect. Reassess closed repairs against the current revision. File a
new `qa-full-sweep` task only for a non-duplicate, including the command,
environment, expected and observed result, source revision, and evidence
artifact. Map every finding to its owning task in the report. The sweep stops
there: repairs, nested dispatch, tags, releases, npm publication, and website
deployment are outside its leaf mandate.

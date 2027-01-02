---
id: RB-14-qa-full-sweep
type: runbook
summary: Mint, execute, recover, and judge Orbit's workspace-local complete pre-release QA sign-off.
reader: "an operator or agent running or judging Orbit's full pre-release QA sweep"
question: "how do I mint, run, recover and judge Orbit's full pre-release QA sign-off?"
tags: [operations, qa, release, automation]
paths: [".orbit/auto_tasks/qa-full-sweep.yaml", "scripts/qa/qa-full-sweep*", "scripts/qa/test-qa-full-sweep.py", "scripts/qa/full_sweep/*", "crates/orbit-core/assets/auto_tasks/qa-full-sweep.yaml"]
related_features: [auto-tasks, activity-job, dashboard, task-publication]
related_artifacts: [ORB-12010, ORB-15327, ORB-25434, ORB-25557, F2026-11-348]
last_validated: 2026-12-04
created_date: 2026-09-10
---

# Run the Full Pre-Release QA Sweep

Inspect the full QA sweep definition to decide whether a pinned Orbit candidate passes every required pre-release scenario or stays `INCOMPLETE`. Run the sweep before cutting a release, or when a `qa-full-sweep` task sends you here; it complements the recent-change `qa-sweep`.

```bash
orbit auto-task show qa-full-sweep --format json
```

**On this page**

- [Mint and run the sweep](#mint-and-run-the-sweep)
- [Run browser, website and hosted macOS legs](#run-browser-website-and-hosted-macos-legs)
- [Recover from interrupted builds and stripped environments](#recover-from-interrupted-builds-and-stripped-environments)
- [Check executed cases and retained evidence](#check-executed-cases-and-retained-evidence)
- [Handle capability-bound legs](#handle-capability-bound-legs)
- [Judge sign-off, check supervision and file findings](#judge-sign-off-check-supervision-and-file-findings)
- [Use this sweep for release-readiness evidence](#use-this-sweep-for-release-readiness-evidence)
- [Tell the workspace-local sweep from the shipped default](#tell-the-workspace-local-sweep-from-the-shipped-default)
- [Related references](#related-references)

<a id="mint-and-run"></a>

## Mint and run the sweep

`qa-full-sweep` is an **auto-task** (a saved task template) that runs Orbit's workspace-local pre-release sign-off. Its enablement, schedule and **crew** (the named provider and model that run a task) are live owner settings. Read them with `orbit auto-task show qa-full-sweep` instead of assuming them from this page.

The rest of this procedure covers this workspace's owner-managed definition and QA **harness** (`scripts/qa/qa-full-sweep.sh` and `scripts/qa/test-qa-full-sweep.py`, which loads the modules in `scripts/qa/full_sweep/`). See [Tell the workspace-local sweep from the shipped default](#tell-the-workspace-local-sweep-from-the-shipped-default) for how it differs from Orbit's generic default.

### Mint one sweep task

Run these commands from the registered `ws_orbit` **owner checkout** (the repository root on the owning machine).

Do not enable the definition merely to perform a release check. Manual minting ignores `enabled`, the schedule and open-instance dedupe. `skip_if_open` prevents periodic duplicates if an operator later enables it.

1. Inspect the live owner definition:

   ```bash
   orbit auto-task show qa-full-sweep --format json
   ```

2. Mint one sweep task and record the returned task ID:

   ```bash
   orbit auto-task mint qa-full-sweep --json
   ```

3. Run the minted task through the normal authorized delivery workflow.

### Run the harness and attach the report

Run the harness from the repository root. Both `scripts/qa/qa-full-sweep.sh` and `scripts/qa/test-qa-full-sweep.py` default to `.orbit/tmp/qa-full-sweep/qa-full-sweep-report.json` and create its parent directory. Use `--output` to override that path, keep reports in ignored scratch storage, and attach them as **task artifacts** (files stored on a task record).

Replace `<TASK_ID>` with the minted sweep task ID:

1. Build the **candidate** (the Orbit executable compiled from this checkout) and run local inventory commands:

   ```bash
   ./scripts/qa/qa-full-sweep.sh --build-candidate \
     --output .orbit/tmp/qa-full-sweep/qa-full-sweep-report.json --run-commands
   ```

2. Attach the report to the task:

   ```bash
   orbit tool run orbit.task.artifact --input \
     '{"action":"put","id":"<TASK_ID>","source_path":".orbit/tmp/qa-full-sweep/qa-full-sweep-report.json","path":"qa-full-sweep-report.json","model":"codex"}'
   ```

### Stage retained evidence under `.orbit/tmp/`

Retained evidence must live inside the checkout under `.orbit/tmp/` (`$ORBIT_SCRATCH_DIR`) before `artifact put` runs. Do not stage into a tracked or untracked-visible path. Leftover copies outside `.orbit/`, or an untracked generated report, are delivery-boundary failures.

`orbit.task.artifact` action `put` is fail-closed. Its `source_path` must resolve beneath `workspace_root`, so ORB-11694 makes it refuse files still in `/tmp` and symlinks inside the workspace that resolve outside it. `.orbit/tmp/` is gitignored and stays out of `git status`.

1. Create the staging directory under `.orbit/tmp/`:

   ```bash
   stage_dir=.orbit/tmp/qa-full-sweep
   mkdir -p "$stage_dir/browser"
   ```

2. Attach each staged evidence file (this example attaches the browser result):

   ```bash
   # Attach each staged evidence file; this example attaches the browser result.
   orbit tool run orbit.task.artifact --input \
     '{"action":"put","id":"<TASK_ID>","source_path":".orbit/tmp/qa-full-sweep/browser/result.json","path":"browser/result.json","model":"codex"}'
   ```

If a file hash manifest represents retained evidence instead of individual files, stage and attach that manifest by the same sequence.

### How `--build-candidate` proves source identity

`--build-candidate` compiles Orbit from the checkout into a disposable target directory. Before building, the harness snapshots `HEAD`, the tracked diff and untracked inputs. It verifies that identity is unchanged after every local scenario and binds every result to the resulting `candidate_id`.

The harness identifies each untracked entry the way Git records a deliverable: its path, entry kind and mode (`100644`, `100755` or `120000`), and its bytes. For a symlink, it hashes the link text without following it, which covers dangling links.

Any change to those inputs between producers fails source stability. Declared report and browser-evidence outputs are excluded. Supplying an installed binary without build attestation intentionally makes provenance `FAIL`, even when `--version` exits zero.

The harness constructs a clean child environment, a disposable Orbit root and disposable Git repositories for mutations. Built-in scenarios run only after source-build provenance passes. A failed build or unavailable executable still writes the report, retains failed command evidence and leaves built-in scenarios `NOT_RUN`.

Disposable `orbit init` calls pass `--skip-host-prerequisites`, so they never install packages, change security policy or require a supported Linux distribution. Built-in scenarios do not exercise native sandbox dispatch, which stays fail-closed until `orbit doctor providers` reports it ready.

If a disposable `init` or another prerequisite fails, the report keeps that `FAIL`. It marks every scenario it blocked `NOT_RUN` with the reason in `stderr`.

If a candidate-written file that a built-in snapshots (workspace config, machine identity, workspace registry or migration-root config) is missing or unreadable after its command exits zero, the report keeps one `FAIL` row for that scenario that names the file. The negative control that compares against it cannot pass, and later built-ins still run.

## Run browser, website and hosted macOS legs

A complete sweep adds the browser leg, the isolated website build and any hosted macOS evidence for the same pinned commit.

### Run the browser leg with the host kit

Prefer the prepared host **browser kit** (the host-level Playwright and Chromium install built by `orbit config browser-kit`). Orbit hands a worker `ORBIT_BROWSER_KIT_ENV` once `orbit config browser-kit install` or `verify` has passed on the host.

Source `ORBIT_BROWSER_KIT_ENV` when set, then pass its module, browser directory and optional Linux loader and font inputs explicitly. macOS needs only the module and browsers. A loader search path may contain multiple colon-separated directories.

The harness forwards those declared inputs into its clean browser child environment. The report records the launched Chromium version, the capability probe and the declared paths. It retains screenshots and JSON results in the output-side evidence directory.

The worker sandbox permits reads of `~/.local/chromium-deps` on both Linux (`linux-bwrap`) and macOS (`sandbox-exec`). The plugin build sandbox is a separate boundary that this sweep does not use. See the [browser kit reference](../../crates/orbit-core/assets/skills/orbit-setup/references/browser-checks.md) for host preparation and sandbox checks.

Do not install into or modify the shared kit during a sweep. The generic default's brief tells workers never to run `orbit config browser-kit`.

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
  # Prepare the disposable kit first using RB-22-website-validation.md's rootless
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

### Use the disposable browser fallback

When the host kit is absent, keep the disposable install under `.orbit/tmp/`.

1. Follow [website validation](RB-22-website-validation.md#stage-playwright-and-chromium-without-root) to install Playwright and Chromium and unpack missing Linux libraries without root.
2. Pass the staged paths into the harness:

   ```bash
   ./scripts/qa/qa-full-sweep.sh --build-candidate --run-commands \
     --output .orbit/tmp/qa-full-sweep/qa-full-sweep-report.json \
     --playwright-module .orbit/tmp/orbit-browser-check/playwright/node_modules/playwright/index.mjs \
     --playwright-browsers-path .orbit/tmp/orbit-browser-check/playwright/browsers \
     --browser-ld-library-path .orbit/tmp/orbit-browser-check/libs/usr/lib/x86_64-linux-gnu \
     --browser-evidence-dir .orbit/tmp/qa-full-sweep/browser
   ```

3. Attach both the JSON report and its retained evidence directory (or its file hash manifest in `results[].retained_evidence`) to the task.

If any prepared path is absent or Chromium cannot launch, the browser scenario stays `NOT_RUN` rather than passing. Retain its capability probe in the report for operator-owned post-merge verification.

### Run the website build leg

Include `--website-build` for a complete sweep. It never deploys. It prepares dependencies and builds through the [isolated build-only procedure](RB-22-website-validation.md#isolated-build-only-sweep) in a scratch copy of the candidate website and imported changelog. It uses the worker's Node/npm toolchain and a private npm cache, leaving candidate dependencies and generated files untouched.

The website row's `preparation` attributes `npm ci` on its own: start time, duration, the 1800-second hard timeout, `timed_out`, exit code and outcome. It records capability notices, the last lines of stdout and stderr, and the build working directory. It also records npm debug log progress: when that log last changed and how long it was idle at exit.

The harness redacts URLs (including userinfo and query strings), IP addresses and credential-bearing lines before building any report field. That includes capability notices and cleanup diagnostics of an unverified install. Raw install output is never retained.

A failed install or build is `FAIL`. Omitting `--website-build` leaves the row `NOT_RUN`.

### Combine hosted macOS evidence

Combine hosted evidence with `--platform-evidence <report.json>`. Import rules depend on the file format:

| Input file | Required match | How the harness treats it |
|---|---|---|
| Schema-version 2 full-sweep report | Exact `candidate_id`, inventory command, assertions and retained browser hashes. | Re-importable; ignores bookkeeping rows, skips declared local scenarios, rejects unknown behavioral scenarios. |
| Hosted `macos-platform-evidence-<run>-<attempt>` | Clean checkout of the exact commit, command, assertions, Actions producer and source hashes. | Records a `NOT_RUN` `native-certificate-claim`; never credits it by itself. |

For browser rows in a schema-version 2 report, the harness expands only `{playwright_module}` and `{evidence_dir}` from the report's browser module and retained evidence directory. All other arguments and assertions must match exactly, and every retained file must exist with its recorded hash.

The macOS workflow uploads `macos-platform-evidence-<run>-<attempt>` after all required tests pass. It records the physical checkout commit, exact required command, assertion set, workflow/run identity, and hashes of the workflow, checker, inventory and importer. Stale revisions, dirty candidates, wrong commands, missing assertions, failed or unrun outcomes, missing GitHub Actions producer fields and changed source hashes are rejected.

Those checks verify content only: producer fields, transcripts and source hashes are writable by whoever created the file, and a hash proves content, not origin. The sweep therefore leaves the row `NOT_RUN` with no assertions as a `native-certificate-claim`. It retains the certificate, `certificate_assertions` and `native_certificate_sha256`, keeping `decision` `INCOMPLETE` on that row alone.

Re-importing a schema-version 2 report keeps the claim and its original digest. A macOS `PASS` row without a certificate is refused.

Each required workflow Cargo command runs through `--record-native-command`, retaining executed arguments, checkout revision, exit status and complete output under `.orbit/tmp/macos-native-execution/`. A timeout, lost supervisor result or unverified cleanup keeps `FAIL` with a null exit status and returns shell status 1; numeric statuses return unchanged.

Built-in negative controls also require a completed nonzero status. A timeout, lost result or unverified cleanup stays `FAIL` with no refusal assertions. A completed refusal earns assertions only after its extra checks (such as unchanged configuration bytes) succeed.

Both emitter and importer require all exact workflow commands, nonzero completed test counts, and no skip or deferral notices. The `run_observation::` command must also record a pass marker for both script-step cancellation rows (`NATIVE_REQUIRED_ROWS` in `scripts/qa/full_sweep/native_evidence.py`), because a row that could not run only prints a `test-note:`. Older listing-only artifacts lack that execution record and must be regenerated. This lets the hosted runner contribute real macOS checks without treating Linux as macOS or needing a manual Mac.

#### Download and import the hosted macOS artifact

No push starts the Mac checks, so a landed commit has no `macOS Platform` run until somebody [starts one](../development/hosted-ci.md#get-a-completed-result-for-a-chosen-agent-main-sha) on it.

1. Select the successful hosted `macOS Platform` run for the landed commit.
2. Download the evidence artifact through authenticated GitHub Actions (that download is the authentication; the file itself carries none):

   ```bash
   gh run download <run-id> --name macos-platform-evidence-<run>-<attempt>
   ```

3. From a clean checkout of that exact commit, import it into the sweep:

   ```bash
   ./scripts/qa/qa-full-sweep.sh --build-candidate --run-commands \
     --platform-evidence /absolute/path/to/macos-platform-evidence.json \
     --output .orbit/tmp/qa-full-sweep/qa-full-sweep-report.json
   ```

4. For release-readiness credit, attach the downloaded file unmodified with `orbit task artifact put` from a bare operator shell (not inside an agent run), or let Orbit's own machinery write it.

The readiness adapter credits the claim only when the readiness task holds an artifact matching `native_certificate_sha256` with a trusted writer class, listed in the task's evidence manifest. A certificate an agent attached, or any other bytes, earns nothing.

#### How `check-ci-macos.sh` emits and validates

The workflow builds the bounded report with:

```bash
./scripts/ci/check-ci-macos.sh --evidence-output macos-platform-evidence.json
```

That emission mode deliberately refuses non-Darwin and non-GitHub-Actions environments. Ordinary `./scripts/ci/check-ci-macos.sh` remains the inventory contract and runs locally to validate workflow paths and test filters.

On every OS, including Darwin, listing stays inventory evidence. The row remains `NOT_RUN` until matching-candidate native execution is imported; OS identity and a `matched N tests` line never earn native assertions.

By default, the script lists each filter with `cargo test -p <crate>` to reuse the macOS job's per-crate builds. `ci-guardrails.sh` passes `--workspace-build` instead, so the Linux `ci` job lists from its nextest workspace build without recompiling crates under per-crate feature resolution.

<a id="interrupted-candidate-builds-and-verified-recovery"></a>

## Recover from interrupted builds and stripped environments

External signals or supervisor timeouts can terminate a foreground `--build-candidate` build before any scenario executes. Use this section to separate interruptions from scenario failures, run through the bounded recovery route, handle stripped browser environments and verify cleanup.

<a id="distinguishing-interrupted-builds-from-failed-scenarios"></a>

### Tell an interrupted build from a failed scenario

Compare the last completed phase and the retained evidence before filing any bug:

- **Interrupted attempt:** The supervisor result or log records a signal or timeout during compilation or initialization (for example, last phase `isolated cargo build, orbit-core compilation`). Shells often report SIGTERM as status 143; wait results may report signal 15. No scenario assertions ran before scenario execution began.
- **Interrupted report shapes:** The report may be absent if the harness died before finalization. If only the supervised build died by signal, the harness can emit a report with a failed build/provenance row and scenarios `NOT_RUN`. Neither an absent report nor a build failure proves a candidate defect.
- **Failed scenario:** Candidate build and source provenance passed, and the scenario ran under harness supervision. Its report row records the outcome and command evidence, with logs under `sweep-logs/`. If the whole harness died mid-scenario, use the last completed phase and command logs to confirm it ran.

When an interrupted build occurs:

1. Retain the attempt logs (for example `sweep-command.log` and `sweep-retry.log`) under `.orbit/tmp/` (`$ORBIT_SCRATCH_DIR`).
2. Record attempt metadata in a task artifact such as `interrupted-attempts.json`: exact command, `source_revision`, `candidate_id` (if available), process result (signal or exit status), `report_produced` and report path if present, last observed phase, and retained scratch directories under `.orbit/tmp/` (for example `.orbit/tmp/orbit-qa-full-<unique>`).
3. If the signal sender or trigger is not definitively known, record the cause as unknown or unconfirmed (for example `"Unconfirmed external SIGTERM; not evidence of a product defect"`). Never invent a cause, culprit daemon or bug finding.

A command-name search such as `pgrep -fa cargo` can find candidates, but a match alone does not prove ownership on a shared host. Never treat or terminate unrelated build processes as leftovers.

4. Inspect the post-exit process table for processes owned by this attempt using its process group, supervisor result and retained scratch roots.

<a id="bounded-permitted-foreground-route"></a>

### Run through `proc.spawn` and the build budget

When native shell foreground runs hit external signal termination, run the build and sweep through Orbit's `proc.spawn` tool (the built-in subprocess runner) admitted through the [build budget](./RB-02-build-budget.md).

`proc.spawn` accepts `timeout_ms`. Inside a managed activity, it clamps to the remaining wall-clock budget (`timeout_ceiling_ms`), up to 45 minutes (`2,700,000` ms). Set a timeout that covers a clean build and sweep (for example `timeout_ms: 1800000`, 30 minutes; typical runs take 600–700 seconds).

1. Write a runner script under `.orbit/tmp/` (for example `.orbit/tmp/qa-full-sweep/run-sweep-budgeted.sh`) that sets `PYTHONUNBUFFERED=1`, runs the budget-admitted command below, captures exit status and keeps output logs:

   ```bash
   scripts/build-budget.py -- ./scripts/qa/qa-full-sweep.sh --build-candidate \
     --run-commands --website-build \
     --output .orbit/tmp/qa-full-sweep/qa-full-sweep-report.json
   ```

2. Dispatch `proc.spawn` with `orbit tool run proc.spawn --input-file <file>` using structured JSON:

   ```json
   {
     "program": "bash",
     "args": [
       "/absolute/path/to/.orbit/tmp/qa-full-sweep/run-sweep-budgeted.sh"
     ],
     "timeout_ms": 1800000
   }
   ```

<a id="browser-kit-inputs-under-sanitized-process-execution"></a>

### Pass browser kit inputs under `proc.spawn`

`proc.spawn` starts children with a sanitized environment and does not inherit caller variables. `ORBIT_BROWSER_KIT_ENV`, `PLAYWRIGHT_MODULE`, `PLAYWRIGHT_BROWSERS_PATH` and `LD_LIBRARY_PATH` are stripped unless handled explicitly. Without browser kit arguments, `ux-measurement-browser` cannot find Chromium and reports `NOT_RUN`.

Use either of two permitted routes.

#### Route 1: Pass explicit arguments in the runner

Resolve the kit values before calling `proc.spawn`, then place them in the runner script or pass them as arguments and forward them to `qa-full-sweep.sh`. If the runner sources the kit file, pass the file path explicitly (for example as a script argument), because `proc.spawn` drops `ORBIT_BROWSER_KIT_ENV`:

- `--playwright-module "$PLAYWRIGHT_MODULE"`
- `--playwright-browsers-path "$PLAYWRIGHT_BROWSERS_PATH"`
- `--browser-ld-library-path "$LD_LIBRARY_PATH"` (on Linux)
- `--browser-fontconfig-file "$FONTCONFIG_FILE"` (if configured)
- `--browser-evidence-dir .orbit/tmp/qa-full-sweep/browser`

#### Route 2: Run a targeted browser follow-up

Use this only when the initial budgeted sweep ran with a sanitized environment and produced a complete report where `ux-measurement-browser` stayed `NOT_RUN` solely due to the missing kit environment.

1. Preserve the initial report as a task artifact (for example `qa-full-sweep-original.json.gz`).
2. Run a foreground follow-up script with the declared kit sourced:

   ```bash
   source "$ORBIT_BROWSER_KIT_ENV"
   python3 .orbit/tmp/qa-full-sweep/run-browser-inventory.py
   ```

3. Have the follow-up script import `scripts/qa/test-qa-full-sweep.py`, call `inspect_browser_capability()`, run the exact inventory command with `{playwright_module}` and `{evidence_dir}` expanded, and validate TAP output with `validate_node_test_evidence()`.
4. Verify candidate continuity (`candidate_source()['candidate_id'] == report['candidate']['id']`) and record `harness-result.json` plus file digests in `retained_evidence`.
5. Update `results[]` for `ux-measurement-browser`, update `browser` capability metadata and recalculate `decision` (`PASS` if full else `INCOMPLETE`).
6. Document the replacement in `evidence_updates` inside `qa-full-sweep-report.json`: scenario ID, exact follow-up command, reason, log artifact (`browser-inventory.log`), scratch root and `cleanup_verified`.

<a id="verification-of-report-and-cleanup"></a>

### Verify the report and cleanup before handoff

Verify both report integrity and process cleanup without relaxing scenario or cleanup rules.

#### Check report integrity

- **Candidate binding:** Reopen `qa-full-sweep-report.json` and confirm `candidate.source_revision` matches the Git revision. `candidate.id` is a separate digest of that revision, tracked diff and untracked inputs; confirm result rows share `candidate.id` instead of comparing it directly to the Git hash.
- **Managed assets:** Check `managed_assets`. `status` `resolved` lists each owner-managed manifest under `.orbit/` with its SHA256 in `manifests`, skipping `.orbit/state` and `.orbit/tmp`. `status` `unavailable` names `searched_root` with no manifests, which is expected in a managed worktree or candidate clone.
- **Scenario completeness:** Confirm every inventory scenario appears in `results[]` (78+ `PASS` on Linux, with declared capability gaps recorded as `NOT_RUN` or `BLOCKED`).
- **Honest decision:** Confirm `decision` stays `INCOMPLETE` whenever required capability gaps (such as macOS on Linux or unprivileged user namespaces) remain. Follow-up runs must never convert genuine host gaps to `PASS`.
- **Evidence updates and hashes:** If `evidence_updates` is present, confirm each entry names its exact command, log artifact and reason. Confirm every log in `sweep-logs/` and `retained_evidence` exists under `.orbit/tmp/` and matches its SHA256 digest.

#### Check process and scratch cleanup

Never execute destructive cleanup such as raw `rm -rf` on workspace paths or untracked directories. Rely on the harness supervisor's process-group settlement and isolated scratch roots.

1. Confirm `cleanup_verified` is `true` on every executed scenario row and follow-up run.
2. Check `scratch_cleanup`: `detached_workers` is empty, `unverified_commands` is empty and `observation_complete` is `true`.
3. Confirm no candidate binary, Node process, Chromium instance or Cargo build process owned by this sweep remains, using supervisor process records, process group and scratch roots. Unrelated processes on a shared host are not leftovers.
4. Leave scratch roots from earlier interrupted attempts (for example `.orbit/tmp/orbit-qa-full-*`) ignored under `.orbit/tmp/` as audit evidence, and confirm they hold no live processes.

<a id="executed-cases-and-retained-evidence"></a>

## Check executed cases and retained evidence

Before running behavior, a source-bound `--run-commands` sweep compiles and lists every exact Rust selection. `--check --check-cargo-selections` runs the same inventory guard without running tests.

The `review-evidence-fulfilment` fixture compiles only on Linux. Other hosts retain that selection as `NOT_RUN` and require matching Linux execution rather than marking it stale.

A zero selection or absent required case fails the guard before sign-off. Discovery also fails on incomplete command output or unverified worker cleanup; in the latter case the scratch directory is retained and named in the diagnostic. Listing never earns assertions.

### Required tests, consolidated rows and notices

`required_tests` names current executable cases. For consolidated fixtures, `required_rows` preserves the original behavioral row names. The fixture emits `qa-scenario-pass: <row>` only after its assertions return, and isolated child fixtures forward those records to public output.

The sweep requires both the wrapper's passing test and every required row completion; an unrelated aggregate pass cannot substitute. A `retired_cases` command is listed and executed the same way as a second row of that scenario with no assertions of its own. Commands retain successful output with `--show-output`.

A `SKIP:`, `DEFERRED:` or `skipping` notice across built-in, command, Cargo, browser, website or imported execution records the missing capability and keeps raw output:

| Execution result | Outcome | Effect on sign-off |
|---|---|---|
| Exit zero with valid evidence and a notice | `NOT_RUN` | Required `NOT_RUN` makes sign-off `INCOMPLETE`. |
| Nonzero exit, failing outer suite, truncated output or validation error | `FAIL` (notices kept) | Required `FAIL` makes sign-off `INCOMPLETE`. |
| Bubblewrap or sandbox deferral on an otherwise passing command | `NOT_RUN` | Required `NOT_RUN` makes sign-off `INCOMPLETE`. |

### Browser measurement scenario (`ux-measurement-browser`)

`ux-measurement-browser` runs `node --test --test-reporter=tap` over four UX measurement regression files: `scripts/ux-rules/tests/text-occlusion.test.mjs`, `text-overflow.test.mjs`, `undersized-text.test.mjs` and `aligned-starts-browser.test.mjs`. It is an ordinary reporting scenario and adds no required status check, merge gate or human-only step.

The runner passes the verified kit to Node via `PLAYWRIGHT_MODULE`, `PLAYWRIGHT_BROWSERS_PATH` and declared loader/font inputs (`browser_env`), so cases run against real Chromium instead of stubbed `page.evaluate` contexts in those files. Mock cases still run as reporting-only; only TAP cases named in `required_cases` count as measurement evidence.

The row retains `executed_cases`, `skipped_cases`, `failed_cases` and `node_test_counts` beside the browser evidence directory. Named cases cover genuine-failure controls (for example a displaced start or opaque overlay still fails), byte-identical whole-line-scroll equivalence and explicit unavailable-geometry cases.

| Condition | Row outcome | Earns `PASS`? |
|---|---|---|
| Host or disposable browser kit missing | `NOT_RUN` | No |
| Skipped required case (including a launch failure converted to skip) | `NOT_RUN` | No |
| Absent or renamed required case, failing case, timeout or nonzero child | `FAIL` | No |

### Rust libtest framing and `--record-native-command`

Rust execution evidence requires an outer libtest frame for each Cargo target announcement, complete named result rows and matching suite counts. Captured `--show-output` diagnostics belong to an identified outer test and close at the outer successes/failures table.

A child summary inside `--show-output` never counts as an executed target or overrides its parent's result. The raw transcript stays intact for behavioral rows and capability notices. Unframed or interleaved output, absent targets, incomplete rows and any failing outer suite are refused, including a failure before a later passing target.

The native recorder logs both requested and executed arguments. It replaces `--nocapture` with `--show-output` to keep diagnostics in owned blocks. It preserves prefixes such as `sandbox-exec -p '<profile>'` or `./scripts/build-budget.py --`. It inserts or reuses the libtest `--` separator after `cargo test` and its Cargo arguments independently of prefix delimiters, keeping other libtest arguments intact:

```bash
python3 scripts/qa/test-qa-full-sweep.py \
  --native-execution-dir .orbit/tmp/qa-native \
  --record-native-command ./scripts/build-budget.py -- \
  cargo test -p orbit-common --test common --locked
```

Fixture forwarders that bypass libtest capture frame their complete child stdout with `qa-child-output-begin/end: <owner>` under one stdout lock. Every frame must close and its owner must appear as a passing outer case. Child bytes remain in the transcript and genuine notices still invalidate coverage.

With one libtest thread, the begin marker may follow `test <owner> ... ` on the same line. The parser retains that pending case prefix across child frames and requires the matching outer result after the final frame closes.

The public regression compiles a miniature libtest executable and records its one-thread and two-thread output, including genuine outer failures. The recorder/import regression replays the retained hosted `test_env` transcript (including its intentional failed-child control) beside contrasting outer failures. That parser check does not prove native release readiness; the committed candidate still needs fresh hosted execution and independent review.

The apply-probe negative control injects a refusal without probing Seatbelt. Its parent asserts the exact named optional skip and strict required failure, then excludes only that simulated notice from child-output forwarding. Real child skips and deferrals still reach output and invalidate coverage; the classifier has no exception for test names or injected refusal text.

### Coverage gaps and `retired_cases` dispositions

Unresolved `coverage_gaps` still block their scenario. A passing suite cannot earn sign-off while a retired identity has no verified equivalent, and original assertions stay intact.

A scenario may instead declare `retired_cases`, naming each retired identity, observable guarantee and disposition (`verified-equivalent` or `standards-excluded`):

- Every named test or row must actually run in the sweep. One identity cannot be both a gap and a disposition.
- `standards-excluded` applies only to contracts `AGENTS.md` forbids pinning (such as prose or a policy asset), must cite `AGENTS.md` and still names surviving behavioral selections.
- A disposition command must be a separate `cargo test` with `--test` or `--lib` and must not filter on the retired identity.
- Entries naming `command_tests` or `command_rows` require a valid executable `command`. Entries without a separate command may reference only `required_tests` or `required_rows` selected by the primary scenario.
- Its result appears as another row of the same scenario. A failure, missing name, or `SKIP:`, `DEFERRED:` or `skipping` notice fails that scenario. Sandbox deferrals on an otherwise passing command stay `NOT_RUN`; a failed command that also prints a deferral stays `FAIL` with the notice retained.
- A macOS-only capability stays `NOT_RUN` in this harness, and Linux evidence never verifies macOS.

#### `mcp_task_eligible` retired row

`mcp_task_eligible_is_advertised_read_only_and_answers_over_stdio` runs as a row of `mcp_roundtrip::task_projection_search_and_audit`. Over stdio, `tools/list` advertises `orbit_task_eligible` as read-only with `status`, `path`, `limit` and `explain`. A proposed task with no context returns under `explain`, and `status: review` or an unknown filter returns `invalid_input`. Lock overlap stays on the CLI eligibility test.

#### Pending breaking-switch retired case

The pending breaking-switch contract splits across two boundaries. `a_breaking_upgrade_refuses_ordinary_joins_until_live_participants_yield` in `orbit-common` refuses an old-generation join until the live participant drops its guard. `a_replaced_mcp_server_defers_handover_until_a_large_partial_request_completes` waits for an in-flight MCP request before binary handover.

Together they form the verified equivalent. They do not re-prove a live **drain** (the background `orbit run auto` loop) worker recording `upgrade_quiesce`, an idle dashboard exit or `mcp serve` exiting for a generation switch. Clock resume of an already recorded interruption is `upgrade_resume` and is not selected here.

#### Shipped final-recovery activity pin

The shipped final-recovery activity document pin stays retired. `AGENTS.md` forbids prose-matching and policy-asset tests, so ORB-15844 removed those schema and instruction assertions. Authority remains on runtime rows enforcing the shipped disallow list, and crew routing remains on the workflow resume input `crew_config_key` of `workflow.final_recovery_crews`.

### Browser producer isolation and `--self-test`

Browser producers receive a unique run directory and a separate directory per scenario. Each row retains its candidate-bound `harness-result.json`, screenshots and producer results there; earlier runs and scenarios are never overwritten.

Before deciding the report, the sweep reopens every retained reference and verifies its path and hash. A missing or changed byte fails that row.

`python3 scripts/qa/test-qa-full-sweep.py --self-test` exercises the public sweep entrypoint with deterministic producers, including a later producer that corrupts or removes an earlier log. These checks use generated command output rather than source-text matching.

<a id="capability-bound-legs"></a>

## Handle capability-bound legs

The inventory is the checklist. Local commands run automatically; every other leg needs explicit operator capability and retains its exact command, output/log reference and `PASS`, `FAIL`, `BLOCKED` or `NOT_RUN` outcome in the report.

| Leg | Requirement | Boundary rule |
|---|---|---|
| Browser | Host browser kit or disposable Playwright recipe. | Unavailable browser is `NOT_RUN`, never a clean dashboard result. |
| Provider | Bounded in advance by the operator. | May never recursively dispatch agents or jobs from the sweep. |
| macOS | Hosted `macOS Platform` artifact on the exact commit. | Linux evidence never verifies macOS; stays `NOT_RUN` without trusted certificate. |
| Linux-only runtime | Native Linux host (`review-evidence-fulfilment`). | Other hosts keep it `NOT_RUN` and require matching Linux execution. |
| Website build | `--website-build` with Node/npm and private cache. | Builds in scratch copy; never deploys. Omitting flag stays `NOT_RUN`. |

### macOS Seatbelt and protected-write probes

On macOS, the harness probes nested Seatbelt application before `definition-policy-boundary`, and protected fixture writes before `distributed-drain-owner-roundtrip` and `workflow-process-boundary`. The write probe uses synthetic environment and `.orbit` files under the same disposable `TMPDIR` as the Cargo fixtures.

A nested `sandbox_apply` `EPERM` or a protected-write `EPERM`/`EACCES` marks the affected scenario `NOT_RUN` with no earned assertions. Each row retains `capability_probe` (exact command, exit status, stdout and stderr) and lists it in `capability_gaps`. Those gaps keep `decision` `INCOMPLETE` and never count as `PASS`.

Probe failures other than recognized permission refusals (timeouts, truncated output or unverified cleanup) stay `FAIL`. If the probe passes, an `EPERM` from the scenario itself stays `FAIL`: the harness never reclassifies scenario failures by matching permission-error text. Non-macOS execution and inventory capability keys are unchanged.

### Local `npm-package` check

The local `npm-package` row runs `./scripts/release/smoke-npm-install.sh --local-package-check` from the candidate root. It checks the Cargo workspace, npm, server and registry-package versions and identities, then runs:

```bash
npm pack ./npm --ignore-scripts --offline --json \
  --pack-destination <candidate>/.orbit/tmp/npm-package-<unique>
```

Lifecycle scripts are disabled, so this builds the proxy archive without downloading a release binary or publishing. It inspects the tarball for six files: `package.json`, `bin/orbit.js`, `./scripts/install-binary.js` (source: `npm/scripts/install-binary.js`), `release-signing.pub`, `README.md` and `LICENSE`. It checks nonempty files, candidate contents, identity and the npm-reported file inventory.

The JSON output retains the pack command and output, input hashes, versions, packed file hashes and archive hash and path. The harness rechecks that evidence against the candidate before earning either npm assertion. Retain and attach the tarball named by `results[].retained_evidence` beside the report.

Malformed metadata, version drift or missing/excluded runtime files fail the row. `python3 scripts/qa/test-qa-full-sweep.py --self-test` exercises these controls with real local packs.

`--dry-run-version-assertion` tests only a narrow version predicate and cannot earn candidate packaging assertions. The no-argument smoke tests the published npm install chain and is reserved for the existing post-release workflow.

### Post-release handoffs

Website deployment and npm publication are user-owned post-release handoffs. This pre-release sweep validates source builds, packaging, installers and dry-run/version contracts, and never deploys or publishes.

Live website and npm freshness report as `PENDING` and stay excluded from the pre-release decision so they cannot create a version/tag cycle. Post-merge hosted macOS execution and exact-commit artifact import remain explicit operator verification; a pre-merge run for an earlier commit is stale by design.

<a id="sign-off-decision-and-findings"></a>

## Judge sign-off, check supervision and file findings

`PASS` is allowed only when every required inventory scenario supplies its complete, exact assertion set for one candidate. Any exit-zero command with empty or wrong structured output, missing assertions, duplicate mixed-candidate evidence, a declared capability gap, or any required `FAIL`, `BLOCKED` or `NOT_RUN` makes `decision` `INCOMPLETE`.

The report lists each reason as a string in `findings` and, in the same order, as a record in `finding_records`: a `kind`, the `finding` text and the `scenario` it concerns (`surface` for a `capability-gap`). A required scenario with no passing evidence is `missing-evidence` (no result), `failed-evidence` or `unrun-evidence`.

Cargo test scenarios also require completed test-suite summaries with at least one passing test. A renamed filter selecting zero tests cannot earn assertions. The report retains passing, failing, ignored and suite counts.

Reviewed scenarios can declare `required_tests`: each named behavioral case must appear as passing in Rust output. An unrelated passing test, or a skipped, renamed or filtered-out required case, cannot satisfy the scenario. Suite and surface mappings identify selected boundary checks; they do not prove every workflow asset or subcommand ran.

### Check Cargo targets and selections

All Cargo rows require named behavioral cases and an explicit `--test` target or `--lib`. The inventory guard checks targets via `cargo metadata` without compiling. To compile and list each exact selection without claiming execution, run:

```bash
python3 scripts/qa/test-qa-full-sweep.py --check --check-cargo-selections
```

That listing includes each `retired_cases` command. A zero selection or missing `command_tests` name fails the guard the same way a scenario selection does. Listing still earns no assertions.

Keep filters and `required_tests` module-qualified, especially with `--exact`:

| Crate | Consolidated targets | Notes |
|---|---|---|
| `orbit-cli` | `mcp`, `output`, `process`, `task`, `tool`, `workspace` | MCP cases start with `mcp_roundtrip::`, including `desktop::`, `transport_operations::` and `internal_drain::`. |
| `orbit-core` | `runtime`, `provider` | Core runtime and fake-provider cases. |
| `orbit-web` | `orbit-web --test http_api` | HTTP boundary checks. |
| `orbit-engine` | `orbit-engine --test engine` | Workflow boundary checks. |

### Treat `coverage-gap` and `coverage_gaps` as blockers

A retired case without equivalent admitted boundary coverage stays in the inventory as `kind: coverage-gap` with a concrete `coverage_gap` explanation and its original assertions, with no command or passing cases.

A non-empty `coverage_gaps` map on a scenario that still has a command is the same sign-off failure: the harness emits `BLOCKED` and clears the scenario's assertions. Unrelated `PASS` evidence cannot earn sign-off, a `retired_cases` disposition does not weaken this rule, and browser navigation does not replace HTTP contracts.

### Check `task-list-pagination`

`task-list-pagination` runs `cargo test -p orbit-web --test http_api pagination:: -- --show-output`. Its two required cases exercise `/api/tasks` and `/api/tasks/all` through a real server in isolated child processes:

- `pagination::filtered_pages_reach_every_match_and_continue_stably_on_both_endpoints`: traverses pages with status, tag, type and search filters across interleaved workspaces, replays continuations and confirms a newer matching insert does not shift an existing continuation but appears on a fresh traversal.
- `pagination::invalid_filter_workspace_and_endpoint_cursors_are_refused_without_state_changes`: verifies malformed or oversized cursors, changed filters or page size, another workspace, the other endpoint and a different aggregate set return structured HTTP client errors without mutating records, history, comments, artifacts or valid continuations.

The row retains `pagination-reaches-every-match`, `invalid-cursor-refused` and `cross-workspace-cursor-refused`. Only passing named cases on the matching candidate earn those assertions.

### Understand POSIX process supervision and cleanup

The command harness requires a POSIX host. It drains stdout and stderr while retaining at most 1 MiB per stream and marks truncated output.

A disposable supervisor owns each command's process group. On Linux it is a child subreaper so a worker starting its own session stays in its tree. macOS has no subreaper: such a worker reparents to PID 1, so the supervisor and harness find it by working directory under the private temp root via `/proc` or libproc.

After the command exits, the supervisor records each worker's PID, process group, working directory and command line, and waits until it exits before publishing the result. Timeout, normal completion, owner loss and unwind all wait for that exit.

#### Identity-bound signals and `process_self_test`

Individual worker signals are identity-bound. On Linux, supervisor and harness open a `pidfd` for the observed incarnation and re-verify its start time. They signal only through that `pidfd`, never by numeric PID, so a replacement process is never signalled. On macOS or without `pidfd`, no numeric fallback runs: a found worker stays recorded as not exited and cleanup stays unverified.

`signal_identity_self_test` and `process_self_test` (reached from `--check` and `--self-test`) assert this contract on both hosts across the direct harness, embedded supervisor and detached-worker settlement. A replaced identity stays unsignalled, and an unchanged Linux identity signals only via `pidfd`. Non-Linux hosts record identity signals as unsupported and send nothing.

`--check --static` skips those fixtures. The macOS workflow's `--record-native-command` lane does not run this self-test; macOS workers reach it through `make ci-fast` when script inputs change.

#### Three-valued observation and `dashboard-api-boundary`

A host with neither a subreaper nor a working-directory source cannot find a detached worker: it reports `cleanup_verified` `false` with `detached worker cleanup NOT_RUN` in output and `scratch_cleanup.warning`. On macOS, a worker whose working directory is outside that root is not found.

Cleanup verification requires a complete, readable supervisor record with explicit descendant counts and exit observations. A missing, malformed or unfinished record leaves descendant facts `null` and cleanup unverified, even when the group sweep succeeds and a working-directory scan finds no workers.

Process observation is three-valued: alive, gone or unknown. A denied or unparseable process listing, identity read or working-directory read is unknown, never gone. Both supervisor record and settlement carry `observation_complete` and `observation_errors`.

Incomplete observation covers both a denied initial scan and lost visibility after finding a worker. It signals nothing it cannot identify, keeps known workers not exited and adds `observation incomplete` to command stderr. Cleanup stays unverified, the root is retained, and `scratch_cleanup.observation_complete` and its warning record the reason.

The `dashboard-api-boundary` builtin runs its `web serve` probe under the same supervisor so a descendant holding an output pipe cannot stall the sweep. A refused teardown fails the row with unverified cleanup. Each assertion is judged alone: `/healthz` must answer `200` with body `ok`, one `/api/workspaces` row's `root` must equal the bound checkout, and a `/api/tasks` `items` row must carry the persisted task ID. An identifier elsewhere earns nothing.

#### Refused process observation on macOS

A macOS agent sandbox can refuse reads of a process outside the sweep, such as the working directory of another application of the same user. Supervision cannot rule that process out, so the whole table is unknown. Before `--check` or a sweep, the harness therefore runs `test-qa-full-sweep.py --probe-process-observation`, which reads the table once as supervision does. It exits 77 only for a permission refusal. A failed, empty or truncated listing, or a timeout, is a failed probe and not a capability gap: `--check` then skips no case, and a sweep records it and ends `INCOMPLETE`. Linux does not run the probe.

| Command | When the probe is refused |
|---|---|
| `--check`, `--check --static` | Prints the probe command and error. Cases that need observation print `NOT_RUN`; the exit status follows the rest. |
| `--self-test` | Runs every case, so the observation cases fail. |
| Sweep | Records `process-observation` in `capability_gaps` and `findings`; `decision` is `INCOMPLETE`. |

A failed probe (`FAIL`: failed, empty or truncated listing, or a timeout) is not a capability gap. A sweep records it in `findings` and retains its exact command, exit and error in the report's `process_observation_probe`, ends `INCOMPLETE`, and names no missing capability. A passing probe produces neither kind of finding.

Under `--check` the read-only `cargo metadata` query is judged on its output when unreadable observation is its only cleanup defect. Its cleanup stays unverified and its scratch directory is kept. `--check --check-cargo-selections` runs build tools and still fails.

A pass with `NOT_RUN` cases does not cover them. Run `--check` on Linux or an unsandboxed macOS host before relying on them. After a successful probe, a later refusal is a failure.

#### Bounded reader and scratch retention

The bounded result reader allows the command wait, a 10-second TERM window, a 5-second KILL grace and time to publish its record, and bounds partial-record reads. A refused group signal, expired reap deadline, timeout or lost-supervisor outcome fails the command.

The harness removes its scratch directory only after every command under that root has verified cleanup and a final working-directory scan confirms known workers exited. That includes non-result commands: browser preflight, sandbox capability probes, built candidate `--version`, website preparation, builtin setup and cargo inventory listings.

Unknown cleanup retains the root and evidence in `scratch_cleanup.root` and `scratch_cleanup.retained`, listing each unverified command with argv, exit code and stderr in `scratch_cleanup.unverified_commands`. Retention is a warning and does not change `decision` by itself, though a scenario row whose own command has unverified cleanup still fails.

Removal ignores ordinary cleanup errors so a late fixture write cannot lose the report. Leftover paths and surviving detached workers appear in `scratch_cleanup.detached_workers`; a survivor is a warning rather than clean cleanup. `python3 scripts/qa/test-qa-full-sweep.py --self-test` exercises these fail-closed rules. Logs and the JSON report are task artifacts, not a parallel results store.

### Report gates and audit CLI paths

A `no-diff-expected` QA sweep task runs no workspace gates or required validation commands and attaches no `no-diff.json` or validation logs; run only what the brief requires.

When a task modifies repository files (a diff), run the required pre-handoff checks: `make ci-guards`, `cargo fmt --all -- --check`, `make ci-lint-affected` for changed workspace crates, and conditional checks such as `make goldens` or `make docs-index`.

At handoff, report checks (`make ci-guards`, `make ci-fast`, `make ci-test-affected`, `make ci-lint`, `make goldens`) as passed, failed or not run with reasons. `make ci-fast` runs no Rust tests. `make ci-test-affected` covers complete test targets of changed crates and their workspace dependents ([validation and CI](../development/validation-and-ci.md#validation-and-ci)). Required PR checks cover the full suite (`make ci`).

For a subcommand grammar audit, run:

```bash
python3 scripts/qa/test-qa-full-sweep.py --orbit-bin target/debug/orbit --list-cli-paths
```

This traverses executable help in a disposable environment and returns command paths. Its output records `behavioral_coverage: false` because reaching help does not verify command execution, persistence, errors or every argument.

For direct command-path evidence from disposable task-administration and run-observation fixtures, run:

```bash
ORBIT_QA_TRACE_CLI=1 cargo test -p orbit-cli --test task --test process -- task_admin_cli:: run_observation:: --nocapture
```

After each successful JSON command, these fixtures emit a `QA_CLI` record containing its argv, exit code and named test. Compare those records with passing harness cases. Help-only paths and source references inside other tests remain separate evidence; a passing suite alone does not prove every discovered path.

### Deduplicate and file findings

This sweep is a **leaf mandate**: do not repair defects, dispatch nested agents or jobs, tag, release, publish to npm or deploy the website.

1. Search open and closed `ws_orbit` tasks using the scenario ID, exact error and boundary.
2. Reuse an open task only when its reproducer covers the same defect. Reassess closed repairs against the current revision.
3. File a new `qa-full-sweep` task only for a non-duplicate, recording the command, environment, expected and observed results, source revision and evidence artifact.
4. Map every finding to its owning task in the report, then stop.

<a id="release-readiness-evidence"></a>

## Use this sweep for release-readiness evidence

The native `qa-full-sweep` definition is also the full-QA target of a **release-readiness** job step once the owner opts in. [`docs/development/examples/release-readiness`](../development/examples/release-readiness/README.md) holds the disabled security and preparation examples, the adapter manifest and the `completion` block to add to the native file. There is no duplicate QA definition and no change to the harness or inventory.

The adapter treats `scripts/qa/qa-full-sweep-inventory.json` as a read-only coverage contract. A step accepts only complete evidence for the job's pinned revision:

- the report's clean candidate and inventory hash, plus every required scenario with exactly its assertions;
- the four supplemental forecast scenarios;
- matching macOS and Linux evidence, plus a discharge for every required capability gap;
- required local command rows naming the executed command, exit status, verified cleanup and executed-test evidence where applicable;
- separate command rows for retired checks, retained proof for browser rows and the expected nonzero exit for builtin refusal probes.

The adapter judges `finding_records`, not the finding text, and refuses a report without them or whose records do not match `findings`. An authenticated macOS certificate discharges only its scenario's `unrun-evidence` record. The adapter accepts an `INCOMPLETE` report decision only when each remaining finding is a required capability gap discharged that way. Anything else leaves the step unavailable. A `qa-full-sweep` task that is merely `done`, whatever its message says, is not accepted.

<a id="compact-backlog-forecast-presentation"></a>

### Keep the compact backlog-forecast scenario aligned

The owner-minted supplemental rendered scenario follows the approved Tasks compact forecast and Analytics presentation in [user-interface design, §8](../design/user-interface/2_design.md#8-task-count-filters-and-the-taskslog-layout) and [Analytics › Forecast, §5b2](../design/user-interface/2_design.md#5b2-analytics--forecast).

When adjusted totals are unavailable, the Tasks link visibly shows `Backlog forecast unavailable` and its specific reason, and any muted baseline figures carry `Pre-regression baseline`. The tooltip and accessible text carry the full reason, freshness and the qualification that the baseline excludes unsupported regression follow-up work.

Unknown percentiles and metrics stay unknown; baseline figures never establish that the adjusted forecast is supported. With no drawable baseline or after a failed read, the link shows the unavailable state without figures. The link remains keyboard and touch navigable to Analytics › Forecast.

Because `.orbit/auto_tasks/qa-full-sweep.yaml` is owner-managed, keep its rendered forecast scenario aligned whenever the UI contract changes. Preserve the Analytics explanation, uncertainty, baseline qualification and evidence requirements, including dark 1440px and 375px screenshots and keyboard navigation checks. A required `FAIL`, `BLOCKED` or `NOT_RUN` still leaves sign-off incomplete.

## Tell the workspace-local sweep from the shipped default

Orbit also ships a generic, product-agnostic `qa-full-sweep` default that coordinates per-area surface-QA chores and a roll-up release decision ([auto-task overview](../design/auto-tasks/1_overview.md#embedded-default-catalog)).

In that default, the roll-up requires the owning machine. Preparation records `required_machine` because area status and `qa-progress.json` reads are owner-task-store evidence. The coordinator wires dependencies with `orbit.task.update` or a `qa_rollup_dependencies_unwired` handoff. Area tasks stay portable. This runbook does not change the generic default.

This workspace's `.orbit/auto_tasks/qa-full-sweep.yaml` predates that default and takes its name. It is gitignored, owner-managed and not a **managed asset** (a file Orbit seeds and syncs). `orbit workspace sync` and `orbit update` keep it byte for byte and never retire it, and sync warns that it occupies the bundled default's name.

That warning is expected here. Do not move, rename or overwrite `.orbit/auto_tasks/qa-full-sweep.yaml`.

The generic default's area brief cites this workspace's runbooks only as guarded examples. Workers use them only when the checkout provides this harness and its workspace guide permits it. Otherwise workers discover the repository's own permitted recipe, and retain `NOT_RUN` with the capability probe when neither a usable host kit nor an applicable recipe exists.

## Related references

- [Release Orbit](./RB-15-release.md)
- [Validate website changes in a job-run sandbox](./RB-22-website-validation.md)
- [Bound concurrent repository builds](./RB-02-build-budget.md)
- [Browser kit reference](../../crates/orbit-core/assets/skills/orbit-setup/references/browser-checks.md)
- [Release-readiness examples](../development/examples/release-readiness/README.md)
- [Validation and CI](../development/validation-and-ci.md#validation-and-ci)

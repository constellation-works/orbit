---
type: context
summary: "What Orbit records when a required validation command fails: the logs and diagnostic files it keeps, the summary a self-selecting command reports, and when a base rerun proves a red base."
created_date: 2026-12-10
reader: "someone reading why a managed validation failed, or writing a command that the validation runner runs"
question: "what does Orbit record when a required command fails, and how does it decide whether the base was already red?"
---

# What Orbit records when validation fails

When a required command fails, Orbit keeps the candidate's log, reruns the command on the base, and records whether the base fails the same way. This page says where that evidence is, what a command must report for the comparison to count, and how output is bounded.

A required command is one listed in `workflow.required_validation_commands`, which the pipeline runs on a task's candidate: the change a run is about to deliver. The base is the commit the candidate is compared with. A red base is a base whose own checks already fail. What to run yourself is in [Validation and CI](validation-and-ci.md).

**On this page**

- [Where a failure's evidence is](#where-a-failures-evidence-is)
- [Report a selection: the validation summary](#report-a-selection-the-validation-summary)
- [The lint summary](#the-lint-summary)
- [When a base run counts](#when-a-base-run-counts)
- [When a failure reproduces on the base](#when-a-failure-reproduces-on-the-base)
- [Replay a few failed tests to spot a flaky test](#replay-a-few-failed-tests-to-spot-a-flaky-test)
- [How much output an artifact keeps](#how-much-output-an-artifact-keeps)
- [Attach diagnostic files from a command](#attach-diagnostic-files-from-a-command)
- [Timing in validation logs](#timing-in-validation-logs)
- [What a passing base run does not prove](#what-a-passing-base-run-does-not-prove)

## Where a failure's evidence is

Required-command failure messages are limited to 16 KiB. They name the command, the exit code, the failing tests, the base verdict and the paths of the candidate and base log artifacts.

Captured output stays in the task's `validation/<run>/<index>.json` and `<index>.baseline.json` artifacts. Claimed runs use their claim namespace. Read the logs with `orbit.task.artifact` action `get`, using the owning task and the artifact path. Recovery uses those same artifacts before choosing a repair.

`orbit run show --json` and Incidents keep these references in the leaf run's message. Follow a parent's recorded `root_cause` to that leaf.

### What a parent run's message carries

Parent gates echo only the leaf run, task, step and code. Incident codes use recorded error codes, falling back to the typed terminal run state. Command stdout and diagnostic prose never supply a code.

A red-base message keeps its exact persisted hold for admission. If that metadata itself exceeds the message budget, validation refuses it. It does not truncate a command or selection needed for a safe replay. The artifacts keep the evidence.

### Earlier attempts are kept

Canonical owner log paths still name the latest validation result. Before a canonical log is replaced, its previous bytes are saved as an immutable copy under `validation/<run>/attempts/<sha256>.json`. That keeps earlier candidate, baseline and failing-test replay evidence across recovery. First-time logs need only their canonical record.

These diagnostic copies do not replace the canonical artifacts used to admit delivery.

## Report a selection: the validation summary

A command that selects tests from the diff would test nothing on the base. So the runner passes it two variables, and the command reports and honours a selection ([decision rules](../config/05-workflow-validation.md#workflowvalidation_env--the-toolchain-required-validation-runs-with)).

`scripts/ci/ci-test-affected.py` implements both. For lint, so does `scripts/ci/ci-lint-affected.py` ([lint summary](#the-lint-summary)).

| Variable | What the command does with it |
|---|---|
| `ORBIT_VALIDATION_SUMMARY` | Writes a summary to this file, outside the checkout |
| `ORBIT_VALIDATION_SELECTION` | Tests exactly the candidate's `selection` instead of its own diff |

### The summary file

The affected-test script writes:

```text
{"schema_version": 1, "selection": {"packages", "target_flags"}, "tests_run": N, "executed_tests": [...], "command", "base", "exit_code", "notices", "compile_ms", "test_ms", "package_timings"}
```

The selection is written before the tests start, with `tests_run: null`, so a run stopped part-way still reports it.

| Field | Meaning |
|---|---|
| `tests_run` | From nextest's JUnit report, enabled with `--tool-config-file`. `null` after a build failure or under the `cargo test` fallback |
| `executed_tests` | Sorted, deduplicated nextest `<binary-id> <test>` identities from non-skipped JUnit testcases. A missing or malformed report leaves it `null` |
| `command` | `ORBIT_VALIDATION_GATE`, which the make target sets to `make ci-test-affected`. `null` when the script runs directly |
| `base` | The comparison base. `null` when given a selection |
| `exit_code` | The run's final status. `null` until it finishes |
| `notices` | Every line of the nextest stream that leads with `SKIP:`, `DEFERRED:`, `skipping:` or `skipping `. Empty under the `cargo test` fallback |

`command`, `base`, `exit_code` and `notices` are what an [implementer's deferral](deferred-sandbox-validation.md#the-record-orbit-derives) is derived from.

#### How many notices it keeps

`notices` keeps at most 1,000 host notices, each cut to 2,048 characters with a marker. When the run printed more, a last `ci-test-affected:` entry counts the unlisted ones. That entry is not a deferral, so the deferred-sandbox handoff refuses the summary ([handing off a deferred gate](deferred-sandbox-validation.md#what-orbit-checks-before-it-commits)).

The relayed output and the log still carry every notice whole.

#### Compile and test times

`compile_ms` and `test_ms` are millisecond totals. `package_timings` is a list of `{package, compile_ms, test_ms}`, sorted by package name. Each total equals the sum of the per-package integers for that phase, except under the `cargo test` fallback.

Compile time is the sum of Cargo unit durations, from the `--timings` report of the build the gate already runs. Those durations overlap when compilation is parallel, so the total can exceed the build's wall time.

Test time is the sum of nextest JUnit testcase durations. Testcase durations overlap when tests run in parallel.

| Case | `compile_ms`, `test_ms` and `package_timings` |
|---|---|
| A phase was not measured | `null` on the total and on every package |
| The `cargo test` fallback | Per-package `test_ms` stays `null`. The total `test_ms` is libtest's `finished in` time, which has no package, so it is not their sum |
| Nothing selected | `0`, `0` and an empty list |
| The record written before the run starts | All three `null` |

### Hand back a selection

With `ORBIT_VALIDATION_SELECTION`, the packages in the candidate's `selection` define the scope of the replay. A package the checkout lacks fails the run without a summary.

A selection may also name `failing_tests`. Each is a nextest `<binary-id> <test>`, or a bare test name, as the failed run printed them. Then the script runs only those tests:

- When every name is binary-qualified, the script builds only the packages those binary IDs name. If any name is bare, it builds all selected packages.
- The script filters with a nextest filterset. When all names are bare, the fallback uses `cargo test -- --exact <names>`.
- The script reports the selection it was handed.

Any selection containing a binary-qualified entry requires `cargo-nextest` and fails without a summary when it is unavailable. A malformed list, or a binary id outside the packages, also fails the run without a summary.

## The lint summary

`make ci-lint-affected` follows the same contract, with a crate selection. With `ORBIT_VALIDATION_SUMMARY` it writes:

```text
{"schema_version": 1, "selection": {"crates": [...]}, "tests_run": N, "base", "exit_code"}
```

`tests_run` counts the lint passes it completed: production, all-targets and rustdoc. It is `0` when nothing was selected, and `null` in the record written before the first pass.

With `ORBIT_VALIDATION_SELECTION` it lints exactly the `crates` named, even on a checkout whose own diff selects none. A selection that is not a `{"crates": [...]}` object, or that names a crate the checkout lacks, fails the run without a summary.

### How a lint failure is compared

A lint failure is a compiler diagnostic, not a test. So its base run always replays the whole selection, and a reproduced failure is a red base (`baseline_red`), never known-red tests.

An error is compared by its located diagnostic, `path:line:column: error…`. A failure of warnings alone has no located error, so Orbit compares the complete output.

The progress lines, `ci-lint-affected: crates=…` with one line per pass, name neither the base nor where the selection came from. So a candidate run and its replay print the same lines, and the same warning in an untouched file reproduces. A changed warning, a different selection or a stopped replay does not confirm the red base.

### Let reviewers confirm a red base for lint

Because a base rerun now lints the candidate's crates, a reviewer can confirm a red base for `make ci-lint-affected` once it is trusted for settlement. Settlement is the review step that decides the review's outcome.

`review.baseline_commands` lives in the workspace's Orbit config, not in a repository file. So the operator adds it, keeping the existing entries:

```bash
orbit config set review.baseline_commands '["make ci-lint", "make ci-test-affected", "make ci-lint-affected"]'
```

## When a base run counts

A base run counts only if it reports the same selection. A base pass counts only if it ran at least one test.

A replay of `failing_tests` must prove that every requested identity ran, whether it passed or failed. Qualified requests match both binary and test. Bare requests match the exact test path in any binary. Missing, malformed, empty or partial `executed_tests` evidence refuses comparison.

A run without the required selection or execution evidence is not comparable. It never makes a failure `baseline_red`, never refutes a reviewer's red-base claim, and never lifts a hold that recorded the selection.

A command that writes no summary has no selection check. So only `make ci-test-affected` and `make ci-lint-affected` are guarded against a base pass that tested or linted nothing.

### Cached and replayed base runs

Older narrow cache entries without this proof are declined, and replayed under the existing cache lock. Compatible full-selection caches stay reusable.

Owner and claimed candidate validation first reuse a conclusive, comparable full cache. Otherwise they make one exact base replay for fully identified, non-timeout test failures.

Compiler, lint, unknown-identity, missing-selection, timeout and host-refused outcomes keep full comparison. The full required candidate command is unchanged.

## When a failure reproduces on the base

Reproduction needs comparable completed runs.

- When the candidate reports failure identities, it must report at least one, and every candidate identity must be in the base failure set.
- Full comparisons also need equal exit status. Exact test replays can use a different status, because they run only part of the selection.
- When neither run reports failure identities, matching nonempty `diagnostic fingerprint sha256:` values and the same exit status establish reproduction.

Timeouts and coverage refusals cannot establish that identity-less match, exact test replays included. Both logs keep the parsed sets, even when captured output is bounded.

### A stopped run is not a verdict

A run stopped by the executor's output capture limit, or by a signal, is an infrastructure failure, never a test verdict.

When a capture limit closes a pipe and its producer exits with SIGPIPE, the primary diagnostic names the observed capture limit. The supervisor keeps both causes and the original child status. SIGPIPE without a capture stop, and other termination signals, keep their signal diagnostics.

#### Stopped candidate and base runs

Candidate stops report the validation-environment marker, without a base replay. Stopped base runs are inconclusive. They are never cached as conclusive results, never establish `baseline_red` and never lift a hold.

Owner known-red claim settlement keeps inconclusive attempted runs separately, so retries reuse its refusal. Ordinary validation and reviewer base comparisons ignore those records. Candidate validation reports the infrastructure cause when its base comparison was stopped.

## Replay a few failed tests to spot a flaky test

When a comparable base passes but the candidate names at most three failed tests, delivery validation makes one isolated candidate replay. It uses the `failing_tests` selection. The affected-test runner runs that selection serially (`--test-threads 1`) with nextest retries disabled, and skips unrelated tests.

Acceptance requires all of:

- a passing replay with the exact requested selection;
- at least as many executed tests as named failures;
- no host coverage refusals.

Missing summaries, unknown failures, timeouts, or larger failure sets do not qualify. A repeated failure keeps the ordinary candidate verdict.

### What a passing replay records

A passing replay records `flaky_validation` in the run and task history. It keeps the initial failure and the passing base and replay outputs. It names the tests, with captured rerun evidence, in the PR.

The owner files each command and test signature once as a friction, accepted claimed handoffs included. A friction is Orbit's record of something that slowed work down.

## How much output an artifact keeps

Required-command artifacts share a 256 KiB source-output budget across stdout and stderr. A short stream stays complete.

Oversized streams keep their head and tail, plus bounded nextest failure blocks. Those include captured scenario and assertion output between test statuses. Failure blocks share at most a quarter of each stream's budget: up to 64 KiB, 16 KiB per block and 128 blocks.

Oversized blocks keep their beginning and end, so an early flood cannot crowd out later failures. Explicit byte-omission markers disclose cuts. A block-count notice discloses when more failures were printed than selected. Output is valid UTF-8.

Failure identities and host-coverage classifications still come from the complete supervised streams, independently of the bounded reader evidence.

## Attach diagnostic files from a command

Required commands may report diagnostic files through the generic `ORBIT_COMMAND_EVIDENCE_DIR` and `ORBIT_COMMAND_EVIDENCE_INVOCATION` channel.

The executor creates a fresh directory outside the checkout for each attempt. It anchors its descriptor before execution, and reads only flat, no-follow regular files.

### The manifest

A command writes `manifest.json` with `schema_version: 1`, its supplied `invocation`, and up to eight `files`. Each file has `name`, a relative `source` label, `bytes`, `sha256` and `complete`. The source label is command-reported provenance, never a path the executor opens.

These are refused: unknown fields, foreign invocations, traversal, symlinks, nonregular files, mismatched sizes or digests, and invalid UTF-8.

The manifest read is capped at 16 KiB. All source and retained bytes together are capped at the existing 1 MiB inline artifact ceiling **per attempt**. These limits do not extend command deadlines.

### The affected-test log

The affected-test script reports its merged nextest log on a failed runner exit. It copies at most 1 MiB, and marks a larger source's prefix incomplete. Standalone execution still leaves the log under `.orbit/tmp/`.

### How Orbit stores the reported bytes

Managed validation captures reported bytes before the host temporary directory ends. It applies secret redaction to the entire text before splitting it. It attaches UTF-8 chunks of at most 16 KiB under `validation/<run>/evidence/<digest>.json`. Each chunk has its byte offset, length and content digest.

A task-bound `<digest>.manifest.json` records:

- the source and retained digests and lengths;
- redaction and completeness;
- the chunk artifact digests and paths;
- exact task, run, command, log, role, head, attempt and invocation provenance, and the source checkout path.

#### Commands, cached logs and attachment failures

The command text is redacted. Its unredacted digest keeps exact command identity.

Candidate, cached base, network attempt and failing-test replay logs keep their own qualifications. Cached base bytes still describe the original invocation, even when attached to a later run's task.

Chunk attachment precedes its manifest. Failed or unknown attachment responses are never retried, and are recorded as `attachment_unknown`, `complete: false`. Disposable scratch may then disappear without erasing conclusively attached evidence.

### When evidence is incomplete

`not_reported` and `refused` also mean incomplete evidence. Oversized command reports are refused, never silently truncated or labelled complete. The workspace script reports its bounded prefix with `complete: false`.

The host withholds the entire payload of a partial source, before in-memory or baseline-cache retention. A cut can hide the credential length, closing delimiter, multiline value, or UTF-8 scalar needed for safe redaction.

#### What a withheld source records

| Field | Value |
|---|---|
| Reported source size and digest | Verified, and unchanged |
| Retained size | Zero, with the empty-content digest |
| `partial_source_withheld` | `true` |
| Both completeness flags | `false` |
| `redacted` | `true` when withholding removed bytes |

This also withholds benign partial payloads. Bounded command output still keeps failure diagnosis. Complete files still undergo whole-text redaction before chunking. Older baseline-cache results without this boundary protection are not reused.

#### What complete means

`complete` describes all reported bytes, with redaction applied. `raw_complete` is false if the producer reported a partial log, or redaction changed it. Binary logs are unsupported. A command interrupted before reporting cannot establish complete raw evidence.

### Evidence is diagnostic only

No report, missing chunk or completeness claim can grant coverage, change exit status, or waive base, replay or host refusals. Claimed known-red failures attach diagnostics before their existing continuation.

`evidence_capture_ms` and `evidence_retention_ms` report advisory capture and attachment overhead separately. Fixture attachment timing does not establish owner-store or network cost.

Existing trusted owner, run and claim routing governs all writes. Command manifests cannot choose an owner or an artifact path.

## Timing in validation logs

Owner validation logs record advisory `timing` separately from the pass or fail evidence. Each attempt keeps:

- its UTC start and end;
- environment and setup milliseconds, and supervised process milliseconds;
- its exit or timeout result;
- the build wrapper's bounded monotonic admission snapshots.

`queued_wall_ms` is the union of wait intervals; summed waits can overlap. This telemetry grants no timeout credit.

### Reruns, phases and cached baselines

Network reruns keep every attempt and the measured backoff, rather than replacing their cost with the last attempt.

Gate-reported compile, test and package durations are kept in `phase_timings`. Compilation-unit and testcase sums can overlap, and must not be presented as wall time. Missing measurements stay null.

Baseline logs keep the original execution timing, even when reused from cache. `cached: true` means that execution cost was not incurred again.

### Comparison time on the candidate log

Candidate logs also record `baseline_comparison_ms` and `candidate_rerun_ms` for the current invocation, or null when absent. The comparison includes cache-lock waiting, checkout preparation and the baseline command. The cached command's historical elapsed time must not be added to it.

Use durable activity start and finish events to separate provider recovery, and each validation invocation, from an end-to-end step span. Subtracting reported test time alone cannot establish engine overhead.

## What a passing base run does not prove

A passing pinned-base execution means the candidate failure was not reproduced in that recorded execution. It does not establish that source changes caused the failure.

Diagnostics distinguish an exact replay of the candidate's failing tests from a command run with its recorded selection. Exact replay covers only those failing tests, without establishing full-suite or load equivalence.

When neither run declares a selection, matching command text does not establish that the same guards ran. Noncomparable or inconclusive base results leave source causation unconfirmed.

These limits do not change the candidate's validation failure, the comparison rules, known-red admission or the replay policy. The candidate and base logs keep the original evidence.

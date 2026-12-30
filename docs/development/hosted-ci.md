---
type: context
summary: "How Orbit's hosted CI runs on pull requests and pushes: job layout, change scope, PR test selection, build caches, manual dispatches, and budget measurement."
created_date: 2026-11-27
reader: "a contributor reading or changing Orbit's hosted CI workflows"
question: "how does Orbit's hosted CI run, and what must I keep in mind when changing its workflows?"
---

# Hosted CI

Hosted CI splits `make ci` across parallel GitHub Actions jobs, narrows each run by changed files, and separates candidate code from workflow helpers.

This page covers how those jobs run, what narrows or skips them, how caches and manual dispatches work, and what workflow edits must preserve. See [Validation and CI](validation-and-ci.md) for local commands such as `make ci`, `make ci-fast`, `make ci-guards`, and `make ci-test-affected`.

**On this page**

- [How a pull request run splits across jobs](#how-a-pull-request-run-splits-across-jobs)
- [Narrow a run with Change scope](#narrow-a-run-with-change-scope)
- [Choose tests on a pull request](#choose-tests-on-a-pull-request)
- [Keep workflow helpers separate from candidate code](#keep-workflow-helpers-separate-from-candidate-code)
- [Compile for Windows by hand](#compile-for-windows-by-hand)
- [Get a completed result for a chosen agent-main SHA](#get-a-completed-result-for-a-chosen-agent-main-sha)
- [Change the release workflow's candidate run](#change-the-release-workflows-candidate-run)
- [How builds, lints, and profiles behave in CI](#how-builds-lints-and-profiles-behave-in-ci)
- [How hosted CI caches dependencies and workspace outputs](#how-hosted-ci-caches-dependencies-and-workspace-outputs)
- [Measure the 400-second CI budget after a merge](#measure-the-400-second-ci-budget-after-a-merge)
- [Read the security review trial](#read-the-security-review-trial)

## How a pull request run splits across jobs

On open pull requests, `.github/workflows/ci.yml` splits the full `make ci` gate across parallel runners. `agent-main` is Orbit's integration branch, where task pull requests land before release promotion to `main`.

| Job | What it runs | Required or awaited by |
|---|---|---|
| `Live PR state` | Checkout-free live PR read (`open`, `closed`, `merged`, or `unknown`) | Gates every downstream job on pull requests |
| `Change scope` | Classifies the change as `docs`, `affected:...`, `skip`, or `full` | Gates build, guard, and test jobs |
| `Docs guards` | `ci-guardrails.sh --static` on `docs`-only runs | Runs only in `docs` mode |
| `Test build` | Folded test build, nextest archive, repack, and partition proof | Awaited by `Check / Clippy / Test`; needed by test jobs |
| `Test shard 1/3` to `3/3` | Count partitions 1, 3, and 4, plus shard-1 capability gates | Required by `agent-main` ruleset; awaited by Check |
| `Test extra partition`, `Test partition 2`, `6`–`13` | Count partitions 5, 2, and 6–13 on ten extra runners | Awaited by `Check / Clippy / Test` |
| `CI guardrails` | `ci-guardrails.sh --guards-core` (guards and core self-tests) | Awaited by `Check / Clippy / Test` |
| `CI QA guardrails` | `ci-guardrails.sh --guards-qa` (QA inventory and fixture self-test) | Awaited by `Check / Clippy / Test` |
| `Apple target check` | `ci-guardrails.sh --checks-apple` (type-check for `aarch64-apple-darwin`) | Awaited by `Check / Clippy / Test` |
| `Check / Clippy / Test` | `ci-guardrails.sh --checks-core`, then awaits every build, test, guard, and Apple target job | Required by `agent-main` ruleset; sets the 400 s budget |

### Live PR state gate

Each PR-triggered workflow starts with a checkout-free `Live PR state` job holding only `pull-requests: read`, with the two macOS exceptions below. If the live API read reports `merged` or `closed`, build and analysis jobs skip under unchanged check names, which GitHub treats as passing.

`ci-macos.yml` and `desktop-macos.yml` omit `Live PR state` (`MAC_WORKFLOWS` in [test-pr-state-workflows.py](../../scripts/ci/test-pr-state-workflows.py) exempts them): their jobs run only on a pull request labeled `mac-ci` or on manual dispatch, so they need no live state read on every pull request.

In `ci.yml`, `desktop.yml`, `website-check.yml`, and `security-review-record.yml`, an API or projection error publishes `unknown` with a warning and admits the build jobs. A PR that closes after the gate reads `open` can still finish.

The event payload never supplies fallback state. Stale closed or merged data could suppress a reopened PR's required checks, and stale open data is not a live read. Push, scheduled, and manual runs skip this gate, so `agent-main`, `main`, and CodeQL runs still cover merged changes.

The same live response passes `changed_files` to `ci.yml`'s `Change scope` job, avoiding a second PR-object API request. An unavailable count runs in full; a numeric count narrows only when the files listing agrees.

Orbit's absent-context landing proof checks that a missing required check will report after a branch update. It accepts only this exact fail-soft command, both output bindings, and the `open`-or-`unknown` condition. Changing the fallback or dropping `unknown` refuses the proof; the older strict live-read form remains supported for older workflow revisions.

`make ci-fast` selects `scripts/ci/test-pr-state-workflows.py` when self-test inputs change, and full `make ci` always runs it. That test replays each gate against recorded API responses, rate limits, and failures.

### Test build and archive repacking

`Test build` runs `ci-guardrails.sh --test-archive PATH`. First it runs the folded workflow test build. Then it runs `cargo nextest archive` over the workspace's bin and test targets under the same lint environment, so archiving triggers no recompile. `--tests` includes library unit tests with `test = true`; `--lib` is omitted so `[lib] test = false` libraries stay excluded.

The intermediate archive uses Zstandard level −7 for fast local creation. `ci-repack-nextest.py pack SOURCE DESTINATION --parts N` re-encodes that tar stream with zstd level 3, a 512 MiB history window, and every core. It then splits the stream into `DESTINATION.1` to `DESTINATION.N` (`NEXTEST_ARCHIVE_PARTS` in `ci.yml`, currently 4).

Level 3 cuts encoding time while keeping long-distance deduplication across repeated linked executables beyond nextest's 2 MiB window. Always compare pack time, restore time, and transfer bytes together on hosted candidates. The runner's `zstd` CLI is required, and the decoder caps its window at the same 512 MiB.

Repacking preserves every tar byte and never extracts members or replaces an existing destination. Both zstd stages must succeed before publishing any part; corrupt input, a missing part, missing `zstd`, or an encoder failure fails the job.

As soon as the intermediate archive exists, `Test build` starts `ci-guardrails.sh --test-partitions PATH` in the background while leaving that archive intact. Repacking and the one-day artifact part uploads run concurrently with the proof.

After the uploads, `Prove the shards cover every test` waits on an exclusive lock acquired before the worker started and held until it exits. It prints the proof's output and exits with its status, or fails if no status was recorded.

The partition proof extracts the intermediate archive once and runs [check-nextest-partitions.py](../../scripts/ci/check-nextest-partitions.py) against its `--binaries-metadata` and `--cargo-metadata`. It lists the extraction once unpartitioned and once per `--partition count:k/N` (`NEXTEST_PARTITIONS` in `ci.yml`, currently 13). It fails unless:

- every test the full list selects lands in exactly one partition;
- every partition selects at least one test (except for an [affected-crates archive](#pr-test-selection)); and
- no partition selects a test outside the full list.

A proof failure fails `Test build`, which fails every test job's first step and `Check / Clippy / Test`.

Doctests are disabled workspace-wide (`[lib] doctest = false`), so `Test build` runs no doctest step. Instead, `scripts/docs/check-doctest-fences.sh` in the guard pool fails any runnable doctest fence.

Cargo unit timings from the folded compile (`--timings`) upload as `test-build-timings`, even when a later step fails. That separates compilation critical paths from filter listing and archive time.

### Test shards and extra partitions

Thirteen parallel test jobs run count partitions `count:1/13` through `count:13/13` from the single build archive. `Test shard 1/3`, `2/3`, and `3/3` run partitions 1, 3, and 4. `Test extra partition` runs partition 5, and `Test partition 2` and `6`–`13` run partitions 2 and 6–13.

Every test job specifies `needs: [pr-state, scope, test-build]`, so it starts only after `Test build` finishes, including the partition proof. Its first step, `Require a successful test build`, immediately fails with `ci-await: Test build concluded <result>: <run url>` if `Test build` did not succeed.

Each test job installs the pinned Rust toolchain in the background (`Start the pinned toolchain install`) while checkout and archive download run. It uses the same exclusive lock pattern, and `Finish the pinned toolchain install` waits on that lock before any step invokes `cargo`. Keep that toolchain version aligned with `rust-toolchain.toml`.

Each test job downloads all archive parts concurrently on Attempt 1 (`Download nextest archive part 1-4`, `pattern: nextest-archive-*`, `merge-multiple: true`, `digest-mismatch: error`, `timeout-minutes: 2`, `continue-on-error: true`). The action cannot see a stalled connection, so only the step limit ends one.

If Attempt 1 fails or times out, `Download nextest archive part 1-4 attempt 2` fetches the parts in order with [ci-download-artifact.py](../../scripts/ci/ci-download-artifact.py). For each part the helper:

- drops a connection that delivers no data for 30 seconds, and asks for the missing bytes on the next try. It starts over if storage ignores the range;
- keeps a slow connection that is still delivering data;
- finds the artifact through the GitHub API, in this run only, and sends the job token to the API but not to the storage host; and
- creates the part file only after the whole zip matches the SHA-256 digest GitHub recorded at upload. A part that is incomplete or altered is never unpacked.

A missing artifact, a missing digest or a refused API call fails at once. Other failures retry until the part's budget is spent.

| Bound | Limit |
|---|---|
| One silent connection in Attempt 2 | 30 seconds |
| All tries of one part | 6 minutes: 2 in Attempt 1, then a 4-minute budget in Attempt 2 (about 0.9 MB/s for a 207 MB part) |
| All four parts | 19 minutes: 2 in Attempt 1, then Attempt 2's 17-minute step limit |

Reading the run's artifacts through the API is why every test job has `actions: read` beside `contents: read`. A failed Attempt 2 fails the job before extraction. Its name keeps the prefix that `workflow.ci_infrastructure_retry.handoff_steps` matches, so Orbit reruns the job as an infrastructure failure.

Each attempt writes to its own directory. `Gather verified nextest archive parts` moves the parts from the attempt whose outcome is `success` into one directory, never from a failed or timed-out attempt, and fails the job if any part is missing.

Immediately after gathering, `Start nextest archive extraction` launches `ci-repack-nextest.py extract SOURCE DESTINATION --parts N` in the background under an exclusive `flock`, overlapping extraction with `Finish the pinned toolchain install`, the tool-cache restore/install steps (`cargo-nextest`, `ripgrep`, `uv`), and `Prepare and probe Bubblewrap`. `Finish nextest archive extraction` waits on that lock, prints extraction output, and propagates any non-zero or missing exit status before `Run nextest shard`. Extraction decodes the concatenated parts once under the checkout's `target/`, admitting only regular files and directories under `target/` through tarfile's `data` filter. Nextest's own decoder cannot accept the 512 MiB transfer window directly.

Extracting into the checkout places `target/debug/orbit` and the test binaries at the paths they were built for. Before invoking `cargo nextest run`, `Run nextest shard` creates a nested directory inside the checkout under `.orbit/tmp/` whose absolute path is at least the length of a managed full QA sweep's `TMPDIR` (141 bytes measured on a typical worktree; at least 120 bytes) and exports `TMPDIR` to it, leaving `HOME` unchanged. Managed full QA sweeps (`RB-14`) isolate `TMPDIR` inside `<worktree>/.orbit/tmp/orbit-qa-full-*`, so fixtures that bind Unix sockets directly under `std::env::temp_dir()` (`sun_path` limits) or discover the enclosing Git checkout would otherwise pass on the runner's short default `/tmp` and fail only at pre-release sign-off. Nextest then runs `cargo nextest run --profile ci --partition count:k/N` from `target/nextest/binaries-metadata.json` and `cargo-metadata.json`, where `N` is `NEXTEST_PARTITIONS` and `k` is the job's `PARTITION`.

Profile `ci` starts measured long tests first using nextest's per-test priority (requires nextest 0.9.91 or newer). Scheduling changes within a shard without altering test identities, ignored-test rules, count partitions, group caps, or process isolation. The default local profile keeps its ordinary order. See the [timing notes](../design-patterns/test_strategy.md#quality-and-the-400-second-budget) before reading a local replay as hosted budget evidence.

Each test job uploads `target/nextest/ci/junit.xml` as `nextest-junit-k` (`Test shard k/3`), `nextest-junit-extra`, or `nextest-junit-partition-k` to record per-test durations.

Shard 1 also runs seven targeted capability and permission-denial gates from the same extraction without extracting the archive again:

| Shard-1 gate | Runs when scope includes | What it enforces |
|---|---|---|
| `Linux sandbox/policy enforcement gate` | Full or `orbit-exec` | Non-empty `orbit-exec`/`orbit-policy`/`orbit-tools` list and ignored `linux_sandbox::` Bubblewrap tests |
| `Linux Landlock ruleset gate` | Full or `orbit-exec` | `linux_landlock::tests::ruleset::`, `the_fetch_ruleset_refuses_tcp_to_any_port_but_443`, and `inherited_descriptor::descriptors_arrive_under_landlock` with `ORBIT_REQUIRE_LANDLOCK_RULESET=1` and no skip/deferral |
| `Linux plugin build sandbox gate` | Full or `orbit-core` | Both consented plugin-build tests with `ORBIT_REQUIRE_PLUGIN_BUILD_SANDBOX=1` and no skip/deferral |
| `Unreadable search index gate` | Full or `orbit-cli` | Non-root search-index permission regression with no skip/deferral |
| `Git metadata denial gate` | Full or `orbit-engine` | Non-root worktree Git metadata denial contract with no skip/deferral |
| `Distributed drain Git metadata denial gate` | Full or `orbit-core` | Non-root distributed-drain Git metadata denial test with no skip/deferral |
| `Unreadable artifact source gate` | Full or `orbit-tools` | Non-root mode-000 artifact source denial test with no skip/deferral |

All test jobs are separate literal jobs with no matrix, gated on `Live PR state` like the other jobs. Orbit's PR-landing recovery certifies a rerun after a failed gate only for literal jobs in this shape.

`agent-main`'s ruleset requires the exact `Test shard k/N` names `Test shard 1/3` to `Test shard 3/3`. Changing `NEXTEST_SHARDS` or any shard name requires updating the ruleset before merge. The ten extra partition jobs keep `NEXTEST_SHARDS` and the ruleset unchanged while `Check / Clippy / Test` awaits all of them. Requiring only `Check / Clippy / Test` would decouple the ruleset from the shard count.

`scripts/ci/test-pr-state-workflows.py` executes each test job's restore and nextest steps, `Test build`'s pack step, and Check's wait with stub tools. It fails unless:

- the test jobs select `count:1/N` through `count:N/N` once each, and every `Run nextest shard` step exports `TMPDIR` to a created directory under `.orbit/tmp/` at least as long as a managed full QA sweep's `TMPDIR`;
- `Test build`'s last upload precedes the partition-proof wait;
- each test job needs `Test build`, starts with `Require a successful test build`, and downloads every uploaded part with no archive-poll wait; and
- Check's wait names `Test build`, every shard, every extra partition job, `CI guardrails`, `CI QA guardrails`, and `Apple target check`.

After any change to this job layout, re-measure the 400-second budget over the latest 20 completed PR runs with `scripts/ci/ci-p90.py`. It computes the nearest-rank p90 of executed Check jobs and reports skipped and cancelled runs as gaps.

### CI guardrails and QA guardrails

`CI guardrails` runs `ci-guardrails.sh --guards-core` on its own runner beside `Test build`. It executes the repository guards, the bundled auto-task body-history check, and the core self-tests (everything except the QA sweep).

`CI QA guardrails` runs `ci-guardrails.sh --guards-qa` on another standard runner: its live CLI/MCP/web inventory check and its selected fixture self-test. `Check / Clippy / Test` awaits both jobs. Local `--guards`, `--fast`, and `--static` keep the QA check inside their single guard pool.

Because `CI guardrails` builds no workspace target, it carries the `sccache` and Bubblewrap setup needed by the compiler-cache namespace regression. Its shared Bubblewrap step calls `scripts/ci/ci-probe-bubblewrap.sh` from the workflow revision, keeping repeated setup out of workflow YAML without changing its probes or bounds.

On a pull request (`CI_SELF_TESTS=changed`), hosted guardrails run the `scripts/**/test-*` self-tests only when their inputs changed since the merge base of the PR head and its base. Commits that landed on the base after the PR forked do not count. A push runs every self-test.

`CI guardrails` then selects per self-test. Each suite declares the repository paths it reads in `SELF_TEST_INPUTS` (`scripts/ci/self_test_inventory.py`). A changed input runs only the suites whose declarations match it, and the job log prints `ci-guardrails: SKIPPED <suite> (declared inputs unchanged)` for each other suite. Repository guards always run. The Markdown reader declaration check scans Rust source and test files against `FILE_READERS` on every pull request: `CI guardrails` runs it for code changes and `Docs guards` runs it for docs-only changes. Local `make ci-guards` runs the same check.

Every self-test still runs in these cases:

- a changed input that no declaration claims;
- a guarded suite with no declaration;
- a selector failure or an unresolvable diff base.

The registration guard fails on a missing declaration (see [Declared self-test inputs](repository-guards.md#declared-self-test-inputs)). `CI QA guardrails` does not narrow apart from the baseline-only change below. `make ci-fast`, local `--guards` and full `make ci` do not narrow: any trigger input below runs every self-test there.

Self-test trigger inputs are:

- `scripts/*`, `.github/*`, `Makefile`, `.gitignore`, `.cargo/*`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `rustfmt.toml`, `desktop/rustfmt.toml`, `clippy.toml`, and `.config/nextest.toml`;
- `install.sh`, `RELEASING.md`, `docs/runbooks/RB-15-release.md` (input to `test-release-promotion.py`), `docs/standards/*`, `AGENTS.md`, `CLAUDE.md`, `plugin/*`, `npm/*`, `.agents/*`, `.claude-plugin/*`, `server.json`, `docs/development/examples/release-readiness/scripts/release-readiness.yaml`, and `docs/development/examples/release-readiness/auto_tasks/release-prep.yaml`;
- `crates/orbit-core/assets/skills/orbit/references/task-authoring-new-files-rust.md`, read by `test-parent-declaration-check.py`;
- `crates/orbit-engine/tests/engine/pr_landing/infrastructure/fixtures/legacy-codeql.yml`, `crates/orbit-engine/src/executor/automation/vcs/*`, `crates/orbit-core/assets/activities/task_pilot.yaml`, and `docs/design/task-pilot/specs/instruction-core.md`.

In `--guards-core`, changing only `scripts/docs/removed-dashboard-labels-allowlist.json` runs `test-ci-fast-guards.py` without the other self-tests; `--guards-qa` and unsplit modes still run all self-tests for it.

In `--guards-core` and `--guards-qa`, changing only `scripts/test-guards/unit-test-baseline.json` runs no self-test. Only the always-run `unit-test-inventory.py --check` guard reads that baseline, and it still runs in `--guards-core`; `--guards-qa` runs the QA inventory check with `--static`, skipping its fixture self-test. Any other self-test input in the same change selects as usual for that route. Unsplit `--guards` and `--fast` still treat the baseline as a self-test input, so they run every self-test for it.

`test-qa-full-sweep.py --check` always runs its inventory check and runs its fixture self-test under the same input rule. Its process fixture sends an identity-bound `pidfd` signal only on Linux. On macOS and other hosts, it records an unsupported identity-signal result and sends no numeric kill.

### Check / Clippy / Test and the job wait

`Check / Clippy / Test` runs `ci-guardrails.sh --checks-core`: formatting, production Clippy, documentation, and the supply-chain gate. It runs no workspace test build, guard pool, or nextest pass.

`Apple target check` runs `ci-guardrails.sh --checks-apple` on its own Linux runner, beside Check's Clippy and documentation instead of after them. It installs the target, then runs `cargo check --workspace --lib --bins --tests --target aarch64-apple-darwin`. Its C compiler, `scripts/ci/ci-apple-target-cc.sh`, is a stub: build scripts run, C is not compiled, and nothing is linked. That type-checks `cfg(target_os = "macos")` code and tests; hosted macOS is ARM and no gate pairs `target_os = "macos"` with a single `target_arch`.

Both jobs run the pull request head's own `ci-guardrails.sh`. A head cut before `--checks-core` and `--checks-apple` existed runs `--checks` in Check, type-check included, and its `Apple target check` passes with a line that says so.

Next, Check waits for `Test build`, all three shards, `Test extra partition`, `Test partition 2`, `6`–`13`, `CI guardrails`, `CI QA guardrails`, and `Apple target check`. It fails as soon as any awaited job concludes without success. Its elapsed time therefore covers the whole gate, including queue wait for awaited runners, and is what the 400-second budget measures.

The wait prints one `ci-await: <job> succeeded started=... completed=... elapsed_s=...` line per job and a final `ci-await-api: listings=... not_modified=... paginated=...` quota readout. Its polling, timeout, and error rules are below.

| Aspect | Rule in `scripts/ci-await-jobs.py` |
|---|---|
| Absolute timeout | `--timeout-seconds` (default 2400; `Check / Clippy / Test` passes 4800) bounds the whole wait. With simultaneous Check and build starts and no queue delay, the 80-minute wait covers the 30-minute build plus a 45-minute shard even if entered immediately, leaving five minutes to observe success. The 95-minute Check cap also allows 10 minutes of checks before the wait and time to report expiry; queue delays or longer checks consume these margins. Each `gh api` call and sleep clips to remaining time; a blocked listing is killed and reaped within 5 s more |
| Late success | A listing arriving after expiry is never accepted as success; the wait fails with a `timed out` diagnostic naming the unavailable listing or pending jobs |
| Failed, skipped, or cancelled job | Fails the wait immediately |
| Unlisted job | Stays pending while any other listed job (except Check itself) is unfinished, then waits `--absent-grace-seconds` (default 120 s) before failing with `ci-await: <job> is absent from the run` (`are` for multiple) |
| Incomplete listing or API error | Never treated as absence; retried within the remaining budget |
| Conditional polling | Single-page job listings with an ETag poll every 3 s; unchanged `304 Not Modified` reuses the cached listing without spending primary quota ([GitHub conditional requests](https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api#use-conditional-requests)) |
| Fallback interval | Missing ETag, API errors, fewer than 100 remaining primary requests, or paginated listings fall back to `--poll-seconds` (default 15 s); a first-page ETag never covers later pages |
| Server backoff | `X-Poll-Interval`, `Retry-After`, and (when exhausted) `X-RateLimit-Reset` raise the interval; HTTP 403 or 429 without `Retry-After` sets a 60 s floor on single-page and paginated listings alike |
| Prompt rate-limit exit | When a 403/429 `Retry-After` or exhausted `X-RateLimit-Reset` exceeds the remaining timeout budget, the wait fails promptly with `ci-await: rate limit:` instead of sleeping out the budget |

A single waiter polling every three seconds makes at most 20 job-listing calls per minute before API latency. That sits well below GitHub's secondary [REST limit of 900 points per minute](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api#about-secondary-rate-limits) for GET requests. Other repository traffic shares those limits, and changed responses still spend primary quota. Inspect `ci-await-api:` counters and fallback behavior on candidate runs instead of assuming every poll is free.

## Narrow a run with Change scope

In `ci.yml`, the `Change scope` job runs [ci-change-scope.sh](../../scripts/ci-change-scope.sh) to narrow each run before allocating build runners. The job never fails (`continue-on-error: true`), and an empty mode admits the full run.

| Mode | When it applies | What runs |
|---|---|---|
| `docs` | Every changed path is qualifying Markdown, and on a push the `before` commit passed its required parent checks | Only `Docs guards` (`ci-guardrails.sh --static`); build and test jobs skip |
| `affected:<crate>,...` | A PR whose changed paths all sit inside workspace crates or `FILE_READERS` (plus qualifying Markdown); never used on pushes | Every job runs, but `Test build` archives only the affected build set and partitions filter to those crates |
| `skip` | A push whose tree matches a merged PR head whose latest `Check / Clippy / Test` succeeded in a `full` run | Nothing reruns; build and test jobs skip |
| `full` | Everything else, including any classification or API error | Every job runs over the entire workspace |

For `skip`, a PR run that tested every crate emits a `Test selection` notice reading `full` in its `Change scope` job. The push requires that notice from the same check suite as the passing `Check / Clippy / Test` check.

An `affected:` PR run, a head with no `Test selection: full` notice, or a merge commit whose tree differs from the PR head runs in `full`. With non-strict required checks, most merges differ because the PR was tested against an older base.

### What qualifies as docs-only

A run qualifies as `docs` only when every changed path is Markdown outside `crates/` and `plugin/` and outside every test-read exclusion:

- Markdown under `crates/` is compiled in as assets, and `plugin/` is the generated skill mirror.
- Every Markdown path declared in `FILE_READERS` in `scripts/ci/ci-test-affected.py` leaves the docs-only lane (derived automatically by `ci-change-scope.sh`), including `docs/design/auto-tasks/1_overview.md` and `website/src/content/docs/reference/config.md`.
- Non-`FILE_READERS` Markdown inputs to `scripts/**/test-*` self-tests also leave the docs-only lane: `RELEASING.md`, `docs/runbooks/RB-15-release.md`, `npm/*`, `docs/design/task-pilot/specs/instruction-core.md`, `docs/standards/*`, `AGENTS.md`, and `CLAUDE.md`.

`docs/runbooks/RB-15-release.md` alone selects `full` because no crate changed. Alongside an eligible crate change, it reads as plain Markdown in `ci-test-affected.py` and narrows to `affected:<crate>,...` for those crates (see [Choose tests on a pull request](#choose-tests-on-a-pull-request)).

A `docs` push additionally requires a successful completed GitHub Actions check on its `before` commit (`Check / Clippy / Test` by default). Any missing, pending, cancelled, failed, or skipped check, or an API error, falls back to `full`. That prevents a skipped run from hiding untested code whose pending run was replaced.

Only `Docs guards` runs in `docs` mode (`ci-guardrails.sh --static`: doc links and indexes, the skill mirror, and other offline file and metadata guards).

### Branch concurrency and parent checks

Push runs of `ci.yml` share one concurrency group per branch without cancelling the running workflow. One run executes, one waits, and a newer push replaces the waiting run. The surviving tip runs in `full` unless its tree already passed full CI on the PR head, or its delta from a checked `before` commit qualifies for `docs`. Replacing a pending code push therefore cannot let a later Markdown-only delta hide untested code.

Skipped jobs keep their check names and report as skipped, which GitHub required checks treat as passing. Orbit's landing logic pays an owed check only with an explicit `success`, so a skipped owed check keeps landing waiting. Orbit's absent-context repair recognizes this exact scope job when proving a missing required check will report after a branch update.

`codeql.yml` and `ci-cache-seed.yml` run the same `ci-change-scope.sh` classifier. Workflows can set `DOCS_BEFORE_CHECKS` (one GitHub check name per line) to override the parent check required for `docs` pushes.

| Workflow | `DOCS_BEFORE_CHECKS` | Precedence and event behavior |
|---|---|---|
| `ci.yml`, `ci-cache-seed.yml` | Unset (defaults to `Check / Clippy / Test`) | `skip` wins over `docs` on pushes |
| `codeql.yml` | `Analyze (actions)`, `Analyze (javascript-typescript)`, `Analyze (rust)` | Every listed check must succeed on `BEFORE`; `docs` overrides `skip`; `schedule` and `workflow_dispatch` always analyze |

An empty mode, or a missing, failed, cancelled, or unfinished parent check, keeps the heavy jobs. `scripts/ci/test-pr-state-workflows.py` tests the classifier against recorded API responses and checks which jobs each mode admits.

<a id="pr-test-selection"></a>

## Choose tests on a pull request

On a non-docs pull request, `Change scope` runs `scripts/ci/ci-test-affected.py --pull-request-scope`, the same dependency graph walk as `make ci-test-affected`. It reads the PR's changed paths and the merge ref's Cargo metadata using the runner's stable toolchain.

It selects the changed crates, their transitive reverse workspace dependents, any crates `FILE_READERS` names for a changed path, and the `ALWAYS_RUN` crates, emitting `affected:<crate>,...`.

`ALWAYS_RUN` is the security and recovery set every PR tests regardless of what changed (about 2% of the suite's test time):

| Crate | Why every PR runs it |
|---|---|
| `orbit-exec` | Sandbox and Bubblewrap boundary; its presence also admits shard 1's Linux sandbox and Landlock gates |
| `orbit-policy` | Authorization policy evaluation |
| `orbit-store` | Store migrations (every failing migration test in the 2026-10-28 to 10-31 CI history lived here) |

The partition guard also runs on every test build. Other failures in that 2026-10-28 to 10-31 history were in `orbit-engine`, `orbit-mcp`, `orbit-cli`, and `orbit-web`, which the reverse-dependency walk selects for any change they can observe.

### When selection falls back to full

Pull-request test selection outputs `full` and runs every test when any of these holds:

- a changed path sits outside `crates/` and is neither declared in `FILE_READERS` nor plain Markdown outside `crates/` and `plugin/` (such as root `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/`, `scripts/`, `plugin/`, or `.github/` files outside the four declared workflows);
- a member's `Cargo.toml` changed, which can alter dependency features across the whole workspace build;
- a path under `crates/` is owned by no current member, such as a removed crate;
- every workspace crate is selected anyway (for example, a change to `orbit-types` or `orbit-common`); or
- the PR file listing is incomplete, or selection fails for any reason (including unreadable Cargo metadata).

A declared `FILE_READERS` path may name zero readers (`()`), so editing it alone runs only `ALWAYS_RUN` instead of `full`:

- `scripts/qa/qa-full-sweep-inventory.json` (read only by the QA guardrail sweep);
- `scripts/test-guards/unit-test-baseline.json` (read only by the always-run `unit-test-inventory.py --check` guard) and the other guard baselines and allowlists listed below;
- `plugin/evals/` (the `claude plugin eval` suite no CI job reads); and
- `scripts/ux-rules/ui/`, `scripts/ux-rules/cli/`, `scripts/ux-rules/tests/`, `scripts/ux-rules/README.md`, `scripts/ux-rules/lib/ui-context.mjs`, `scripts/ux-rules/lib/cli-context.mjs`, and `scripts/ux-rules/lib/manifest.mjs` (no Cargo test reads them since the ux-rules routine was removed; `scripts/ux-rules/run.mjs` is undeclared and still triggers `full`).

### Cross-crate and non-crate file readers

Cargo metadata cannot see a test reading files from another crate or from the repository root. `FILE_READERS` in `scripts/ci/ci-test-affected.py` declares those edges so edits select the reading crates and their reverse dependents.

| Path or prefix in `FILE_READERS` | Selected reader crates |
|---|---|
| `crates/orbit-core/assets/skills/orbit-orchestrate/references/run-debugging-delivery-holds.md`, `plugin/skills/orbit-orchestrate/references/run-debugging-delivery-holds.md` | `orbit-types` (which selects the full workspace) |
| `plugin/skills/` | `orbit-core` (the generated skill mirror; selects `orbit-core` and its dependents plus `ALWAYS_RUN`) |
| `crates/orbit-core/assets/{jobs,activities,executors,auto_tasks}` | `orbit-engine` (`jobs`, `activities`) and `orbit-cli` (`jobs`, `executors`, `auto_tasks`) |
| `crates/orbit-web/assets/dashboard/vendor` | `orbit-mcp` (compiles in vendored dashboard scripts without depending on `orbit-web`) |
| `crates/orbit-engine/tests/engine/pr_landing/fixtures/base-refresh-forge.sh`, `crates/orbit-tools/tests/fixtures/plugins`, `crates/orbit-agent/tests/provider_invocation/fixtures` | `orbit-core`, `orbit-cli`, and `orbit-engine` respectively |
| `.github/workflows/{ci,ci-macos,website-check,codeql}.yml`, `scripts/build-budget.py`, `scripts/ci-await-jobs.py`, `scripts/release/release-readiness-adapter.py`, `docs/development/examples/release-readiness/scripts/release-readiness.yaml` | `orbit-engine` |
| `scripts/ci/ci-test-affected.py`, `scripts/qa/test-qa-full-sweep.py`, `scripts/qa/full_sweep/`, `scripts/release/check_npm_package.py`, `docs/development/examples/release-readiness/auto_tasks/release-prep.yaml`, `docs/design/auto-tasks/1_overview.md`, `docs/README.md` | `orbit-core` |
| `docs/config/01-environment.md`, `docs/development/qa.md`, `website/src/content/docs/reference/config.md`, `plugin/hooks/`, `server.json` | `orbit-cli` |
| Guard baselines/allowlists (listed below), `scripts/qa/qa-full-sweep-inventory.json`, `plugin/evals/`, and the `scripts/ux-rules/` files above | None (`()`; runs `ALWAYS_RUN` alone) |

The zero-reader guard baselines and allowlists in `FILE_READERS` are:

- `scripts/test-guards/unit-test-baseline.json`, `scripts/test-guards/test-child-runner-allowlist.json`, and `scripts/test-guards/test-shell-waits-allowlist.json`;
- `scripts/architecture/too-many-arguments-baseline.json`;
- `scripts/rust-style/rust-source-order-baseline.tsv` and `scripts/dashboard/dashboard-css-literals-baseline.json`;
- `scripts/docs/removed-dashboard-labels-allowlist.json` and `scripts/docs/removed-code-identifiers-allowlist.json`.

Any other non-crate file (besides plain Markdown) triggers `full`.

### How affected test builds keep cached features

`Test build` passes the scope mode to `ci-guardrails.sh --test-archive` as `CI_TEST_SCOPE`. For an `affected:` scope, `ci-test-affected.py --test-build-packages` inspects the PR head's metadata with `cargo tree`. It adds any unselected members needed to keep every dependency's resolved features identical to the workspace build.

Cargo's Resolver 2 unifies features over only the selected packages, so a narrower selection would otherwise recompile dependencies that the CI caches hold with workspace features. Those added crates are **feature anchors**.

`orbit-cli` depends on every other crate, so it appears in nearly every selection. Its dev-dependencies enable the test-only features other crates need (`tokio`'s `test-util`, `rusqlite`'s `hooks`, and `test-support` on `orbit-exec` and `orbit-mcp`), so selections normally need no anchor. A new feature gap adds an anchor (paying its unit-test harness compile cost), and the build log's reason line names it.

Both the folded build (`check-ci-macos.sh --workspace-build --packages`, which checks only macOS workflow filters for built crates) and `cargo nextest archive` receive `-p` for that build set. If the PR head lacks a crate or a feature gap cannot be closed, the build falls back to the full workspace.

The build writes the compiled package list to `PATH.packages`, and the partition proof runs with `--allow-empty`. An archive with few tests can leave a count partition empty while still requiring every test to appear in exactly one partition.

Every test runner passes `-E 'package(a) | package(b) …'` for only the `affected:` crates, so feature anchors' tests are built but not run. The partition guard lists the same filter. Shards keep their names and pass `--no-tests pass`, so an empty shard passes. A `full` archive can never have an empty shard because its partition proof fails `Test build`.

Shard 1's Linux sandbox and Landlock gates run on every `full` run and every `affected:` run containing `orbit-exec`. The other shard-1 gates check their own owning crate (`orbit-core`, `orbit-cli`, or `orbit-engine`). Production Clippy, documentation, and repository guards stay workspace-wide, and every test job still runs so a failed or skipped job fails `Check / Clippy / Test`.

The MSRV check is no longer part of pull requests; it runs push-only on `agent-main` in `.github/workflows/msrv.yml`.

A PR run can still miss a cross-crate file read that neither Cargo dependencies nor `FILE_READERS` records. Pushes to `agent-main` run the full suite by default unless `skip` or `docs` proof applies (see [Narrow a run with Change scope](#narrow-a-run-with-change-scope)).

`scripts/ci/test-pr-state-workflows.py` replays PR selection against `scripts/fixtures/ci-crate-graph.json`. It covers leaf, mid-graph, and core crates, workspace and toolchain files, member manifests, non-crate paths, cross-crate fixtures, removed crates, and selection errors. It also verifies push `skip` evidence, empty-partition handling, and shard-1 sandbox-gate conditions.

## Keep workflow helpers separate from candidate code

Pull request jobs separate candidate code from trusted workflow orchestration into distinct checkouts. Workflow and helper interface edits therefore need neither backward compatibility with older PR heads nor rebases of open PRs.

| Checkout location | Revision | What runs from it |
|---|---|---|
| Primary workspace root | `github.event.pull_request.head.sha` on PRs; `github.sha` on pushes | Candidate builds, tests, and candidate validation scripts (`ci-guardrails.sh`, advisories, compiler cache, CPU timing) |
| `.orbit/tmp/workflow-ci` (sparse checkout) | `github.sha` (the workflow's revision / PR merge ref) | Orchestration helpers: `ci-download-artifact.py`, `ci-download-verified.sh`, `ci-repack-nextest.py`, `ci-probe-bubblewrap.sh`, `ci-rust-dependency-cache-key.py`, and `ci-workspace-cache.py` in `ci.yml` (`ci-download-verified.sh` in `desktop.yml` and `ci-macos.yml`) |
| `.orbit/tmp/dependency-producer` (full checkout in Check) | `github.event.pull_request.base.sha \|\| github.sha` | `scripts/ci-await-jobs.py` in Check's `Await the test build and nextest shards` step, hash-verified from the immutable base Git tree in a scrubbed environment |
| `Change scope` job checkout | `github.sha` directly | `scripts/ci-change-scope.sh` |

Keep this rule when adding a workflow-coupled `scripts/ci/ci-*.py` or `scripts/ci/ci-*.sh` helper to any workflow. Check it out into `.orbit/tmp/workflow-ci` before its first call and invoke it from that path.

Candidate validation scripts stay in the primary checkout so they validate the PR's code and tests. For candidate guards, desktop advisories, compiler cache, and CPU timing scripts, workflow steps select the grouped path (such as `scripts/ci/ci-guardrails.sh`) when present and otherwise fall back to the older flat path.

`scripts/ci/test-pr-state-workflows.py` guards helper ownership and executes an old-head two-revision checkout fixture.

Every checkout sets `persist-credentials: false`, so the job token stays out of `.git/config` while build and test steps run. No job here pushes or fetches from the remote after checkout, and the one authenticated push (`release.yml`'s tap update) passes its credential to that command only. `CheckoutCredentialTests` in `scripts/ci/test-pr-state-workflows.py` fails when a `ci.yml` checkout omits the key.

Orbit's CI-failure sweep (the host pipeline that reads failed GitHub runs and files remediation tasks) reads the workspace-root checkout as the commit under test. It ignores any checkout whose directory is a strict descendant of another checkout directory in the same job log. That keeps `.orbit/tmp/workflow-ci` and `.orbit/tmp/dependency-producer` from looking like a second commit identity. Two workspace checkouts naming different commits remain ambiguous.

## Compile for Windows by hand

`.github/workflows/windows-check.yml` compiles the workspace for `x86_64-pc-windows-msvc` on a hosted Windows runner. It starts only by hand and is not a gate:

```bash
gh workflow run windows-check.yml --ref agent-main
```

- **A green run does not mean that Orbit compiles.** The run ends green even when the compile fails, so that it never holds a merged delivery that waits for base CI. Read the run's summary, which names each crate that failed.
- **The full compiler output is the run's artifact**, `windows-check-<run>-<attempt>`, kept for 14 days.
- **The list can be incomplete.** Cargo goes on after errors, but skips every crate whose dependency failed.
- **Do not start it on a commit that a delivery waits on.** Until the run ends, such a delivery waits for it too.

<a id="getting-a-completed-result-for-a-chosen-agent-main-sha"></a>

## Get a completed result for a chosen agent-main SHA

The release runbook ([RB-15](../runbooks/RB-15-release.md)) deploys only an exact `agent-main` SHA with a completed successful `CI` result, plus completed successful `macOS Platform` (`ci-macos.yml`) and `Desktop App (macOS)` (`desktop-macos.yml`) results for macOS, as [RELEASING.md](../../RELEASING.md) requires.

On a busy day, a push to `agent-main` may never finish. `ci.yml`'s push runs share one group per branch (one running, one pending), so a later merge replaces the waiting run and leaves that SHA `cancelled` with no jobs started. Running `gh run rerun` re-enters the same push group and can be replaced again.

Use a manual `workflow_dispatch` instead. All three workflows — `ci.yml`, `ci-macos.yml` and `desktop-macos.yml` — give each dispatch run a concurrency group of its own (`run-<run_id>`), so later `agent-main` pushes never queue behind, replace, or cancel them.

A dispatch run always takes the `full` change scope (covering every crate in `ci.yml`) and runs all macOS and CodeQL jobs rather than skipping for `docs`. No push starts either macOS workflow, so this dispatch is the only way an `agent-main` SHA gets a [macOS Platform and Desktop App (macOS) result](validation-and-ci.md#run-the-mac-checks).

Workflow helpers still run from the dispatched ref's `github.sha`, as on push and PR runs.

### When the SHA is still the agent-main head

Dispatch all three workflows on `agent-main` and confirm all three runs report your exact `$SHA` (a merge landing between choosing and dispatching moves the branch head):

```bash
SHA=<full agent-main commit>
gh workflow run ci.yml --ref agent-main
gh workflow run ci-macos.yml --ref agent-main
gh workflow run desktop-macos.yml --ref agent-main
gh run list --workflow ci.yml --branch agent-main --event workflow_dispatch --limit 1 --json databaseId,headSha,status,conclusion
gh run list --workflow ci-macos.yml --branch agent-main --event workflow_dispatch --limit 1 --json databaseId,headSha,status,conclusion
gh run list --workflow desktop-macos.yml --branch agent-main --event workflow_dispatch --limit 1 --json databaseId,headSha,status,conclusion
```

### When the SHA is no longer the head

Pin the commit with a throwaway `deploy-candidate/*` ref first. Pushing that ref starts no workflow because it is not a push-trigger branch; it only names the commit for dispatch:

```bash
SHA=<full agent-main commit>
git push origin "${SHA}:refs/heads/deploy-candidate/${SHA:0:12}"
gh workflow run ci.yml --ref "deploy-candidate/${SHA:0:12}"
gh workflow run ci-macos.yml --ref "deploy-candidate/${SHA:0:12}"
gh workflow run desktop-macos.yml --ref "deploy-candidate/${SHA:0:12}"
```

### Wait, verify, and clean up

Wait for all three runs, then verify each run's `headSha` equals `$SHA` and its `conclusion` is `success` before treating the SHA as deployable under RB-15. If a dispatch on `agent-main` reports a different `headSha`, redo it through a `deploy-candidate/*` ref. Delete the temporary ref only after all three runs complete:

```bash
gh run watch <ci-run-id> --exit-status
gh run watch <macos-run-id> --exit-status
gh run watch <desktop-macos-run-id> --exit-status
gh run view <ci-run-id> --json headSha,conclusion,event
gh run view <macos-run-id> --json headSha,conclusion,event
gh run view <desktop-macos-run-id> --json headSha,conclusion,event
git push origin --delete "deploy-candidate/${SHA:0:12}" # only for the pinned-ref route, after all three runs complete
```

## Change the release workflow's candidate run

`release.yml` runs in three modes, chosen by its `plan` job: a tag push publishes, a manual start with `candidate_version` and `candidate_commit` builds a [release candidate](../../RELEASING.md#9c-build-the-release-candidate), and a manual start with `tag` backfills desktop bundles. A workflow edit must keep these true; `scripts/release/test-release-candidate.py` checks them offline:

- A candidate run reaches no job that names a `secrets.` value or asks for write access. That is why its desktop legs are a job of their own, with the steps of `build-desktop`'s Linux legs less the cache.
- One source choice holds for the whole tag run. `plan` picks the candidate or a new build, `desktop-preflight` refuses a candidate the run could not publish whole, and both `prepare-release` and the desktop jobs wait for it.
- A job downstream of one that a mode skips needs `!cancelled()` in its `if`, with each result it needs spelled out. Without it GitHub skips the job too, and a candidate would never be published.
- `scripts/release/release_candidate.py` holds the asset list and every check on a candidate. The list matches `prepare-release`'s. A candidate fits only a tag on the commit the run was started on.
- A candidate run builds the commit that started it. `candidate_commit` only guards against starting on the wrong one, and only the shared `build-desktop` job names a checkout `ref` (`refs/tags/${{ needs.desktop-preflight.outputs.tag }}`), which runs for fresh tag builds and manual backfills only; candidate jobs check out the run commit. A run on the default branch that executes a commit named by an input could poison its caches.
- The `orbit-release-candidate` artifact name stays outside every `pattern:` the workflow downloads.
- No job that a candidate runs restores or saves a cache. It runs on the default branch, whose caches every later tag run can restore.

A change to a workflow file also needs the hosted CodeQL on its exact head: `gh workflow run codeql.yml --ref <branch>`, then read the `Analyze (actions)` job and its alerts. Pull requests do not start it, and `scripts/codeql-rust-local.sh` reads only Rust.

## How builds, lints, and profiles behave in CI

### Profiles, debuginfo, and stripping

In `Cargo.toml`, `[profile.dev.package."*"]` builds dependencies at `opt-level = 1`, and the `test` profile inherits it. That speeds up cold dependency compilation compared with level 2; always measure build time and shard runtime together before changing it.

Workspace members keep their unoptimized debug profile, and release builds keep `[profile.release]`. This profile setting applies to local, Linux, macOS, and Windows dev and test builds alike.

`ci-macos.yml` keys its target caches on the Rust toolchain, lockfiles, all Cargo manifests, and `.cargo/config.toml`. A profile change therefore saves a new cache after rebuilding, while toolchain and legacy restore prefixes reuse compatible artifacts.

`ci.yml` sets `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`, dropping debuginfo from dev and test builds (dependencies included). It also sets `CARGO_PROFILE_DEV_STRIP=symbols` and `CARGO_PROFILE_TEST_STRIP=symbols`: symbol tables and names still took 103 MiB of a 268 MiB CLI binary without debuginfo.

Stripping at link time shrinks the archived, repacked, and extracted binaries. Both profiles match so Cargo reuses artifacts across them. Tests keep their compiled-in names and panic source locations, and no job sets `RUST_BACKTRACE`.

`.github/workflows/coverage.yml` also sets both `DEBUG` variables to `0`, because LLVM source instrumentation embeds coverage mapping without needing debug line tables. Release builds keep their own settings, and local builds keep `[profile.dev]` line tables (`debug = "line-tables-only"`).

### Runner sandbox setup on Linux

The ephemeral Linux runner installs `bubblewrap` and `apparmor-profiles` through `sudo env` with per-invocation `NEEDRESTART_MODE=l` (list-only). That prevents restarting unrelated image services while keeping signed `apt` installation, the live Bubblewrap namespace probe, and the guarded packaged AppArmor profile checks.

See the [Ubuntu needrestart manual](https://manpages.ubuntu.com/manpages/noble/man1/needrestart.1.html) for this environment override; it changes no persistent host setting.

### Local make ci and ci-guardrails.sh phases

Locally, `make ci` keeps single-process full mode: the folded build, then nextest from its binary listing.

`ci-guardrails.sh` repeats a wall-second phase breakdown at Bash's one-second resolution (with each command's exit status) at the end of its log, including on failure. That lets bounded hosted excerpts separate build and check costs from nextest testcase sums and total job elapsed time.

| `ci-guardrails.sh` mode | Recorded phases |
|---|---|
| Full (`make ci`) | `fmt`, `workflow-test-list-build` (folds in all-targets Clippy), `exclusive-self-tests`, `workspace-test-listing`, `workspace-tests`, `clippy-production`, `documentation`, `supply-chain`, `guard-pool`, `repository-guards` |
| `--test-archive PATH` | `workflow-test-list-build`, `workspace-test-archive` |
| `--test-partitions PATH` | `workspace-test-archive-extract`, `workspace-test-partitions` (stops before `workspace-test-partitions` if extraction fails) |
| `--checks` (local; no hosted job) | `fmt`, `clippy-production`, `documentation`, `apple-target-check`, `supply-chain` |
| `--checks-core` | `fmt`, `clippy-production`, `documentation`, `supply-chain` |
| `--checks-apple` | `apple-target-check` |
| `--guards`, `--guards-core` | `guard-pool`, `exclusive-self-tests`, `repository-guards` |
| `--guards-qa` | `qa-guards` (explicitly logs whether the fixture self-test ran or was skipped) |

`apple-target-check` uses plain `rustc` with `RUSTC_WORKSPACE_WRAPPER` and `CLIPPY_ARGS` unset, lowered like the other check-chain commands. Full local `make ci` skips it so local runs stay on the host target; the informational `macOS Clippy (informational)` job is unchanged.

`guard-pool` measures from pool launch through its last reaped member.
The verified-download fixture runs beside the pool outside its slots.
`exclusive-self-tests` measures from exclusive lane launch through that
worker's completion. The workers record their completion before the parent
joins or replays their logs.

`repository-guards` covers the whole guard window, including the
verified-download fixture. Its `tail_seconds` field reports how long that
fixture extends the window after both lanes finish. All three records use
Bash's whole-second resolution. In full mode the guard work can overlap
the workflow test build.

In full mode, `workspace-test-listing` lists the folded build's binaries and `workspace-tests` runs nextest without invoking Cargo. Meanwhile, production Clippy and then documentation run in the background under Linux's idle scheduling class (`chrt --idle 0`), or `nice -n 19` where unavailable. Neither lowers the parent process's priority.

Production Clippy checks lib and bin targets and writes no test binary nextest runs. The production check, folded test build, and documentation all invoke `clippy-driver` through [with-test-build-lint.sh](../../scripts/ci/with-test-build-lint.sh). Its checked modes reject compiler warnings outside the source-order baseline, including Cargo's diagnostic replays for fresh units.

The repository guards also run [the Rust module-order check](../../scripts/rust-style/check-rust-module-order.py) on changed files in both Rust workspaces, including declarations in inactive `cfg` branches. See [the source-order decision](../design/architecture-restructure/4_decisions.md#source-order-and-review-coverage) for the tests-last rule, macro expectations, and literal review checks.

Production code denies `clippy::disallowed_methods` via crate-root attributes that override the wrapper's command-line `-A`. Cargo fingerprints the lint environment, so `cargo doc` reuses that check of every workspace library and runs only `rustdoc`. The background check chain joins before `supply-chain`, and an earlier failure still reports later phases.

## How hosted CI caches dependencies and workspace outputs

### Rust dependency caches

`Swatinem/rust-cache` stores dependency artifacts only. It keeps one entry each for `Test build`, `Check / Clippy / Test`, `Apple target check`, and `CI guardrails` in `ci.yml`, plus the MSRV entry saved by `msrv.yml` pushes.

Every job, plus each seeder in `ci-cache-seed.yml`, derives its `prefix-key` from `scripts/ci/ci-rust-dependency-cache-key.py`. Adding a workspace dependency keeps the restore namespace, while a profile or root build-setting change starts a new namespace.

Every `rust-cache` step sets `save-if: ${{ github.event_name == 'push' }}`. Pull requests restore the base branch's entries and never save; only pushes to `main` or `agent-main` save. `scripts/ci/test-pr-state-workflows.py` fails if any cache step in `ci.yml` can save on a non-push event. A missed key or failed restore leaves a cold or partial `target/`, and Cargo rebuilds what is missing.

Hosted CI keeps no shared compiler-object cache:

- `Test build`, `Check / Clippy / Test`, and `Apple target check` run `rustc` directly (`ORBIT_COMPILER_CACHE=0`).
- Only `CI guardrails` installs `sccache`, solely for the compiler-cache namespace regression, which keeps its cache in a temporary folder.
- `sccache` cannot cache folded workspace compilations running through `clippy-driver`, and `rust-cache` already supplies dependencies. See [hosted CI build caches](ci-build-caches.md#why-sccache-did-nothing) for measurements.

### Workspace output cache in Test build

`Test build` separately restores workspace member outputs into `target/`. The v3 cache uses `ci-workspace-cache.py pack --exclude-package orbit-cli` to store a 512 MiB Zstandard-window tar stream containing only `target/.orbit-source-inputs.json` and non-excluded workspace-member outputs, omitting third-party dependency artifacts already restored by `Swatinem/rust-cache` and `orbit-cli` (which always rebuilds per commit because `build.rs` embeds HEAD). A v3 miss falls back to the previous v2 full-target cache until an executed protected-branch push populates v3.

The cache key binds the Rust toolchain, root and member Cargo manifests, `Cargo.lock`, `.cargo/config.toml`, `scripts/ci/with-test-build-lint.sh`, and `scripts/ci/ci-workspace-cache.py`. `ci.yml` is intentionally excluded so job-scheduling edits reuse workspace outputs. Only protected-branch pushes save this cache.

After unpacking, `ci-workspace-cache.py restore` restores old source mtimes only for files with identical bytes, modes, and sizes, and gives changed or new files a fresh mtime. Cargo still invalidates compiler, feature, and codegen environment changes. A workflow file is an ordinary tracked input: changed bytes get a fresh mtime, and Cargo rebuilds only consumers tracking it via `include_str!` or `cargo:rerun-if-changed`.

The restore step prints one JSON object:

| Restore outcome | JSON fields printed |
|---|---|
| No manifest (including cold miss) | `cache: "miss"`, `reused_inputs: 0` (no `source_head` or `changed_inputs`) |
| Restored manifest | `cache: "restored"`, `reused_inputs`, `changed_inputs`, and `source_head` (commit captured in the manifest; a partial `restore-keys` match may be older than the PR base) |

`git diff --name-only <source_head> <tested_head>` and `changed_inputs` measure different things. The commit diff lists tracked path changes between commits (including deletions) and never lists untracked files. `changed_inputs` counts current regular files (tracked or non-ignored untracked) whose bytes, mode, or size differ from or are absent from the manifest. Deletions are not counted, and each counted file gets a fresh mtime.

Because `check-ci-macos.sh --workspace-build` consumes Cargo's JSON stream, Cargo's own progress is hidden and the step prints `check-ci-macos: workspace units rebuilt=N fresh=M rebuilt_packages=…` instead.

Editing a library's `src/` rebuilds that library and every selected workspace dependent, while a test-only edit rebuilds its test target. `orbit-cli`'s `build.rs` also watches non-ignored top-level workspace entries (skipping `.git`, `target`, and any directory containing `OUT_DIR`) and Git HEAD/index refs, so `orbit-cli` units appear in nearly every PR's rebuilt set. Read both the restore JSON and the rebuilt-units line before attributing build time to runner CPUs.

### Background: the 2026-11-17 cache-key investigation

An investigation on 2026-11-17 traced a 279 s folded test build in hosted run 44043933622 (`Check / Clippy / Test`: 516 s) to a workspace-cache miss. Hashing `ci.yml` into the cache key had invalidated the cache on every workflow edit.

A local six-run replay tested a workflow-only edit on a dependency-free two-target fixture under the folded lint environment. Median restore-plus-build time dropped from 0.279 s to 0.073 s, and compiler invocations dropped from two to zero. Changed codegen settings and embedded workflow bytes still rebuilt, and no checks were retired.

That replay measured cache invalidation, not hosted seconds saved. Download and copy costs were excluded, the fixture was small, and an executed protected-branch `Test build` must populate a new namespace (`ci-cache-seed.yml` seeds dependencies only, not workspace outputs). Measurement commands, logs, and the replay script remain in that task's `ci-budget/` artifacts.

<a id="hosted-ci-budget-handoff"></a>

## Measure the 400-second CI budget after a merge

After a CI scheduling or cache change merges, wait for 20 completed `ci.yml` pull-request runs carrying the merged layout. Collect their raw REST job data and replay the p90 offline. The [budget measurement handoff](../design-patterns/test_strategy.md#quality-and-the-400-second-budget) gives the full collection details; local implementation runs never certify a post-merge hosted p90.

Record the collection time, each run ID, reported head SHA, conclusion, and workflow revision:

```bash
mkdir -p .orbit/tmp/ci-budget-after
# Collect the completed PR population, including executed failures.
gh run list --workflow ci.yml --event pull_request --status completed \
  --limit 20 --json databaseId,headSha,conclusion,createdAt \
  > .orbit/tmp/ci-budget-after/list.json
python3 - <<'PYTHON'
import json
import subprocess
from pathlib import Path
root = Path('.orbit/tmp/ci-budget-after')
runs = []
for entry in json.loads((root / 'list.json').read_text()):
    run = str(entry['databaseId'])
    # Keep the raw REST data: gh run view's job projection omits fields that
    # may be useful when diagnosing scheduling, such as job created_at.
    data = subprocess.run(['gh', 'api', '--paginate', '--slurp',
        f'repos/{{owner}}/{{repo}}/actions/runs/{run}/jobs?filter=latest&per_page=100'],
        capture_output=True, text=True, check=True).stdout
    (root / f'{run}-jobs.json').write_text(data)
    runs.append(dict(entry, jobs=[job for page in json.loads(data) for job in page['jobs']]))
(root / 'runs.json').write_text(json.dumps(runs, indent=2) + '\n')
PYTHON
python3 scripts/ci/ci-p90.py --from-json .orbit/tmp/ci-budget-after/runs.json \
  --budget-seconds 400 > .orbit/tmp/ci-budget-after/p90.log
```

You can also run `python3 scripts/ci/ci-p90.py --limit 20 --budget-seconds 400` directly against GitHub, though saving raw REST job JSON preserves `created_at` for queue-wait reporting.

Preserve `ci-p90.py`'s exit status:

| Exit status | Meaning |
|---|---|
| `0` | Nearest-rank p90 is within the 400 s budget |
| `1` | Nearest-rank p90 exceeds the budget |
| `2` | No executed `Check / Clippy / Test` job in the cohort |
| `3` | `gh` CLI failure (not an over-budget verdict) |

Include every required metric in the measurement record:

- **Durations and gaps:** report nearest-rank `ceil(0.9 * n)`, the ascending executed Check start-to-completion durations, median, and maximum. Count skipped, cancelled, missing/invalid jobs, and executed failures separately; never count a gap as a zero-duration pass.
- **Attempts and cohort limits:** the snippet selects `filter=latest`; include earlier attempts separately if reruns occurred. Disclose mixed workflow revisions or fewer than 20 usable runs rather than discarding slow runs.
- **Attribution checks:** compare workspace and dependency cache hits, selected crates, runner image/CPU, compile/guard/transfer/partition phases, and cold-cache runs before attributing any delta.

Report runner queue wait independently from Check elapsed time:

- Record Check's pre-start wait (`started_at - created_at`) separately when `created_at` is available.
- For each awaited job, report its queue overlap with Check's window: `max(0, min(job.started_at, check.completed_at) - max(job.created_at, check.started_at))`. Report each interval and their union, never their sum as extra elapsed time.
- Label these intervals as scheduling/queue upper bounds unless an actual ready/queued timestamp exists, because job creation can precede dependency readiness.
- If `created_at` is absent, report exact queue wait as unavailable; `workflow.createdAt` to job start includes dependencies and is only an upper bound.
- Also report lag from `Change scope` completion to each runner's start, which exposes extra test runners waiting for capacity.

Never subtract queue time from the 400 s Check budget. Attach raw records, `p90.log`, and gap counts to the operator's measurement record. A p90 over 400 s requires a follow-up repair and must never be recorded as restored.

### Pass 20 — Guardrail phase timing and changed-input fixtures

The 2026-12-05 watch recorded 921 s Check p90 over 17 executed jobs in 20
completed PR runs. CI guardrails finished last in all seven runs that
selected self-tests. The phase records now distinguish the two lane
completions from the waiting-fixture tail. The fast guard self-test batches
its changed-input matrix while retaining full guard runs for each Git input
source. See the [budget pass record](../design-patterns/test_strategy.md#pass-20--guardrail-phase-timing-and-changed-input-fixtures).

The local diagnostic ran one clean and one edited pass in sequence on the same
Linux checkout at `1b01e36751eafb62be9cc5a5f40ee7be18a3d033` with
`ORBIT_COMPILER_CACHE=0 CI_SELF_TESTS=all scripts/ci/ci-guardrails.sh --guards`.
Bash 5.3.9, Rust and Cargo 1.98.1, ripgrep 16.0.0, and
`/usr/bin/python3` 3.14.4 were identical across the two runs. Both used the
host's default CPU affinity and exited 0.

Whole-run wall was 500.511 s on the starting checkout and 387.865 s on the
candidate. The fast guard self-test took 95.025 s and 61.503 s, respectively.
The candidate recorded 371 s for the pool, 387 s for the exclusive lane, and
387 s for repository guards, with a 0 s tail.

Hosted compliance with the 400 s budget remains unverified. After merge,
once the latest 20 completed PR runs carry the revision, run
`python3 scripts/ci/ci-p90.py --limit 20 --budget-seconds 400`. Report
executed, skipped, cancelled, and missing counts. Report the self-test stratum
with a `CI guardrails` job over 600 s separately and keep queue waits separate.

### Pass 21 — Test-lane workspace cache trimming, parallel archive download, background extraction, skill scope narrowing, and long-test scheduling

The 2026-12-11 watch (`ORB-35649`, latest 20 completed `pull_request` `ci.yml` runs `48756446048` back to `48747232774`) recorded a nearest-rank Check p90 of `649 s` over 7 executed runs (5 success, 2 failure; 13 skipped docs-only, 0 cancelled, 0 missing; ascending `247, 438, 481, 503, 565, 582, 649` s; median `503 s`; successes n=5 p90 `582 s`). The Test lane (`Test build` + slowest test partition) bound 5 of 7 executed runs and exceeded `400 s` on 6 of 7 (`+473..+663 s`). See the [budget pass record](../design-patterns/test_strategy.md#pass-21--test-lane-workspace-cache-trimming-parallel-archive-download-background-extraction-skill-scope-narrowing-and-long-test-scheduling).

Against pre-edit base `48db7fbfc9d0d3245c55e91efb8af6ba5fde7be8` under matching CI-profile conditions (`rustc`/`cargo 1.98.1`, `ORBIT_COMPILER_CACHE=0`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_{DEV,TEST}_DEBUG=0`, `CARGO_PROFILE_{DEV,TEST}_STRIP=symbols`), the candidate delivers five deterministic Test-lane reductions:

- **Workspace output cache `v3` (`ci-workspace-cache.py pack --exclude-package orbit-cli`, with `v2` fallback):** packed files drop `3,643 -> 427` (`-88.3%`), raw bytes drop `6,216.3 MiB -> 3,587.2 MiB` (`-42.3%`), and `zstd -3 --long=29 -T4` compressed bytes drop `1,176.6 MiB -> 660.3 MiB` (`-43.9%`; local diagnostic pack/unpack wall `8.66 s -> 5.35 s` and `4.814 s -> 2.903 s`). Background `Start the shard coverage proof` also runs at `nice -n 19` to yield CPU to `Pack nextest archive for transfer`.
- **Parallel Attempt-1 shard archive download:** normal-path downloads collapse from 4 serial steps (`19.2–31.9 s` hosted) to 1 parallel 4-part step (`Download nextest archive part 1-4`, `digest-mismatch: error`), while retaining per-part verified retry attempts 2 and 3 on Attempt-1 failure.
- **Background shard archive extraction:** `Start nextest archive extraction` overlaps `ci-repack-nextest.py extract` behind an exclusive `flock` with `Finish the pinned toolchain install`, the 3 tool-cache restore/install steps, and `Prepare and probe Bubblewrap` (removing 8 serial steps ahead of extraction), joining at `Finish nextest archive extraction` before `Run nextest shard`.
- **Narrowed `FILE_READERS` skill escalation:** non-delivery-holds skill edits (e.g., `crates/orbit-core/assets/skills/orbit/SKILL.md`) drop from `full` (`20` crates, `53` test binaries, `5,261` tests) to `affected:8` (`8` crates, `26` test binaries, `3,425` tests, `0` feature anchors; `-60.0%` crates / `-50.9%` binaries / `-34.9%` tests), while both `run-debugging-delivery-holds.md` copies still select `orbit-types` (`full`).
- **`[profile.ci]` long-test priority scheduling:** all `41` live unprioritized cohort `>= 12 s` + Partition-6 tail tests (`10.70–50.07 s` hosted) now run with `priority = 100`.

Every required check, `ALWAYS_RUN` crate (`orbit-exec`, `orbit-policy`, `orbit-store`), shard-1 capability/sandbox gate, and exact-once 13-partition proof (`5,261` tests) stays enabled with no retries, sleeps, hidden skips, or weakened assertions.

Local measurements are diagnostic only and do **not** certify hosted `400 s` p90 compliance. After merge (and once an executed protected-branch push populates the `v3` workspace cache and 20 completed `pull_request` `ci.yml` runs carry the merged revision), the operator runs:

```bash
python3 scripts/ci/ci-p90.py --limit 20 --budget-seconds 400
```

Report executed, skipped, cancelled, and missing counts, executed failures, and separate runner queue wait without subtracting queue wait from the 400 s Check budget.

## Read the security review trial

`.github/workflows/security-review-record.yml` records what a required security review would decide for each pull request to `agent-main` or `main`. It blocks nothing and is not a required check. It posts a passing status named `Security review (trial)` whose text starts with `Would pass` or `Would hold`, then names the target branch and the reason.

It would hold a pull request in these cases:

- it changes a path in `PATHS` in `scripts/ci/security-review-trial.py`, which copies the workspace's security path hold rule. A moved file counts under its old and new path;
- it has the `security` label. The hold stays on that commit after the label is removed, and a new push is decided again;
- GitHub's file list could not be read in full. The next event reads it again.

It records nothing for a pull request from a fork, whose token cannot post a status, or while a pull request has a merge conflict, because GitHub then starts no `pull_request` workflow. It also records nothing for a pull request that closed or merged before its jobs started.

To set the answers beside what merged, use the time the trial landed as the start:

```bash
python3 scripts/ci/security-review-trial.py compare --since 2026-12-22T00:00
```

Keep these properties when changing the workflow:

- **Its token can post statuses.** The script comes from the default branch, not the pull request, and reads the pull request through the API. Never check out or run pull request code in it. GitHub does take the workflow file itself from the pull request, so a change to that file needs a security review.
- **It uses `pull_request`.** GitHub blocks `pull_request_target` on public repositories by default: such a run ends in a startup failure and posts nothing.
- **Its job must always pass.** A failed or cancelled check can stop a delivery that is waiting on other checks. No step can fail the job, and runs for one pull request queue instead of replacing each other.
- **It hides a missing CI run.** Delivery re-requests checks when a pushed head has no workflow run at all, and this run counts as one. Such a head waits for its normal limit instead.

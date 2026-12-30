---
type: context
summary: "What to run before handing off an Orbit change, which checks gate its pull request, and where to look when a check fails."
created_date: 2026-11-27
reader: "a contributor who wants to know what to run before handing off a change, or why a check failed"
question: "what do I run before I hand off a change, and why did a check fail?"
---

# Validation and CI

Before you hand off a change, run `make ci-guards` and `cargo fmt --all -- --check`, plus `make ci-lint-affected` when a workspace crate changed. Then run the tests of the behavior you changed.

On macOS, keep `CARGO_TARGET_DIR` outside `/tmp`, `/private/tmp` and `/private/var/folders`. Confined processes may write those system scratch folders, so tests that expect writes there to be refused can fail. The required pull request checks run the full suite, so no local full-suite run is required.

Handoff is the point where you pass a finished change on for review and delivery. When a check fails, find it in the sections below: each names where its output and its fix are.

**On this page**

- [Run these before every handoff](#run-these-before-every-handoff)
- [Add the checks your change needs](#add-the-checks-your-change-needs)
- [What each make target runs](#what-each-make-target-runs)
- [Lint the crates you changed](#lint-the-crates-you-changed)
- [Which tests make ci-test-affected runs](#which-tests-make-ci-test-affected-runs)
- [Check whether a failure is pre-existing](#check-whether-a-failure-is-pre-existing)
- [Set up Python for the guards](#set-up-python-for-the-guards)
- [Read a failed managed validation](#read-a-failed-managed-validation)
- [Required validation commands](#required-validation-commands)
- [Checks that do not run on your pull request](#checks-that-do-not-run-on-your-pull-request)
- [Tasks that expect no diff](#tasks-that-expect-no-diff)
- [Where the other questions went](#where-the-other-questions-went)

## Run these before every handoff

These local checks are required for every diff.

| Check | When | What it catches |
|---|---|---|
| `make ci-guards` | Every diff | Static repository guards. No build and no network. [What each guard checks](repository-guards.md) |
| `cargo fmt --all -- --check` | Every diff in a Rust workspace | Formatting, test targets included |
| `rustfmt --check --edition <crate edition> <path> ...` | Each changed test `.rs` file | Formatting, with the edition of the file's crate |
| `make ci-lint-affected` | A workspace crate changed | Clippy and warnings-denied rustdoc for the changed crates. [Details](#lint-the-crates-you-changed) |
| Strict Cargo Clippy | `desktop/` changed | Lint for the desktop app, a separate Cargo workspace |

When you apply rustfmt fixes, include the changed test files. Do not limit formatting to production files. `make ci-lint-affected` exits without compiling when no workspace crate changed.

Run these even when pipeline final validation names the same guard, and fix what they report. Pipeline final validation is the list of commands, `task.final_validation_commands`, that the delivery pipeline runs itself on the committed candidate. It does not replace these checks, and these checks do not replace any required delivery gate.

### What the pull request checks cover

There is no required local full-suite run. The required PR checks are `Check / Clippy / Test` and `Test shard 1/3`, `Test shard 2/3` and `Test shard 3/3`. They gate formatting, guardrails, lint, rustdoc, goldens and the whole test suite.

So the make targets below are focused tools, not blanket pre-handoff gates. A red required check on the PR is repaired through the PR, by auto-fix or a follow-up commit. [Hosted CI](hosted-ci.md) explains how those jobs run.

## Add the checks your change needs

Run the tests of the behavior you changed, and the rows below that match your change.

| Your change | Run |
|---|---|
| A golden surface: CLI help, the CLI environment reference, MCP text (including the per-role surface budget and the help row and MCP description length bounds), sandbox profiles or ledger schemas | `make goldens`. To regenerate, `make goldens UPDATE=1`, then review the diff |
| Only the environment documentation | The environment-reference command [below](#regenerate-the-environment-reference) |
| A generated row in `docs/INDEX.md` or `docs/design/FEATURES.md` | `make docs-index`, then `scripts/docs/generate-doc-indexes.sh --check`. [Details](#regenerate-the-docs-indexes) |
| A test that macOS CI selects, renamed or merged | Update the filter in `.github/workflows/ci-macos.yml`, then run `make check-ci-macos` |
| A skill doc | Edit it under `crates/orbit-core/assets/skills/`, then run `scripts/plugins/sync-plugin-skills.sh` |
| Rust behavior | The tests of that behavior. [Focused filters do not stand in for the affected-test gate](#tests-you-ran-do-not-stand-in-for-the-gate) |

A golden is a saved copy of output, such as help text, that a test compares against.

`make check-ci-macos` lists the tests actually compiled, with the workspace feature set. So a macOS filter cannot silently become a pass that ran no test.

Skill docs are canonical under `crates/orbit-core/assets/skills/`. The sync script regenerates the mirror in `plugin/skills/`, and `make ci-fast` fails on a stale mirror.

### Regenerate the environment reference

For a change to the environment documentation alone, run this and review the generated change in the [configuration reference](../config/01-environment.md#environment-variables):

```bash
ORBIT_UPDATE_HELP_GOLDENS=1 cargo test -p orbit-cli --test output help_goldens::env_reference::config_environment_reference_matches_registry -- --exact
```

### Regenerate the docs indexes

An edit can change a generated row in `docs/INDEX.md` or `docs/design/FEATURES.md`. Indexed Markdown frontmatter, a first heading or a summary can each do it. Then run `make docs-index`, review the generated files, and run `scripts/docs/generate-doc-indexes.sh --check`.

Include any generated change with the source edits. Do so even when `make ci-fast` is pipeline-owned final validation.

### Tests you ran do not stand in for the gate

`make ci-fast` passing says nothing about the Rust tests. Focused test filters help you investigate, but they do not replace `make ci-test-affected`. An existing test can encode behavior your change breaks, even when your new tests pass.

### Run Cargo gates one at a time

Run Cargo-based gates one at a time when they share a target directory, or give each its own `CARGO_TARGET_DIR`. These are `ci-fast`, `ci-test-affected`, `goldens`, `ci-lint`, and `cargo test` or `nextest`.

Concurrent gates in one target can rebuild `target/debug/orbit` under running generation-bound fixtures and fail them.

## What each make target runs

```bash
make ci-guards         # static repository guards; no build or network
make ci-fast           # MSRV compile check, formatting, script guardrails; no Rust tests
make ci-test-affected  # complete test targets of changed crates and their workspace dependents
make ci-lint           # clippy for production and all targets, then rustdoc
make ci-lint-affected  # production, all-targets and rustdoc wrapper checks for changed crates
make goldens           # CLI/MCP (tools/list snapshot, role-surface budget and length bounds), environment reference, CI log, sandbox and SQLite ledger schema goldens
```

`make ci-guards` is the same as `scripts/ci/ci-guardrails.sh --static`. It is the offline subset of the fast repository guards. It names failing guards, exits nonzero on failure, and prints each guard's wall time and the total. [Repository guards](repository-guards.md#what-make-ci-guards-runs) lists what it includes.

`make ci-fast` runs the repository script checks and the MSRV compile check, but no Rust tests. [Repository guards](repository-guards.md#how-make-ci-fast-runs-the-guards) explains how it runs them.

## Lint the crates you changed

`make ci-lint-affected` is the pre-handoff lint check for Rust changes. For each workspace crate changed against the base, it runs both `ci-lint` Clippy passes and warnings-denied rustdoc, one after another, under `scripts/build-budget.py`.

The base is `CI_TEST_BASE`. Without it, the gate uses the merge base with `origin/agent-main`, or with `agent-main`. When no workspace crate changed, it exits `0` without compiling.

```bash
make ci-lint-affected
# equivalent per-crate commands:
scripts/build-budget.py -- scripts/ci/with-test-build-lint.sh --check cargo check -p <crate> --lib --bins --message-format=json --quiet
scripts/build-budget.py -- scripts/ci/with-test-build-lint.sh --check cargo check -p <crate> --all-targets --message-format=json --quiet
RUSTDOCFLAGS="-D warnings" scripts/build-budget.py -- scripts/ci/with-test-build-lint.sh --check cargo doc --no-deps -p <crate> --message-format=json --quiet
```

Replace `<crate>` with the package name. For a crate with no library target, `orbit-cli`, the gate uses `--bins` in place of `--lib --bins` in the production Clippy command.

`--quiet` drops Cargo's cache-dependent build progress. So a warning-only failure prints the same output on a cold and a warm target directory.

Under Orbit's validation runner, the gate reports its crate selection and lints a handed selection instead of the diff. See [the lint summary](validation-evidence.md#the-lint-summary).

### What the three checks cover

Keep the whole final-validation commands with the pipeline. These scoped checks cover production channel restrictions, test targets, and private or broken documentation links.

All three use the lint environment from `make ci-lint`. Crate-root `deny(clippy::disallowed_methods)` attributes override its command-line `-A` in production. The doc build reuses Clippy's check.

The wrapper fails on compiler warnings, except the recorded [STD-12 ordering debt](../design/architecture-restructure/4_decisions.md#roll-out-std-12-declaration-and-literal-order).

### Rustdoc fails with EPERM on a macOS agent lane

On a macOS agent lane, the warnings-denied rustdoc command can fail with `EPERM` when a rustdoc output path matches the agent sandbox's case-insensitive secret-file deny, `**/*.env.*`. An agent lane is the sandbox an agent run executes in.

orbit-common emits no matching page. Its `Env` type is a `#[doc(hidden)]` alias of `EnvSnapshot` (`crates/orbit-common/src/env.rs`), so rustdoc writes `struct.EnvSnapshot.html` and no `struct.Env.html`. A future rustdoc page that matches the deny fails the same way: rustdoc tries to create it, the deny refuses the write, and the command exits 101.

The deny is correct and stays. Do not add a sandbox policy or test exception for it.

1. Record that run as `not_run`, quoting the `EPERM` denial and the exit status. Never describe it as passed.
2. Name its evidence in the execution summary: the hosted Linux CI documentation step. That is the `Check / Clippy / Test` job's format, Clippy and documentation step (`scripts/ci/ci-guardrails.sh --checks-core`). It runs the same warnings-denied `cargo doc` over the whole workspace.

<a id="affected-test-selection"></a>

## Which tests make ci-test-affected runs

`make ci-test-affected` (`scripts/ci/ci-test-affected.py`) reads Cargo metadata without compiling. It selects every crate with changed paths, plus all transitive reverse workspace dependents. Dev, build, renamed, optional and target-specific edges all count.

It then runs their library, binary and integration test targets with nextest, or Cargo if nextest is missing. It runs under the shared [build-budget admission](../runbooks/RB-02-build-budget.md). For example, a change under `crates/orbit-core/` selects `orbit-core`, `orbit-cmd`, `orbit-web` and `orbit-cli`.

Doctests are disabled workspace-wide (`[lib] doctest = false`). `scripts/docs/check-doctest-fences.sh` fails a runnable fence instead of running it.

| Rule | Detail |
|---|---|
| Diff | Committed, staged, unstaged and non-ignored untracked paths. A move selects both crates |
| Base | The merge base of `HEAD` with `origin/agent-main`, or local `agent-main` if the remote ref is absent. Override it with `CI_TEST_BASE=<rev>`. An unavailable base fails the gate |
| Everything | A change to `Cargo.toml`, `Cargo.lock`, `.cargo/`, `.config/` or the toolchain files, or a removed crate, selects every crate |
| Nothing | A docs-only diff selects nothing and passes without compiling |
| Inspect | `python3 scripts/ci/ci-test-affected.py --list [--base <commit>]` |

A reviewer with a pinned delivery base must run `CI_TEST_BASE=<base.commit> make ci-test-affected`.

### Tests that read files in another crate

Cargo cannot see a test reading files outside its crate. Declare the path prefix and the reading crates in `FILE_READERS` in `scripts/ci/ci-test-affected.py`. A declared crate missing from metadata fails the gate.

The static repository guard checks common literal Markdown paths in Cargo test and source files on every pull request and in `make ci-guards`. Dynamically constructed paths and other read forms still need a manual declaration.

### The gate fails on a stale macOS test name

The gate first runs `scripts/ci/check-ci-macos.sh` under build admission when the diff touches either of these:

- a path under a crate's `tests/` directory (`crates/**/tests/**`, `crates/**/src/**/tests/**`), added, deleted, renamed or edited;
- `.github/workflows/ci-macos.yml`, edited.

The check lists the tests the macOS workflow names and runs none. If one of its paths or filters no longer matches, it exits before any test runs. The failure names the stale entry in `.github/workflows/ci-macos.yml`, which is the file to fix.

A diff touching neither skips the check. A replayed `ORBIT_VALIDATION_SELECTION` carries no diff, so it skips the check too: the candidate run that named the selection already ran it.

### Entry points for hosted CI

`--pull-request-scope FILE` and `--test-build-packages CRATES` are the pull-request CI's entry points ([PR test selection](hosted-ci.md#pr-test-selection)). They read Cargo metadata, and `cargo tree`, but no diff, and run no test.

### How the gate runs nextest and reports output

Nextest runs with `--success-output immediate`. The gate archives its complete merged stdout and stderr in a unique `ci-test-affected-nextest-*.log` under `.orbit/tmp/`. It streams progress, summaries, diagnostics and failing-test blocks.

Passing-test blocks stream only host-evidence notices: `DEFERRED:`, `SKIP:`, `skipping:` or `skipping `, and sandbox-unavailable markers. They also stream a Git-feature note, `test-note: git feature unavailable:` ([why](testing.md#git-features-the-installed-git-lacks)), but it is relayed without being listed in the summary's `notices`. The summary keeps up to 1,000 prefixed notices, truncating each after 2,048 characters with a pointer to the log. An extra entry counts omitted notices.

The gate reads the runner in 64 KiB chunks and writes each chunk to the log before decoding it. It judges and relays a longer line in pieces of at most that size, so one endless line cannot grow gate memory.

Without nextest, `cargo test` runs full targets or replays bare names with `--exact`. It does not expose passing-test captured output. A selection containing any binary-qualified test requires nextest because applying bare names across packages could run other tests. Only the JUnit report supplies executed identities.

#### The test environment

A temporary directory inside the checkout is added to `GIT_CEILING_DIRECTORIES`. `ORBIT_WORKER_CONTEXT_REQUIRED` is dropped ([why](testing.md#test-process-environment)). The rest of the run envelope passes through.

#### Observed streams and shutdown

The Cargo fallback drains stdout and stderr independently and relays partial lines immediately. Both runners collect timing evidence as output arrives, so later noise cannot evict earlier measurements. Timing parsing skips individual lines longer than 64 KiB. Cargo reports and JUnit take precedence over console totals. A relay I/O failure stops the command's process group before waiting for the readers, then propagates the original error.

These commands own a separate session. The gate forwards graceful SIGTERM shutdown through cleanup, escalating to SIGKILL after a short grace to stop descendants holding the pipes. Killing the gate directly with SIGKILL cannot run this cleanup.

## Check whether a failure is pre-existing

A failure is pre-existing when the same tests also fail with the same errors on the unmodified base. A test that fails only on the candidate, or with a different error, belongs to the change. When the environment stops the affected tests from reaching their assertions on both sides, the gate is `not_run`, not pre-existing. Replay it soon after the candidate run, since fixture deadlines depend on host load.

1. Extract the base under `.orbit/tmp/`, for example `git archive <base> | tar -x -C .orbit/tmp/base`.
2. Refresh the extracted files' timestamps.
3. Give the replay its own `CARGO_TARGET_DIR`. On macOS, put it outside `/tmp`, `/private/tmp` and `/private/var/folders`. Confinement allows writes to those system scratch folders, so tests expecting those writes to be refused can fail. The `orbit update` fixtures copy the tested binary to their own `target/debug/orbit`.
4. Set `GIT_CEILING_DIRECTORIES` to `.orbit/tmp`, so its fixtures cannot find the surrounding checkout.
5. Replay only the failing tests, not the whole selection, in one of two ways:
   - hand the candidate's summary `selection` back with `failing_tests` added ([validation summary](validation-evidence.md#report-a-selection-the-validation-summary));
   - run nextest with `-E 'binary_id(=<binary-id>) & test(=<test>)'` for each failure it printed.

## Set up Python for the guards

The guardrails need Python 3.11 or later, for `tomllib`, and PyYAML. Stock macOS `/usr/bin/python3` is 3.9. Missing prerequisites fail; nothing installs automatically.

To set up, create a virtual environment with your supported Python, activate it before validation, and install the module there:

```bash
python3 -m venv .venv
source .venv/bin/activate
python3 -m pip install PyYAML
python3 -c 'import sys, tomllib, yaml; print(sys.executable, yaml.__version__)'
```

Put a supported `python3` first on `PATH`. For an existing writable Python environment, use that exact interpreter's `-m pip install PyYAML` and confirm its import as above.

A package installed for another Python version, or in an inactive environment, does not satisfy the check. For an externally managed interpreter, such as Homebrew Python, use the virtual environment. Do not override its package-management protections.

### What checks the interpreter

[require-python.sh](../../scripts/ci/require-python.sh) runs first in `make ci-fast`, `make ci-lint` and `ci-guardrails.sh`. It stops with the version and interpreter it found. Its diagnostic names the interpreter selected from `PATH` and gives the setup steps.

`ci-guardrails.sh` also checks `import yaml` with the same `python3`, before Cargo or any repository guard runs.

### Which modes need PyYAML

Every guard-pool mode needs PyYAML, whatever the self-test selection. The auto-task body-history generator runs in each of them and imports it at load, so a crates-only change needs PyYAML too.

| Mode | Where it runs | Needs PyYAML |
|---|---|---|
| `--fast` | `make ci-fast` | Yes |
| `--static` | `make ci-guards`, and the hosted `Docs guards` job for docs-only changes | Yes |
| `--guards-core` | The hosted `CI guardrails` job, for other changes | Yes |
| Full | `make ci` | Yes |
| `--checks-core` | The hosted `Check / Clippy / Test` job, which runs no guard pool | No |
| `--checks-apple` | The hosted `Apple target check` job, which runs no guard pool | No |
| `--checks` | Local runs of both parts | No |
| `--guards-qa` | The hosted `CI QA guardrails` route | Keeps its existing gate |

The selected fixture self-tests, the verified-download fixture included, need PyYAML too. The standalone local workflow YAML linter may still warn and skip without it. That optional boundary never substitutes for the mandatory selected fixtures.

The compiler-cache namespace regression, `scripts/build/test-compiler-cache-namespaces.sh`, also needs Python 3.11 or later, for `subprocess.Popen(process_group=...)`. When the cache and user namespaces are available, it runs the same preflight before starting any participant.

<a id="validation-failure-diagnostics"></a>

## Read a failed managed validation

A managed validation is the pipeline's run of the required commands on a task's candidate. The candidate is the change a run is about to deliver. When a required command fails, its message names the command, the exit code, the failing tests, the base verdict and the paths of the candidate and base logs.

The captured output is in the task's `validation/<run>/<index>.json` and `<index>.baseline.json` artifacts. Claimed runs use their claim namespace. Read them with `orbit.task.artifact` action `get`, using the owning task and the artifact path.

`orbit run show --json` and Incidents keep these references in the leaf run's message. Follow a parent's recorded `root_cause` to that leaf.

When a required command fails, Orbit also reruns it on the base, to tell a red base from a candidate failure. A red base is a base commit whose own checks already fail. [What Orbit records when validation fails](validation-evidence.md) gives the full rules: the summary a command reports, when a base run counts, and how output is bounded.

## Required validation commands

This repository has no blanket local required-validation commands. The required PR checks gate merges on `agent-main`: `Check / Clippy / Test` and `Test shard 1/3`, `Test shard 2/3` and `Test shard 3/3`.

Use focused local checks for the changed behavior, as [AGENTS.md](../../AGENTS.md#gates) describes. The PR checks report their results on GitHub. `workflow.required_validation_commands` in the workspace config sets what the pipeline runs.

### How a managed implementer treats the list

An implementer is the agent run that makes a task's change. When an owner configures required validation commands, candidate validation runs them in order on the final candidate, after base synchronization. Before-PR review requires a passing record of each. Tasks tagged `no-diff-expected` do not run this list.

The implementer finds the list in its envelope's `task.final_validation_commands`. It records each as `not_run` for that later validation ([required validation](../config/05-workflow-validation.md#required-validation)).

For a diff it still runs each pre-handoff check the workspace guide requires before handoff, such as `make ci-guards`, even when the list names it. It also runs focused checks and any gate the list omits.

Its task execution summary names each phase:

- the pre-handoff phase records each command's actual outcome;
- the pipeline final-validation phase records each listed command as `not_run` ([task execution, Step 5](../../crates/orbit-core/assets/skills/orbit/references/task-execution-steps.md#step-5--summarize-and-hand-off)).

A pre-handoff run of a listed command does not count as pipeline final validation. The pipeline's attached validation logs remain the record of committed-candidate validation ([required validation receipts](../config/05-workflow-validation.md#required-validation)).

### An example list

A narrowed repair needs a nonempty required list, so this example sets one. It is illustrative. The repository's own policy is the reviewable example further down.

```toml
[workflow]
required_validation_commands = ["make ci-guards"]
unlocked_path_validation_commands = ["make ci-fast"]

[workflow.generated_paths]
"docs/INDEX.md" = "make docs-index"
"docs/design/FEATURES.md" = "make docs-index"

[workflow.validation_env]
build_output_env = ["CARGO_TARGET_DIR"]
```

The reviewable [workspace configuration example](../../config/orbit-workspace.toml) shows the current repository policy. Merge applicable settings into the owner configuration during operator rollout.

Cargo output selection is this repository's policy. The generic runtime has no build-tool default ([build output contract](../config/05-workflow-validation.md#workspace-build-output)).

### When a repair reruns only some commands

Narrowing compares the candidate with the run's last full pass, so it needs a nonempty required list. An empty full list, with no required command and no deferred-sandbox replay, records no comparison point and runs no unlocked command.

A repair that changed only `workflow.unlocked_context_paths` since that pass reruns only `make ci-fast`. Those paths are Markdown by default ([revalidating an unlocked-path repair](../config/05-workflow-validation.md#revalidating-an-unlocked-path-repair)).

When `sync_base` rewrote the candidate, the applicable `workflow.post_sync_check_commands` run first, ahead of `make ci-fast`. A candidate that was not rewritten runs only `make ci-fast`.

This repository's required list is currently empty, so narrowing applies here only through a deferred-sandbox replay. A conflict on `docs/INDEX.md` or `docs/design/FEATURES.md` is resolved by regenerating it ([generated paths](../config/22-workflow-concurrency.md#generated-paths-are-regenerated-not-merged)).

### Conflict recovery uses the same list

Managed PR conflict recovery at `sync_base` uses that same captured list. It runs focused resolution checks, and leaves the full commands to the host after the rebase continuation and any base chase.

If the base absorbs the candidate, `git_rebase` runs the commands on that final clean head. It attaches their logs before no-diff settlement, which bypasses the ordinary validation step.

Standalone recovery, later completion recovery and claims without captured owner gates keep their advisory checks. A later rewrite still requires validation of the new head; earlier evidence cannot cover it.

### Change the list

Commands run in list order, and the first failure stops the step. Roll a list change out from the operator's shell, never from an agent:

1. Deploy the Orbit build that reads it.
2. Edit the owner's `.orbit/config.toml`.
3. Copy it to each follower replica too. `orbit doctor`'s `pull-gates` row compares them.
4. Start a new drain. A drain is Orbit's unattended run through queued tasks.

A claim already admitted keeps the list its admission captured, which is never rewritten. A fresh admission picks up the new list.

## Checks that do not run on your pull request

Five workflows run outside the required PR checks. None of their checks is required.

| Workflow | When it runs | Check names |
|---|---|---|
| macOS (`ci-macos.yml`) | [Only on request](#run-the-mac-checks) | `macOS Clippy (informational)` and `macOS Sandbox` |
| macOS desktop (`desktop-macos.yml`) | [Only on request](#run-the-mac-checks) | `Desktop check (macos-latest)` |
| CodeQL (`codeql.yml`) | `main` pushes, and daily on `agent-main` | `Analyze (actions)`, `Analyze (javascript-typescript)` and `Analyze (rust)` |
| Website | Pull requests that change `website/**`, `CHANGELOG.md` or the website workflow, and `main` pushes with the same paths | `Check and build` |
| Security review trial (`security-review-record.yml`) | Pull request events on `agent-main` and `main`; [it blocks nothing](hosted-ci.md#read-the-security-review-trial) | `Record trial decision`, and the status `Security review (trial)` |

CodeQL does not run on pull requests, and the Mac checks run only on request, because GitHub's hosted-runner concurrency was the merge bottleneck. A failure on `agent-main` becomes a repair task, as a CodeQL alert does.

The check names stay stable. The historical `informational` label does not weaken Clippy: the job runs `make ci-lint` and fails on errors.

`scripts/ci/check-ci-macos.sh` requires that `ci-macos.yml` can be started by hand and never runs on a push. It keeps the exact target and filter listings and the validation of native execution evidence.

### Run the Mac checks

GitHub gives the organization only a few Mac runners, so no push and no ordinary pull request starts a Mac job. There are two ways to ask for one:

- **Label the pull request `mac-ci`.** Do it for a change to Mac-only code, and for the version pull request of a release. The label itself starts nothing: it counts from the next push, or when the pull request is reopened. `desktop-macos.yml` also needs a change under its paths.
- **Start it by hand on a branch**, for a result at once or for [a release](../../RELEASING.md#9b-confirm-the-test-jobs-ran-on-the-release-commit): `gh workflow run ci-macos.yml --ref <branch>`, and the same with `desktop-macos.yml`. A manual run has a group of its own, so nothing replaces it.

Without the label the checks report as skipped. **Only a completed green run on the exact commit counts, never a skipped one**: a pull request that loses the label and is reopened shows skipped jobs even after a red run.

### Why a commit has no CodeQL run

`codeql.yml` uses one group per ref for push, schedule and dispatch, with cancellation off. One run executes and one waits, and a newer push replaces the waiting run. So an intermediate commit can get no run, while the newest commit always does.

#### Docs-only pushes skip the heavy jobs

A docs-only push skips all three CodeQL analysis jobs when its parent already has a successful completed run of them. The parent's result still covers the unchanged code.

A push that changes any non-docs path, or a docs-only push whose parent has no such proof, starts those jobs. `workflow_dispatch` and CodeQL's daily schedule always run every job.

The dispatch route under [Get a completed result for a chosen agent-main SHA](hosted-ci.md#get-a-completed-result-for-a-chosen-agent-main-sha) gives a chosen SHA its own result. A dispatch run is not docs-scoped.

Required-check settings are managed separately, in the repository's provider rules.

## Tasks that expect no diff

Tasks tagged `no-diff-expected` run no workspace gates or required validation commands. They attach no `no-diff.json` or workspace validation logs, in owner or claimed mode.

Run only the commands the task's own brief requires. A QA sweep may build and run the product, and a review may reproduce a finding when its brief asks for it. Keep the brief's evidence artifacts and execution summary.

## Where the other questions went

These questions have their own pages. Each old section of this page that moved keeps its anchor here, leading on to its new home.

| Old section | Page that answers it |
|---|---|
| <a id="pilot-origin-fixtures"></a>[Pilot origin fixtures](pilot-origin-fixtures.md) | [Does a pilot instruction change break a historical case?](pilot-origin-fixtures.md) |
| <a id="validation-summary-and-base-reruns"></a>[Validation summary and base reruns](validation-evidence.md#report-a-selection-the-validation-summary) | [What Orbit records when validation fails](validation-evidence.md) |
| [Validation failure diagnostics](validation-evidence.md#where-a-failures-evidence-is) | [What Orbit records when validation fails](validation-evidence.md) |
| The guard descriptions: source style, doc links, instruction size, removed labels and identifiers, orphan modules, portability, CodeQL paths, verified downloads | [Repository guards](repository-guards.md) |
| The test clocks for delivery, engine and landing fixtures, and the task and MCP contract tables | [Testing](testing.md#clocks-for-delivery-engine-and-landing-fixtures) |

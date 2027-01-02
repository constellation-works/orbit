---
type: context
summary: "What each repository guard in make ci-guards and make ci-fast checks, how the guard runner schedules them, and how to fix what a guard reports."
created_date: 2026-12-10
reader: "a contributor whose repository guard failed, or who is changing a guard script"
question: "what does each repository guard check, and how do I fix what it reports?"
---

# Repository guards

This page lists the repository guards that `make ci-guards` and `make ci-fast` run, what each one checks, and how to fix what it reports. It is for a contributor whose guard failed, or who is changing a guard script.

A guard is a script that checks the repository's files, not its behavior. Most run without a build. What to run before handoff is in [Validation and CI](validation-and-ci.md#run-these-before-every-handoff).

**On this page**

- [What make ci-guards runs](#what-make-ci-guards-runs)
- [How make ci-fast runs the guards](#how-make-ci-fast-runs-the-guards)
- [Rust source style](#rust-source-style)
- [Doc links](#doc-links)
- [Design-doc frontmatter paths](#design-doc-frontmatter-paths)
- [Instruction word budgets](#instruction-word-budgets)
- [Removed dashboard labels](#removed-dashboard-labels)
- [Removed code identifiers](#removed-code-identifiers)
- [Orphan modules and other source guards](#orphan-modules-and-other-source-guards)
- [Unused dependencies](#unused-dependencies)
- [Portability guards](#portability-guards)
- [CodeQL production paths](#codeql-production-paths)
- [Workflow YAML and the npm smoke publisher step](#workflow-yaml-and-the-npm-smoke-publisher-step)
- [Verified downloads in Linux CI](#verified-downloads-in-linux-ci)
- [Where guard scripts live](#where-guard-scripts-live)

## What make ci-guards runs

`make ci-guards`, or `scripts/ci/ci-guardrails.sh --static`, runs the offline subset of the fast repository guards before candidate handoff. It includes:

- unit-test admissions, the QA surface inventory and public artifact IDs;
- test shell waits and test child runners;
- dependency direction, including its shared clean fixture layout;
- self-test registration and orphan modules;
- workflow YAML parsing, the Homebrew shell-injection check and the npm smoke publisher step (`scripts/ci/check-workflow-yaml.py`);
- vendored standards integrity (`docs/standards/check.sh`);
- doc links and indexes, design-doc frontmatter paths, instruction word budgets and the skill mirror check;
- the body-history check (`python3 scripts/assets/update-auto-task-body-history.py --check`);
- the pilot-fixture check (`scripts/pilot-fixtures/test-pilot-fixtures.py`), which fails when a fixture in `scripts/pilot-fixtures/cases.yaml` contradicts the pilot activity;
- the `.gitignore` regression check (`scripts/build/test-gitignore-bytecode.py`), which fails when `scripts/build` Python bytecode or dotenv secret files (`.env`, `.env.local`, `.env.production` at the root or under a nested directory) stop being ignored or when `.env.example` becomes ignored, with global excludes disabled.

The command uses the same bounded pool as `make ci-fast`. It names failing guards, returns a nonzero status on failure, and prints per-guard and total wall times.

### What it needs, and what it leaves out

It needs Python 3.11 or later, PyYAML, ripgrep and an installed Cargo toolchain ([Python setup](validation-and-ci.md#set-up-python-for-the-guards)). The Claude Code Markdown link cases also run offline, under Node 22.18 or later.

Cargo is used only for metadata, with `CARGO_NET_OFFLINE=true`. No compilation, formatting, Rust tests or network requests run. The QA inventory uses `--check --static`, to omit its fixture self-tests and explicitly request offline metadata.

The networked workflow action-pin check, the Node UI behavior tests and scratch plugin installation stay in `make ci-fast` and full CI. The static lane runs the pilot fixtures, the bytecode ignore check and the Rust parser regressions that require no compilation or formatting. The remaining self-tests run in `make ci-fast` and full CI.

### Body history in a shallow checkout

The body-history check validates intact saved source fixtures for revisions missing from shallow Git history. It recomputes the revisions available locally.

Substituted fixtures cannot reproduce the original digest. So shallow checks compare their record, fixture and marker against a committed integration ref, or against HEAD without one. Removing such a record, fixture or marker also fails.

A mismatch reports the historical revision to fetch. This comparison does not independently verify the baseline itself; full history is needed for that.

## How make ci-fast runs the guards

`make ci-fast` runs independent repository script checks through a background pool. The pool's width is the build budget's Cargo job count, from `scripts/build-budget.py --cargo-jobs`. That is `ORBIT_CARGO_JOBS`, then `CARGO_BUILD_JOBS`, then the `cargo-jobs` file, and 4 by default. So guard fan-out never exceeds the budget Cargo receives.

The pool admits a new guard whenever any running member finishes. A slow early guard therefore does not keep the slots of guards that have already exited. At most that many guards run at once.

A pool member that exits without reporting completion, such as one killed by a signal, fails the pool instead of hanging it. The parent checks every `ORBIT_GUARD_POOL_WAIT_SECONDS` seconds (30 by default). A launched guard whose process has exited without reporting is reaped, and the failure names the guard and says it exited without signaling completion. Guards that are still running are waited on with no overall time limit.

### What it prints

Each script's output is captured separately and printed in launch order, with per-script wall times. Every failing script is named before the first failure's exit code is returned.

That captured output waits until the guards finish, so progress lines go to stderr as the run goes. `make ci-guards` prints them too:

- `ci-guardrails-progress: <name> finished in <seconds> s` when a guard finishes, whether it passed or failed;
- `ci-guardrails-progress: still running: <name> <name>` every 30 seconds, naming the guards that have not finished. `ORBIT_GUARD_PROGRESS_SECONDS` changes the interval.

A guard that exits without reporting completion gets `ci-guardrails-progress: <name> exited without signaling completion` instead of a finish line, once the pool notices it.

The MSRV compile check is timed on its own, separate from those scripts. Make prints `ci-fast: MSRV check <seconds> s` for `cargo +<MSRV> check --workspace --locked`. Each guardrail keeps its own `ci-guardrails: <name> <seconds> s` line.

### Which changes run the fixture self-tests

Fixture self-tests run only when one of their inputs changes:

- `scripts/`, `.github/`, `Makefile`, `.cargo/`, `rust-toolchain.toml`, `rustfmt.toml`, `desktop/rustfmt.toml` and `clippy.toml`;
- `.gitignore`, an input to `test-gitignore-bytecode.py`;
- the root Cargo manifest and lockfile, and `.config/nextest.toml`;
- `crates/orbit-engine/tests/engine/pr_landing/infrastructure/fixtures/legacy-codeql.yml` and `crates/orbit-engine/src/executor/automation/vcs/`;
- `install.sh`, `RELEASING.md`, and `docs/runbooks/RB-15-release.md`, an input to `test-release-promotion.py`;
- `docs/standards/`;
- `crates/orbit-core/assets/skills/orbit/references/task-authoring-new-files-rust.md`, read by `test-parent-declaration-check.py`;
- `scripts/pilot-fixtures/`, `crates/orbit-core/assets/activities/task_pilot.yaml` and `docs/design/task-pilot/specs/instruction-core.md`;
- `AGENTS.md`, `CLAUDE.md`, `plugin/`, `npm/`, `.agents/` and `.claude-plugin/`;
- `server.json`, the QA npm fixture's input;
- `docs/development/examples/release-readiness/scripts/release-readiness.yaml` and `docs/development/examples/release-readiness/auto_tasks/release-prep.yaml`, the adapter self-test's inputs.

Selection compares from the merge base of `HEAD` and the delivery base (`CI_TEST_BASE`, else `origin/agent-main` or `agent-main`). Commits that landed on the base after the fork point do not select self-tests. It includes committed, staged, unstaged, deleted and untracked paths. If Git cannot resolve the base, its merge base with `HEAD`, or the diff, every self-test runs.

In `make ci-fast` and local `--guards`, any changed input runs every self-test. The hosted core guardrails (`--guards-core` on a pull request) narrow that per self-test, as below.

The QA sweep inventory check still runs for crates-only changes, because it reads live CLI, MCP and web surfaces. Full `make ci` always runs all self-tests.

#### Declared self-test inputs

`SELF_TEST_INPUTS` in `scripts/ci/self_test_inventory.py` declares, for each guarded `scripts/**/test-*` suite, the repository paths it reads as Bash `case` globs (`*` also matches `/`). A declaration covers the suite, its helpers and every script it runs against the checkout. Most suites claim `scripts/*`; `architecture/test-check-dependency-direction.py` declares its specific script inputs and the VCS directory tree instead.

On a pull request, `--guards-core` passes the changed self-test inputs to `self_test_inventory.py --select`. It runs the self-tests whose declarations match at least one of them, and prints `ci-guardrails: SKIPPED <suite> (declared inputs unchanged)` for each other suite. Every self-test runs when:

- a changed input matches no declaration, such as `.github/CODEOWNERS`;
- a guarded suite has no declaration;
- the selector fails, or Git cannot resolve the changed inputs.

`check-self-test-registration.py` in `make ci-guards` fails when a guarded suite has no declaration, an empty or malformed one, or one whose globs do not match its own path. It also fails on a declaration with no suite. When a self-test starts reading a new path, update its declaration and ensure `scripts/ci/ci-self-test-inputs.sh` passes that path to the selector.

`make ci-fast`, local `--guards` and full `make ci` keep their selection, and so does `--guards-qa` apart from the baseline-only change below. A push runs every self-test.

#### A change to the removed-labels allowlist alone

A pull request may change only `scripts/docs/removed-dashboard-labels-allowlist.json` among the self-test inputs. Then the core guardrails (`--guards-core`) run its live guard and the `test-ci-fast-guards.py` fixture suite that owns its cases, not every fixture suite.

With other changed self-test inputs, the core guardrails add that suite to the suites their declarations select. In `make ci-fast` and full `make ci` the allowlist selects all suites. QA and full push selection are unchanged.

#### A change to the unit-test baseline alone

A pull request may change only `scripts/test-guards/unit-test-baseline.json` among the self-test inputs (Rust files may change alongside it). Then `--guards-core` and `--guards-qa` run no self-test: only the always-run `unit-test-inventory.py --check` guard reads the baseline, so it still runs in `--guards-core`, and the QA sweep runs its inventory check with `--static`. Other changed self-test inputs select as usual for that route. Unsplit `--guards`, `make ci-fast` and pushes run every self-test for it.

### Self-tests that run alone

Some self-tests assert wall-clock time or timeouts, measure build-budget admission, or drive a real Cargo target. They run one at a time, at normal priority, in a separate exclusive lane:

- `test-build-budget.sh`, `test-ci-await-jobs.py`, `test-ci-fast-guards.py` and `test-rust-source-order.py`;
- `test-ci-workspace-cache.py`, `test-installer-security.sh`, `test-ci-test-affected.py` and `test-ci-lint-affected.py`;
- `test-codeql-rust-local.py`, `test-compiler-cache.sh` and `test-compiler-cache-namespaces.sh`.

The lane starts after formatting, beside the pool. Every other guard and self-test shares the pool.

`test-ci-download-verified.py` spends nearly all of its wall time in fixed slow-child and hang delays. So it starts beside the pool, outside its window, and is reaped after the pool drains. Its helper deadlines run on an injected clock.

### Scratch stays out of the checkout

`docs/standards/check.sh` walks the whole checkout while the pool and the exclusive lane run. It fails when a directory vanishes during the walk. So no guard or self-test that runs beside it builds scratch in the checkout, not even under `.orbit/tmp`.

- In Python, pass `dir=SCRATCH_ROOT` from `scripts/ci/guard_scratch.py`. It is the system temp directory, or `/tmp` when `TMPDIR` points inside the checkout.
- In shell and Node, use `mktemp -d` or the system temp directory. `ci-guardrails.sh` sets `TMPDIR` to the same root in both lanes.

`check-self-test-scratch.py` in `make ci-guards` reads the scripts the lanes launch and the test modules they load. It names the file and line of any scratch path in the checkout. It does not follow a path passed through a function parameter, or into a tool the self-test runs, so check those by hand.

There are no exceptions today. A suite that needs scratch in the checkout has to run where the walk does not, as the hosted QA job does.

### Priority, and the overlap with the test build

Each pool guard starts in Linux's idle scheduling class. In full mode, so does the workflow test build. Where idle scheduling is unavailable, the guard is launched directly with `nice -n 19`.

Priority changes apply to the launching command itself, so macOS workers need no permission to renice a parent process. Nice scheduling lowers competition for CPU. Linux's idle class uses only CPU time the exclusive suites leave idle.

In full mode the pool and the exclusive lane overlap the workflow test build. Both join before the workspace tests start, the pool first. So no guard shares the host with the tests' elapsed-time and timeout assertions, and a pool failure stays the job's exit status. Nothing in the pool depends on that build or takes the Cargo build lock.

### Hang ceilings

A fixture step is killed after 120 s without output. Each output refreshes that inactivity window. An independent 300 s absolute ceiling also kills a step that keeps writing. Neither deadline is approached by a correct fixture run.

Separately, pooled workflow and fixture self-tests share a 120 s hang ceiling, `HANG_CEILING_SECONDS` in `scripts/ci/self_test_hang.py`. A step that exits is not failed for wall time. A step still running at the ceiling is killed, and the failure names the step or command.

The removed 10 s and 20 s caps failed correct release and PR-state steps when idle scheduling stretched wall time. Timeouts that are the subject of a test stay as they are. These include the exclusive-lane suites and the QA sweep's supervision cases.

### Process groups in the hang guard

The pooled hang guard and the verified-download fixture reserve each command's process group. They do it with a separate owned child, blocked on a stdin pipe. Polling or communicating with an exited command may reap it. The anchor stays unreaped through the final group signal; then both owned children are reaped and their pipes closed.

Cleanup also runs after successful commands and startup failures. This uses Python 3.11's `process_group`, without `preexec_fn`, so threaded fixtures can use it. Descendants that intentionally leave the group need their own identity-bound guard.

The public runner regressions in `test-pr-state-workflows.py` and `test-ci-download-verified.py` share an intercepted process model, in `scripts/ci/self_test_hang_regression.py`. Reaping immediately permits a replacement group, and every signal must still have an owned reservation.

They cover exited leaders and escaped pipe holders, without PID churn or synthetic load. The real descendant-cleanup fixtures remain enabled.

### Guard fixtures

The guard fixtures keep full runner success and failure checks for shell-wait routing. They then exercise the remaining syntax and exception rows directly through the checker executable.

Action-pin fixtures record interleaved curl attempts and exact sleep requests, instead of waiting for simulated network retries. The production guard still performs its normal backoff.

## Rust source style

`scripts/rust-style/check-source-style-diff.py` checks the Rust source style of STD-12, the language and source style standard. It runs in `ci-guardrails.sh`.

| Finding | When it fails |
|---|---|
| R12, R16, R21, R26 and R27 | Every finding in the current checkout |
| R1, R13, R19 and R22 | A new finding against the merge base: `CI_TEST_BASE`, else `origin/agent-main` |
| Inline `crate::` path | An added line names an item as `crate::a::b::Item` (three or more segments after `crate`) |

Check a change locally with `CI_TEST_BASE=<base commit> python3 scripts/rust-style/check-source-style-diff.py`.

The checker uses Node to run the checked-in Tree-sitter Rust parser. It takes comment, literal, item and import boundaries from the syntax tree and applies the layout rules to the original lines. The same spans drive `--fix`. The parser runs offline and its inputs are SHA-256 pinned alongside the checker and formatter configuration. See the [parser vendor notes](../../scripts/rust-style/source_style/vendor/README.md) for updates.

Existing findings for the diff-gated rules are recorded debt in [the architecture decisions](../design/architecture-restructure/4_decisions.md#shared-source-style-checker-gates-new-findings).

### Base on a promotion pull request

A [promotion pull request](../../RELEASING.md#10b-promote-to-main) into `main` carries a release tag's commit from `agent-main`. There `ci-guardrails.sh` gives this guard and the [removed code identifiers](#removed-code-identifiers) guard that commit as their base, so their diff is empty. It does so only when all of these hold:

- `GITHUB_BASE_REF` is `main`;
- HEAD is reachable from `origin/agent-main`;
- a `v<X.Y.Z>` tag, with or without a pre-release suffix, points at HEAD.

Every other pull request into `main`, hotfixes included, keeps `CI_TEST_BASE`. The fixtures are in `python3 scripts/ci/test-ci-fast-guards.py GuardrailTests`.

### Inline crate paths

An added line that names an item through `crate::` followed by three or more segments (`crate::a::b::Item`) fails the gate. Import the item with `use`, or reach a sibling module through `super::`. A `crate::module::Item` path, two segments after `crate`, is left alone. A single colon immediately before the path does not exempt it, with or without a following space. Lines already at the merge base are not reported, including when the file is renamed and that line is unchanged.

The finding cites STD-12 R28. The standard makes it a SHOULD that a reviewer checks; this guard refuses it on added lines.

These are not findings:

- a `use` item, including `pub use` and `pub(crate) use`, even when the path continues on the next line;
- a visibility restriction, `pub(in crate::…)`;
- a doc comment, an intra-doc link, any other comment, and a string literal;
- a path inside `macro_rules!`, and a macro invocation written `crate::a::b::mac!(…)`, `mac! {…}` or `mac![…]`;
- a same-line comment `style-guard: inline-crate-path:` whose reason is at least two words, for a real disambiguation where two imported names would collide. A doc comment does not count. One word, or no reason, does not suppress the line.

```rust
let deadline = crate::a::b::Item; // style-guard: inline-crate-path: the two Item names collide
```

### How it compares with the base

Rename detection includes untracked, non-ignored files, using isolated Git storage. It leaves the real index and object store unchanged. Existing split-index sidecars keep their names and contents, though Git may refresh a referenced sidecar's mtime.

The comparator matches findings by file, rule, message and line text. It matches the R12 module-documentation boundary finding by file, rule and message alone, even when the first item changes. But whole-tree enforcement fails for that finding even when the merge base records it.

### What each whole-tree rule asks

| Rule | Finding | Fix |
|---|---|---|
| R12 | A tight run of items with no blank line between them | `--fix` inserts the blank line |
| R16 | A `use` brace group holding `::` | Split it into one `use` per module |
| R21 | An impl that does not directly follow its type, or impls out of order: inherent, standard-library traits, then the rest | `fix-impl-order.py` moves each impl to follow its type |
| R26 | A path containing `super::super` | `fix-super-super.py` rewrites it to a `crate::` path |
| R27 | A `use` run out of group order, or split by a blank line | `--fix` on the file regroups it |

R12 reads each inline module's items as top-level items. It also reads every member of an `impl`: associated consts and types, as well as methods. So a tight `const` run in either is a finding. A `const` in a function body is not read.

### Fix findings with --fix

`python3 scripts/rust-style/check-source-style.py --fix <file.rs or directory>...` regroups each file's use block into the R27 groups. It inserts each missing R12 blank line. A block it leaves unchanged still gets the blank line R12 requires above it.

Use blocks and `mod x;` blocks with an unsafe boundary are left whole instead.

A directory stands for the `.rs` files beneath it that the checker reads: tracked or new, not ignored, and not under `target/`. A path that is neither a file nor a directory exits 2 before any file is rewritten.

#### Rows --fix leaves for you

`--fix` leaves a row unchanged in two cases:

- the row that needs the blank line starts inside a multiline block comment opened on an earlier line;
- it sits below a line ending in a trailing outer doc comment.

It then prints `R12: not fixed` on stderr and still exits 0. The finding remains and the whole-tree gate reports it, so fix that row by hand.

### Close up a run of mod declarations

`--mod-block` also closes the blank lines inside a run of `mod x;` declarations, which R12 (STD-12@11) fails. Consecutive `mod x;` declarations form one block with no blank line inside it. An inline `mod x { … }` is an item that ends the run.

R20's test modules, `#[cfg(test)] mod x;`, may follow the block after one blank line, and are then not part of it. A blank line between two of them is still a finding.

A tight run is sorted test modules first. So in a file that ends in `mod x;` declarations, `--mod-block` leaves a test module that rustfmt would sort before the others after that blank line.

### Rewrite super::super paths

`python3 scripts/rust-style/fix-super-super.py [--dry-run] [<file.rs or directory>...]` rewrites each R26 `super::super…` path. It writes the `crate::…` path of the file's module, resolved from the crate's `mod` tree, including `#[path]` and inline modules.

It names and skips a chain in any of these, and exits 1 if it skipped any:

- a `macro_rules!` body;
- a file reached under two module paths, or from no crate root;
- a chain opening a `super::{super::…}` group.

An operand is absolute or relative to the current directory, and selects the same files either way. One outside the repository, or neither a Rust source nor a directory, exits 2 before any file is rewritten.

Run `--fix` and `cargo fmt` after it. Shorten by hand any macro-argument line the rewrite pushes past 100 characters, since rustfmt does not reflow it.

### Reorder impls

`python3 scripts/rust-style/fix-impl-order.py [--dry-run] [<file.rs or directory>...]` moves each impl, with its doc comments and attributes, to follow its type in the R21 order. It changes nothing inside an impl and refuses to write a file whose non-blank lines would change.

It leaves an impl that uses a `macro_rules!` macro defined above it, names it on stderr and exits 1. A type defined twice under different `cfg`s keeps each impl beside one of its definitions.

Run `cargo fmt` after it.

## Doc links

[check-doc-links.py](../../scripts/docs/check-doc-links.py) checks tracked and non-ignored untracked Markdown for missing relative links, heading anchors and backticked source paths. Run `python3 scripts/docs/check-doc-links.py`. Its fixtures are in `python3 scripts/ci/test-ci-fast-guards.py`.

- Relative links must resolve inside the worktree.
- Linked files and backticked source files must be tracked, or non-ignored untracked files present in the worktree.
- Website links resolve through Starlight routes.
- A `/`-rooted link in `website/src/content/docs/` must reach a content page, with its heading anchor checked, a `website/src/pages/` route or a `website/public/` file. A `_redirects` entry alone is never enough.
- Code blocks are ignored.
- Its exclusions are listed in the script: historical decisions, RCAs, templates, the changelog and fixture prose.

## Design-doc frontmatter paths

[check-design-doc-paths.py](../../scripts/docs/check-design-doc-paths.py) reads the YAML frontmatter `paths:` list from every tracked `docs/design/*/2_design.md` file. It runs in `make ci-guards` and `make ci-fast`, and its fixtures are in [test-check-design-doc-paths.py](../../scripts/docs/test-check-design-doc-paths.py).

- **Dead-path check (blocking):** exits 1 and names the design doc and entry when any `paths:` entry matches zero tracked files, or when frontmatter YAML or `paths:` is malformed.
- **Diff-scoped overlap notice (advisory):** against `--base`, `CI_TEST_BASE`, or the `agent-main` merge-base, prints one line per untouched `docs/design/*/2_design.md` whose `paths:` globs match a changed file (committed, staged, unstaged, deleted, renamed or untracked). Design docs already modified in the diff are omitted. Overlap notices do not change the exit code. When the default `agent-main` ref resolves but shares no ancestor with HEAD, it prints an overlap-coverage-unavailable notice naming the missing history instead of silently skipping the scan; the dead-path check still runs. An absent `agent-main` still skips overlap discovery silently.
- **Website manifest:** [website-doc-paths.json](../../scripts/docs/website-doc-paths.json) maps tracked Markdown pages under `website/src/content/docs/` to non-empty lists of source globs. Repeated page keys, invalid JSON or entries, untracked or invalid page paths, and globs matching no tracked files block the guard. For the same diff and base, a `website-doc-paths:` notice identifies each untouched mapped page whose source changed; touching the page suppresses its notice. The manifest is optional in fixture repositories.
- **Glob rules:** exact paths match directly, trailing `/` and `/**` match files beneath that directory prefix, and `*`, `**`, `?` and `[...]` match path segments without letting `*` cross `/`.

## Instruction word budgets

[check-instruction-size.py](../../scripts/assets/check-instruction-size.py) runs in `make ci-guards`. It bounds the words in each activity's `spec.instruction`, in `crates/orbit-core/assets/activities/*.yaml`. It also bounds each non-retired auto-task body, its description plus acceptance criteria, in `crates/orbit-core/assets/auto_tasks/*.yaml`. A word is a whitespace-separated token.

Each file's limit is in [instruction-size-budget.json](../../scripts/assets/instruction-size-budget.json). A file without an entry takes the budget's `default`, 3000 words. The limits start at the measured size plus 5%. A failure names the file, its count and its limit.

### Raise or drop a limit

Raising a limit is an edit to that entry in the same change, so growth shows in review. Lowering one is encouraged.

A budget entry for a file that is no longer measured fails, so a removed or retired template drops its entry. Retired templates are read from `RETIRED_AUTO_TASK_FILES` in [retired.rs](../../crates/orbit-core/src/app/auto_task/retired.rs). Self-test: `python3 scripts/assets/test-check-instruction-size.py`.

## Removed dashboard labels

[check-removed-dashboard-labels.py](../../scripts/docs/check-removed-dashboard-labels.py) fails when a dashboard label the delivery diff removes from `crates/orbit-web/assets/dashboard/` is still quoted in any of these:

- the user-interface design docs;
- `docs/agents/dashboard-map.md`;
- the website or the shipped skills.

It takes JavaScript strings from the parser bundled with Node, through [dashboard-js-strings.cjs](../../scripts/docs/dashboard-js-strings.cjs). A missing `node` or a source that does not parse fails the guard.

It reads removed, added and remaining labels by one rule. So a label the dashboard still renders elsewhere is not a removal, and one left only in a comment, a class list or a property name is.

Legitimate keeps go in `scripts/docs/removed-dashboard-labels-allowlist.json`; a `doc` of `*` keeps an ordinary phrase in every document. Its fixtures are in `python3 scripts/ci/test-ci-fast-guards.py RemovedDashboardLabelTests`.

### Which diff it reads

It compares the delivery diff from the merge base of HEAD and that guard's base. So labels the base branch added after a pull request's branch point never count as removed by it.

A checkout that holds no merge base with `CI_TEST_BASE` fails with an insufficient-history report, instead of comparing from the base tip. A shallow clone without the common ancestor is one.

## Removed code identifiers

[check-removed-code-identifiers.py](../../scripts/docs/check-removed-code-identifiers.py) fails when a live document names a removed identifier as an inline backticked token. Legitimate keeps go in `scripts/docs/removed-code-identifiers-allowlist.json`, with a reason. Its fixtures are in `python3 scripts/ci/test-ci-fast-guards.py RemovedCodeIdentifierTests`.

It compares the delivery diff the same way as the removed-labels guard: from the merge base of HEAD and its base. A checkout with no merge base with `CI_TEST_BASE` fails with an insufficient-history report.

### What counts as removed

It takes the names the diff deletes, drops any the diff re-adds or the tree still defines, and checks the rest:

- the Rust `const`, `static`, `fn`, `struct`, `enum`, `trait` and `type` names;
- the `pub use` re-export paths;
- the CSS class selectors (`.name`).

A Rust item or `pub use` inside a comment or quoted Rust literal is not a definition or re-export, whether the diff adds or deletes it. Items and re-exports are judged from the whole file, not the changed lines.

A class counts wherever a selector names it, so removing the last `.retired` from `.active.retired` is a removal. Class-shaped text in a CSS comment, a quoted string, a `url(...)` or a declaration value is not a class.

### Which documents are live

Live documents are:

- `docs/`, except `docs/design/*/4_decisions.md`, `docs/agents/records/rca/` and `docs/standards/`;
- `website/src/content` and the shipped skills;
- `ARCHITECTURE.md`, and the per-crate `AGENTS.md` and `CLAUDE.md` files.

## Orphan modules and other source guards

Repository source guards reuse work only within one invocation. Each later invocation reads the current files again. No persisted source cache, reduced guard selection or wider concurrency is involved.

The CLI import guard reads each source once, with the same comment and string masking and per-crate diagnostics. The unused-dependency guard collects reference names once per file, and combines them only within the original normal, dev or build scope.

### What the orphan-module guard scans

The orphan-module guard enumerates the same production and sibling-test trees, and masks each source once for lexical module declarations.

Its scan includes hidden, ignored and symlinked source files. This matches the physical tree checked for orphans, so ignore rules cannot hide module owners. Symlinked `lib.rs` and `main.rs` entrypoints are discovered directly. That includes roots that share a physical source but own different logical directories.

Traversal starts only at conventional Cargo entrypoints: `src/lib.rs`, `src/main.rs`, and binaries under `src/bin/`. Directory `mod.rs` files, sibling `tests/mod.rs` included, must themselves be reachable. A disconnected owner cannot register its children.

It accepts declarations regardless of cfg, rather than evaluating build configurations, and does not expand macros.

### Path attributes it understands

It resolves ordinary declarations and direct `#[path = "..."]` literals. Between attribute tokens it accepts whitespace and Rust comments, including between `#` and `[`, as in `# /* comment */ [path = "other.rs"]`. It also accepts trailing line comments and nested block comments.

In the path literal it accepts ordinary Rust escapes: quote, backslash, ASCII `\xNN`, Unicode `\u{...}`, control characters and line continuations. It also accepts raw `r"..."` and hash-delimited `r#"..."#` strings, with matching hash counts.

The scan masks comments and literals to find declarations. It then masks only comments within each attribute, to keep the attribute's actual path literal.

### How it resolves a module's directory

It uses [Rust's enclosing module directory rules](https://doc.rust-lang.org/reference/items/modules.html#the-path-attribute):

- explicit paths outside inline modules start at the source directory;
- ordinary declarations and inline modules add their directory components and, for ordinarily loaded file modules, the source stem;
- a file loaded through an explicit path owns its containing directory for ordinary children and inline descendants.

The guard follows declarations to carry that ownership into each child. An inline module's own path attribute replaces its default directory.

An external module's explicit path replaces its ordinary destination. `#[path="other.rs"] mod lost;` registers only `other.rs`, leaving a sibling `lost.rs` orphaned.

It tracks nested braces and compares actual destination files, including `.` and `..` components. An unrelated file with the same basename cannot register a production module or sibling test.

### Symlinks

Symlinked source files keep their logical owner directory and filename for child resolution. Canonical file identity is used for registration and source caching.

Indexing distinguishes each source-directory and child-directory context for a physical owner. Canonical source directories make growing directory-symlink spellings converge on contexts already indexed. Finite nested reuse of the same physical file is not rejected.

Directory discovery does not follow symlinks. Declared file destinations may resolve through them.

### Its fixtures

The disposable command fixtures are in `python3 scripts/ci/test-ci-fast-guards.py OrphanModuleTests`. They compile miniature crates with `rustc --test` and enumerate their tests. They verify ordinary, raw-string, redirected, inline and nested path registration, while keeping same-name and same-basename orphan files rejected.

Several regressions also execute the registered tests: escaped or spaced attributes, separated hash and bracket openings included; trailing-comment attributes; symlink owners; and symlinked crate roots. They keep genuine orphan controls, and check that a growing symlink cycle terminates.

## Unused dependencies

[check-unused-dependencies.py](../../scripts/architecture/check-unused-dependencies.py) fails on any of these:

- a manifest dependency its sources never use;
- a normal dependency that only test targets use;
- a `[workspace.dependencies]` entry no member declares.

Keep a feature-only dependency in its `FEATURE_ONLY` allowlist, with a reason. Keep a dependency that only fixes the version of a crate another dependency brings in in `VERSION_ONLY`, with a reason; its manifest must declare an exact version (`=x.y.z`). Self-test: `python3 scripts/architecture/test-check-unused-dependencies.py`.

## Test-only sandbox feature

[check-sandbox-test-support.py](../../scripts/architecture/check-sandbox-test-support.py) fails when the `test-support` feature of `cw-sandbox` is on in a build without dev-dependencies. With that feature the plugin broker can accept a peer by its parent process alone, which is weaker than a sandbox's PID namespace. The check follows features through every normal, build and target dependency and every `[features]` entry, starting from each crate's default features. It also fails when a crate outside the workspace depends on `cw-sandbox`, because it cannot see that crate's features. It reads manifests and `Cargo.lock` only. Self-test: `python3 scripts/architecture/test-check-sandbox-test-support.py`.

## Portability guards

Three lexical guards stand in for compiling on another platform.

| Guard | Runs in | Fails on |
|---|---|---|
| [check-linux-gated-test-items.py](../../scripts/portability/check-linux-gated-test-items.py) | `make ci-guards` | A test item left ungated while every use is compiled out on macOS |
| [check-openpty-portability.py](../../scripts/portability/check-openpty-portability.py) | `make ci-guards` | An immutable fourth or fifth `libc::openpty` argument reachable on macOS |
| [check-windows-portability.py](../../scripts/portability/check-windows-portability.py) | `make ci-guards` and `make ci-fast` | A Unix std API reachable on Windows, test helpers included |

### Test items gated to Linux

`check-linux-gated-test-items.py` runs in the static guard list, beside `check-windows-portability.py`. It checks an import, a test helper `fn`, `const` or `static`, or a fixture `mod`, in a Rust test file or a `#[cfg(test)]` module.

It fails when the item is left ungated while every use site is compiled out on macOS, typically by `#[cfg(target_os = "linux")]`. Such an item turns native macOS Clippy red under `-D warnings`, with `unused import` or `never used`.

It reuses the Windows guard's cfg evaluation and module edges for a macOS target. It scans `crates/` and `desktop/`, and names the file, line and item of each failure.

#### What it skips

It is lexical. It matches use sites by name within the item's block and the modules declared or `include!`d in it. It skips:

- `pub` items;
- UpperCamel imports, since a trait import is also used implicitly through method calls;
- items under `allow(dead_code)` or `allow(unused_imports)`. A `cfg_attr` allowance counts only where its condition may hold on macOS.

It does not reach dead code behind macros. Self-test: `python3 scripts/portability/test-linux-gated-test-items.py`.

### openpty arguments on macOS

`check-openpty-portability.py` rejects recognizable immutable fourth or fifth `libc::openpty` arguments in Rust code reachable on macOS. It shares the Windows guard's tokenizer, cfg evaluation and module reachability. It ignores comments and literals, and reports the argument and file:line.

This lexical check does not resolve aliased calls, function pointers, macro-generated calls, pointer locals, turbofish `null::<T>()` or other unknown pointer expressions. Native compilation remains necessary.

Self-test: `python3 scripts/portability/test-openpty-portability.py`. The existing guard self-test route also selects it when script inputs change.

### Unix APIs on Windows

`check-windows-portability.py` rejects recognizable Unix std APIs reachable on Windows, test helpers included. It checks Rust files under `crates/`.

Native Windows is unsupported and only a [workflow started by hand](hosted-ci.md#compile-for-windows-by-hand) compiles for it, so this lexical check is the only Windows guard. It runs on every worker without installing a Windows target or linker, and needs no path allowlist. Self-test: `python3 scripts/portability/test-windows-portability.py`.

#### What it looks for

It scans for:

- Unix std paths and grouped imports (`std::os::{unix,linux,macos,fd}`);
- distinctive extension calls, such as `from_mode`, `pre_exec` and `ino`;
- qualified permission and metadata trait calls, and `permissions().mode()`.

It ignores comments and literals. It does not expand macros or infer receiver types. So ambiguous application methods, such as `mode`, `set_mode` and `blocks`, are checked only in recognizable std forms.

#### Which code it treats as reachable

It accepts enclosing item, module or file gates that exclude Windows. It evaluates `unix`, `windows`, `target_os`, `target_family`, `all`, `any` and `not`, and conditional `cfg_attr`. Unknown features and test flags remain potentially enabled. `cfg!(unix)` does not remove code from compilation.

It follows external and inline module declarations, `#[path]` included. Ordinary and raw string literals, `r"..."` and `r#"..."#`, both count as path attributes. An inline module's `#[path]` replaces that module's directory for its children, as an external `#[path]` replaces the file.

Ordinary file modules resolve children under their stem directory. `mod.rs`, Cargo roots and files loaded through `#[path]` resolve children beside the file.

The shared scanner tracks these loading contexts separately, inline descendants included. So excluding one context does not activate its children through another, while independent Cargo targets remain checked.

## CodeQL production paths

[check-codeql-production-paths.py](../../scripts/codeql/check-codeql-production-paths.py) runs in `make ci-guards` and `make ci-fast`. It rejects production Rust sources matched by the `paths-ignore` of `.github/codeql/codeql-config.yml` unless they meet one of the exceptions below, and reports the file and pattern. It checks tracked and non-ignored untracked sources.

It also rejects a production module under `crates/` or `desktop/` that Linux does not compile, and reports the file. Such a file makes the [local CodeQL extraction](../runbooks/RB-04-codeql-local.md#keep-production-modules-compiled-on-linux) incomplete. It reuses the Windows guard's [cfg evaluation and module edges](#which-code-it-treats-as-reachable) for a Linux target. Test-only modules and the named exception below pass.

The behavioral fixtures run in [test-codeql-production-paths.py](../../scripts/codeql/test-codeql-production-paths.py).

### Which matches are allowed

A source is exempt as a Cargo test target only when it is under `tests/`, `examples/` or `benches/`, directly beneath a directory containing `Cargo.toml`. A directory with one of those names elsewhere, such as `src/tests/`, is not exempt by name alone.

Other matches need a test-only proof for every declaration that leads to the source. A direct `#[cfg(test)]` or `#[cfg(feature = "test-support")]` gate qualifies. The latter is the existing feature for helpers enabled from dev-dependencies.

There is one named production-source exception: `crates/orbit-common/src/process/identity/darwin.rs` may be excluded only when that exact path is the sole `paths-ignore` pattern matching it, and every `mod darwin;` declaration in `crates/orbit-common/src/process/identity/mod.rs` carries `#[cfg(target_os = "macos")]`. A glob or any additional matching pattern does not qualify.

No other excluded production source gets this exception; it still needs the test-only proof above.

#### Composite gates

The checker also recognizes composite gates:

- `all(...)` when at least one condition requires tests;
- `any(...)` only when every alternative requires tests.

These rules apply recursively to nested gates. Declarations inside a test-only module inherit its proof.

Unsupported gates and unrecognized module layouts fail closed. In those cases, use a filename that CodeQL includes.

## Workflow YAML and the npm smoke publisher step

[check-workflow-yaml.py](../../scripts/ci/check-workflow-yaml.py) parses every workflow. It also compares the step in `smoke-npm-install.yml` that downloads, verifies and extracts the MCP publisher with its reviewed copy, [smoke-publisher-step.sh](../../scripts/ci/smoke-publisher-step.sh), and refuses any difference or a shell other than `bash`. The keys of the workflow, of job `smoke` and of the step must each be exactly the reviewed set, so an added `env`, `defaults` or `container` fails by name. A publisher bump edits the workflow and the copy together.

## Verified downloads in Linux CI

Linux CI installs nextest, cargo-deny, uv and ripgrep through [ci-download-verified.sh](../../scripts/ci/ci-download-verified.sh):

```bash
scripts/ci/ci-download-verified.sh HTTPS_URL SHA256 NEW_FILE
```

Public helper and workflow installer fixtures run in the existing guardrails, through [test-ci-download-verified.py](../../scripts/ci/test-ci-download-verified.py).

### Retries and the deadline

Each invocation retries transient responses until one monotonic deadline is spent. There is no fixed attempt count. The default and maximum budget is 60 seconds, and `--budget-seconds` may lower it.

The deadline covers every GET attempt, digest verification, and the backoff between attempts. The backoff grows one second after each failed attempt, capped at five seconds. A retry starts only when the remaining budget exceeds its backoff. If the budget runs out after transient responses, the last line reports `class=transient`.

Only these can retry: curl DNS, connection and timeout exits (6, 7, 28), and HTTP 429, 500, 502, 503 and 504 with curl exit 22. TLS, authentication, partial transfers, unknown outcomes and digest mismatches fail closed.

### What it publishes

HTTPS-only redirects and normal certificate checks remain enabled. Curl configuration files and internal retries are disabled.

Each attempt uses fresh bytes, and only a matching digest publishes the new destination. Existing destinations, including those created during publication, are refused without replacement.

A warm-cache hit copies the cache entry into private destination-local scratch, verifies that copy and publishes it without replacement. So the destination holds the verified bytes, whatever happens to the cache path meanwhile.

Installer traps remove scratch archives on success or failure, and archive and version checks never retry.

### In the job log

Attempt diagnostics and total elapsed time remain in the Check job log. All setup attempts, backoff, failures and post actions count toward the complete job's 400-second budget.

### Its fixtures

Offline fixtures inject file and symlink publication races on warm and cold paths. They exercise the cross-filesystem cache fallback, and check QA workspace and artifact readback against the real built-in validators.

The short-deadline fixtures publish completed receipts by atomic replacement, and signal readiness through an inherited pipe.

#### The virtual clock

The self-test points `ORBIT_CI_DOWNLOAD_FAKE_CLOCK` at a file holding a decimal second count. The helper sleeps by advancing that clock exactly. A stalled transport waits until the helper arms the attempt deadline, then crosses it, so the same watchdog kills and reaps the child.

Budgets stay 0.3 s and 1.4 s, and host scheduling cannot move the outcome. The fixtures assert exact receipt counts, the remaining second-attempt budget, an unsuccessful exit, destination absence, scratch cleanup and child reaping.

Cancellation barriers reproduce interrupted in-place receipts and transport startup, without synthetic host load.

Backoff in the transient-table, checksum and budget-exhaustion cases also runs on that virtual clock. Each case records its delays instead of sleeping them. The transient-table and checksum cases record one second. The exhaustion case records 1, 2, 3 and 4 seconds, before its next five-second delay exceeds the remaining budget.

#### Cases on the real clock

The real-TLS boundary case and the remaining download and installer cases leave the variable unset. They use `time.monotonic`, with the helper's real `subprocess` timeout. So the real-TLS recovery case keeps its one-second backoff as a real sleep.

The self-test puts no short wall-clock cap on those commands. A child that exits, or keeps writing, is not failed for host speed. A child that produces no progress is killed at a hang ceiling no correct local run approaches, with a diagnostic that names the hung step.

## Where guard scripts live

Repository maintenance scripts live under `scripts/<subject>/`, one folder per subject, with each self-test beside the script it tests.

Keep supported entrypoints at their documented paths, such as the root `install.sh`. Keep component-local scripts with their component, such as `website/scripts/`.

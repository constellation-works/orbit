#!/usr/bin/env python3
"""Run complete test targets for changed crates and their workspace dependents.

Set ORBIT_VALIDATION_SELECTION to a candidate selection to replay those
packages on the base commit. Its optional `failing_tests` list accepts
nextest `<binary-id> <test>` pairs or bare names. Qualified pairs require
nextest. If every test is qualified, only the named packages build. Bare
names match across the selected packages.

Set ORBIT_VALIDATION_SUMMARY to a file to record the request, the command
from ORBIT_VALIDATION_GATE, the comparison base and the final exit status.
The executed count and identities come from nextest's JUnit report.
The summary keeps up to 1,000 prefixed host notices of up to 2,048 characters
each. Long notices carry a cut marker. An extra entry counts omitted notices.
The full nextest log retains the original bytes.

compile_ms and test_ms sum Cargo unit and nextest testcase durations,
including overlapping work. package_timings lists each package's share.
Without a report the gate uses Cargo and libtest console totals when
available. Libtest provides no per-package split. Unmeasured values are null.

The workspace disables doctests, so this gate never runs `cargo test --doc`.
"""

import argparse
from collections import deque
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import signal
import subprocess
import sys
import tempfile
import threading
import time
import xml.etree.ElementTree


ROOT = Path(__file__).resolve().parents[2]
SUMMARY_ENV = "ORBIT_VALIDATION_SUMMARY"
SELECTION_ENV = "ORBIT_VALIDATION_SELECTION"
GATE_ENV = "ORBIT_VALIDATION_GATE"
FAILING_TESTS = "failing_tests"
# An optional nextest binary id (`crate`, `crate::target`, `crate::bin/name`),
# then a Rust test path: nothing a filterset or libtest filter must escape.
TEST_ID = re.compile(r"(?:([A-Za-z0-9_-]+)(?:::[A-Za-z0-9_./-]+)? )?[A-Za-z0-9_]+(?:::[A-Za-z0-9_]+)*")


def git(*arguments):
    return subprocess.check_output(
        ["git", "-C", str(ROOT), *arguments],
        env=dict(os.environ, GIT_OPTIONAL_LOCKS="0"),
    )


def comparison_base(explicit):
    if explicit:
        return git("rev-parse", "--verify", f"{explicit}^{{commit}}").decode().strip()
    for branch in ("refs/remotes/origin/agent-main", "refs/heads/agent-main"):
        exists = subprocess.run(
            ["git", "-C", str(ROOT), "rev-parse", "--verify", "--quiet", branch],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        if exists.returncode == 0:
            return git("merge-base", "HEAD", branch).decode().strip()
    raise ValueError("cannot resolve agent-main; set CI_TEST_BASE to the delivery base commit")


def changed_paths(base):
    # A commit-to-worktree diff includes committed, staged and unstaged changes.
    # Disabling rename detection includes both the old and new crate of a move.
    tracked = git("diff", "--name-only", "--no-renames", "-z", base, "--")
    untracked = git("ls-files", "--others", "--exclude-standard", "-z")
    return {os.fsdecode(path) for path in (tracked + untracked).split(b"\0") if path}


# Files that a crate's tests read at run time from outside its own directory:
# another crate's assets, or a repository-root file. Cargo metadata cannot see
# these edges, so each is declared here as (path prefix, reading crates). A
# changed path under a prefix selects the readers and their reverse dependents.
# scripts/ci-change-scope.sh loads this list and treats every Markdown path
# under a prefix as non-docs. A Markdown file a Cargo test reads belongs here,
# or a docs-only pull request skips the build and test jobs.
FILE_READERS = (
    (Path("scripts/build-budget.py"), ("orbit-engine",)),
    (Path("scripts/ci-await-jobs.py"), ("orbit-engine",)),
    (Path("scripts/ci/ci-test-affected.py"), ("orbit-core",)),
    (Path("scripts/release/release-readiness-adapter.py"), ("orbit-engine",)),
    (Path("docs/development/examples/release-readiness/scripts/release-readiness.yaml"), ("orbit-engine",)),
    # The reuse test follows the rule this example instruction ships.
    (Path("docs/development/examples/release-readiness/auto_tasks/release-prep.yaml"), ("orbit-core",)),
    (Path(".github/workflows/ci.yml"), ("orbit-engine",)),
    (Path(".github/workflows/ci-macos.yml"), ("orbit-engine",)),
    (Path(".github/workflows/website-check.yml"), ("orbit-engine",)),
    (Path(".github/workflows/codeql.yml"), ("orbit-engine",)),
    (Path("docs/design/auto-tasks/1_overview.md"), ("orbit-core",)),
    (Path("docs/config/01-environment.md"), ("orbit-cli",)),
    (Path("docs/README.md"), ("orbit-core",)),
    # Only stale_branch_guidance in orbit-types reads the delivery-holds guide;
    # other skills under crates/orbit-core/assets/skills belong to orbit-core.
    (
        Path("crates/orbit-core/assets/skills/orbit-orchestrate/references/run-debugging-delivery-holds.md"),
        ("orbit-types",),
    ),
    # The scripted-QA recipe regression extracts and runs this recipe.
    (Path("docs/development/qa.md"), ("orbit-cli",)),
    (Path("crates/orbit-engine/tests/engine/pr_landing/fixtures/base-refresh-forge.sh"), ("orbit-core",)),
    (Path("crates/orbit-tools/tests/fixtures/plugins"), ("orbit-cli",)),
    (Path("crates/orbit-agent/tests/provider_invocation/fixtures"), ("orbit-engine",)),
    (Path("crates/orbit-core/assets/executors"), ("orbit-cli",)),
    (Path("crates/orbit-core/assets/jobs"), ("orbit-engine", "orbit-cli")),
    (Path("crates/orbit-core/assets/activities"), ("orbit-engine",)),
    (Path("crates/orbit-core/assets/auto_tasks"), ("orbit-cli",)),
    # Compiled into orbit-mcp's task panel; orbit-mcp does not depend on orbit-web.
    (Path("crates/orbit-web/assets/dashboard/vendor"), ("orbit-mcp",)),
    (Path("plugin/hooks"), ("orbit-cli",)),
    (Path("server.json"), ("orbit-cli",)),
    (Path("website/src/content/docs/reference/config.md"), ("orbit-cli",)),
    # default_catalog reads the generated setup references as well as their source;
    # only stale_branch_guidance in orbit-types reads the delivery-holds mirror.
    (
        Path("plugin/skills/orbit-orchestrate/references/run-debugging-delivery-holds.md"),
        ("orbit-core", "orbit-types"),
    ),
    (Path("plugin/skills"), ("orbit-core",)),
    # Read only by scripts/qa/test-qa-full-sweep.py, which the guardrails run.
    (Path("scripts/qa/qa-full-sweep-inventory.json"), ()),
    # review_baseline_hold executes the sweep and its imported npm validator.
    (Path("scripts/qa/test-qa-full-sweep.py"), ("orbit-core",)),
    (Path("scripts/qa/full_sweep"), ("orbit-core",)),
    (Path("scripts/release/check_npm_package.py"), ("orbit-core",)),
    # [ORB-21420] Read only by scripts/test-guards/unit-test-inventory.py --check, a
    # repository guard every CI guardrails run executes. No Cargo test reads it.
    (Path("scripts/test-guards/unit-test-baseline.json"), ()),
    # Guard baselines and allowlists read only by their scripts/check-*.py
    # guards in CI guardrails. No Cargo test reads them; declaring () readers
    # prevents baseline-ratchet updates alongside crate edits from forcing a
    # full 20-crate build and full suite.
    (Path("scripts/architecture/too-many-arguments-baseline.json"), ()),
    (Path("scripts/rust-style/rust-source-order-baseline.tsv"), ()),
    (Path("scripts/test-guards/test-child-runner-allowlist.json"), ()),
    (Path("scripts/test-guards/test-shell-waits-allowlist.json"), ()),
    (Path("scripts/dashboard/dashboard-css-literals-baseline.json"), ()),
    (Path("scripts/docs/removed-dashboard-labels-allowlist.json"), ()),
    (Path("scripts/docs/removed-code-identifiers-allowlist.json"), ()),
    # The `claude plugin eval` suite runs outside CI. No Cargo test, guard
    # or CI job reads its cases, graders or mocks.
    (Path("plugin/evals"), ()),
    # The UX rules are a hand-run QA tool since the ux-rules routine and its
    # filer were removed [ORB-22844]: the UI and CLI rules, their lib helpers,
    # README.md and the Node tests under tests/ have no Cargo reader, and no
    # CI job runs those Node tests. run.mjs is not listed: nothing here
    # executes the checkout's copy, and an undeclared path stays a full run.
    (Path("scripts/ux-rules/ui"), ()),
    (Path("scripts/ux-rules/lib/ui-context.mjs"), ()),
    (Path("scripts/ux-rules/README.md"), ()),
    (Path("scripts/ux-rules/lib/cli-context.mjs"), ()),
    (Path("scripts/ux-rules/lib/manifest.mjs"), ()),
    (Path("scripts/ux-rules/cli"), ()),
    (Path("scripts/ux-rules/tests"), ()),
)


def undeclared_markdown_reads(repo, readers):
    """Find literal Markdown paths in common Cargo test read and path operations."""
    expression = re.compile(r'(?:include_str!|include_bytes!|\.join|(?:read_to_string|read|open))\s*\(\s*"([^"\n]+\.md)"')
    issues = []
    sources = [*(repo / "crates").glob("*/tests/**/*.rs"),
               *(repo / "crates").glob("*/src/**/*.rs")]
    for source in sources:
        crate = source.relative_to(repo).parts[1]
        for literal in expression.findall(source.read_text(encoding="utf-8")):
            if "/" not in literal:
                continue  # A fixture-local filename has no repository path.
            for base in (source.parent, repo / "crates" / crate, repo):
                target = (base / literal).resolve()
                if not target.is_relative_to(repo) or not target.is_file():
                    continue
                path = target.relative_to(repo)
                if path.parts[0] == "crates":
                    break
                if not any(path.is_relative_to(prefix) and crate in names
                           for prefix, names in readers):
                    issues.append((source.relative_to(repo), path, crate))
                break
    return issues


# Include the sandbox boundary, authorization and store migrations whenever
# a pull request runs an affected subset. Full test builds already cover the
# workspace. Docs-only and skipped runs bypass this selection.
ALWAYS_RUN = ("orbit-exec", "orbit-policy", "orbit-store")

# ci-macos.yml names test paths and filters that a moved or deleted test leaves
# stale. Only check-ci-macos.sh reads them, so the gate runs it whenever a
# crate test file changes or the workflow itself does.
MACOS_WORKFLOW = ".github/workflows/ci-macos.yml"
MACOS_CHECK = ROOT / "scripts/ci/check-ci-macos.sh"


def touches_macos_workflow(paths):
    """Whether a changed path is the macOS workflow or a file under a tests directory of a crate."""
    for raw_path in paths:
        parts = Path(raw_path).parts
        if raw_path == MACOS_WORKFLOW:
            return True
        if len(parts) >= 3 and parts[0] == "crates" and "tests" in parts[1:-1]:
            return True
    return False


def affected_packages(metadata, paths):
    members = set(metadata["workspace_members"])
    packages = {package["name"]: package for package in metadata["packages"]
                if package["id"] in members}
    if not packages:
        raise ValueError("cargo metadata reported no workspace packages")
    roots = {name: Path(package["manifest_path"]).resolve().parent.relative_to(ROOT)
             for name, package in packages.items()}
    by_root = {ROOT / path: name for name, path in roots.items()}
    selected = set()
    shared_files = {"Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml"}
    for raw_path in paths:
        path = Path(raw_path)
        if raw_path in shared_files or path.parts[0] in {".cargo", ".config"}:
            return sorted(packages)
        owners = {name for name, root in roots.items() if path.is_relative_to(root)}
        if not owners and path.parts[0] == "crates":
            # A removed member no longer appears in current Cargo metadata.
            return sorted(packages)
        selected.update(owners)
        for prefix, readers in FILE_READERS:
            if path.is_relative_to(prefix):
                missing = [name for name in readers if name not in packages]
                if missing:
                    raise ValueError(f"FILE_READERS names unknown workspace crates: {', '.join(missing)}")
                selected.update(readers)

    reverse = {name: set() for name in packages}
    for name, package in packages.items():
        for dependency in package["dependencies"]:
            # --no-deps metadata retains dev/build/optional/target-specific edges,
            # including renamed dependencies. Match workspace paths, not registry
            # names, so a registry package with the same name is not an edge.
            dependency_path = dependency.get("path")
            owner = by_root.get(Path(dependency_path).resolve()) if dependency_path else None
            if owner is not None:
                reverse[owner].add(name)
    pending = list(selected)
    while pending:
        for dependent in reverse[pending.pop()] - selected:
            selected.add(dependent)
            pending.append(dependent)
    return sorted(selected)


def test_target_flags(metadata, names):
    """Cargo's bin and test target flags for `names`.

    Never `--lib`: an explicit `--lib` overrides a library's
    `[lib] test = false` and builds its empty harness. `--tests` already
    selects every target with `test = true`, including library unit tests,
    and omits libraries that disabled them.
    """
    return ["--bins", "--tests"] if names else []


def workspace_packages(metadata):
    members = set(metadata["workspace_members"])
    return sorted(package["name"] for package in metadata["packages"] if package["id"] in members)


def pull_request_scope(metadata, paths):
    """The tests a pull request's CI runs: `(None, reason)` for the full suite,
    or `(packages, reason)` for the changed crates, their reverse dependents
    and the ALWAYS_RUN crates.

    Stricter than the local gate. A path outside crates/ runs everything
    (workspace manifests, toolchain, .cargo/, .github/, scripts/, plugin/ and
    any other repository file a test may read) unless FILE_READERS declares
    which crates read it, or it is Markdown outside crates/ and plugin/.
    Markdown read by Cargo tests must have FILE_READERS entries selecting their
    readers. The CI guardrails job still
    runs the scripts/**/test-* self-tests whose inputs changed, such as
    test-release-promotion.py for RELEASING.md. A member manifest can change
    the features of the whole workspace build, so it runs everything too.
    Inside crates/, affected_packages adds FILE_READERS' cross-crate readers
    and runs everything for a path no member owns.
    """
    crate_paths = set()
    for raw_path in sorted(paths):
        path = Path(raw_path)
        if path.parts[0] == "crates" and len(path.parts) >= 3:
            if len(path.parts) == 3 and path.name == "Cargo.toml":
                return None, f"{raw_path} can change the workspace's dependency features"
            crate_paths.add(raw_path)
        elif any(path.is_relative_to(prefix) for prefix, _ in FILE_READERS):
            crate_paths.add(raw_path)
        elif path.suffix != ".md" or path.parts[0] in ("crates", "plugin"):
            return None, f"{raw_path} is outside a crate"
    if not crate_paths:
        return None, "no crate changed"
    workspace = workspace_packages(metadata)
    missing = [name for name in ALWAYS_RUN if name not in workspace]
    if missing:
        raise ValueError(f"ALWAYS_RUN names unknown workspace crates: {', '.join(missing)}")
    affected = affected_packages(metadata, crate_paths)
    packages = sorted({*affected, *ALWAYS_RUN})
    if packages == workspace:
        return None, "every workspace crate is affected"
    return packages, f"{len(affected)} affected crate(s) and {len(packages) - len(affected)} always-run"


def feature_units(cargo, packages=None):
    """Each dependency-graph unit's resolved features, as `cargo tree` prints
    them for the given packages (the whole workspace by default)."""
    selection = ["--workspace"] if packages is None else [
        argument for name in packages for argument in ("-p", name)]
    listing = subprocess.check_output(
        [*cargo, "tree", "--locked", "--color", "never", "--edges", "normal,build,dev",
         "--prefix", "none", "--format", "{p}\t{f}", *selection], cwd=ROOT, text=True)
    units = {}
    for line in listing.splitlines():
        package, _, features = line.removesuffix(" (*)").partition("\t")
        if package:
            units.setdefault(package, set()).add(features)
    return units


def feature_gap(workspace, selected):
    """(package, feature) pairs where a selected build's units differ from the
    workspace build's; `(package, "")` for a difference in units alone."""
    def tokens(units):
        return {token for features in units for token in features.split(",") if token}

    gap = set()
    for package, units in selected.items():
        expected = workspace.get(package, set())
        if units != expected:
            gap |= {(package, token) for token in tokens(units) ^ tokens(expected)} or {(package, "")}
    return gap


def test_build_packages(metadata, packages, cargo):
    """The packages a selected test build compiles: `(packages, reason)`, or
    `(None, reason)` to build the whole workspace instead.

    Resolver 2 unifies features over the packages a command selects. A test
    build of fewer packages can resolve a dependency with fewer features than
    the workspace build whose objects the CI caches hold, and then recompiles
    that dependency and everything above it. Add the unselected members that
    restore the workspace's features (a member's dev-dependency features, for
    example), one at a time while each closes part of the gap.
    """
    known = workspace_packages(metadata)
    unknown = sorted(set(packages) - set(known))
    if unknown:
        return None, f"this checkout has no crate {', '.join(unknown)}"
    workspace = feature_units(cargo)
    build = sorted(set(packages))
    gap = feature_gap(workspace, feature_units(cargo, build))
    for candidate in known:
        if not gap:
            break
        if candidate in build:
            continue
        trial = feature_gap(workspace, feature_units(cargo, [*build, candidate]))
        if len(trial) < len(gap):
            build, gap = sorted([*build, candidate]), trial
    if gap:
        differing = sorted({package for package, _ in gap})
        return None, f"no crate subset resolves {', '.join(differing)} as the workspace does"
    added = sorted(set(build) - set(packages))
    return build, f"feature anchors: {', '.join(added) or 'none'}"


def scope_command(metadata, arguments, cargo):
    """Print the scope, or the build set and its Cargo package and target
    arguments, then the reason, one per line. Never runs tests."""
    if arguments.pull_request_scope is not None:
        source = sys.stdin if arguments.pull_request_scope == "-" else open(arguments.pull_request_scope)
        with source:
            paths = {line.rstrip("\n") for line in source if line.strip()}
        packages, reason = pull_request_scope(metadata, paths)
        print("full" if packages is None else "affected:" + ",".join(packages))
    else:
        requested = [name for name in arguments.test_build_packages.split(",") if name]
        if not requested:
            raise ValueError("--test-build-packages needs at least one crate")
        packages, reason = test_build_packages(metadata, requested, cargo)
        if packages is None:
            print("workspace", "--workspace --bins --tests", sep="\n")
        else:
            print(" ".join(packages), " ".join(
                [*(argument for name in packages for argument in ("-p", name)),
                 *test_target_flags(metadata, packages)]), sep="\n")
    print(reason)
    return 0


def given_selection(metadata, text):
    """The packages a candidate's summary selection names, all of them current
    members, and the failing tests it names, if any."""
    selection = json.loads(text)
    packages = selection.get("packages") if isinstance(selection, dict) else None
    if not isinstance(packages, list) or not all(isinstance(name, str) for name in packages):
        raise ValueError(f"{SELECTION_ENV} must be a JSON object with a list of package names")
    members = set(metadata["workspace_members"])
    known = {package["name"] for package in metadata["packages"] if package["id"] in members}
    missing = sorted(set(packages) - known)
    if missing:
        raise ValueError(f"{SELECTION_ENV} names packages this checkout lacks: {', '.join(missing)}")
    tests = selection.get(FAILING_TESTS)
    if tests is not None:
        if (not isinstance(tests, list) or not tests
                or not all(isinstance(test, str) and TEST_ID.fullmatch(test) for test in tests)):
            raise ValueError(f"{SELECTION_ENV} {FAILING_TESTS} must be a non-empty list of test names")
        outside = sorted({match.group(1) for match in map(TEST_ID.fullmatch, tests)
                          if match.group(1)} - set(packages))
        if outside:
            raise ValueError(f"{SELECTION_ENV} {FAILING_TESTS} name packages outside the selection: "
                             f"{', '.join(outside)}")
        if not packages:
            raise ValueError(f"{SELECTION_ENV} {FAILING_TESTS} names bare failing tests "
                             "but packages is empty; there is no package to replay them in")
    return sorted(set(packages)), tests


def failing_test_runs(packages, tests):
    """The packages to build and the filters to run only `tests`: a nextest
    filterset, and exact libtest names when no binary ID is required."""
    matches = [TEST_ID.fullmatch(test) for test in tests]
    # A bare name could be in any selected package; only binary ids narrow the build.
    owners = {match.group(1) for match in matches}
    run_packages = packages if None in owners else sorted(owners)
    filterset = " | ".join(
        f"(binary_id(={test.split(' ', 1)[0]}) & test(={test.split(' ', 1)[1]}))" if " " in test
        else f"test(={test})" for test in tests)
    names = sorted(set(tests)) if owners == {None} else None
    return run_packages, filterset, names


def executed_tests(junit):
    """How many tests nextest's JUnit report says ran, or None without a report."""
    try:
        tests = xml.etree.ElementTree.parse(junit).getroot().get("tests")
    except (OSError, xml.etree.ElementTree.ParseError):
        return None
    return int(tests) if tests is not None and tests.isdigit() else None


def executed_test_identities(junit):
    """Normalized binary/test identities that actually ran, never skipped cases.

    A missing or malformed report provides no proof. Do not derive identities
    from the requested filter: a filter can match only part of that request.
    """
    try:
        root = xml.etree.ElementTree.parse(junit).getroot()
    except (OSError, xml.etree.ElementTree.ParseError):
        return None
    identities = set()
    for suite in root.iter("testsuite"):
        binary = suite.get("name") or ""
        for case in suite.findall("testcase"):
            if case.find("skipped") is not None:
                continue
            identity = f"{binary} {case.get('name') or ''}"
            if not TEST_ID.fullmatch(identity):
                return None
            identities.add(identity)
    return sorted(identities)


def deferred_bubblewrap_tests(junit, notices):
    """Bind a Bubblewrap notice to the testcase whose output contained it."""
    prefixes = ("DEFERRED: agent lane sandbox cannot nest Bubblewrap:",
                "DEFERRED: bubblewrap unavailable:")
    deferred = {notice for notice in notices if notice.startswith(prefixes)}
    if not deferred:
        return []
    try:
        root = xml.etree.ElementTree.parse(junit).getroot()
    except (OSError, xml.etree.ElementTree.ParseError):
        return []
    return sorted({
        f"{suite.get('name')} {case.get('name')}"
        for suite in root.iter("testsuite") for case in suite.findall("testcase")
        if any(line.strip() in deferred for stream in ("system-out", "system-err")
               for line in text_lines(case.findtext(stream, "")))
    })


def milliseconds(seconds):
    """Round a non-negative duration to milliseconds, or None."""
    try:
        value = float(seconds) * 1000
        return round(value) if value >= 0 else None
    except (TypeError, ValueError, OverflowError):
        return None


def text_lines(text):
    return ANSI_ESCAPE.sub("", text).replace("\r", "\n").splitlines()


def unit_milliseconds(path):
    """Package name to compile milliseconds from one Cargo timings report.

    None when the report is not readable. An empty dict is a report that
    named no units. Durations of the same package are summed.
    """
    try:
        if path.stat().st_size > 32 * 1024 * 1024:
            return None
        text = path.read_text(errors="replace")
    except OSError:
        return None
    marker = "const UNIT_DATA = "
    start = text.find(marker)
    if start < 0:
        return None
    try:
        units, _ = json.JSONDecoder().raw_decode(text[start + len(marker):])
    except json.JSONDecodeError:
        return None
    if not isinstance(units, list):
        return None
    totals = {}
    for unit in units:
        if not isinstance(unit, dict):
            continue
        name = unit.get("name")
        duration = unit.get("duration")
        if not isinstance(name, str) or not name or isinstance(duration, bool):
            continue
        ms = milliseconds(duration)
        if ms is None:
            continue
        totals[name] = totals.get(name, 0) + ms
    return totals


FINISHED_SECONDS = re.compile(r"^\s*Finished\b.*\bin\s+([0-9]*\.?[0-9]+)s\s*$")
TEST_RESULT_SECONDS = re.compile(r"test result:.*\bfinished in ([0-9]*\.?[0-9]+)s\s*$")


def suite_milliseconds(suite):
    cases = list(suite.findall("testcase"))
    timed = [milliseconds(case.get("time")) for case in cases]
    if cases and any(ms is not None for ms in timed):
        return sum(ms for ms in timed if ms is not None)
    return milliseconds(suite.get("time"))


def package_test_milliseconds(junit):
    """Per-package nextest time from a JUnit report, or None when it has none."""
    try:
        root = xml.etree.ElementTree.parse(junit).getroot()
    except (OSError, xml.etree.ElementTree.ParseError):
        return None
    totals = {}
    saw = False
    for suite in root.iter("testsuite"):
        name = (suite.get("name") or "").split("::", 1)[0]
        ms = suite_milliseconds(suite)
        if not name or ms is None:
            continue
        totals[name] = totals.get(name, 0) + ms
        saw = True
    return totals if saw else None


class PhaseTimings:
    """Collect evidence for one command before verbose output evicts it.

    Keep a bounded partial line per pipe, scalar fallback totals and the
    Cargo report locations. Parse files only after the readers have drained.
    Cargo unit times and JUnit testcase times supersede console totals.
    """

    def __init__(self, packages):
        self.packages = packages
        self.pending = {}
        self.reports = set()
        self.report_bytes = 0
        self.finished_ms = None
        self.libtest_ms = None

    def observe(self, raw, stream):
        """Consume one bounded read. A None prefix skips an oversized line to its end."""
        parts = raw.replace(b"\r", b"\n").split(b"\n")
        prefix = self.pending.get(stream, b"")
        for part in parts[:-1]:
            if prefix is not None and len(prefix) + len(part) <= RELAY_CHUNK_BYTES:
                self.line(prefix + part)
            prefix = b""
        last = parts[-1]
        self.pending[stream] = (prefix + last if prefix is not None
                                and len(prefix) + len(last) <= RELAY_CHUNK_BYTES else None)

    def line(self, raw):
        line = ANSI_ESCAPE.sub("", raw.decode("utf-8", errors="replace"))
        marker = "Timing report saved to "
        if marker in line and self.report_bytes + len(raw) <= COMMAND_EVIDENCE_BYTES:
            # Only accept Cargo's report directory and file naming convention.
            path = Path(line.split(marker, 1)[1].strip())
            if (path.name.startswith("cargo-timing") and path.suffix == ".html"
                    and path.parent.name == "cargo-timings" and path not in self.reports):
                self.reports.add(path)
                self.report_bytes += len(raw)
        if match := FINISHED_SECONDS.match(line):
            if (ms := milliseconds(match[1])) is not None:
                self.finished_ms = (self.finished_ms or 0) + ms
        if match := TEST_RESULT_SECONDS.search(line):
            if (ms := milliseconds(match[1])) is not None:
                self.libtest_ms = (self.libtest_ms or 0) + ms

    def record(self, junit=None):
        """Return totals and package shares, or None when nothing was measured."""
        for tail in self.pending.values():
            if tail:
                self.line(tail)
        self.pending.clear()
        units = None
        for path in self.reports:
            parsed = unit_milliseconds(path) if path.is_file() else None
            if parsed is not None:
                if units is None:
                    units = {}
                for name, value in parsed.items():
                    units[name] = units.get(name, 0) + value
        tests = package_test_milliseconds(junit) if junit is not None else None
        compile_ms = sum(units.values()) if units is not None else self.finished_ms
        test_ms = sum(tests.values()) if tests is not None else self.libtest_ms
        if compile_ms is None and test_ms is None:
            return None
        names = sorted(set(self.packages).union(units or {}, tests or {}))
        if units is None and len(names) == 1:
            units = {names[0]: compile_ms}
        # Libtest has no package attribution. Leave those rows unmeasured.
        entries = [dict(
            package=name,
            compile_ms=units.get(name, 0) if units is not None else None,
            test_ms=tests.get(name, 0) if tests is not None else None,
        ) for name in names]
        return compile_ms, test_ms, entries


def write_summary(path, selection, tests_run, base=None, exit_code=None, notices=(), timings=None,
                  executed=None, bubblewrap_tests=()):
    if timings is None:
        compile_ms = test_ms = package_timings = None
    else:
        compile_ms, test_ms, package_timings = timings
    if path:
        Path(path).write_text(json.dumps(dict(
            schema_version=1, selection=selection, tests_run=tests_run,
            executed_tests=executed, bubblewrap_tests=list(bubblewrap_tests),
            command=os.environ.get(GATE_ENV), base=base, exit_code=exit_code,
            notices=list(notices),
            compile_ms=compile_ms, test_ms=test_ms, package_timings=package_timings)))


# Relay host notices even from a passing test. Ordinary passing-test
# output stays in the full log.
HOST_NOTICE_PREFIXES = ("SKIP:", "DEFERRED:", "skipping:", "skipping ")
# A Git-version skip (`orbit_types::workflow::GIT_FEATURE_NOTE_PREFIX`). The host
# judge does not refuse it, so a passing test's copy is relayed to the gate output
# but never listed as a notice of the validation summary.
GIT_FEATURE_NOTE_PREFIX = "test-note: git feature unavailable:"
HOST_NOTICE_MARKERS = ("sandbox_apply: Operation not permitted",
                       "sandbox-exec cannot apply a profile",
                       "No permissions to create a new namespace",
                       "No permissions to create new namespace",
                       "Creating new namespace failed: Operation not permitted",
                       "Creating new namespace failed: Permission denied")
ANSI_ESCAPE = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
NEXTEST_STATUS = re.compile(r"^( *)([A-Z][A-Z0-9 +/]*?)\s+\[")
# The existing task artifact inline ceiling, also enforced independently by
# the generic executor. An oversized source is reported as a partial prefix.
COMMAND_EVIDENCE_BYTES = 1024 * 1024


def report_command_evidence(log_path):
    """Report failed raw runner bytes through the host's generic evidence channel.

    Standalone gates retain their scratch log as before. The executor supplies
    a fresh directory and invocation; no runner pathname is interpreted by core.
    Copy at most the inline artifact ceiling, marking an oversized source's
    prefix incomplete. The host independently enforces read/retention ceilings
    and redaction; a producer report never claims durable retention.
    """
    directory = os.environ.get("ORBIT_COMMAND_EVIDENCE_DIR")
    invocation = os.environ.get("ORBIT_COMMAND_EVIDENCE_INVOCATION")
    if not directory or not invocation:
        return
    try:
        target = Path(directory) / log_path.name
        digest = hashlib.sha256()
        size = 0
        with log_path.open("rb") as source, target.open("xb") as output:
            while size < COMMAND_EVIDENCE_BYTES:
                block = source.read(min(64 * 1024, COMMAND_EVIDENCE_BYTES - size))
                if not block:
                    break
                digest.update(block)
                size += len(block)
                output.write(block)
            complete = not source.read(1)
        manifest = dict(schema_version=1, invocation=invocation, files=[dict(
            name=target.name, source=log_path.relative_to(ROOT).as_posix(),
            bytes=size, sha256=digest.hexdigest(), complete=complete)])
        (Path(directory) / "manifest.json").write_text(json.dumps(manifest))
    except (OSError, ValueError) as error:
        # Evidence failure never masks or repairs the runner's nonzero status.
        print(f"ci-test-affected: command evidence report unavailable: {error}",
              file=sys.stderr, flush=True)


class BoundedCapture:
    """Tail-bounded in-memory copy; the full stream still goes to its log/relay.

    Keeps at most ``limit`` characters/bytes, dropping oldest chunks.
    Timing evidence is collected separately as each chunk arrives.
    """

    def __init__(self, limit, is_str=True):
        self.limit = limit
        self.parts = deque()
        self.size = 0
        self.is_str = is_str

    def append(self, part):
        if not self.parts and self.size == 0:
            self.is_str = isinstance(part, str)
        self.parts.append(part)
        self.size += len(part)
        while self.size > self.limit and len(self.parts) > 1:
            dropped = self.parts.popleft()
            self.size -= len(dropped)
        if self.size > self.limit and self.parts:
            # One line longer than the cap: keep only its tail.
            only = self.parts[0]
            self.parts[0] = only[-self.limit:] if self.limit else only[:0]
            self.size = len(self.parts[0])

    def text(self):
        if self.is_str:
            return "".join(self.parts)
        return b"".join(self.parts)


# The relay reads the runner in chunks of this size and judges at most this
# much of one line at a time, so a test that prints one endless line cannot
# grow gate memory.
RELAY_CHUNK_BYTES = 64 * 1024
# Host notices kept for the validation summary: at most this many, each cut to
# this many characters. Every notice is still relayed and archived whole.
HOST_NOTICE_LIMIT = 1000
HOST_NOTICE_CHARS = 2048
HOST_NOTICE_CUT = " [cut; the full line is in the nextest log]"


def relay_pieces(stream, log):
    """Yield (bytes, starts_line) pieces of `stream`, none over RELAY_CHUNK_BYTES.

    Every chunk is written to `log` as it is read, before it is split or
    decoded. A piece ends at a newline, or at the size bound inside a longer
    line; the pieces that continue such a line have starts_line False.
    """
    pending = b""
    starts_line = True
    while chunk := stream.read1(RELAY_CHUNK_BYTES):
        log.write(chunk)
        pending += chunk
        start = 0
        while True:
            newline = pending.find(b"\n", start, start + RELAY_CHUNK_BYTES)
            if newline >= 0:
                end = newline + 1
            elif len(pending) - start > RELAY_CHUNK_BYTES:
                end = start + RELAY_CHUNK_BYTES
                # Keep a UTF-8 sequence in one piece.
                while end > start + RELAY_CHUNK_BYTES - 3 and pending[end] & 0xC0 == 0x80:
                    end -= 1
            else:
                break
            yield pending[start:end], starts_line
            starts_line = newline >= 0
            start = end
        pending = pending[start:]
    if pending:
        yield pending, starts_line


def run_nextest(command, environment, timings=None):
    """Retain the complete merged stream, relaying diagnostics and failed blocks.

    Nextest prints a status header before each captured test-output block.
    Passing blocks are suppressed except for host-evidence notices and Git-feature
    notes; progress headers and the summary delimit them and are always relayed.
    Returns the exit status and the lines that lead with a host-notice prefix,
    bounded by HOST_NOTICE_LIMIT and HOST_NOTICE_CHARS. A Git-feature note is
    relayed but not returned. When more notices were printed, the last entry
    says how many are not listed: it is not a deferral, so a reader that requires
    every notice to be one refuses the run.
    """
    notices = []
    unlisted = 0
    captured = BoundedCapture(COMMAND_EVIDENCE_BYTES)
    scratch = ROOT / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(prefix="ci-test-affected-nextest-", suffix=".log",
                                     dir=scratch, delete=False) as log:
        print(f"ci-test-affected: full nextest output: {log.name}", file=sys.stderr, flush=True)
        passing_block = False
        # Decided where a line starts and kept for the pieces that continue it.
        relay_line = prefixed = noted = False
        overlap = max(map(len, HOST_NOTICE_MARKERS)) - 1
        previous = ""
        previous_relayed = False
        with subprocess.Popen(command, cwd=ROOT, env=environment, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT) as process:
            try:
                for raw, starts_line in relay_pieces(process.stdout, log):
                    line = raw.decode("utf-8", errors="replace")
                    plain = ANSI_ESCAPE.sub("", line)
                    if timings is not None:
                        timings.observe(raw, "merged")
                    captured.append(plain)
                    if starts_line:
                        previous = ""
                        status = NEXTEST_STATUS.match(plain)
                        # Nextest right-aligns the status in a 12-column field.
                        # Captured payload has its own indentation: a test printing
                        # nested runner output must not open a failing block here.
                        if status and status.end(2) != 12:
                            status = None
                        if status:
                            passing_block = status.group(2).endswith("PASS")
                        elif plain.startswith("────────") or plain.startswith("     Summary "):
                            passing_block = False
                        prefixed = plain.lstrip().startswith(HOST_NOTICE_PREFIXES)
                        if prefixed and len(notices) < HOST_NOTICE_LIMIT:
                            text = plain.strip()
                            if len(text) > HOST_NOTICE_CHARS:
                                text = text[:HOST_NOTICE_CHARS] + HOST_NOTICE_CUT
                            notices.append(text)
                        elif prefixed:
                            unlisted += 1
                        noted = plain.lstrip().startswith(GIT_FEATURE_NOTE_PREFIX)
                        relay_line = bool(status) or not passing_block or prefixed or noted
                    # A marker may start in a suppressed piece and end in
                    # this one. Relay just its missing prefix before this piece.
                    marked = any(marker in plain for marker in HOST_NOTICE_MARKERS)
                    if previous:
                        boundary = previous + plain[:overlap]
                        for marker in HOST_NOTICE_MARKERS:
                            start = boundary.find(marker, max(0, len(previous) - len(marker) + 1))
                            if 0 <= start < len(previous):
                                if not previous_relayed:
                                    print(previous[start:], end="", file=sys.stderr)
                                marked = True
                                break
                    if relay_line or marked:
                        print(plain if prefixed or noted or marked else line, end="", file=sys.stderr, flush=True)
                    previous = plain[-overlap:] if not relay_line else ""
                    previous_relayed = relay_line or marked
                exit_code = process.wait()
                log.flush()
                if unlisted:
                    overflow = (f"ci-test-affected: {unlisted} more host notices are not listed "
                                f"(the summary keeps {HOST_NOTICE_LIMIT}); every notice is in {log.name}")
                    notices.append(overflow)
                    print(overflow, file=sys.stderr, flush=True)
                if exit_code:
                    report_command_evidence(Path(log.name))
                return exit_code, notices, captured.text()
            except BaseException:
                process.terminate()
                process.wait()
                raise


def _stop_observed_group(process):
    """Keep the child unreaped until after the last group signal."""
    if process.returncode is not None:
        return
    with contextlib.suppress(OSError):
        os.killpg(process.pid, signal.SIGTERM)
    # Waiting on Popen here would reap the group leader and release its PID.
    # Even a dead, unreaped leader reserves that number through escalation.
    time.sleep(0.1)
    with contextlib.suppress(OSError):
        os.killpg(process.pid, signal.SIGKILL)
    with contextlib.suppress(OSError):
        process.kill()
    with contextlib.suppress(OSError):
        process.wait()


def run_observed(command, environment, timings=None):
    """Run a command, relay both streams, and return its exit code and bounded output tails.

    Each pipe has its own reader and bounded capture. Chunks relay even
    without a newline. The timing parser keeps separate partial lines so
    one pipe cannot interrupt a measurement on the other.

    A relay failure wakes the supervisor before it joins either reader. The
    command owns a session so cleanup can stop descendants holding the pipes,
    even after the command exits. Its unreaped leader reserves the group id
    until the final group signal. SIGTERM also enters this cleanup
    path when the surrounding executor stops the gate gracefully. The handler
    only records the signal; the supervisor raises at its own checkpoints, so
    the signal never interrupts a lock held inside a wait.
    """
    process = subprocess.Popen(
        command, cwd=ROOT, env=environment, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, start_new_session=True)
    previous_sigterm = None
    started = []
    stopped = []

    def check_stopped():
        if stopped:
            raise SystemExit(128 + stopped[0])

    try:
        if threading.current_thread() is threading.main_thread():
            def interrupted(signum, frame):
                # Raising here could land inside Condition lock restoration
                # and turn the stop into "release unlocked lock".
                stopped.append(signum)

            previous_sigterm = signal.signal(signal.SIGTERM, interrupted)
        stdout_capture = BoundedCapture(COMMAND_EVIDENCE_BYTES, is_str=False)
        stderr_capture = BoundedCapture(COMMAND_EVIDENCE_BYTES, is_str=False)
        errors = []
        failed = threading.Event()
        lock = threading.Lock()

        def drain(pipe, dest, capture):
            try:
                while True:
                    raw = pipe.read1(RELAY_CHUNK_BYTES)
                    if raw == b"":
                        return
                    # Record the chunk before relaying it. The relay write can
                    # block on the consumer; holding the lock across it would
                    # stop the other pipe from being drained.
                    with lock:
                        if timings is not None:
                            timings.observe(raw, pipe)
                        capture.append(raw)
                    dest.write(raw)
                    dest.flush()
            except BaseException as caught:
                with lock:
                    errors.append(caught)
                failed.set()

        threads = (
            threading.Thread(target=drain, args=(process.stdout, sys.stdout.buffer, stdout_capture)),
            threading.Thread(target=drain, args=(process.stderr, sys.stderr.buffer, stderr_capture)),
        )
        for thread in threads:
            thread.start()
            started.append(thread)
        while any(thread.is_alive() for thread in started):
            check_stopped()
            if failed.wait(0.05):
                break
        check_stopped()
        if errors:
            raise errors[0]
        while True:
            try:
                exit_code = process.wait(timeout=0.05)
                break
            except subprocess.TimeoutExpired:
                check_stopped()
        check_stopped()
        result = exit_code, b"\n".join((stdout_capture.text(), stderr_capture.text())).decode("utf-8", errors="replace")
    except BaseException:
        # Cleanup must not replace the original relay error. Kill the group
        # after the grace, before reaping the leader: a descendant may ignore
        # SIGTERM and still hold a reader's pipe.
        if previous_sigterm is not None:
            signal.signal(signal.SIGTERM, signal.SIG_IGN)
        if process is not None:
            _stop_observed_group(process)
        for thread in started:
            thread.join()
        raise
    finally:
        if previous_sigterm is not None:
            signal.signal(signal.SIGTERM, previous_sigterm)
        if process is not None:
            for pipe in (process.stdout, process.stderr):
                with contextlib.suppress(OSError):
                    pipe.close()
    # A stop recorded after the child was reaped still cancels the gate.
    check_stopped()
    return result


def build_budget_command():
    if "BUILD_BUDGET" in os.environ:
        return shlex.split(os.environ["BUILD_BUDGET"])
    return [str(ROOT / "scripts/build-budget.py")]


def test_process_environment():
    environment = dict(os.environ)
    # A test that runs this script must not report into the outer run's summary.
    environment.pop(SUMMARY_ENV, None)
    environment.pop(SELECTION_ENV, None)
    # A claimed executor exports the worker-binding marker so the Orbit commands
    # its agent runs refuse to start without the binding recorded for them. A
    # test process has no binding: inherited, the marker makes every in-process
    # fixture that opens a runtime fail closed. Tests of the refusal set it.
    environment.pop("ORBIT_WORKER_CONTEXT_REQUIRED", None)
    temporary_root = Path(tempfile.gettempdir()).resolve()
    if temporary_root.is_relative_to(ROOT) and temporary_root != ROOT:
        # Non-Git fixtures must not discover the enclosing managed checkout.
        # Keep any caller-supplied boundaries and the sandbox permissions.
        environment["GIT_CEILING_DIRECTORIES"] = os.pathsep.join(filter(None, (
            environment.get("GIT_CEILING_DIRECTORIES"), str(temporary_root))))
    return environment


def run_macos_workflow_check():
    """Run check-ci-macos.sh under build admission; it lists the tests ci-macos.yml names and runs none."""
    print(f"ci-test-affected: a test file or {MACOS_WORKFLOW} changed; running scripts/ci/check-ci-macos.sh",
          file=sys.stderr, flush=True)
    status = subprocess.run([*build_budget_command(), "--", str(MACOS_CHECK)], cwd=ROOT,
                            env=test_process_environment()).returncode
    if status:
        print(f"ci-test-affected: fix the stale path or filter in {MACOS_WORKFLOW} named above",
              file=sys.stderr, flush=True)
    return status


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base", default=os.environ.get("CI_TEST_BASE"),
                        help="exact delivery base revision (default: merge base with origin/agent-main or agent-main)")
    parser.add_argument("--list", action="store_true",
                        help="list selected package names without compiling or running tests")
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--pull-request-scope", metavar="FILE",
                       help="print a pull request's CI test scope (`full` or `affected:<crate>,...`) "
                            "and the reason for the changed paths in FILE (`-`: stdin), one per line")
    scope.add_argument("--test-build-packages", metavar="CRATES",
                       help="print the packages a CI test build of the comma-separated CRATES "
                            "compiles (or `workspace`) and the reason")
    parser.add_argument("--check-markdown-readers", action="store_true",
                        help="check literal Markdown readers against FILE_READERS without Cargo")
    arguments = parser.parse_args()
    if arguments.check_markdown_readers:
        issues = undeclared_markdown_reads(ROOT, FILE_READERS)
        for source, path, crate in issues:
            print(f"ci-test-affected: {source} reads {path}; declare crate {crate} in FILE_READERS",
                  file=sys.stderr)
        return int(bool(issues))
    cargo = shlex.split(os.environ.get("CARGO", "cargo"))
    metadata_command = [*cargo, "metadata", "--format-version", "1", "--no-deps",
                        "--manifest-path", str(ROOT / "Cargo.toml")]
    if arguments.pull_request_scope is not None or arguments.test_build_packages is not None:
        return scope_command(json.loads(subprocess.check_output(metadata_command, cwd=ROOT)),
                             arguments, cargo)
    given = os.environ.get(SELECTION_ENV)
    summary = None if arguments.list else os.environ.get(SUMMARY_ENV)
    base = None if given else comparison_base(arguments.base)
    metadata = json.loads(subprocess.check_output(metadata_command, cwd=ROOT))
    failing_tests = None
    changed = None
    if given:
        packages, failing_tests = given_selection(metadata, given)
        print(f"ci-test-affected: running the selection {SELECTION_ENV} names", file=sys.stderr, flush=True)
    else:
        changed = changed_paths(base)
        packages = affected_packages(metadata, changed)
        print(f"ci-test-affected: base={base}", file=sys.stderr, flush=True)
    target_flags = test_target_flags(metadata, packages)
    selection = dict(packages=packages, target_flags=target_flags)
    filters, names = [], []
    run_packages, run_target_flags = packages, target_flags
    if failing_tests is not None:
        # Echo the request separately from proof of what the runner executed.
        selection[FAILING_TESTS] = failing_tests
        run_packages, filterset, names = failing_test_runs(packages, failing_tests)
        run_target_flags = test_target_flags(metadata, run_packages)
        filters = ["-E", filterset, "--test-threads", "1", "--retries", "0"]
    # Checked before the empty-selection return, so a workflow-only change still runs it.
    # A replayed selection carries no diff, so the candidate run that named it decided.
    if changed is not None and not arguments.list and touches_macos_workflow(changed):
        macos_status = run_macos_workflow_check()
        if macos_status:
            return macos_status
    if not packages:
        print("ci-test-affected: no affected workspace crates; no Rust tests to run", file=sys.stderr)
        write_summary(summary, selection, 0, base, 0, timings=(0, 0, []))
        return 0
    if arguments.list:
        print("\n".join(packages))
        return 0

    if failing_tests is None:
        print(f"ci-test-affected: running full test targets for {', '.join(packages)}", file=sys.stderr, flush=True)
    else:
        print(f"ci-test-affected: replaying {len(failing_tests)} failing test(s) in {', '.join(run_packages)}",
              file=sys.stderr, flush=True)
    package_flags = [argument for name in run_packages for argument in ("-p", name)]
    test_environment = test_process_environment()
    budget = build_budget_command()
    nextest = subprocess.run([*cargo, "nextest", "--version"], cwd=ROOT,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    # One timings object across the test command.
    # `--timings` is a report of the build that command already does.
    timings = PhaseTimings(run_packages) if summary else None
    with tempfile.TemporaryDirectory(prefix="ci-test-affected-") as report:
        junit = Path(report) / "junit.xml"
        if nextest.returncode == 0:
            report_flags = []
            if summary:
                # The executed-test count comes from nextest's JUnit report. A
                # tool config file adds it under the repository's own profile.
                tool_config = Path(report) / "nextest.toml"
                tool_config.write_text(f"[profile.default.junit]\npath = {json.dumps(str(junit))}\n"
                                       "store-success-output = true\n")
                report_flags = ["--tool-config-file", f"ci-test-affected:{tool_config}"]
            # nextest hides a passing test's stdout and stderr, and with it the
            # `DEFERRED:` notice of a test that returned without running its
            # sandboxed path [ORB-15161]. The host judge classifies the gate's
            # notice output, so those lines from passing tests must reach it.
            command = [*cargo, "nextest", "run", "--timings", "--no-fail-fast", "--success-output", "immediate",
                       *report_flags, *package_flags, *run_target_flags, *filters]
        else:
            if names is None:
                raise ValueError("binary-qualified failing tests require cargo-nextest for exact replay")
            libtest_filters = ["--", "--exact", *names, "--test-threads", "1"] if names else []
            # cargo test reports no executed-test count, so the summary records none.
            print("ci-test-affected: cargo-nextest unavailable; falling back to cargo test", file=sys.stderr)
            command = [*cargo, "test", "--timings", "--no-fail-fast", *package_flags, *run_target_flags, *libtest_filters]
        # A run stopped before nextest finishes still reports what it selected,
        # so its failures so far can be replayed alone [ORB-15328].
        write_summary(summary, selection, None, base)
        notices = []
        if nextest.returncode == 0:
            exit_code, notices, _ = run_nextest([*budget, "--", *command], test_environment, timings)
        else:
            exit_code, _ = run_observed([*budget, "--", *command], test_environment, timings)
        measured = timings.record(junit) if timings else None
        tests_run = executed_tests(junit)
        executed = executed_test_identities(junit)
        bubblewrap_tests = deferred_bubblewrap_tests(junit, notices)

    write_summary(summary, selection, tests_run, base, exit_code, notices, measured,
                  executed, bubblewrap_tests)
    return exit_code


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f"ci-test-affected: {error}", file=sys.stderr)
        sys.exit(1)

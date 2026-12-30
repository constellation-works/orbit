#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
workflow="${CI_MACOS_WORKFLOW:-$repo_root/.github/workflows/ci-macos.yml}"
evidence_output=""
# --workspace-build lists the filtered tests from one
# `cargo test --workspace --bins --tests --examples --no-run` build
# instead of a `cargo test -p <crate>` build per filter. Per-package
# invocations resolve features differently from the workspace build (resolver
# 2), so on a runner that also runs the workspace-wide nextest pass they
# recompile serde, tokio, hyper, reqwest and every workspace crate up to
# orbit-core a second time. That build also lints workspace members with
# clippy-driver through `scripts/ci/with-test-build-lint.sh --check-json`: its
# `CLIPPY_ARGS` allows `clippy::disallowed_methods` (crate-root denies still
# reject it in production) while the `--check-json` warning gate fails on
# warnings outside the `scripts/rust-style/check-rust-source-order.py` baseline.
# `--examples` is required
# because `--all-targets` lints examples and `--tests` does not. This repo has
# no benches. Dependencies keep the configured sccache rustc wrapper; Cargo
# chains it in front of clippy-driver for workspace members. The default keeps
# the per-invocation listing, without that lint, for callers whose artifacts
# are already warm (the macOS job, local runs without --workspace-build): it
# forwards every `-p` on the workflow line, including the macOS job's
# `-p orbit-cli` feature anchor, so the listing builds under the same
# feature resolution as the job.
# [DANI-10428]
# --packages CRATE,... (with --workspace-build) builds only those crates, the
# pull-request test build of the affected crates, and lists only the filters
# that name one of them. A filter naming another crate is unaffected by the
# change: that crate's sources and dependencies did not change, and an edit to
# the workflow itself runs the full build.
workspace_build=""
packages=""

usage() {
  echo "usage: $0 [--evidence-output PATH] [--workspace-build [--packages CRATE,...]]" >&2
  exit 2
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --evidence-output)
      [[ -n "${2:-}" ]] || usage
      evidence_output="$2"
      shift 2
      ;;
    --workspace-build)
      workspace_build=1
      shift
      ;;
    --packages)
      [[ -n "${2:-}" ]] || usage
      packages="$2"
      shift 2
      ;;
    *) usage ;;
  esac
done
[[ -z "$packages" || -n "$workspace_build" ]] || usage

if ! command -v python3 >/dev/null 2>&1; then
  echo "check-ci-macos: python3 is required; install it before running" >&2
  exit 1
fi

python3 - "$repo_root" "$workflow" "$evidence_output" "$workspace_build" "$packages" <<'PY'
from __future__ import annotations

import hashlib
import json
import os
import platform
import re
import shlex
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import NamedTuple


repo_root = Path(sys.argv[1]).resolve()
workflow = Path(sys.argv[2]).resolve()
evidence_output = Path(sys.argv[3]).resolve() if sys.argv[3] else None
workspace_build = bool(sys.argv[4])
selected_packages = [name for name in sys.argv[5].split(",") if name]

if not workflow.is_file():
    print(f"check-ci-macos: workflow does not exist: {workflow}", file=sys.stderr)
    raise SystemExit(1)

lines = workflow.read_text(encoding="utf-8").splitlines()


def indentation(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def workflow_entries(section: str):
    """Yield direct entries and their child fields in the workflow's block mappings.

    The standalone listing has no YAML dependency. Only the first indentation
    level below a job contains its fields. Deeper step conditions cannot admit it.
    """
    in_section = False
    entry_indent = field_indent = None
    name = None
    fields = {}
    for line in lines:
        stripped = re.sub(r"\s+#.*$", "", line).strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = indentation(line)
        if not in_section:
            in_section = indent == 0 and stripped == section + ":"
            continue
        if indent == 0:
            break
        if entry_indent is None:
            entry_indent = indent
        key, _, value = stripped.partition(":")
        if indent == entry_indent:
            if name is not None:
                yield name, fields
            name, fields, field_indent = key, {}, None
        else:
            if field_indent is None:
                field_indent = indent
            if indent == field_indent:
                fields[key] = value.strip()
    if name is not None:
        yield name, fields


# A filter whose tests compile only on Darwin carries this marker. The Linux
# guardrail cannot list them, so it reports the skip; on Darwin (the macOS job
# itself) a zero match is still an error.
DARWIN_ONLY_MARKER = "# check-ci-macos: darwin-only"


class FilteredTest(NamedTuple):
    """One workflow `cargo test` step, reduced to what decides its test set."""

    package: str
    # Every `-p` selection on the line, in order. The first names the package
    # whose tests the filter selects; later ones (the macOS job's orbit-cli
    # feature anchor) only unify the feature resolution, and the target
    # selectors keep their tests out of the run.
    packages: list[str]
    test_filter: str
    darwin_only: bool
    # Cargo target selectors (`--test <name>`, `--lib`, `--bins`, ...) that
    # narrow which test binaries the step builds and runs.
    selectors: list[str]
    # libtest flags after `--` that change which tests match (`--exact`, ...).
    libtest_flags: list[str]

    def describe(self) -> str:
        return " ".join([self.package, self.test_filter, *self.selectors, *self.libtest_flags])


# Cargo options that take a value; the value is never the test filter.
CARGO_VALUE_OPTIONS = {
    "-p", "--package", "--test", "--bin", "--example", "--bench", "--features", "-F",
    "--target", "--profile", "--jobs", "-j", "--manifest-path", "--exclude", "--color",
    "--message-format", "--target-dir", "--config", "-Z", "--timings", "--exclude-from",
}
# Target selectors that carry a name, and those that stand alone.
CARGO_NAMED_SELECTORS = {"--test", "--bin", "--example", "--bench"}
CARGO_SELECTOR_FLAGS = {
    "--lib", "--bins", "--tests", "--examples", "--benches", "--doc", "--all-targets",
}
# libtest flags that change which tests a `--list` run reports.
LIBTEST_FILTER_FLAGS = {"--exact", "--ignored", "--include-ignored"}


def libtest_filter_flags(libtest_args: list[str]) -> list[str]:
    flags: list[str] = []
    index = 0
    while index < len(libtest_args):
        token = libtest_args[index]
        if token in LIBTEST_FILTER_FLAGS:
            flags.append(token)
        elif token == "--skip" and index + 1 < len(libtest_args):
            flags += [token, libtest_args[index + 1]]
            index += 1
        elif token.startswith("--skip="):
            flags.append(token)
        index += 1
    return flags


def filtered_cargo_tests() -> list[FilteredTest]:
    commands: list[FilteredTest] = []

    for line in lines:
        if "cargo test" not in line or line.lstrip().startswith("#"):
            continue

        darwin_only = DARWIN_ONLY_MARKER in line
        try:
            tokens = shlex.split(line.split(DARWIN_ONLY_MARKER)[0].strip())
        except ValueError as error:
            print(f"check-ci-macos: cannot parse workflow command {line!r}: {error}", file=sys.stderr)
            raise SystemExit(1) from error

        try:
            cargo_index = tokens.index("cargo")
        except ValueError:
            continue

        if cargo_index + 1 >= len(tokens) or tokens[cargo_index + 1] != "test":
            continue

        try:
            separator = tokens.index("--", cargo_index + 2)
        except ValueError:
            separator = len(tokens)

        cargo_args = tokens[cargo_index + 2:separator]
        packages: list[str] = []
        selectors: list[str] = []
        positional: list[str] = []
        index = 0
        while index < len(cargo_args):
            token = cargo_args[index]
            option, equals, inline_value = token.partition("=")
            if token.startswith("--") and equals and option in CARGO_VALUE_OPTIONS:
                value = inline_value
            elif token in CARGO_VALUE_OPTIONS:
                value = cargo_args[index + 1] if index + 1 < len(cargo_args) else None
                option = token
                index += 1
            elif token in CARGO_SELECTOR_FLAGS:
                selectors.append(token)
                index += 1
                continue
            elif token.startswith("-"):
                index += 1
                continue
            else:
                positional.append(token)
                index += 1
                continue
            index += 1
            if value is None:
                continue
            if option in ("-p", "--package"):
                if value not in packages:
                    packages.append(value)
            elif option in CARGO_NAMED_SELECTORS:
                selectors += [option, value]

        if not packages or not positional:
            continue

        commands.append(FilteredTest(
            packages[0], packages, positional[0], darwin_only, selectors,
            libtest_filter_flags(tokens[separator + 1:]),
        ))

    return commands


errors: list[str] = []

# The macOS checks run on request: a push must never take a Mac runner, and a
# release starts them by hand on its exact commit.
events = dict(workflow_entries("on"))
if "workflow_dispatch" not in events:
    errors.append("workflow must be startable by hand (workflow_dispatch:)")
for job, fields in workflow_entries("jobs"):
    if (fields.get("runs-on", "").strip("'\"").startswith("macos")
            and "labels.*.name, 'mac-ci')" not in fields.get("if", "")):
        errors.append(f"{job} must require the pull request label mac-ci in its job-level `if:`")
if "push" in events:
    errors.append("workflow must not run on pushes; Mac runners are for requested checks")

filtered_tests = filtered_cargo_tests()
if not filtered_tests:
    errors.append("no filtered cargo test commands found in the macOS workflow")


def failure_output(result: subprocess.CompletedProcess[str]) -> str:
    # `--message-format json` moves rustc's diagnostics to stdout as
    # `compiler-message` objects. The lint name, file and line exist only in
    # their rendered text; stderr keeps cargo's one-line summary.
    rendered: list[str] = []
    for line in result.stdout.splitlines():
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(message, dict) and message.get("reason") == "compiler-message":
            text = message.get("message", {}).get("rendered", "").strip()
            if text:
                rendered.append(text)
    return "\n".join([*rendered, result.stderr.strip()]).strip()


def run_listing(command: list[str], label: str) -> str | None:
    result = subprocess.run(command, cwd=repo_root, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        errors.append(f"{label} (exit {result.returncode}): {failure_output(result)}")
        return None
    return result.stdout


class TestBinary(NamedTuple):
    executable: str
    name: str
    kinds: list[str]


def workspace_test_executables() -> dict[str, list[TestBinary]]:
    """Map each workspace package to the test binaries of one workspace build.

    The build is what `cargo nextest run --workspace --bins --tests`
    runs, plus examples so the folded all-targets lint covers them. Listing
    still selects only the binaries the workflow filters name. Doctests are
    not listed, because `[lib] doctest = false` disables them workspace-wide;
    the guard only needs >= 1 match. No `--lib`: it overrides
    `[lib] test = false`; `--tests` selects library unit tests whose test flag
    is true.
    """
    metadata = run_listing(
        ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
        "cargo metadata failed",
    )
    if metadata is None:
        return {}
    packages = json.loads(metadata)["packages"]
    selection = ["--workspace"]
    if selected_packages:
        selection = [argument for name in selected_packages for argument in ("-p", name)]
    # The all-targets lint flags come from the shared wrapper. The nextest run
    # and the sandbox gate use it too, so they reuse these artifacts.
    build = run_listing(
        [str(repo_root / "scripts/ci/with-test-build-lint.sh"), "--check-json",
         "cargo", "test", *selection, "--bins", "--tests", "--examples",
         "--locked", "--no-run", "--timings", "--message-format", "json"],
        "workspace test build failed",
    )
    if build is None:
        return {}
    names = {pkg["id"]: pkg["name"] for pkg in packages}
    executables: dict[str, list[TestBinary]] = {}
    # Workspace units this build compiled or reused. The JSON message format
    # hides Cargo's progress, so this line is the step log's only record of
    # how much of a restored workspace cache a change invalidated.
    units = {"rebuilt": 0, "fresh": 0}
    rebuilt_packages: set[str] = set()
    for line in build.splitlines():
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        if message.get("reason") == "compiler-artifact" and message.get("package_id") in names:
            units["fresh" if message.get("fresh") else "rebuilt"] += 1
            if not message.get("fresh"):
                rebuilt_packages.add(names[message["package_id"]])
        if message.get("reason") != "compiler-artifact" or not message.get("executable"):
            continue
        if not message.get("profile", {}).get("test"):
            continue
        name = names.get(message.get("package_id"))
        if name is not None:
            target = message.get("target", {})
            executables.setdefault(name, []).append(
                TestBinary(message["executable"], target.get("name", ""), target.get("kind", []))
            )
    print(f"check-ci-macos: workspace units rebuilt={units['rebuilt']} fresh={units['fresh']} "
          f"rebuilt_packages={','.join(sorted(rebuilt_packages)) or 'none'}")
    return executables


def binary_matches_selectors(binary: TestBinary, selectors: list[str]) -> bool:
    """Whether `cargo test <selectors>` would run this test binary.

    No selector means every target. Otherwise a binary is kept when any
    selector names it, the way cargo ORs target selectors together.
    """
    if not selectors:
        return True
    kinds = set(binary.kinds)
    is_lib = not kinds & {"bin", "test", "example", "bench", "custom-build"}
    index = 0
    while index < len(selectors):
        selector = selectors[index]
        index += 1
        if selector in CARGO_NAMED_SELECTORS:
            name = selectors[index]
            index += 1
            if selector[2:] in kinds and binary.name == name:
                return True
        elif selector == "--lib" and is_lib:
            return True
        elif selector == "--bins" and "bin" in kinds:
            return True
        elif selector == "--tests" and (is_lib or kinds & {"bin", "test"}):
            return True
        elif selector == "--examples" and "example" in kinds:
            return True
        elif selector == "--benches" and "bench" in kinds:
            return True
        elif selector == "--all-targets":
            return True
    return False


def list_filtered_tests(step: FilteredTest) -> str | None:
    if not workspace_build:
        return run_listing(
            ["cargo", "test",
             *[argument for name in step.packages for argument in ("-p", name)],
             "--locked", *step.selectors, step.test_filter,
             "--", "--list", *step.libtest_flags],
            f"filtered cargo test failed for {step.describe()!r}",
        )
    binaries = executables.get(step.package)
    if not binaries:
        errors.append(f"workspace build produced no test binaries for package {step.package}")
        return None
    selected = [binary for binary in binaries if binary_matches_selectors(binary, step.selectors)]
    if not selected:
        errors.append(
            f"workspace build produced no test binary matching {' '.join(step.selectors)} "
            f"for package {step.package}"
        )
        return None
    listing = ""
    for binary in selected:
        stdout = run_listing(
            [binary.executable, "--list", step.test_filter, *step.libtest_flags],
            f"listing {binary.executable} {step.test_filter!r} failed",
        )
        if stdout is None:
            return None
        listing += stdout
    return listing


executables = workspace_test_executables() if workspace_build and filtered_tests else {}

for step in filtered_tests:
    if step.darwin_only and platform.system() != "Darwin":
        print(f"check-ci-macos: {step.describe()} is Darwin-only; listed by the macOS job")
        continue
    if selected_packages and step.package not in selected_packages:
        print(f"check-ci-macos: {step.describe()} names a crate outside this build; not listed")
        continue
    listing = list_filtered_tests(step)
    if listing is None:
        continue

    test_count = sum(1 for line in listing.splitlines() if re.search(r": test\s*$", line))
    if test_count == 0:
        errors.append(f"filtered cargo test matched zero tests: {step.describe()}")
    else:
        print(f"check-ci-macos: {step.describe()} matched {test_count} tests")

if errors:
    for error in errors:
        print(f"check-ci-macos: {error}", file=sys.stderr)
    raise SystemExit(1)

print("check-ci-macos: workflow triggers and filtered tests passed")

if evidence_output is not None:
    required_environment = {
        "GITHUB_ACTIONS": "true",
        "RUNNER_OS": "macOS",
    }
    for name, expected in required_environment.items():
        if os.environ.get(name) != expected:
            print(
                f"check-ci-macos: --evidence-output requires {name}={expected!r}",
                file=sys.stderr,
            )
            raise SystemExit(1)
    producer_fields = [
        "GITHUB_REPOSITORY", "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT",
        "GITHUB_WORKFLOW_REF", "GITHUB_WORKFLOW_SHA",
    ]
    missing = [name for name in producer_fields if not os.environ.get(name)]
    if missing:
        print(
            "check-ci-macos: hosted evidence environment is incomplete: " + ", ".join(missing),
            file=sys.stderr,
        )
        raise SystemExit(1)
    if platform.system() != "Darwin":
        print("check-ci-macos: hosted evidence requires a Darwin runtime", file=sys.stderr)
        raise SystemExit(1)

    checked_out_commit = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=repo_root, text=True
    ).strip()
    # The workflow wrapper retains completed libtest output, including notices
    # from successful children. Listing alone cannot emit execution credit.
    import runpy
    harness = runpy.run_path(str(repo_root / "scripts/qa/test-qa-full-sweep.py"))
    source_paths = [Path(path) for path in harness["NATIVE_SOURCE_PATHS"]]
    execution = [json.loads(path.read_text()) for path in
                 sorted((repo_root / ".orbit/tmp/macos-native-execution").glob("*.json"))]
    try:
        harness["validate_native_execution"](execution, repo_root, checked_out_commit)
    except (ValueError, KeyError, TypeError) as error:
        print(f"check-ci-macos: incomplete native execution: {error}", file=sys.stderr)
        raise SystemExit(1) from error
    report = {
        "schema_version": 1,
        "evidence_type": "orbit-macos-platform",
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "platform": "macos",
        "source_revision": checked_out_commit,
        "command": ["./scripts/ci/check-ci-macos.sh"],
        "outcome": "PASS",
        "assertions": [
            "macos-required-workflow-is-current",
            "macos-check-ran-on-matching-revision",
        ],
        "execution": execution,
        "producer": {
            "system": "github-actions",
            "repository": os.environ["GITHUB_REPOSITORY"],
            "run_id": os.environ["GITHUB_RUN_ID"],
            "run_attempt": os.environ["GITHUB_RUN_ATTEMPT"],
            "workflow_ref": os.environ["GITHUB_WORKFLOW_REF"],
            "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"],
        },
        "source_identity": {
            str(path): hashlib.sha256((repo_root / path).read_bytes()).hexdigest()
            for path in source_paths
        },
    }
    evidence_output.parent.mkdir(parents=True, exist_ok=True)
    evidence_output.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    print(f"check-ci-macos: wrote hosted evidence to {evidence_output}")
PY

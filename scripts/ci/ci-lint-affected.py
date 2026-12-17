#!/usr/bin/env python3
"""Run production, all-targets, and rustdoc lint-wrapper checks on changed crates.

Resolves the delivery base from CI_TEST_BASE (or `--base`), falling back to
the merge base with origin/agent-main or agent-main. Maps committed, staged,
unstaged, deleted, and non-ignored untracked paths to workspace crates, then
runs the three `scripts/ci/with-test-build-lint.sh --check` passes sequentially
under `scripts/build-budget.py` for each changed crate. Exits 0 without
compiling when no workspace crate changed.

Orbit's validation runner sets two environment variables, the contract
`scripts/ci/ci-test-affected.py` follows. When ORBIT_VALIDATION_SUMMARY names a
file, the run writes a JSON summary there: `schema_version` 1, the crate
`selection` (`{"crates": [...]}`) and `tests_run`, the number of lint passes
it completed. When ORBIT_VALIDATION_SELECTION holds such a selection (from a
candidate run), the run lints exactly those crates instead of selecting from
a diff, so a rerun on the base commit lints what the candidate linted rather
than the base's own, empty, diff. A selection naming a crate this checkout
lacks fails before any summary is written. The progress lines name the crates
and passes but not the base or the selection's source, so a failure that is
only warnings (no located error) prints the same output in both runs.
"""

import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[2]
BASE_BRANCHES = ("refs/remotes/origin/agent-main", "refs/heads/agent-main")
SUMMARY_ENV = "ORBIT_VALIDATION_SUMMARY"
SELECTION_ENV = "ORBIT_VALIDATION_SELECTION"


class GateError(Exception):
    """A condition that stops the gate before checks can run."""


def git(*arguments):
    try:
        return subprocess.check_output(
            ["git", "-C", str(ROOT), *arguments],
            env=dict(os.environ, GIT_OPTIONAL_LOCKS="0"),
            stderr=subprocess.PIPE,
        )
    except subprocess.CalledProcessError as error:
        detail = error.stderr.decode(errors="replace").strip() if error.stderr else ""
        raise GateError(f"git {arguments[0]} failed: {detail}" if detail else f"git {arguments[0]} failed") from error
    except OSError as error:
        raise GateError(f"git {arguments[0]} could not run: {error}") from error


def has_ref(ref):
    return subprocess.run(
        ["git", "-C", str(ROOT), "rev-parse", "--verify", "--quiet", ref],
        env=dict(os.environ, GIT_OPTIONAL_LOCKS="0"),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ).returncode == 0


def resolve_base(explicit):
    """The merge base of HEAD and CI_TEST_BASE (else origin/agent-main or agent-main)."""
    revision = (explicit or "").strip()
    if not revision:
        revision = next((ref for ref in BASE_BRANCHES if has_ref(ref)), "")
    if not revision:
        raise GateError("no base revision: set CI_TEST_BASE or fetch origin/agent-main")
    commit = git("rev-parse", "--verify", f"{revision}^{{commit}}").decode().strip()
    fork = git("merge-base", "HEAD", commit).decode().strip()
    if not fork:
        raise GateError(f"no merge base between HEAD and {revision}")
    return fork


def changed_paths(base):
    """Committed, staged, unstaged, deleted, and untracked paths since `base`."""
    # Disabling rename detection includes both the old and new paths of a move.
    tracked = git("diff", "--name-only", "--no-renames", "-z", base, "--")
    untracked = git("ls-files", "--others", "--exclude-standard", "-z")
    return {os.fsdecode(path) for path in (tracked + untracked).split(b"\0") if path}


def workspace_packages(metadata):
    members = set(metadata["workspace_members"])
    packages = {
        package["name"]: package
        for package in metadata["packages"]
        if package["id"] in members
    }
    if not packages:
        raise GateError("cargo metadata reported no workspace packages")
    return packages


def changed_crates(packages, paths):
    """Sorted workspace crate names owning any path in `paths`."""
    roots = {
        name: Path(package["manifest_path"]).resolve().parent.relative_to(ROOT)
        for name, package in packages.items()
    }
    selected = set()
    for raw_path in paths:
        path = Path(raw_path)
        for name, root in roots.items():
            if path.is_relative_to(root):
                selected.add(name)
    return sorted(selected)


def given_selection(packages, text):
    """The crates a candidate's summary selection names, all of them current members."""
    try:
        selection = json.loads(text)
    except json.JSONDecodeError as error:
        raise GateError(f"{SELECTION_ENV} is not JSON: {error}") from error
    crates = selection.get("crates") if isinstance(selection, dict) else None
    if not isinstance(crates, list) or not all(isinstance(name, str) for name in crates):
        raise GateError(f"{SELECTION_ENV} must be a JSON object with a list of crate names")
    missing = sorted(set(crates) - set(packages))
    if missing:
        raise GateError(f"{SELECTION_ENV} names crates this checkout lacks: {', '.join(missing)}")
    return sorted(set(crates))


def write_summary(path, crates, passes_run, base=None, exit_code=None):
    """Record the selection and completed lint passes where Orbit asked for them."""
    if path:
        Path(path).write_text(json.dumps(dict(
            schema_version=1, selection=dict(crates=crates), tests_run=passes_run,
            base=base, exit_code=exit_code,
        )))


def production_target_flags(package):
    """Target flags for the production Clippy pass (`--bins` for bin-only crates)."""
    kinds = {kind for target in package.get("targets", []) for kind in target.get("kind", [])}
    if "lib" in kinds:
        return ["--lib", "--bins"]
    if "bin" in kinds:
        return ["--bins"]
    return []


def crate_checks(crate, package, cargo):
    """The three wrapper checks from docs/development/validation-and-ci.md for one crate."""
    checks = []
    prod_flags = production_target_flags(package)
    if prod_flags:
        checks.append((
            "production",
            [*cargo, "check", "-p", crate, *prod_flags, "--message-format=json", "--quiet"],
            {},
        ))
    checks.append((
        "all-targets",
        [*cargo, "check", "-p", crate, "--all-targets", "--message-format=json", "--quiet"],
        {},
    ))
    checks.append((
        "rustdoc",
        [*cargo, "doc", "--no-deps", "-p", crate, "--message-format=json", "--quiet"],
        {"RUSTDOCFLAGS": "-D warnings"},
    ))
    return checks


def command_from_env(name, default):
    raw = os.environ.get(name, "").strip()
    return shlex.split(raw) if raw else list(default)


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--base",
        default=os.environ.get("CI_TEST_BASE"),
        help="base revision (default: CI_TEST_BASE, else merge base with origin/agent-main or agent-main)",
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="list changed workspace crate names without running checks",
    )
    arguments = parser.parse_args()

    cargo = command_from_env("CARGO", ["cargo"])
    budget = command_from_env("BUILD_BUDGET", [str(ROOT / "scripts/build-budget.py")])
    lint_wrapper = ROOT / "scripts/ci/with-test-build-lint.sh"

    given = os.environ.get(SELECTION_ENV, "").strip()
    summary = None if arguments.list else os.environ.get(SUMMARY_ENV)
    base = None if given else resolve_base(arguments.base)
    metadata = json.loads(
        subprocess.check_output(
            [*cargo, "metadata", "--format-version", "1", "--no-deps", "--manifest-path", str(ROOT / "Cargo.toml")],
            cwd=ROOT,
        )
    )
    packages = workspace_packages(metadata)
    if given:
        crates = given_selection(packages, given)
    else:
        crates = changed_crates(packages, changed_paths(base))

    if arguments.list:
        if crates:
            print("\n".join(crates))
        return 0

    if not crates:
        against = f"against {base[:12]}" if base else f"in {SELECTION_ENV}"
        print(f"ci-lint-affected: no changed workspace crates {against}; nothing to lint", file=sys.stderr)
        write_summary(summary, crates, 0, base, 0)
        return 0

    # The banner names neither the base nor where the selection came from: a
    # candidate run and its base replay lint the same crates, and a warning-only
    # failure has no located identity, so its output must compare equal. The
    # summary records the base.
    print(f"ci-lint-affected: crates={', '.join(crates)}", file=sys.stderr, flush=True)
    # A run stopped before the passes finish still reports what it selected.
    write_summary(summary, crates, None, base)
    passes_run = 0
    for crate in crates:
        for label, cargo_command, extra_env in crate_checks(crate, packages[crate], cargo):
            print(f"ci-lint-affected: {crate} ({label})", file=sys.stderr, flush=True)
            env = dict(os.environ, **extra_env)
            status = subprocess.run(
                [*budget, "--", str(lint_wrapper), "--check", *cargo_command],
                cwd=ROOT,
                env=env,
            ).returncode
            passes_run += 1
            if status != 0:
                print(
                    f"ci-lint-affected: FAILED {crate} ({label}, exit {status})",
                    file=sys.stderr,
                    flush=True,
                )
                write_summary(summary, crates, passes_run, base, status)
                return status
    write_summary(summary, crates, passes_run, base, 0)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (GateError, OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"ci-lint-affected: {error}", file=sys.stderr)
        sys.exit(1)

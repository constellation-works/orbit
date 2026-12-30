#!/usr/bin/env python3
"""Decide what a release workflow run does, and check a release candidate.

A candidate is a run of the release workflow started by hand on agent-main for
one commit and version. It builds every file and records their digests, unsigned.
A tag push takes those files when everything about the run fits, builds as usual
when the commit has no candidate, and stops when a candidate only half fits.

Every value the GitHub API or a dispatch input supplies is data: it is compared
exactly and never reaches a shell.

  release_candidate.py plan      # mode and source, to $GITHUB_OUTPUT
  release_candidate.py record    # write candidate.json over the built files
  release_candidate.py verify    # check a downloaded candidate
"""

import argparse
import fnmatch
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

WORKFLOW = ".github/workflows/release.yml"
BRANCH = "agent-main"
# Outside every `pattern:` the workflow downloads.
ARTIFACT = "orbit-release-candidate"
RECORD = "candidate.json"
SCHEMA = 1

# Keep in step with the assets prepare-release requires.
CLI_ASSETS = (
    "install.sh",
    "orbit-aarch64-apple-darwin.tar.gz",
    "orbit-aarch64-unknown-linux-gnu.tar.gz",
    "orbit-x86_64-apple-darwin.tar.gz",
    "orbit-x86_64-unknown-linux-gnu.tar.gz",
    "orbit-bwrap-x86_64-linux",
    "orbit-bwrap-x86_64-linux.buildinfo",
    "orbit-bwrap-aarch64-linux",
    "orbit-bwrap-aarch64-linux.buildinfo",
    "orbit-bwrap-NOTICE.txt",
    "orbit-bwrap-build.sh",
    "orbit-version.txt",
)
# The Bubblewrap sources carry their versions in their names.
SOURCE_PATTERNS = ("bubblewrap-*.tar.xz", "libcap-*.tar.xz")
# The macOS bundle is signed and notarized, so no candidate can hold it.
DESKTOP_ASSETS = (
    "orbit-desktop-x86_64-unknown-linux-gnu.deb",
    "orbit-desktop-x86_64-unknown-linux-gnu.AppImage",
    "orbit-desktop-aarch64-unknown-linux-gnu.deb",
    "orbit-desktop-aarch64-unknown-linux-gnu.AppImage",
)

VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?")
COMMIT = re.compile(r"[0-9a-f]{40}")


class Refusal(Exception):
    """Why the run stops."""


def require(condition, message):
    if not condition:
        raise Refusal(message)


def command(*arguments):
    result = subprocess.run(arguments, capture_output=True, text=True)
    if result.returncode:
        raise Refusal(f"{' '.join(arguments[:3])} failed: {result.stderr.strip()}")
    return result.stdout


def is_ancestor(commit, of):
    result = subprocess.run(["git", "merge-base", "--is-ancestor", commit, of],
                            capture_output=True, text=True)
    require(result.returncode in (0, 1),
            f"cannot tell whether {commit} is on {of}: {result.stderr.strip()}")
    return result.returncode == 0


def api_pages(path):
    return json.loads(command("gh", "api", "--paginate", "--slurp", path))


def workspace_version(commit):
    manifest = command("git", "show", f"{commit}:Cargo.toml")
    section = re.search(r"^\[workspace\.package\]$(.*?)(^\[|\Z)", manifest, re.M | re.S)
    found = section and re.search(r'^version\s*=\s*"([^"]*)"', section[1], re.M)
    require(found, f"Cargo.toml at {commit} names no workspace version")
    return found[1]


def candidate_title(version, commit):
    """The run-name release.yml gives a candidate run."""
    return f"release candidate {version} {commit}"


def find_candidate(repository, commit, version):
    """The (run id, artifact id) to publish, or None when the commit has none."""
    pages = api_pages(f"repos/{repository}/actions/workflows/release.yml/runs"
                      "?event=workflow_dispatch&per_page=100")
    runs = [run for page in pages for run in page["workflow_runs"]
            if str(run.get("display_title", "")).startswith("release candidate ")
            and run["display_title"].endswith(f" {commit}")]
    if not runs:
        return None
    # The newest run started on agent-main decides, so an older good run never
    # hides a newer failed one.
    on_branch = [run for run in runs if run.get("head_branch") == BRANCH]
    run = max(on_branch or runs, key=lambda run: run["id"])
    refuse = f"the release candidate for {commit}, run {run['id']}, does not fit: "

    def check(name, actual, wanted):
        require(actual == wanted, f"{refuse}{name} is {actual!r}, expected {wanted!r}")

    check("its branch", run.get("head_branch"), BRANCH)
    check("its title", run.get("display_title"), candidate_title(version, commit))
    check("its workflow", run.get("path"), WORKFLOW)
    check("its event", run.get("event"), "workflow_dispatch")
    check("its repository", (run.get("repository") or {}).get("full_name"), repository)
    check("its head repository", (run.get("head_repository") or {}).get("full_name"), repository)
    check("its status", run.get("status"), "completed")
    check("its conclusion", run.get("conclusion"), "success")
    # A branch name alone proves little: the workflow that ran must be one that
    # agent-main holds, started at or after the commit it built.
    head = str(run.get("head_sha"))
    require(COMMIT.fullmatch(head), f"{refuse}its head commit is {head!r}")
    require(is_ancestor(head, f"origin/{BRANCH}"), f"{refuse}{head} is not on {BRANCH}")
    require(is_ancestor(commit, head), f"{refuse}{commit} is not on the branch it ran from")

    pages = api_pages(f"repos/{repository}/actions/runs/{int(run['id'])}/artifacts?per_page=100")
    artifacts = [artifact for page in pages for artifact in page["artifacts"]
                 if artifact.get("name") == ARTIFACT]
    require(len(artifacts) == 1,
            f"{refuse}it holds {len(artifacts)} {ARTIFACT} artifacts, expected 1")
    check("its artifact's expiry", artifacts[0].get("expired"), False)
    check("its artifact's run", (artifacts[0].get("workflow_run") or {}).get("id"), run["id"])
    return int(run["id"]), int(artifacts[0]["id"])


def plan(env):
    """Outputs for the workflow: mode, build_cli, source, commit, version, run_id, artifact_id."""
    event = env["GITHUB_EVENT_NAME"]
    outputs = dict(mode="publish", build_cli="true", source="build", commit=env["GITHUB_SHA"],
                   version="", run_id="", artifact_id="")
    if event == "push":
        name = env["GITHUB_REF_NAME"]
        require(name.startswith("v") and VERSION.fullmatch(name[1:]),
                "the tag must be vMAJOR.MINOR.PATCH with an optional prerelease suffix")
        outputs["version"] = name[1:]
        found = find_candidate(env["GITHUB_REPOSITORY"], env["GITHUB_SHA"], name[1:])
        if found:
            outputs.update(build_cli="false", source="candidate",
                           run_id=str(found[0]), artifact_id=str(found[1]))
        return outputs

    require(event == "workflow_dispatch", f"release.yml does not run on {event}")
    tag = env.get("INPUT_TAG", "")
    version = env.get("INPUT_CANDIDATE_VERSION", "")
    commit = env.get("INPUT_CANDIDATE_COMMIT", "")
    if tag and not version and not commit:
        # desktop-preflight validates the tag.
        outputs.update(mode="backfill", build_cli="false", source="none")
        return outputs
    require(version and commit and not tag,
            "give either tag, to attach missing desktop bundles, or both candidate_version "
            "and candidate_commit, to build a release candidate")
    require(env["GITHUB_REF"] == f"refs/heads/{BRANCH}",
            f"start a release candidate on {BRANCH}")
    require(VERSION.fullmatch(version), "candidate_version must be MAJOR.MINOR.PATCH, without v")
    require(COMMIT.fullmatch(commit), "candidate_commit must be a full lowercase commit id")
    require(is_ancestor(commit, env["GITHUB_SHA"]), f"{commit} is not on {BRANCH}")
    built = workspace_version(commit)
    require(built == version, f"{commit} is version {built}, not {version}")
    outputs.update(mode="candidate", source="build", commit=commit, version=version)
    return outputs


def digest(path):
    hasher = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(1 << 20):
            hasher.update(chunk)
    return hasher.hexdigest()


def files_under(root):
    """Every file of a candidate, by its path under root; the record aside."""
    found = {}
    for path in sorted(root.rglob("*")):
        name = path.relative_to(root).as_posix()
        require(not path.is_symlink(), f"the candidate holds a link: {name}")
        if path.is_dir():
            require(name in ("cli", "desktop"), f"the candidate holds a folder: {name}")
        elif name != RECORD:
            require(path.is_file(), f"the candidate holds something that is no file: {name}")
            require(path.stat().st_size > 0, f"the candidate holds an empty file: {name}")
            found[name] = path
    return found


def require_assets(names, desktop):
    """Refuse a set of candidate paths that lacks an asset or holds another."""
    left = set(names)
    wanted = [f"cli/{name}" for name in CLI_ASSETS]
    if desktop or any(name.startswith("desktop/") for name in left):
        wanted += [f"desktop/{name}" for name in DESKTOP_ASSETS]
    for name in wanted:
        require(name in left, f"the candidate lacks {name}")
        left.remove(name)
    for pattern in SOURCE_PATTERNS:
        sources = {name for name in left if fnmatch.fnmatchcase(name, f"cli/{pattern}")}
        require(sources, f"the candidate lacks cli/{pattern}")
        left -= sources
    require(not left, f"the candidate holds files that are no asset: {', '.join(sorted(left))}")


def identity(arguments):
    return dict(schema=SCHEMA, repository=arguments.repository, commit=arguments.commit,
                version=arguments.version, run_id=arguments.run_id)


def require_version_file(root, version):
    require((root / "cli/orbit-version.txt").read_bytes() == f"{version}\n".encode(),
            f"cli/orbit-version.txt does not name version {version}")


def record(arguments):
    root = arguments.dir
    require(not (root / RECORD).exists(), f"{RECORD} already exists")
    files = files_under(root)
    require_assets(files, arguments.desktop)
    require_version_file(root, arguments.version)
    document = identity(arguments)
    document["files"] = {name: digest(path) for name, path in files.items()}
    (root / RECORD).write_text(json.dumps(document, indent=2, sort_keys=True) + "\n")


def verify(arguments):
    root = arguments.dir
    try:
        document = json.loads((root / RECORD).read_text())
        recorded = dict(document["files"])
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise Refusal(f"the candidate record cannot be read: {error}") from error
    for name, wanted in identity(arguments).items():
        require(document.get(name) == wanted,
                f"the candidate record's {name} is {document.get(name)!r}, expected {wanted!r}")
    files = files_under(root)
    require(set(files) == set(recorded),
            "the candidate's files are not the recorded ones: "
            f"{', '.join(sorted(set(files) ^ set(recorded)))}")
    require_assets(files, arguments.desktop)
    for name, path in files.items():
        require(digest(path) == recorded[name], f"{name} does not match its recorded digest")
    require_version_file(root, arguments.version)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("plan")
    for name in ("record", "verify"):
        sub = commands.add_parser(name)
        sub.add_argument("--dir", type=Path, required=True)
        sub.add_argument("--repository", required=True)
        sub.add_argument("--commit", required=True)
        sub.add_argument("--version", required=True)
        sub.add_argument("--run-id", type=int, required=True)
        sub.add_argument("--desktop", action="store_true", help="require the desktop bundles")
    arguments = parser.parse_args(argv)
    try:
        if arguments.command == "plan":
            lines = "".join(f"{key}={value}\n" for key, value in plan(os.environ).items())
            with open(os.environ["GITHUB_OUTPUT"], "a") as output:
                output.write(lines)
            print(lines, end="")
        elif arguments.command == "record":
            record(arguments)
        else:
            verify(arguments)
    except Refusal as refusal:
        print(f"release candidate: {refusal}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

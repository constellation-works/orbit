#!/usr/bin/env python3
"""Decide what a release workflow run does, and check a release candidate.

A candidate is a run of the release workflow started by hand on agent-main for
one commit and version. It builds every file and records their digests, unsigned.
A tag push takes those files when everything about the run fits, builds as usual
when the commit is proven to have no candidate, and stops when a candidate only
half fits or the list of runs may be cut short.

Every value the GitHub API or a dispatch input supplies is data: it is compared
exactly and never reaches a shell.

  release_candidate.py plan      # mode and source, to $GITHUB_OUTPUT
  release_candidate.py record    # write candidate.json over the built files
  release_candidate.py verify    # check a downloaded candidate
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

WORKFLOW = ".github/workflows/release.yml"
BRANCH = "agent-main"
# What a candidate run executes besides the commit it builds.
RECIPE_FILES = (WORKFLOW, "scripts/release/release_candidate.py")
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
# The Bubblewrap sources, and the variables of the build script that pin each.
SOURCES = (("bubblewrap", "BWRAP"), ("libcap", "LIBCAP"))
# The macOS bundle is signed and notarized, so no candidate can hold it.
DESKTOP_ASSETS = (
    "orbit-desktop-x86_64-unknown-linux-gnu.deb",
    "orbit-desktop-x86_64-unknown-linux-gnu.AppImage",
    "orbit-desktop-aarch64-unknown-linux-gnu.deb",
    "orbit-desktop-aarch64-unknown-linux-gnu.AppImage",
)

VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?")
COMMIT = re.compile(r"[0-9a-f]{40}")
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")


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


def listing(path, key):
    """Every item of a paged GitHub list, or a refusal when some may be missing.

    No filter is passed: GitHub cuts a filtered list of runs off at 1,000.
    """
    pages = json.loads(command("gh", "api", "--paginate", "--slurp", f"{path}?per_page=100"))
    items = [item for page in pages for item in page[key]]
    totals = [page.get("total_count") for page in pages]
    require(totals and all(total == len(items) for total in totals)
            and len({item["id"] for item in items}) == len(items),
            f"GitHub's list of {key} is not certain to be complete: it counts {totals} "
            f"and lists {len(items)}; re-run all jobs")
    return items


def workspace_version(commit):
    manifest = command("git", "show", f"{commit}:Cargo.toml")
    section = re.search(r"^\[workspace\.package\]$(.*?)(^\[|\Z)", manifest, re.M | re.S)
    found = section and re.search(r'^version\s*=\s*"([^"]*)"', section[1], re.M)
    require(found, f"Cargo.toml at {commit} names no workspace version")
    return found[1]


def changed_recipe(revision, commit):
    """The first file a candidate run executes that differs between the two commits."""
    for path in RECIPE_FILES:
        if command("git", "rev-parse", f"{revision}:{path}") != command(
                "git", "rev-parse", f"{commit}:{path}"):
            return path
    return None


def candidate_title(version, commit):
    """The run-name release.yml gives a candidate run."""
    return f"release candidate {version} {commit}"


def find_candidate(repository, commit, version):
    """(run id, artifact id, revision) to publish, or None when the commit has none."""
    runs = [run for run in listing(f"repos/{repository}/actions/workflows/release.yml/runs",
                                   "workflow_runs")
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
    # A re-run keeps the run id, so only a first attempt says which jobs made
    # and checked the files.
    check("its attempt", run.get("run_attempt"), 1)
    # A branch name alone proves little: the workflow that ran must be one that
    # agent-main holds, started at or after the commit it built.
    head = str(run.get("head_sha"))
    require(COMMIT.fullmatch(head), f"{refuse}its head commit is {head!r}")
    require(is_ancestor(head, f"origin/{BRANCH}"), f"{refuse}{head} is not on {BRANCH}")
    require(is_ancestor(commit, head), f"{refuse}{commit} is not on the branch it ran from")
    changed = changed_recipe(head, commit)
    require(not changed, f"{refuse}it ran with another {changed} than {commit} holds")

    artifacts = [artifact for artifact in
                 listing(f"repos/{repository}/actions/runs/{int(run['id'])}/artifacts", "artifacts")
                 if artifact.get("name") == ARTIFACT]
    require(len(artifacts) == 1,
            f"{refuse}it holds {len(artifacts)} {ARTIFACT} artifacts, expected 1")
    check("its artifact's expiry", artifacts[0].get("expired"), False)
    check("its artifact's run", (artifacts[0].get("workflow_run") or {}).get("id"), run["id"])
    require(DIGEST.fullmatch(str(artifacts[0].get("digest"))),
            f"{refuse}its artifact carries no sha256 digest")
    return int(run["id"]), int(artifacts[0]["id"]), head


def plan(env):
    """Outputs: mode, build_cli, source, commit, version, run_id, artifact_id, revision."""
    event = env["GITHUB_EVENT_NAME"]
    outputs = dict(mode="publish", build_cli="true", source="build", commit=env["GITHUB_SHA"],
                   version="", run_id="", artifact_id="", revision="")
    if event == "push":
        name = env["GITHUB_REF_NAME"]
        require(name.startswith("v") and VERSION.fullmatch(name[1:]),
                "the tag must be vMAJOR.MINOR.PATCH with an optional prerelease suffix")
        outputs["version"] = name[1:]
        found = find_candidate(env["GITHUB_REPOSITORY"], env["GITHUB_SHA"], name[1:])
        if found:
            outputs.update(build_cli="false", source="candidate",
                           run_id=str(found[0]), artifact_id=str(found[1]), revision=found[2])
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
    changed = changed_recipe(env["GITHUB_SHA"], commit)
    require(not changed, f"{BRANCH} holds another {changed} than {commit}, so no tag run "
                         "would take this candidate")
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


def pinned_sources(recipe):
    """The source archives the build script names, by candidate path, with their digests."""
    try:
        text = recipe.read_text()
    except OSError as error:
        raise Refusal(f"the build script cannot be read: {error}") from error
    pins = {}
    for name, prefix in SOURCES:
        versions = re.findall(rf"^{prefix}_VERSION=([0-9]+(?:\.[0-9]+)*)$", text, re.M)
        digests = re.findall(rf"^{prefix}_SHA256=([0-9a-f]{{64}})$", text, re.M)
        require(len(versions) == 1 and len(digests) == 1,
                f"{recipe} does not pin one {name} source")
        pins[f"cli/{name}-{versions[0]}.tar.xz"] = digests[0]
    return pins


def require_assets(files, desktop, pins):
    """Refuse candidate files that lack an asset, hold another or carry a wrong source."""
    wanted = [f"cli/{name}" for name in CLI_ASSETS] + list(pins)
    if desktop:
        wanted += [f"desktop/{name}" for name in DESKTOP_ASSETS]
    for name in wanted:
        require(name in files, f"the candidate lacks {name}")
    extra = set(files) - set(wanted)
    require(not extra, f"the candidate holds files that are no asset: {', '.join(sorted(extra))}")
    for name, pinned in pins.items():
        require(digest(files[name]) == pinned, f"{name} is not the source the build script pins")


def identity(arguments):
    # A candidate is always a first attempt.
    return dict(schema=SCHEMA, repository=arguments.repository, commit=arguments.commit,
                version=arguments.version, run_id=arguments.run_id, run_attempt=1,
                revision=arguments.revision, desktop=arguments.desktop)


def require_version_file(root, version):
    require((root / "cli/orbit-version.txt").read_bytes() == f"{version}\n".encode(),
            f"cli/orbit-version.txt does not name version {version}")


def record(arguments):
    root = arguments.dir
    require(not (root / RECORD).exists(), f"{RECORD} already exists")
    require(arguments.run_attempt == 1,
            "a candidate is not re-run; start a new one with the same inputs")
    files = files_under(root)
    require_assets(files, arguments.desktop, pinned_sources(arguments.recipe))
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
    require_assets(files, arguments.desktop, pinned_sources(arguments.recipe))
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
        sub.add_argument("--revision", required=True, help="the commit the candidate run ran from")
        sub.add_argument("--recipe", type=Path, required=True,
                         help="the commit's build-bundled-bwrap.sh")
        sub.add_argument("--desktop", action="store_true", help="the run ships desktop bundles")
        if name == "record":
            sub.add_argument("--run-attempt", type=int, required=True)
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

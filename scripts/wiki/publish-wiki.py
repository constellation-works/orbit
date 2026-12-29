#!/usr/bin/env python3
"""Copy docs/wiki/ into a wiki repository; a dry run unless --publish is given.

The wiki may hold only the history up to --adopted plus commits this script
made. Anything else is someone's edit, and the run stops without writing.
Page text and file names stay data: no shell, and the diff is printed with
GitHub workflow commands switched off.
"""

import argparse
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

BOT_NAME = "github-actions[bot]"
BOT_EMAIL = "41898282+github-actions[bot]@users.noreply.github.com"
TRAILER = re.compile(r"^Wiki-Source: [0-9a-f]{40}$", re.MULTILINE)
VERSION = re.compile(
    r"^This guide follows \[Orbit v(\d+\.\d+\.\d+)\]"
    r"\(https://github\.com/constellation-works/orbit/releases/tag/v\1\)",
    re.MULTILINE,
)


class Refused(Exception):
    """The run must stop without writing to the wiki."""


def git(repo, *args):
    command = [
        "git",
        "-C",
        str(repo),
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "commit.gpgsign=false",
        *args,
    ]
    env = dict(
        os.environ,
        GIT_AUTHOR_NAME=BOT_NAME,
        GIT_AUTHOR_EMAIL=BOT_EMAIL,
        GIT_COMMITTER_NAME=BOT_NAME,
        GIT_COMMITTER_EMAIL=BOT_EMAIL,
    )
    done = subprocess.run(command, env=env, capture_output=True, check=False)
    if done.returncode != 0:
        detail = done.stderr.decode("utf-8", "replace").strip()
        raise Refused(f"git {args[0]} failed: {detail!r}")
    return done.stdout.decode("utf-8", "replace")


def pages(source):
    """The files to publish: regular, visible files directly in the folder."""
    if source.is_symlink() or not source.is_dir():
        raise Refused(f"{str(source)!r} is not a folder")
    found = sorted(source.iterdir())
    for path in found:
        if path.name.startswith(".") or path.is_symlink() or not path.is_file():
            raise Refused(f"only plain, visible files are published: {path.name!r}")
    if source / "Home.md" not in found:
        raise Refused("Home.md is missing; publishing would empty the wiki's front page")
    return found


def page_version(source):
    match = VERSION.search((source / "Home.md").read_text(encoding="utf-8"))
    if not match:
        raise Refused("Home.md does not name the release it follows")
    return match.group(1)


def refuse_foreign_commits(wiki, adopted):
    try:
        git(wiki, "merge-base", "--is-ancestor", adopted, "HEAD")
    except Refused:
        raise Refused(
            f"the wiki history no longer contains the adopted commit {adopted}"
        ) from None
    for commit in git(wiki, "rev-list", f"{adopted}..HEAD").split():
        author, committer, body = git(
            wiki, "show", "-s", "--format=%ae%x00%ce%x00%B", commit
        ).split("\0", 2)
        if author != BOT_EMAIL or committer != BOT_EMAIL or not TRAILER.search(body):
            raise Refused(f"wiki commit {commit} did not come from this workflow")


def show(diff):
    """Print page text without letting it act as a workflow command."""
    token = secrets.token_hex(16)
    print(f"::stop-commands::{token}")
    print(diff)
    print(f"::{token}::")


def publish(source, remote, adopted, source_commit, push):
    files = pages(source)
    with tempfile.TemporaryDirectory() as scratch:
        wiki = Path(scratch) / "wiki"
        git(scratch, "clone", "--quiet", "--", remote, str(wiki))
        refuse_foreign_commits(wiki, adopted)
        git(wiki, "rm", "-r", "-q", "--ignore-unmatch", "--", ".")
        for path in files:
            shutil.copyfile(path, wiki / path.name)
        git(wiki, "add", "--all", "--force")
        if not git(wiki, "status", "--porcelain"):
            print("The wiki already matches; nothing to publish.")
            return
        show(git(wiki, "diff", "--cached", "--no-ext-diff", "--no-color"))
        if not push:
            print("Dry run: nothing was pushed.")
            return
        message = f"Publish docs/wiki\n\nWiki-Source: {source_commit}"
        git(wiki, "commit", "--quiet", "--message", message)
        branch = git(wiki, "symbolic-ref", "--short", "HEAD").strip()
        # A plain push: an edit made since the clone rejects it.
        git(wiki, "push", "--quiet", "origin", f"HEAD:refs/heads/{branch}")
        print("Published.")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--source", type=Path, default=Path("docs/wiki"))
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("version", help="print the release the page follows")
    copy = commands.add_parser("copy", help="show, and with --publish push, the difference")
    copy.add_argument("--remote", required=True)
    copy.add_argument("--adopted", required=True)
    copy.add_argument("--source-commit", required=True)
    copy.add_argument("--publish", action="store_true")
    args = parser.parse_args(argv)
    try:
        if args.command == "version":
            print(page_version(args.source))
        else:
            publish(args.source, args.remote, args.adopted, args.source_commit, args.publish)
    except Refused as refusal:
        print(f"refused: {refusal}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

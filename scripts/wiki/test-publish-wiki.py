#!/usr/bin/env python3
"""The wiki copy against a local bare repository standing in for the wiki."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("publish-wiki.py")
PAGE = (
    "This guide follows [Orbit v1.2.3]"
    "(https://github.com/constellation-works/orbit/releases/tag/v1.2.3).\n"
)


def git(repo, *args):
    identity = ["-c", "user.name=Person", "-c", "user.email=person@example.com"]
    config = ["-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"]
    return subprocess.run(
        ["git", "-C", str(repo), *identity, *config, *args],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()


class PublishWiki(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        root = Path(scratch.name)
        self.wiki = root / "wiki.git"
        self.person = root / "person"
        self.source = root / "source"
        self.source.mkdir()
        (self.source / "Home.md").write_text(PAGE)
        git(root, "init", "--quiet", "--bare", "--initial-branch=master", str(self.wiki))
        git(root, "clone", "--quiet", str(self.wiki), str(self.person))
        self.edit_by_hand("Home.md", "old page\n")
        self.adopted = self.head()

    def edit_by_hand(self, name, text):
        if self.has_commits():
            git(self.person, "pull", "--quiet", "--ff-only", "origin", "master")
        (self.person / name).write_text(text)
        git(self.person, "add", "--all")
        git(self.person, "commit", "--quiet", "--message", "hand edit")
        git(self.person, "push", "--quiet", "origin", "HEAD:refs/heads/master")

    def has_commits(self):
        found = subprocess.run(
            ["git", "-C", str(self.wiki), "rev-parse", "--verify", "--quiet", "master"],
            capture_output=True,
            check=False,
        )
        return found.returncode == 0

    def head(self):
        return git(self.wiki, "rev-parse", "master")

    def run_script(self, *args):
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--source", str(self.source), *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def copy(self, *extra):
        return self.run_script(
            "copy",
            "--remote",
            str(self.wiki),
            "--adopted",
            self.adopted,
            "--source-commit",
            "a" * 40,
            *extra,
        )

    def test_a_dry_run_shows_the_difference_and_writes_nothing(self):
        done = self.copy()
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("-old page", done.stdout)
        self.assertEqual(self.head(), self.adopted)

    def test_publishing_adds_one_commit_and_repeating_it_adds_none(self):
        name = "$(touch pwned) ; -x.md"
        (self.source / name).write_text("::error::not a command\n")
        done = self.copy("--publish")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(git(self.wiki, "rev-parse", "master~1"), self.adopted)
        self.assertEqual(git(self.wiki, "show", f"master:{name}"), "::error::not a command")
        published = self.head()
        again = self.copy("--publish")
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertEqual(self.head(), published)

    def test_an_edit_made_on_the_wiki_stops_the_run(self):
        self.assertEqual(self.copy("--publish").returncode, 0)
        self.edit_by_hand("Home.md", "someone's correction\n")
        edited = self.head()
        for extra in ([], ["--publish"]):
            done = self.copy(*extra)
            self.assertEqual(done.returncode, 1)
            self.assertIn("did not come from this workflow", done.stderr)
            self.assertEqual(self.head(), edited)

    def test_a_link_or_folder_in_the_source_is_refused(self):
        link = self.source / "Secrets.md"
        link.symlink_to(self.wiki / "config")
        self.assertEqual(self.copy("--publish").returncode, 1)
        link.unlink()
        (self.source / "nested").mkdir()
        self.assertEqual(self.copy("--publish").returncode, 1)
        self.assertEqual(self.head(), self.adopted)

    def test_the_version_is_read_only_from_a_matching_release_link(self):
        self.assertEqual(self.run_script("version").stdout, "1.2.3\n")
        (self.source / "Home.md").write_text(PAGE.replace("tag/v1.2.3", "tag/v1.2.2"))
        self.assertEqual(self.run_script("version").returncode, 1)


if __name__ == "__main__":
    unittest.main()

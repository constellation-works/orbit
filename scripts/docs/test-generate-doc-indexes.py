#!/usr/bin/env python3
"""Fixture for the feature board's Git-visibility rule.

A Git-ignored local notes directory under docs/design/ must not make
feature-board generation or --check fail or change their output, while a
Git-visible feature with a missing overview or a missing/invalid stage
still fails with a targeted error. Every design's id must be a unique,
well-formed DS-nn, only the project folder 0-orbit (with its vision) takes
DS-00, and the board lists every design in id order. A Git query that fails must stop
generation and --check with a Git diagnostic and leave the generated
files untouched. A different tracked path that contains a newline must
not make that ignored notes directory, or an ignored overview, look
visible. Every Git child runs without the host's Git configuration, so an
inherited global hook or ignore setting cannot change the result. A Git-visible
Markdown file under docs/ that no rendered index reaches (for example in a new
folder the generator does not read) fails --check and is named, as does a covered
file without type or summary frontmatter; vendored standards are excepted. Exercises
the public generator script rather than its shell internals.
"""
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT

ROOT = Path(__file__).resolve().parents[2]
GENERATOR = ROOT / "scripts/docs/generate-doc-indexes.sh"

VALID_OVERVIEW = """\
---
type: design
summary: Fixture feature.
id: DS-01
stage: building
next: Ship it.
owner: Fixture
---

# Valid Feature
"""

MINIMAL_INDEX = """\
---
type: context
summary: Fixture index.
---

# Fixture
"""


def git_env():
    """Child environment that hides the host's Git configuration.

    GIT_CONFIG_GLOBAL names the null file, so a global core.hooksPath, alias
    or ignore setting is never read. GIT_CONFIG_NOSYSTEM drops the system
    file, and config injected through GIT_CONFIG_* variables is removed.
    Needs Git 2.32 or later.
    """
    env = {
        name: value for name, value in os.environ.items()
        if not name.startswith("GIT_CONFIG")
    }
    env["GIT_CONFIG_GLOBAL"] = os.devnull
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    return env


def make_repo(directory):
    """Create a minimal git repo shaped like the docs tree."""
    repo = Path(directory)
    (repo / "docs/design/valid-feature").mkdir(parents=True)
    (repo / "docs/runbooks").mkdir(parents=True)
    (repo / "docs/agents/records/rca").mkdir(parents=True)
    (repo / "docs/design/valid-feature/1_overview.md").write_text(
        VALID_OVERVIEW, encoding="utf-8"
    )
    (repo / "docs/INDEX.md").write_text(MINIMAL_INDEX, encoding="utf-8")
    subprocess.run(
        ["git", "init", "-q"], cwd=repo, check=True,
        capture_output=True, text=True, env=git_env(),
    )
    return repo


def write_design(repo, folder, design_id, entry="1_overview.md"):
    """Write a design entry doc; a `design_id` of None leaves the id out."""
    directory = repo / "docs/design" / folder
    directory.mkdir(parents=True, exist_ok=True)
    id_line = "" if design_id is None else f"id: {design_id}\n"
    (directory / entry).write_text(
        f"---\ntitle: {directory.name}\ntype: design\nsummary: Fixture design.\n{id_line}stage: shipped\n---\n",
        encoding="utf-8",
    )
    return directory


def run_generator(repo, *args):
    return subprocess.run(
        ["bash", str(GENERATOR), *args, str(repo)],
        capture_output=True, text=True, check=False, env=git_env(),
    )


def stage_newline_decoy(repo, suffix):
    """Stage one file whose Git path contains a newline, then `suffix`.

    `suffix` is the second record a newline-splitting reader would invent.
    The newline sits inside a single path component, so Git stores one path.
    """
    relative = "docs/assets/archive\n" + suffix
    path = repo
    for part in relative.split("/")[:-1]:
        path = path / part
    path.mkdir(parents=True, exist_ok=True)
    (path / relative.split("/")[-1]).write_text("decoy\n", encoding="utf-8")
    subprocess.run(
        ["git", "add", "--", relative],
        cwd=repo, check=True, capture_output=True, text=True, env=git_env(),
    )
    listed = subprocess.run(
        ["git", "ls-files", "-z"],
        cwd=repo, check=True, capture_output=True, env=git_env(),
    )
    records = [record for record in listed.stdout.split(b"\0") if record]
    encoded = relative.encode("utf-8")
    if records.count(encoded) != 1:
        raise AssertionError(
            "fixture must stage one Git path that contains a newline, "
            f"got {records!r}"
        )
    return relative


def commit_all(repo):
    """Commit the fixture, so its files are tracked as in a real checkout."""
    subprocess.run(["git", "add", "-A"], cwd=repo, check=True,
                   capture_output=True, text=True, env=git_env())
    subprocess.run(
        ["git", "-c", "user.name=fixture",
         "-c", "user.email=fixture@example.invalid",
         "-c", "commit.gpgsign=false",
         "commit", "-q", "-m", "fixture"],
        cwd=repo, check=True, capture_output=True, text=True, env=git_env(),
    )


class GenerateDocIndexesFixture(unittest.TestCase):
    def test_desktop_release_runbook_is_grouped_with_release_procedures(self):
        with tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as directory:
            repo = make_repo(directory)
            runbook = "RB-52-desktop-release"
            (repo / f"docs/runbooks/{runbook}.md").write_text(
                f"---\nid: {runbook}\ntype: runbook\nsummary: Fixture release guide.\n"
                "---\n\n# Release the desktop app\n",
                encoding="utf-8",
            )
            result = run_generator(repo)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

            groups = []
            heading = ""
            for line in (repo / "docs/INDEX.md").read_text(encoding="utf-8").splitlines():
                if line.startswith("### "):
                    heading = line.removeprefix("### ")
                if line.startswith("| ") and f"](./runbooks/{runbook}.md)" in line:
                    groups.append(heading)
            self.assertEqual(groups, ["Develop and release"])

    def test_runbook_name_and_id_are_enforced(self):
        with tempfile.TemporaryDirectory(prefix="runbook-names-", dir=SCRATCH_ROOT) as directory:
            repo = make_repo(directory)
            runbooks = repo / "docs/runbooks"
            invalid = runbooks / "invalid.md"
            invalid.write_text("---\nid: invalid\n---\n", encoding="utf-8")
            result = run_generator(repo, "--check")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("invalid runbook filename", result.stderr)
            invalid.rename(runbooks / "RB-01-valid.md")
            result = run_generator(repo, "--check")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("runbook id", result.stderr)
            (runbooks / "RB-01-valid.md").write_text(
                "---\nid: RB-01-valid\ntype: runbook\nsummary: Fixture\n---\n# Valid\n",
                encoding="utf-8",
            )
            (runbooks / "_template.md").write_text("template\n", encoding="utf-8")
            self.assertEqual(run_generator(repo).returncode, 0)
            self.assertEqual(run_generator(repo, "--check").returncode, 0)
            (runbooks / "README.md").write_text("# Runbooks\n", encoding="utf-8")
            self.assertEqual(run_generator(repo).returncode, 0)
            self.assertEqual(run_generator(repo, "--check").returncode, 0)
            index = (repo / "docs/INDEX.md").read_text(encoding="utf-8")
            self.assertNotIn("runbooks/README.md", index)
            (runbooks / "readme.md").write_text("x\n", encoding="utf-8")
            result = run_generator(repo, "--check")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("invalid runbook filename", result.stderr)

    def test_unindexed_file_in_new_folder_fails_check(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-uncovered-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            new_area = repo / "docs/new-area"
            new_area.mkdir()
            page = new_area / "page.md"
            page.write_text(
                "---\ntype: context\nsummary: New area page.\n---\n\n# New Area\n",
                encoding="utf-8",
            )
            # Write mode still regenerates the known folders; it does not index
            # the new folder, which is why --check must report it.
            written = run_generator(repo)
            self.assertEqual(
                written.returncode, 0, written.stdout + written.stderr
            )
            self.assertNotIn(
                "new-area", (repo / "docs/INDEX.md").read_text(encoding="utf-8")
            )
            result = run_generator(repo, "--check")
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("docs/new-area/page.md", result.stderr)
            self.assertIn("not covered", result.stderr)

    def test_reference_link_covers_page_and_code_example_does_not(self):
        cases = [
            (
                "full reference link",
                "See [New Area][new-area].\n\n[new-area]: ../new-area/page.md\n",
                True,
            ),
            (
                "collapsed reference link",
                "See [New Area][].\n\n[new area]: ../new-area/page.md\n",
                True,
            ),
            (
                "shortcut reference link",
                "See [New Area].\n\n[new area]: ../new-area/page.md\n",
                True,
            ),
            (
                "inline link in fenced code block",
                "Example:\n\n```markdown\n[New Area](../new-area/page.md)\n```\n",
                False,
            ),
            (
                "inline link in code span",
                "Example: `[New Area](../new-area/page.md)`.\n",
                False,
            ),
            (
                "unused reference definition",
                "No rendered link here.\n\n[new-area]: ../new-area/page.md\n",
                False,
            ),
            (
                "tilde fence in a block quote",
                "> ~~~\n> [New Area](../new-area/page.md)\n> ~~~\n",
                False,
            ),
            (
                "tilde fence in a list item",
                "- Example:\n\n  ~~~\n  [New Area](../new-area/page.md)\n  ~~~\n",
                False,
            ),
            (
                "fence opening a list item in a quote",
                "> 1. ```\n>    [New Area](../new-area/page.md)\n>    ```\n",
                False,
            ),
            (
                "link after a quoted fence ends with its quote",
                "> ```\n> example\n\n[New Area](../new-area/page.md)\n",
                True,
            ),
            (
                "literal backticks in separate paragraphs",
                "A ` mark.\n\n[New Area](../new-area/page.md)\n\nA ` mark.\n",
                True,
            ),
            (
                "literal backticks in separate list items",
                "- A ` mark.\n- [New Area](../new-area/page.md)\n- A ` mark.\n",
                True,
            ),
            (
                "code spans spelling comment delimiters",
                "Open with `<!--`.\n\n[New Area](../new-area/page.md)\n\n"
                "Close with `-->`.\n",
                True,
            ),
            (
                "link in a comment block",
                "<!--\n\n[New Area](../new-area/page.md)\n-->\n",
                False,
            ),
            (
                "reference defined in a block quote",
                "See [New Area][ref].\n\n> [ref]: ../new-area/page.md\n",
                True,
            ),
            (
                "definition-shaped line inside a paragraph",
                "See [New Area][ref].\n\nSome text\n[ref]: ../new-area/page.md\n",
                False,
            ),
        ]
        for name, body, should_pass in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory(
                prefix="doc-indexes-links-", dir=SCRATCH_ROOT
            ) as directory:
                repo = make_repo(directory)
                config_dir = repo / "docs/config"
                config_dir.mkdir()
                (config_dir / "README.md").write_text(
                    "---\ntype: context\nsummary: Start page.\n---\n\n# Start\n\n" + body,
                    encoding="utf-8",
                )
                new_area = repo / "docs/new-area"
                new_area.mkdir()
                (new_area / "page.md").write_text(
                    "---\ntype: context\nsummary: New area page.\n---\n\n# New Area\n",
                    encoding="utf-8",
                )
                commit_all(repo)
                written = run_generator(repo)
                self.assertEqual(
                    written.returncode, 0, written.stdout + written.stderr
                )
                result = run_generator(repo, "--check")
                if should_pass:
                    self.assertEqual(
                        result.returncode, 0, result.stdout + result.stderr
                    )
                else:
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn("docs/new-area/page.md", result.stderr)
                    self.assertIn("not covered", result.stderr)

    def test_covered_file_without_type_or_summary_fails_check(self):
        cases = [
            ("missing type",
             "---\nsummary: Fixture guide.\n---\n\n# Guide\n", "missing: type"),
            ("missing summary",
             "---\ntype: context\n---\n\n# Guide\n", "missing: summary"),
            ("comment-only values",
             "---\ntype: # note\nsummary: # note\n---\n\n# Guide\n",
             "missing: type, summary"),
            ("yaml null values",
             "---\ntype: null\nsummary: ~\n---\n\n# Guide\n",
             "missing: type, summary"),
            ("empty quoted values",
             "---\ntype: \"\"\nsummary: '   '\n---\n\n# Guide\n",
             "missing: type, summary"),
            ("tagged null values",
             "---\ntype: !!null null\nsummary: !!null null\n---\n\n# Guide\n",
             "missing: type, summary"),
            ("empty block scalars",
             "---\ntype: |-\nsummary: >2-\n---\n\n# Guide\n",
             "missing: type, summary"),
            ("aliased null value",
             "---\ntype: &none ~\nsummary: *none\n---\n\n# Guide\n",
             "missing: type, summary"),
            ("invalid yaml",
             "---\ntype: context\nsummary: Guide: setup\n---\n\n# Guide\n",
             "invalid YAML frontmatter"),
            ("unclosed frontmatter fence",
             "---\ntype: context\nsummary: Fixture guide.\n\n# Guide\n",
             "missing closing frontmatter fence"),
        ]
        for name, content, expected in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory(
                prefix="doc-indexes-frontmatter-", dir=SCRATCH_ROOT
            ) as directory:
                repo = make_repo(directory)
                patterns = repo / "docs/design-patterns"
                patterns.mkdir()
                (patterns / "guide.md").write_text(content, encoding="utf-8")
                written = run_generator(repo)
                self.assertEqual(
                    written.returncode, 0, written.stdout + written.stderr
                )
                result = run_generator(repo, "--check")
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("docs/design-patterns/guide.md", result.stderr)
                self.assertIn(expected, result.stderr)

    def test_indented_frontmatter_values_pass_check(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-indented-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            config_dir = repo / "docs/config"
            config_dir.mkdir()
            (config_dir / "README.md").write_text(
                "---\ntype:\n  context\nsummary:\n  Start page written\n"
                "  over two lines.\n---\n\n# Start\n",
                encoding="utf-8",
            )
            written = run_generator(repo)
            self.assertEqual(written.returncode, 0, written.stdout + written.stderr)
            result = run_generator(repo, "--check")
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_entry_docs_need_frontmatter_and_other_design_docs_do_not(self):
        cases = [
            ("active", "valid-feature", "1_overview.md"),
            ("archived overview", "_archived/old", "1_overview.md"),
            ("archived scope", "_archived/old", "1_scope.md"),
        ]
        for name, folder, entry in cases:
            for field in ("type", "summary"):
                with self.subTest(case=name, missing=field), tempfile.TemporaryDirectory(
                    prefix="doc-indexes-entry-", dir=SCRATCH_ROOT
                ) as directory:
                    repo = make_repo(directory)
                    design = write_design(repo, folder, "DS-02", entry=entry)
                    for other in ("2_design.md", "specs/detail.md"):
                        (design / other).parent.mkdir(exist_ok=True)
                        (design / other).write_text("# Detail\n", encoding="utf-8")
                    commit_all(repo)
                    written = run_generator(repo)
                    self.assertEqual(
                        written.returncode, 0, written.stdout + written.stderr
                    )
                    complete = run_generator(repo, "--check")
                    self.assertEqual(
                        complete.returncode, 0, complete.stdout + complete.stderr
                    )
                    page = design / entry
                    lines = page.read_text(encoding="utf-8").splitlines(keepends=True)
                    page.write_text(
                        "".join(l for l in lines if not l.startswith(field + ":")),
                        encoding="utf-8",
                    )
                    run_generator(repo)
                    result = run_generator(repo, "--check")
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn(
                        f"docs/design/{folder}/{entry} needs {field} frontmatter",
                        result.stderr,
                    )
                    self.assertNotIn("2_design.md", result.stderr)
                    self.assertNotIn("detail.md", result.stderr)

    def test_docs_wiki_is_audited_and_root_wiki_stays_outside(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-wiki-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            root_wiki = repo / "wiki"
            root_wiki.mkdir()
            (root_wiki / "Home.md").write_text("# Root Wiki\n", encoding="utf-8")
            commit_all(repo)
            self.assertEqual(run_generator(repo).returncode, 0)
            root_only = run_generator(repo, "--check")
            self.assertEqual(
                root_only.returncode, 0, root_only.stdout + root_only.stderr
            )

            docs_wiki = repo / "docs/wiki"
            docs_wiki.mkdir()
            (docs_wiki / "page.md").write_text("# Unindexed Wiki Page\n", encoding="utf-8")
            commit_all(repo)
            result = run_generator(repo, "--check")
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("docs/wiki/page.md is not covered", result.stderr)
            self.assertIn(
                "docs/wiki/page.md needs type and summary frontmatter",
                result.stderr,
            )
            self.assertNotIn("wiki/Home.md", result.stderr)

    def test_vendored_standards_file_is_excepted(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-vendored-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            vendored = repo / "docs/standards/example"
            vendored.mkdir(parents=True)
            (vendored / "page.md").write_text("# Vendored\n", encoding="utf-8")
            written = run_generator(repo)
            self.assertEqual(
                written.returncode, 0, written.stdout + written.stderr
            )
            result = run_generator(repo, "--check")
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_ignored_notes_change_nothing(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-ignored-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            notes = repo / "docs/design/local-notes"
            notes.mkdir()
            (notes / "notes.md").write_text(
                "# Scratch notes\n\nLocal only.\n", encoding="utf-8"
            )
            (repo / ".gitignore").write_text(
                "docs/design/local-notes/\n", encoding="utf-8"
            )
            ignored = subprocess.run(
                ["git", "check-ignore", "-q",
                 "docs/design/local-notes/notes.md"],
                cwd=repo, check=False, env=git_env(),
            )
            self.assertEqual(
                ignored.returncode, 0,
                "fixture must actually ignore the notes file",
            )

            result = run_generator(repo)
            self.assertEqual(
                result.returncode, 0, result.stdout + result.stderr
            )
            board = repo / "docs/design/FEATURES.md"
            index = repo / "docs/INDEX.md"
            self.assertIn("Valid Feature", board.read_text(encoding="utf-8"))
            self.assertNotIn("local-notes", board.read_text(encoding="utf-8"))
            with_notes_board = board.read_bytes()
            with_notes_index = index.read_bytes()

            check = run_generator(repo, "--check")
            self.assertEqual(check.returncode, 0, check.stdout + check.stderr)

            for child in sorted(notes.iterdir()):
                child.unlink()
            notes.rmdir()
            rerun = run_generator(repo)
            self.assertEqual(rerun.returncode, 0, rerun.stdout + rerun.stderr)
            self.assertEqual(board.read_bytes(), with_notes_board)
            self.assertEqual(index.read_bytes(), with_notes_index)

    def test_newline_in_other_path_ignores_local_notes(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-newline-notes-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            notes = repo / "docs/design/local-notes"
            notes.mkdir()
            (notes / "notes.md").write_text(
                "# Scratch notes\n\nLocal only.\n", encoding="utf-8"
            )
            (repo / ".gitignore").write_text(
                "docs/design/local-notes/\n", encoding="utf-8"
            )
            ignored = subprocess.run(
                ["git", "check-ignore", "-q",
                 "docs/design/local-notes/notes.md"],
                cwd=repo, check=False, env=git_env(),
            )
            self.assertEqual(
                ignored.returncode, 0,
                "fixture must actually ignore the notes file",
            )

            baseline = run_generator(repo)
            self.assertEqual(
                baseline.returncode, 0, baseline.stdout + baseline.stderr
            )
            board = repo / "docs/design/FEATURES.md"
            index = repo / "docs/INDEX.md"
            self.assertIn("Valid Feature", board.read_text(encoding="utf-8"))
            self.assertNotIn("local-notes", board.read_text(encoding="utf-8"))
            before_board = board.read_bytes()
            before_index = index.read_bytes()

            stage_newline_decoy(
                repo, "docs/design/local-notes/record.txt"
            )
            still_ignored = subprocess.run(
                ["git", "check-ignore", "-q",
                 "docs/design/local-notes/notes.md"],
                cwd=repo, check=False, env=git_env(),
            )
            self.assertEqual(still_ignored.returncode, 0)

            for args in (("--check",), ()):
                with self.subTest(mode=args or ("write",)):
                    result = run_generator(repo, *args)
                    self.assertEqual(
                        result.returncode, 0, result.stdout + result.stderr
                    )
                    self.assertNotIn("1_overview.md", result.stderr)
                    self.assertEqual(board.read_bytes(), before_board)
                    self.assertEqual(index.read_bytes(), before_index)
                    self.assertNotIn(
                        "local-notes", board.read_text(encoding="utf-8")
                    )

    def test_newline_in_other_path_ignores_overview(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-newline-overview-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            visible = repo / "docs/design/visible"
            visible.mkdir()
            (visible / "2_design.md").write_text(
                "# Visible design\n", encoding="utf-8"
            )
            (visible / "1_overview.md").write_text(
                "---\nnext: Ship it.\nowner: Fixture\n---\n\n# No Stage\n",
                encoding="utf-8",
            )
            (repo / ".gitignore").write_text(
                "docs/design/visible/1_overview.md\n", encoding="utf-8"
            )
            subprocess.run(
                ["git", "add", "--", "docs/design/visible/2_design.md"],
                cwd=repo, check=True, capture_output=True, text=True,
                env=git_env(),
            )
            ignored = subprocess.run(
                ["git", "check-ignore", "-q",
                 "docs/design/visible/1_overview.md"],
                cwd=repo, check=False, env=git_env(),
            )
            self.assertEqual(
                ignored.returncode, 0,
                "fixture must actually ignore the overview",
            )

            baseline = run_generator(repo)
            self.assertEqual(
                baseline.returncode, 0, baseline.stdout + baseline.stderr
            )
            board = repo / "docs/design/FEATURES.md"
            index = repo / "docs/INDEX.md"
            self.assertNotIn("No Stage", board.read_text(encoding="utf-8"))
            before_board = board.read_bytes()
            before_index = index.read_bytes()

            decoy = stage_newline_decoy(repo, "docs/design/visible/1_overview.md")
            still_ignored = subprocess.run(
                ["git", "check-ignore", "-q",
                 "docs/design/visible/1_overview.md"],
                cwd=repo, check=False, env=git_env(),
            )
            self.assertEqual(still_ignored.returncode, 0)

            for args in (("--check",), ()):
                with self.subTest(mode=args or ("write",)):
                    result = run_generator(repo, *args)
                    if args:
                        # The decoy itself is a Git-visible Markdown-named file
                        # with no frontmatter or index coverage, so --check names
                        # it as one whole path; the ignored overview behind it
                        # must still not become visible.
                        self.assertNotEqual(result.returncode, 0, result.stdout)
                        self.assertIn(decoy, result.stderr)
                    else:
                        self.assertEqual(
                            result.returncode, 0, result.stdout + result.stderr
                        )
                    self.assertNotIn("needs stage", result.stderr)
                    self.assertEqual(board.read_bytes(), before_board)
                    self.assertEqual(index.read_bytes(), before_index)
                    self.assertNotIn(
                        "No Stage", board.read_text(encoding="utf-8")
                    )

    def test_visible_missing_overview_fails(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-overview-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            broken = repo / "docs/design/broken"
            broken.mkdir()
            (broken / "2_design.md").write_text(
                "# Broken design\n", encoding="utf-8"
            )
            result = run_generator(repo)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("1_overview.md", result.stderr)
            self.assertIn("broken", result.stderr)

    def test_visible_missing_stage_fails(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-stage-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            (repo / "docs/design/valid-feature/1_overview.md").write_text(
                "---\nnext: Ship it.\nowner: Fixture\n---\n\n# No Stage\n",
                encoding="utf-8",
            )
            result = run_generator(repo)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("needs stage", result.stderr)

    def test_visible_invalid_stage_fails(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-bad-stage-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            (repo / "docs/design/valid-feature/1_overview.md").write_text(
                "---\nstage: someday\nnext: Ship it.\nowner: Fixture\n"
                "---\n\n# Bad Stage\n",
                encoding="utf-8",
            )
            result = run_generator(repo)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("needs stage", result.stderr)
            self.assertIn("someday", result.stderr)

    def test_committed_missing_overview_fails(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-committed-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            broken = repo / "docs/design/broken"
            broken.mkdir()
            (broken / "2_design.md").write_text(
                "# Broken design\n", encoding="utf-8"
            )
            commit_all(repo)
            result = run_generator(repo)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("1_overview.md", result.stderr)
            self.assertIn("broken", result.stderr)

    def assert_rejected(self, repo, *messages):
        """Both modes fail with `messages` and leave the board unwritten."""
        for args in ((), ("--check",)):
            result = run_generator(repo, *args)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            for message in messages:
                self.assertIn(message, result.stderr)
            self.assertFalse((repo / "docs/design/FEATURES.md").exists())

    def test_board_lists_every_design_in_id_order(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-id-view-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            project = write_design(repo, "0-orbit", "DS-00")
            (project / "3_vision.md").write_text("# Vision\n", encoding="utf-8")
            write_design(repo, "late", "DS-100")
            write_design(repo, "middle", "DS-11")
            write_design(repo, "_archived/old", "DS-02", entry="1_scope.md")
            result = run_generator(repo)
            self.assertEqual(
                result.returncode, 0, result.stdout + result.stderr
            )
            board = (repo / "docs/design/FEATURES.md").read_text(encoding="utf-8")
            rows = [
                line.split("|")[1].strip()
                for line in board.split("### By id")[1].splitlines()
                if line.startswith("| DS-")
            ]
            self.assertEqual(
                rows, ["DS-00", "DS-01", "DS-02", "DS-11", "DS-100"]
            )
            self.assertIn(
                "| DS-02 | [Old](./_archived/old/1_scope.md) | Archived |", board
            )

    def test_bad_design_ids_fail(self):
        archived = "_archived/old"
        cases = [
            ("missing", "other", None, "needs id: DS-nn"),
            ("missing when archived", archived, None, "needs id: DS-nn"),
            ("one digit", "other", "DS-7", "malformed id 'DS-7'"),
            ("padded", "other", "DS-007", "malformed id 'DS-007'"),
            ("placeholder", "other", "DS-nn", "malformed id 'DS-nn'"),
            ("lower case", "other", "ds-02", "malformed id 'ds-02'"),
            ("duplicate", "other", "DS-01", "duplicate design id DS-01"),
            ("duplicate of archived", archived, "DS-01",
             "duplicate design id DS-01"),
        ]
        for name, folder, design_id, message in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory(
                prefix="doc-indexes-bad-id-", dir=SCRATCH_ROOT
            ) as directory:
                repo = make_repo(directory)
                write_design(repo, folder, design_id)
                self.assert_rejected(repo, message, folder)

    def test_project_design_folder_rules(self):
        cases = [
            ("misnamed", "0-other", "DS-00", True, "is not named 0-orbit"),
            ("0- prefix", "0-other", "DS-02", True, "is not named 0-orbit"),
            ("DS-00 elsewhere", "other", "DS-00", True, "is not named 0-orbit"),
            ("wrong id", "0-orbit", "DS-02", True, "must carry id: DS-00"),
            ("no vision", "0-orbit", "DS-00", False, "has no 3_vision.md"),
        ]
        for name, folder, design_id, has_vision, message in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory(
                prefix="doc-indexes-project-", dir=SCRATCH_ROOT
            ) as directory:
                repo = make_repo(directory)
                project = write_design(repo, folder, design_id)
                if has_vision:
                    (project / "3_vision.md").write_text(
                        "# Vision\n", encoding="utf-8"
                    )
                self.assert_rejected(repo, message, folder)

    def test_git_visibility_failure_stops_both_modes(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-git-failure-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            broken = repo / "docs/design/broken"
            broken.mkdir()
            (broken / "2_design.md").write_text(
                "# Broken design\n", encoding="utf-8"
            )
            commit_all(repo)
            board = repo / "docs/design/FEATURES.md"
            index = repo / "docs/INDEX.md"
            board.write_text("SENTINEL BOARD\n", encoding="utf-8")
            index.write_text("SENTINEL INDEX\n", encoding="utf-8")
            # A corrupt index makes `git ls-files` exit 128 (fatal), not "not visible".
            (repo / ".git/index").write_bytes(b"not a git index")

            for args in ((), ("--check",)):
                with self.subTest(mode=args or ("write",)):
                    result = run_generator(repo, *args)
                    self.assertNotEqual(
                        result.returncode, 0, result.stdout + result.stderr
                    )
                    self.assertIn("git ls-files failed", result.stderr)
                    self.assertEqual(
                        board.read_text(encoding="utf-8"), "SENTINEL BOARD\n"
                    )
                    self.assertEqual(
                        index.read_text(encoding="utf-8"), "SENTINEL INDEX\n"
                    )

    def test_non_ascii_feature_stays_listed(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-unicode-", dir=SCRATCH_ROOT
        ) as directory:
            repo = make_repo(directory)
            cafe = repo / "docs/design/café"
            cafe.mkdir()
            (cafe / "1_overview.md").write_text(
                "---\ntitle: Café Feature\nid: DS-02\nstage: building\nnext: Ship it.\n"
                "owner: Fixture\n---\n\n# Café Feature\n",
                encoding="utf-8",
            )
            commit_all(repo)
            result = run_generator(repo)
            self.assertEqual(
                result.returncode, 0, result.stdout + result.stderr
            )
            board = (repo / "docs/design/FEATURES.md").read_text(encoding="utf-8")
            self.assertIn("Café Feature", board)

    def test_inherited_hook_config_is_not_invoked(self):
        with tempfile.TemporaryDirectory(
            prefix="doc-indexes-hook-", dir=SCRATCH_ROOT
        ) as directory:
            host = Path(directory)
            hooks = host / "hooks"
            hooks.mkdir()
            calls = host / "hook-calls.log"
            hook = hooks / "pre-commit"
            hook.write_text(
                f"#!/bin/sh\necho invoked >> '{calls}'\nexit 1\n",
                encoding="utf-8",
            )
            hook.chmod(0o755)
            global_config = host / "gitconfig"
            global_config.write_text(
                f"[core]\n\thooksPath = {hooks}\n", encoding="utf-8"
            )
            repo = make_repo(host / "repo")
            with mock.patch.dict(
                os.environ, {"GIT_CONFIG_GLOBAL": str(global_config)}
            ):
                visible = subprocess.run(
                    ["git", "config", "--get", "core.hooksPath"],
                    cwd=repo, check=False, capture_output=True, text=True,
                )
                self.assertEqual(
                    visible.stdout.strip(), str(hooks),
                    "fixture must make the rejecting hook visible to Git",
                )
                commit_all(repo)
                result = run_generator(repo)
            self.assertEqual(
                result.returncode, 0, result.stdout + result.stderr
            )
            self.assertFalse(calls.exists(), "inherited hook must not run")

    def test_copy_failure_reports_error_and_omits_updated_for_both_destinations(self):
        real_cp = subprocess.run(
            ["which", "cp"], check=True, capture_output=True, text=True
        ).stdout.strip()
        for target_rel in ("docs/INDEX.md", "docs/design/FEATURES.md"):
            with self.subTest(target=target_rel):
                with tempfile.TemporaryDirectory(
                    prefix="doc-indexes-copy-fail-", dir=SCRATCH_ROOT
                ) as directory:
                    host = Path(directory)
                    repo = make_repo(host / "repo")
                    commit_all(repo)
                    initial = run_generator(repo)
                    self.assertEqual(
                        initial.returncode, 0, initial.stdout + initial.stderr
                    )
                    unchanged = run_generator(repo)
                    self.assertEqual(
                        unchanged.returncode, 0, unchanged.stdout + unchanged.stderr
                    )
                    self.assertIn("unchanged docs/INDEX.md", unchanged.stdout)
                    self.assertIn("unchanged docs/design/FEATURES.md", unchanged.stdout)
                    verified = run_generator(repo, "--check")
                    self.assertEqual(
                        verified.returncode, 0, verified.stdout + verified.stderr
                    )
                    self.assertIn("verified docs/INDEX.md", verified.stdout)
                    self.assertIn("verified docs/design/FEATURES.md", verified.stdout)

                    target_path = repo / target_rel
                    before_bytes = target_path.read_bytes()
                    (repo / "docs/design/valid-feature/1_overview.md").write_text(
                        "---\ntype: design\nid: DS-01\nstage: building\nnext: Ship next.\nowner: Fixture\n"
                        "summary: Updated summary.\n---\n\n# Renamed Feature\n",
                        encoding="utf-8",
                    )
                    (repo / "docs/runbooks/RB-01-fixture.md").write_text(
                        "---\nid: RB-01-fixture\ntype: runbook\nsummary: Fixture runbook.\n---\n\n# Fixture Runbook\n",
                        encoding="utf-8",
                    )
                    stale = run_generator(repo, "--check")
                    self.assertNotEqual(stale.returncode, 0)
                    self.assertIn(f"error: {target_rel} is stale", stale.stderr)

                    fake_bin = host / "bin"
                    fake_bin.mkdir()
                    fake_cp = fake_bin / "cp"
                    fake_cp.write_text(
                        f"#!/bin/sh\n"
                        f'case "$2" in\n'
                        f'  *"{target_rel}")\n'
                        f'    echo "cp: injected copy failure for $2" >&2\n'
                        f'    exit 1\n'
                        f'    ;;\n'
                        f'esac\n'
                        f'exec "{real_cp}" "$@"\n',
                        encoding="utf-8",
                    )
                    fake_cp.chmod(0o755)
                    env = git_env()
                    env["PATH"] = f"{fake_bin}{os.pathsep}{env['PATH']}"
                    failed = subprocess.run(
                        ["bash", str(GENERATOR), str(repo)],
                        capture_output=True, text=True, check=False, env=env,
                    )
                    self.assertNotEqual(
                        failed.returncode, 0, failed.stdout + failed.stderr
                    )
                    self.assertNotIn(f"updated {target_rel}", failed.stdout)
                    self.assertIn(f"error: failed to update {target_rel}", failed.stderr)
                    self.assertEqual(target_path.read_bytes(), before_bytes)


if __name__ == "__main__":
    unittest.main()

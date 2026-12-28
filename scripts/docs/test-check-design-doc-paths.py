#!/usr/bin/env python3
"""Self-test for scripts/docs/check-design-doc-paths.py.

Exercises dead-path failures, untouched-doc overlap notices, modified-doc
suppression, glob matching semantics, frontmatter validation, and base
resolution in throwaway Git repositories outside the checkout.
"""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


ROOT = Path(__file__).resolve().parents[2]
CHECKER = ROOT / "scripts/docs/check-design-doc-paths.py"


def git_env(**extra: str) -> dict[str, str]:
    """Build a child environment isolated from host Git config and CI_TEST_BASE."""
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith("GIT_CONFIG") and key != "CI_TEST_BASE"
    }
    env["GIT_CONFIG_GLOBAL"] = os.devnull
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    env.update(extra)
    return env


def git(repo: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args],
        cwd=repo,
        env=git_env(),
        capture_output=True,
        text=True,
        check=check,
    )


def write_file(repo: Path, rel: str, content: str) -> Path:
    path = repo / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    return path


def commit_all(repo: Path, message: str = "commit") -> str:
    git(repo, "add", "-A")
    git(
        repo,
        "-c", "user.name=fixture",
        "-c", "user.email=fixture@example.invalid",
        "-c", "commit.gpgsign=false",
        "commit", "-q", "-m", message,
    )
    return git(repo, "rev-parse", "HEAD").stdout.strip()


def init_repo(directory: str) -> Path:
    repo = Path(directory)
    git(repo, "init", "-q", "-b", "main")
    return repo


def run_checker(repo: Path, *args: str, env_extra: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(CHECKER), "--repo", str(repo), *args],
        env=git_env(**(env_extra or {})),
        capture_output=True,
        text=True,
        check=False,
    )


def design_doc(paths: list[str] | None = None) -> str:
    lines = ["---", "title: Fixture"]
    if paths is not None:
        lines.append("paths:")
        for entry in paths:
            lines.append(f"  - {entry}")
    lines.extend(["---", "", "# Fixture design", ""])
    return "\n".join(lines)


class CheckDesignDocPathsTests(unittest.TestCase):
    def _temp_repo(self):
        return tempfile.TemporaryDirectory(prefix="design-doc-paths-", dir=SCRATCH_ROOT)

    def test_website_manifest_validation_and_overlap(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            doc = "website/src/content/docs/reference/resident.md"
            source = "crates/resident/src/lib.rs"
            manifest = "scripts/docs/website-doc-paths.json"
            write_file(repo, doc, "# Resident\n")
            write_file(repo, source, "original\n")
            write_file(repo, manifest, json.dumps({doc: ["crates/resident/**"]}))
            base = commit_all(repo, "base")

            clean = run_checker(repo, "--base", base)
            self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
            self.assertNotIn("website-doc-paths:", clean.stdout)
            write_file(repo, source, "changed\n")
            changed = run_checker(repo, "--base", base)
            self.assertEqual(changed.returncode, 0, changed.stdout + changed.stderr)
            self.assertIn(f"website-doc-paths: {doc} untouched; changed: {source}", changed.stdout)
            write_file(repo, doc, "# Resident updated\n")
            touched = run_checker(repo, "--base", base)
            self.assertEqual(touched.returncode, 0, touched.stdout + touched.stderr)
            self.assertNotIn("website-doc-paths:", touched.stdout)

            for payload, diagnostic in (
                ({doc: ["crates/missing/**"]}, "crates/missing/**"),
                ({"website/src/content/docs/missing.md": [source]}, "missing.md"),
                ({"docs/other.md": [source]}, "docs/other.md"),
                ({doc: "not a list"}, doc),
                ({doc: [42]}, doc),
                ([], "expected an object"),
            ):
                with self.subTest(payload=payload):
                    write_file(repo, manifest, json.dumps(payload))
                    result = run_checker(repo, "--base", base)
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn(diagnostic, result.stderr)
            write_file(repo, manifest, "{broken")
            malformed = run_checker(repo, "--base", base)
            self.assertEqual(malformed.returncode, 1, malformed.stdout + malformed.stderr)
            self.assertIn(manifest, malformed.stderr)
            self.assertIn("invalid JSON", malformed.stderr)

    def test_duplicate_website_page_keys_are_rejected(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            doc = "website/src/content/docs/reference/resident.md"
            first_source = "crates/resident/src/lib.rs"
            second_source = "crates/other/src/lib.rs"
            manifest = "scripts/docs/website-doc-paths.json"
            write_file(repo, doc, "# Resident\n")
            write_file(repo, first_source, "first\n")
            write_file(repo, second_source, "second\n")
            write_file(
                repo,
                manifest,
                '{\n'
                f'  {json.dumps(doc)}: ["crates/resident/**"],\n'
                f'  {json.dumps(doc)}: ["crates/other/**"]\n'
                '}\n',
            )
            base = commit_all(repo, "base with duplicate website page key")

            result = run_checker(repo, "--base", base)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn(manifest, result.stderr)
            self.assertIn(doc, result.stderr)
            self.assertIn("duplicate website page key", result.stderr)

    def test_dead_path_exact_and_glob_exit_nonzero(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "crates/live/src/lib.rs", "pub fn ok() {}\n")
            write_file(
                repo,
                "docs/design/alpha/2_design.md",
                design_doc([
                    "crates/live/src/lib.rs",
                    "crates/missing/src/gone.rs",
                    "crates/missing_dir/**",
                    "crates/missing_slash/",
                ]),
            )
            commit_all(repo, "base")

            result = run_checker(repo)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("docs/design/alpha/2_design.md", result.stderr)
            self.assertIn("crates/missing/src/gone.rs", result.stderr)
            self.assertIn("crates/missing_dir/**", result.stderr)
            self.assertIn("crates/missing_slash/", result.stderr)
            self.assertNotIn("crates/live/src/lib.rs", result.stderr)

    def test_deleted_tracked_file_fails_dead_path_check(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "crates/app/src/only.rs", "pub fn x() {}\n")
            write_file(repo, "docs/design/alpha/2_design.md", design_doc(["crates/app/src/only.rs"]))
            base = commit_all(repo, "base")

            ok = run_checker(repo, "--base", base)
            self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)

            git(repo, "rm", "-q", "crates/app/src/only.rs")
            commit_all(repo, "remove file")

            dead = run_checker(repo, "--base", base)
            self.assertEqual(dead.returncode, 1, dead.stdout + dead.stderr)
            self.assertIn("dead path 'crates/app/src/only.rs'", dead.stderr)

    def test_untouched_doc_reports_overlap_with_base_and_env(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "crates/alpha/src/a.rs", "pub fn a() {}\n")
            write_file(repo, "crates/beta/src/b.rs", "pub fn b() {}\n")
            write_file(repo, "docs/design/alpha/2_design.md", design_doc(["crates/alpha/**"]))
            write_file(repo, "docs/design/beta/2_design.md", design_doc(["crates/beta/**"]))
            base = commit_all(repo, "base")

            write_file(repo, "crates/alpha/src/a.rs", "pub fn a() { /* updated */ }\n")
            commit_all(repo, "touch alpha")

            by_flag = run_checker(repo, "--base", base)
            self.assertEqual(by_flag.returncode, 0, by_flag.stdout + by_flag.stderr)
            self.assertIn("docs/design/alpha/2_design.md untouched", by_flag.stdout)
            self.assertIn("crates/alpha/src/a.rs", by_flag.stdout)
            self.assertNotIn("docs/design/beta/2_design.md", by_flag.stdout)

            by_env = run_checker(repo, env_extra={"CI_TEST_BASE": base})
            self.assertEqual(by_env.returncode, 0, by_env.stdout + by_env.stderr)
            self.assertIn("docs/design/alpha/2_design.md untouched", by_env.stdout)
            self.assertIn("crates/alpha/src/a.rs", by_env.stdout)
            self.assertNotIn("docs/design/beta/2_design.md", by_env.stdout)

            # Unstaged and untracked changes are included in overlap reporting.
            write_file(repo, "crates/beta/src/b.rs", "pub fn b() { /* dirty */ }\n")
            write_file(repo, "crates/beta/src/new.rs", "pub fn new() {}\n")
            dirty = run_checker(repo, "--base", base)
            self.assertEqual(dirty.returncode, 0, dirty.stdout + dirty.stderr)
            self.assertIn("docs/design/beta/2_design.md untouched", dirty.stdout)
            self.assertIn("crates/beta/src/b.rs", dirty.stdout)
            self.assertIn("crates/beta/src/new.rs", dirty.stdout)

    def test_staged_edit_restored_in_worktree_still_reports_overlap(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "crates/alpha/src/a.rs", "pub fn a() {}\n")
            write_file(repo, "docs/design/alpha/2_design.md", design_doc(["crates/alpha/**"]))
            base = commit_all(repo, "base")

            # Stage an edit, then restore the base bytes in the working tree only.
            # The next commit still takes the staged bytes, so the path counts.
            write_file(repo, "crates/alpha/src/a.rs", "pub fn a() { /* staged */ }\n")
            git(repo, "add", "crates/alpha/src/a.rs")
            write_file(repo, "crates/alpha/src/a.rs", "pub fn a() {}\n")
            self.assertEqual(
                git(repo, "diff", "--cached", "--name-only", base).stdout.split(),
                ["crates/alpha/src/a.rs"],
            )
            self.assertEqual(git(repo, "diff", "--name-only", base).stdout, "")

            result = run_checker(repo, "--base", base)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn(
                "docs/design/alpha/2_design.md untouched; changed: crates/alpha/src/a.rs",
                result.stdout,
            )

    def test_modified_doc_is_suppressed_while_other_untouched_doc_reports(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "crates/shared/src/lib.rs", "pub fn s() {}\n")
            write_file(repo, "docs/design/alpha/2_design.md", design_doc(["crates/shared/**"]))
            write_file(repo, "docs/design/gamma/2_design.md", design_doc(["crates/shared/src/lib.rs"]))
            base = commit_all(repo, "base")

            write_file(repo, "crates/shared/src/lib.rs", "pub fn s() { /* change */ }\n")
            write_file(repo, "docs/design/alpha/2_design.md", design_doc(["crates/shared/**"]) + "\nUpdated.\n")
            commit_all(repo, "update code and alpha doc")

            result = run_checker(repo, "--base", base)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertNotIn("docs/design/alpha/2_design.md", result.stdout)
            self.assertIn("docs/design/gamma/2_design.md untouched", result.stdout)
            self.assertIn("crates/shared/src/lib.rs", result.stdout)

    def test_glob_matching_semantics(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            files = {
                "crates/dir/sub/one.rs": "1\n",
                "crates/dir_other/two.rs": "2\n",
                "crates/slash/sub/three.rs": "3\n",
                "crates/slash_other/four.rs": "4\n",
                "crates/flat/direct.rs": "5\n",
                "crates/flat/nested/deep.rs": "6\n",
                "docs/guide/top.md": "7\n",
                "docs/guide/a/b/deep.md": "8\n",
                "docs/guide_other/nope.md": "9\n",
                "crates/wild/file_1.rs": "10\n",
                "crates/wild/file_3.rs": "11\n",
                "crates/wild/xa.rs": "12\n",
                "crates/wild/xab.rs": "13\n",
            }
            for rel, content in files.items():
                write_file(repo, rel, content)
            write_file(repo, "docs/design/dstar/2_design.md", design_doc(["crates/dir/**"]))
            write_file(repo, "docs/design/slash/2_design.md", design_doc(["crates/slash/"]))
            write_file(repo, "docs/design/flat/2_design.md", design_doc(["crates/flat/*.rs"]))
            write_file(repo, "docs/design/midglob/2_design.md", design_doc(["docs/guide/**/*.md"]))
            write_file(
                repo,
                "docs/design/wild/2_design.md",
                design_doc(["crates/wild/file_[12].rs", "crates/wild/x?.rs"]),
            )
            base = commit_all(repo, "base")

            # Modify only the non-matching decoys first.
            for decoy in (
                "crates/dir_other/two.rs",
                "crates/slash_other/four.rs",
                "crates/flat/nested/deep.rs",
                "docs/guide_other/nope.md",
                "crates/wild/file_3.rs",
                "crates/wild/xab.rs",
            ):
                write_file(repo, decoy, "changed decoy\n")
            commit_all(repo, "touch decoys")

            decoys_only = run_checker(repo, "--base", base)
            self.assertEqual(decoys_only.returncode, 0, decoys_only.stdout + decoys_only.stderr)
            self.assertNotIn("untouched; changed:", decoys_only.stdout)

            # Now modify the real matches.
            for real in (
                "crates/dir/sub/one.rs",
                "crates/slash/sub/three.rs",
                "crates/flat/direct.rs",
                "docs/guide/top.md",
                "docs/guide/a/b/deep.md",
                "crates/wild/file_1.rs",
                "crates/wild/xa.rs",
            ):
                write_file(repo, real, "changed real\n")
            commit_all(repo, "touch real")

            result = run_checker(repo, "--base", base)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            lines = {
                line.split()[1]: line
                for line in result.stdout.splitlines()
                if "untouched; changed:" in line
            }
            self.assertEqual(
                set(lines),
                {
                    "docs/design/dstar/2_design.md",
                    "docs/design/slash/2_design.md",
                    "docs/design/flat/2_design.md",
                    "docs/design/midglob/2_design.md",
                    "docs/design/wild/2_design.md",
                },
            )
            self.assertIn("crates/dir/sub/one.rs", lines["docs/design/dstar/2_design.md"])
            self.assertNotIn("dir_other", lines["docs/design/dstar/2_design.md"])
            self.assertIn("crates/slash/sub/three.rs", lines["docs/design/slash/2_design.md"])
            self.assertNotIn("slash_other", lines["docs/design/slash/2_design.md"])
            self.assertIn("crates/flat/direct.rs", lines["docs/design/flat/2_design.md"])
            self.assertNotIn("nested/deep.rs", lines["docs/design/flat/2_design.md"])
            self.assertIn("docs/guide/top.md", lines["docs/design/midglob/2_design.md"])
            self.assertIn("docs/guide/a/b/deep.md", lines["docs/design/midglob/2_design.md"])
            self.assertNotIn("guide_other", lines["docs/design/midglob/2_design.md"])
            self.assertIn("crates/wild/file_1.rs", lines["docs/design/wild/2_design.md"])
            self.assertIn("crates/wild/xa.rs", lines["docs/design/wild/2_design.md"])
            self.assertNotIn("file_3.rs", lines["docs/design/wild/2_design.md"])
            self.assertNotIn("xab.rs", lines["docs/design/wild/2_design.md"])

    def test_negated_bracket_class_never_matches_slash(self) -> None:
        # A bracket class stays within one path segment: a negated class
        # whose only would-be match puts "/" where the class stands is a
        # dead path, and changing that nested file raises no overlap notice.
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "src/x/y.rs", "nested\n")
            write_file(
                repo,
                "docs/design/negated/2_design.md",
                design_doc(["src/x[!a]y.rs"]),
            )
            write_file(
                repo,
                "docs/design/caret/2_design.md",
                design_doc(["src/x[^a]y.rs"]),
            )
            write_file(
                repo,
                "docs/design/explicit/2_design.md",
                design_doc(["src/x[/]y.rs"]),
            )
            base = commit_all(repo, "base")

            dead = run_checker(repo, "--base", base)
            self.assertEqual(dead.returncode, 1, dead.stdout + dead.stderr)
            self.assertIn(
                "docs/design/negated/2_design.md: dead path 'src/x[!a]y.rs' matches 0 tracked files",
                dead.stderr,
            )
            self.assertIn(
                "docs/design/caret/2_design.md: dead path 'src/x[^a]y.rs' matches 0 tracked files",
                dead.stderr,
            )
            self.assertIn(
                "docs/design/explicit/2_design.md: dead path 'src/x[/]y.rs' matches 0 tracked files",
                dead.stderr,
            )

            write_file(repo, "src/x/y.rs", "changed nested\n")
            commit_all(repo, "touch nested")
            still_dead = run_checker(repo, "--base", base)
            self.assertEqual(still_dead.returncode, 1, still_dead.stdout + still_dead.stderr)
            self.assertNotIn("untouched; changed:", still_dead.stdout)
            self.assertNotIn("src/x/y.rs", still_dead.stdout)

        # Positive case: the same negated class matches an allowed
        # character inside the segment (but not the excluded one), and a
        # positive class matches its listed characters in-segment.
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "src/xby.rs", "b\n")
            write_file(repo, "src/xay.rs", "a\n")
            write_file(
                repo,
                "docs/design/negated/2_design.md",
                design_doc(["src/x[!a]y.rs"]),
            )
            write_file(
                repo,
                "docs/design/positive/2_design.md",
                design_doc(["src/x[ab]y.rs"]),
            )
            base = commit_all(repo, "base")

            live = run_checker(repo, "--base", base)
            self.assertEqual(live.returncode, 0, live.stdout + live.stderr)

            write_file(repo, "src/xby.rs", "b changed\n")
            write_file(repo, "src/xay.rs", "a changed\n")
            commit_all(repo, "touch both")
            result = run_checker(repo, "--base", base)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            lines = {
                line.split()[1]: line
                for line in result.stdout.splitlines()
                if "untouched; changed:" in line
            }
            self.assertIn("src/xby.rs", lines["docs/design/negated/2_design.md"])
            self.assertNotIn("src/xay.rs", lines["docs/design/negated/2_design.md"])
            self.assertIn("src/xby.rs", lines["docs/design/positive/2_design.md"])
            self.assertIn("src/xay.rs", lines["docs/design/positive/2_design.md"])

    def test_frontmatter_edge_cases(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "docs/design/plain/2_design.md", "# No frontmatter\n")
            write_file(repo, "docs/design/nopaths/2_design.md", design_doc(paths=None))
            write_file(repo, "docs/design/empty/2_design.md", design_doc(paths=[]))
            write_file(repo, "docs/design/_archived/old/2_design.md", design_doc(["crates/gone/**"]))
            write_file(repo, "docs/design/_templates/full/2_design.md", design_doc(["crates/<crate>/**"]))
            commit_all(repo, "valid")

            ok = run_checker(repo)
            self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)

            write_file(repo, "docs/design/badlist/2_design.md", "---\npaths: crates/a.rs\n---\n")
            write_file(repo, "docs/design/blankentry/2_design.md", "---\npaths:\n  - ''\n---\n")
            write_file(repo, "docs/design/unterminated/2_design.md", "---\npaths:\n  - a.rs\n")
            commit_all(repo, "invalid")

            bad = run_checker(repo)
            self.assertEqual(bad.returncode, 1, bad.stdout + bad.stderr)
            self.assertIn("docs/design/badlist/2_design.md", bad.stderr)
            self.assertIn("docs/design/blankentry/2_design.md", bad.stderr)
            self.assertIn("docs/design/unterminated/2_design.md", bad.stderr)

    def test_invalid_bracket_range_names_doc_and_pattern_and_still_reports_dead_path(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "src/file_a.rs", "pub fn a() {}\n")
            write_file(
                repo,
                "docs/design/invalidrange/2_design.md",
                design_doc(["src/file_[z-a].rs"]),
            )
            write_file(
                repo,
                "docs/design/other/2_design.md",
                design_doc(["src/other-missing.rs"]),
            )
            commit_all(repo, "base")

            result = run_checker(repo)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("docs/design/invalidrange/2_design.md", result.stderr)
            self.assertIn("src/file_[z-a].rs", result.stderr)
            self.assertIn("docs/design/other/2_design.md", result.stderr)
            self.assertIn("dead path 'src/other-missing.rs'", result.stderr)
            self.assertNotIn("Traceback", result.stdout + result.stderr)
            self.assertNotIn("PatternError", result.stdout + result.stderr)

    def test_merge_base_ignores_base_branch_advances_and_caps_match_list(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            for idx in range(10):
                write_file(repo, f"crates/many/f{idx}.rs", f"pub const X{idx}: u8 = {idx};\n")
            write_file(repo, "crates/baseonly/b.rs", "pub fn b() {}\n")
            write_file(repo, "docs/design/many/2_design.md", design_doc(["crates/many/**"]))
            write_file(repo, "docs/design/baseonly/2_design.md", design_doc(["crates/baseonly/**"]))
            commit_all(repo, "common")

            git(repo, "checkout", "-q", "-b", "feature")
            for idx in range(10):
                write_file(repo, f"crates/many/f{idx}.rs", f"pub const X{idx}: u8 = {idx + 1};\n")
            commit_all(repo, "feature changes")

            git(repo, "checkout", "-q", "main")
            write_file(repo, "crates/baseonly/b.rs", "pub fn b() { /* main moved */ }\n")
            base_tip = commit_all(repo, "main moved forward")

            git(repo, "checkout", "-q", "feature")
            result = run_checker(repo, "--base", base_tip)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertNotIn("docs/design/baseonly/2_design.md", result.stdout)
            many_lines = [
                line for line in result.stdout.splitlines()
                if "docs/design/many/2_design.md" in line
            ]
            self.assertEqual(len(many_lines), 1, result.stdout)
            self.assertIn("(+2 more)", many_lines[0])

    def test_invalid_explicit_base_fails(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "crates/a/lib.rs", "pub fn a() {}\n")
            write_file(repo, "docs/design/a/2_design.md", design_doc(["crates/a/lib.rs"]))
            commit_all(repo, "base")

            bad_flag = run_checker(repo, "--base", "does-not-exist")
            self.assertEqual(bad_flag.returncode, 1, bad_flag.stdout + bad_flag.stderr)
            self.assertIn("cannot resolve --base", bad_flag.stderr)

            bad_env = run_checker(repo, env_extra={"CI_TEST_BASE": "does-not-exist"})
            self.assertEqual(bad_env.returncode, 1, bad_env.stdout + bad_env.stderr)
            self.assertIn("cannot resolve CI_TEST_BASE", bad_env.stderr)

    def test_default_agent_main_without_common_ancestor_reports_overlap_unavailable(self) -> None:
        with self._temp_repo() as directory:
            repo = init_repo(directory)
            write_file(repo, "crates/alpha/src/a.rs", "pub fn a() {}\n")
            write_file(repo, "docs/design/alpha/2_design.md", design_doc(["crates/alpha/**"]))
            write_file(repo, "docs/design/dead/2_design.md", design_doc(["crates/missing/**"]))
            base = commit_all(repo, "base")

            # An unrelated agent-main history: the ref resolves, but it
            # shares no ancestor with HEAD (as in a shallow local clone).
            git(repo, "checkout", "-q", "--orphan", "agent-main")
            git(repo, "rm", "-q", "-rf", ".")
            write_file(repo, "unrelated.txt", "unrelated\n")
            commit_all(repo, "unrelated agent-main")
            git(repo, "checkout", "-q", "main")

            write_file(repo, "crates/alpha/src/a.rs", "pub fn a() { /* changed */ }\n")
            commit_all(repo, "touch alpha")

            # Dead-path diagnostics remain observable in the same run, and
            # the missing history is reported instead of silently
            # omitting every overlap.
            unavailable = run_checker(repo)
            self.assertEqual(unavailable.returncode, 1, unavailable.stdout + unavailable.stderr)
            self.assertIn("overlap coverage unavailable", unavailable.stdout)
            self.assertIn("insufficient history", unavailable.stdout)
            self.assertIn(
                "no common ancestor of refs/heads/agent-main and HEAD",
                unavailable.stdout,
            )
            self.assertIn("dead path 'crates/missing/**'", unavailable.stderr)
            self.assertNotIn("untouched; changed:", unavailable.stdout)

            write_file(
                repo,
                "docs/design/dead/2_design.md",
                design_doc(["crates/alpha/src/a.rs"]),
            )
            commit_all(repo, "fix dead path")

            # With no dead paths the unavailable notice is advisory:
            # the run still reports OK and does not fabricate overlaps.
            advisory = run_checker(repo)
            self.assertEqual(advisory.returncode, 0, advisory.stdout + advisory.stderr)
            self.assertIn("overlap coverage unavailable", advisory.stdout)
            self.assertIn("insufficient history", advisory.stdout)
            self.assertIn("design-doc-paths: OK", advisory.stdout)
            self.assertNotIn("untouched; changed:", advisory.stdout)

            # The successful full-history overlap scan remains observable
            # when an explicit base with a common ancestor is supplied.
            full_history = run_checker(repo, "--base", base)
            self.assertEqual(full_history.returncode, 0, full_history.stdout + full_history.stderr)
            self.assertIn("docs/design/alpha/2_design.md untouched", full_history.stdout)
            self.assertIn("crates/alpha/src/a.rs", full_history.stdout)
            self.assertNotIn("overlap coverage unavailable", full_history.stdout)

            # An absent agent-main still skips overlap discovery silently.
            git(repo, "branch", "-D", "agent-main")
            absent = run_checker(repo)
            self.assertEqual(absent.returncode, 0, absent.stdout + absent.stderr)
            self.assertIn("design-doc-paths: OK", absent.stdout)
            self.assertNotIn("overlap coverage unavailable", absent.stdout)
            self.assertNotIn("untouched; changed:", absent.stdout)


if __name__ == "__main__":
    unittest.main()

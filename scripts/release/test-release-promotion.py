#!/usr/bin/env python3
"""Run the documented release preparation, tag, promotion and hotfix back-port against isolated Git repositories.

The fixture origin takes changes to `main` only through a simulated pull request
merge, as the repository ruleset does, and refuses non-fast-forward updates. Each
test executes the documented shell block from RELEASING.md or the release runbook and checks history and
file contents.
"""

import contextlib
import os
from pathlib import Path
import re
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
import self_test_hang
from guard_scratch import SCRATCH_ROOT
import shlex
import shutil
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[2]
RELEASING = ROOT / "RELEASING.md"
RUNBOOK = ROOT / "docs/runbooks/RB-15-release.md"
ZERO = "0000000000000000000000000000000000000000"
HOTFIX = "hotfix-payload-9f3c1a\n"
DEVELOPMENT = "development-payload\n"
SHELL_FENCE = re.compile(r"^[ \t]*```(sh|bash|shell)\n(.*?)^[ \t]*```[ \t]*$", re.M | re.S)


def hotfix_section(text):
    marker = "## Hotfix flow"
    start = text.find(marker)
    if start < 0:
        raise AssertionError("release document has no hotfix flow section")
    rest = text[start + len(marker):]
    following = re.search(r"(?m)^## ", rest)
    return rest[:following.start()] if following else rest


def section(text, heading, level):
    """Return the body of the Markdown section that starts at `heading`."""
    start = text.find(heading)
    if start < 0:
        raise AssertionError(f"release document has no section {heading!r}")
    rest = text[start + len(heading):]
    following = re.search(rf"(?m)^#{{1,{level}}} ", rest)
    return rest[:following.start()] if following else rest


def command_lines(block):
    lines = []
    for raw in textwrap.dedent(block).splitlines():
        line = raw.strip()
        if line and not line.startswith("#"):
            lines.append(line)
    return lines


def fenced_block(body, marker, label):
    """Return the one shell block in `body` whose command lines contain `marker`."""
    chosen = []
    for match in SHELL_FENCE.finditer(body):
        block = match.group(2)
        if any(marker in line for line in command_lines(block)):
            chosen.append(textwrap.dedent(block).strip() + "\n")
    if len(chosen) != 1:
        raise AssertionError(f"expected one {label} shell block, found {len(chosen)}")
    return chosen[0]


def promotion_script(text, version):
    """Return the 10b gate block with the release version filled in.

    The block is the fenced shell under the promote section that pushes the
    promotion branch. Callers assert repository state, not the block's wording.
    """
    body = section(text, "### 10b. Promote to `main`", 3)
    return fenced_block(body, "refs/heads/promote/", "promotion gate").replace("<X.Y.Z>", version)


def postcheck_script(text, version):
    """Return the 10c check block with the release version filled in."""
    body = section(text, "### 10c. Confirm `main` and `agent-main` agree", 3)
    return fenced_block(body, "origin/main^2", "post-promotion check").replace("<X.Y.Z>", version)


def backport_script(text, slug):
    """Return the hotfix back-port block with the hotfix slug filled in."""
    return fenced_block(
        hotfix_section(text), "git merge --squash origin/main", "hotfix back-port"
    ).replace("<slug>", slug)


def tag_script(text, version, release):
    """Return the runbook's step 7 tag block with the version and landed SHA filled in."""
    start = text.find("7. **Tag the release commit on `agent-main`.**")
    end = text.find("8. **Watch", start)
    if start < 0 or end < 0:
        raise AssertionError("runbook has no step 7 tag section")
    block = fenced_block(text[start:end], "git tag -a", "release tag")
    return block.replace("vX.Y.Z", f"v{version}").replace("<merged-commit-sha>", release).replace("X.Y.Z", version)


def preparation_script(text, version):
    """Return the Step 8 commit-push-open block with its placeholders filled in."""
    body = section(text, "### 8. Commit and open the release PR", 3)
    block = fenced_block(body, 'git switch -c "$release_branch"', "release preparation")
    return (
        block.replace("<agent> <agent-email>", "Release Agent <agent@example.com>")
        .replace("<agent-email>", "agent@example.com")
        .replace("<agent>", "Release Agent")
        .replace("<task-id>", "ORB-0")
        .replace("<one or two sentences>", "Bump the version.")
        .replace("<X.Y.Z>", version)
        .replace("vX.Y.Z", f"v{version}")
    )


def recovery_script(text, version):
    """Return the Step 8 recovery block with the release version filled in."""
    body = section(text, "### 8. Commit and open the release PR", 3)
    block = fenced_block(body, "git ls-remote --heads origin", "release recovery")
    return block.replace("<X.Y.Z>", version).replace("vX.Y.Z", f"v{version}")


def alignment_script(text, version):
    """Return the post-hotfix bookkeeping alignment block for one release."""
    body = section(text, "#### Align bookkeeping, then promote the tag", 4)
    block = fenced_block(body, "refs/heads/align/", "bookkeeping alignment")
    return block.replace("<X.Y.Z>", version)


class GitFixtureCase(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="release-promotion-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        home = self.root / "home"
        home.mkdir()
        global_config = home / "gitconfig"
        global_config.write_text("")
        self.push_log_path = self.root / "push.log"
        self.env = {
            "PATH": os.environ["PATH"],
            "HOME": str(home),
            "TMPDIR": str(self.root),
            "LANG": "C",
            "LC_ALL": "C",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": str(global_config),
            "GIT_CONFIG_COUNT": "6",
            "GIT_CONFIG_KEY_0": "safe.directory",
            "GIT_CONFIG_VALUE_0": "*",
            "GIT_CONFIG_KEY_1": "commit.gpgsign",
            "GIT_CONFIG_VALUE_1": "false",
            "GIT_CONFIG_KEY_2": "tag.gpgsign",
            "GIT_CONFIG_VALUE_2": "false",
            "GIT_CONFIG_KEY_3": "init.defaultBranch",
            "GIT_CONFIG_VALUE_3": "main",
            "GIT_CONFIG_KEY_4": "advice.detachedHead",
            "GIT_CONFIG_VALUE_4": "false",
            "GIT_CONFIG_KEY_5": "protocol.file.allow",
            "GIT_CONFIG_VALUE_5": "always",
            "GIT_AUTHOR_NAME": "Orbit Test",
            "GIT_AUTHOR_EMAIL": "orbit-test@example.com",
            "GIT_COMMITTER_NAME": "Orbit Test",
            "GIT_COMMITTER_EMAIL": "orbit-test@example.com",
            "GIT_MERGE_AUTOEDIT": "no",
            "GIT_EDITOR": "true",
            "GIT_SEQUENCE_EDITOR": "true",
            "GIT_TERMINAL_PROMPT": "0",
            "GIT_CEILING_DIRECTORIES": str(self.root),
        }

    def git(self, repo, *args, check=True):
        result = self_test_hang.run(
            ["git", "-C", str(repo), *args],
            step="git",
            env=self.env,
            text=True,
            capture_output=True,
        )
        if check and result.returncode != 0:
            self.fail(
                f"git -C {repo.name} {shlex.join(args)} -> {result.returncode}\n"
                f"{result.stderr}{result.stdout}"
            )
        return result

    def run_git(self, *args, check=True):
        result = self_test_hang.run(
            ["git", *args],
            step="git",
            cwd=self.root,
            env=self.env,
            text=True,
            capture_output=True,
        )
        if check and result.returncode != 0:
            self.fail(
                f"git {shlex.join(args)} -> {result.returncode}\n{result.stderr}{result.stdout}"
            )
        return result

    def rev(self, repo, ref):
        return self.git(repo, "rev-parse", ref).stdout.strip()

    def show(self, repo, spec):
        return self.git(repo, "show", spec).stdout

    def push_log(self):
        if not self.push_log_path.exists():
            return []
        return self.push_log_path.read_text().splitlines()

    def write_hook(self, origin, refuse_release_creation=False):
        """Log every ref update; refuse non-fast-forward updates and direct updates to main.

        Main accepts updates only while the `allow-main` marker exists, which
        stands for the pull request merge that the release operator performs.
        With `refuse_release_creation`, origin also declines the first publication
        of any `release/*` branch, as a server policy can, leaving no ref behind.
        """
        hook = origin / "hooks" / "pre-receive"
        log = shlex.quote(str(self.push_log_path))
        allow = shlex.quote(str(origin / "allow-main"))
        policy = ""
        if refuse_release_creation:
            policy = (
                "  case \"$ref\" in\n"
                "    refs/heads/release/*)\n"
                f"      if [ \"$old\" = {ZERO} ]; then\n"
                "        echo 'release branch creation declined by policy' >&2\n"
                "        exit 1\n"
                "      fi ;;\n"
                "  esac\n"
            )
        hook.write_text(
            "#!/bin/sh\n"
            "set -eu\n"
            f"log={log}\n"
            f"allow={allow}\n"
            "while read -r old new ref; do\n"
            "  printf '%s %s %s\\n' \"$old\" \"$new\" \"$ref\" >> \"$log\"\n"
            "  if [ \"$ref\" = refs/heads/main ] && [ ! -e \"$allow\" ]; then\n"
            "    echo 'main takes changes only through pull requests' >&2\n"
            "    exit 1\n"
            "  fi\n"
            f"{policy}"
            "done\n"
        )
        hook.chmod(0o755)
        self.git(origin, "config", "receive.denyNonFastForwards", "true")
        self.git(origin, "config", "core.logAllRefUpdates", "true")

    @contextlib.contextmanager
    def main_accepts_pull_requests(self):
        marker = self.origin / "allow-main"
        marker.touch()
        try:
            yield
        finally:
            marker.unlink()

    def commit_file(self, repo, name, content, message):
        (repo / name).write_text(content)
        self.git(repo, "add", "--", name)
        self.git(repo, "commit", "-m", message)

    def describe(self, result):
        return f"returncode {result.returncode}\nstdout:\n{result.stdout}\nstderr:\n{result.stderr}"


class PromotionFixture(GitFixtureCase):
    VERSION = "1.0.0"

    def build(self):
        """Create origin (main=base, agent-main=base), an operator clone and a second clone."""
        self.origin = self.root / "origin.git"
        self.origin.mkdir()
        self.git(self.origin, "init", "--bare", "--initial-branch=main")
        self.write_hook(self.origin)

        seed = self.root / "seed"
        seed.mkdir()
        self.git(seed, "init", "--initial-branch=main")
        self.commit_file(seed, "base.txt", "base\n", "base")
        if getattr(self, "with_notes", False):
            scripts = seed / "scripts/release"
            scripts.mkdir(parents=True)
            shutil.copy2(ROOT / "scripts/release/changelog-release-notes.sh", scripts)
            (seed / "CHANGELOG.md").write_text(f"## {self.VERSION}\nvalid notes\n")
            self.git(seed, "add", "scripts/release/changelog-release-notes.sh", "CHANGELOG.md")
            self.git(seed, "commit", "-m", "release notes and preflight")
        self.base = self.rev(seed, "HEAD")
        self.git(seed, "branch", "agent-main")
        self.git(seed, "remote", "add", "origin", str(self.origin))
        with self.main_accepts_pull_requests():
            self.git(seed, "push", "origin", "main", "agent-main")

        self.operator = self.root / "operator"
        self.run_git("clone", str(self.origin), str(self.operator))
        self.git(self.operator, "checkout", "-b", "agent-main", "--track", "origin/agent-main")
        self.other = self.root / "other"
        self.run_git("clone", str(self.origin), str(self.other))
        self.git(self.other, "checkout", "-b", "agent-main", "--track", "origin/agent-main")

    def pr_branch(self, version=None):
        return f"promote/v{version or self.VERSION}"

    def sync_agent_main(self):
        self.git(self.operator, "fetch", "origin")
        self.git(self.operator, "checkout", "agent-main")
        self.git(self.operator, "merge", "--ff-only", "origin/agent-main")

    def tag_release(self, version=None):
        """Commit a release on agent-main, annotate its tag, and push both."""
        version = version or self.VERSION
        self.sync_agent_main()
        self.commit_file(self.operator, "version.txt", f"{version}\n", f"release {version}")
        self.release = self.rev(self.operator, "HEAD")
        self.git(self.operator, "tag", "-a", f"v{version}", "-m", "release")
        self.assertNotEqual(
            self.rev(self.operator, f"v{version}"), self.release, "tag must be annotated"
        )
        self.git(self.operator, "push", "origin", "agent-main")
        self.git(self.operator, "push", "origin", f"v{version}")
        return self.release

    def land_development_after_tag(self):
        self.git(self.other, "pull", "--ff-only", "origin", "agent-main")
        self.commit_file(self.other, "dev.txt", DEVELOPMENT, "development after tag")
        self.development = self.rev(self.other, "HEAD")
        self.git(self.other, "push", "origin", "agent-main")

    def land_hotfix_pull_request(self, path="hotfix.txt", content=HOTFIX):
        """Merge a hotfix branch cut from main into main with a merge commit."""
        self.hotfixes = getattr(self, "hotfixes", 0) + 1
        branch = f"hotfix/test-{self.hotfixes}"
        self.git(self.other, "fetch", "origin")
        self.git(self.other, "checkout", "-B", "hotfix", "origin/main")
        self.commit_file(self.other, path, content, "hotfix")
        self.git(self.other, "push", "origin", f"HEAD:refs/heads/{branch}")
        self.merge_pull_request(branch)
        return self.rev(self.origin, "main^2")

    def merge_pull_request(self, branch):
        """Merge origin/<branch> into main with a merge commit, as the operator does on GitHub."""
        self.git(self.operator, "fetch", "origin")
        self.git(self.operator, "checkout", "-B", "pull-request", "origin/main")
        self.git(self.operator, "merge", "--no-ff", "--no-edit", f"origin/{branch}")
        with self.main_accepts_pull_requests():
            self.git(self.operator, "push", "origin", "HEAD:refs/heads/main")
        return self.rev(self.origin, "main")

    def promote(self, version=None):
        script = promotion_script(RELEASING.read_text(encoding="utf-8"), version or self.VERSION)
        self.log_before = len(self.push_log())
        # No `-e`: the documented block must stop itself, not rely on the shell.
        return self_test_hang.run(
            ["bash", "-o", "pipefail", "-c", script],
            step="release promotion",
            cwd=self.operator,
            env=self.env,
            text=True,
            capture_output=True,
        )

    def postcheck(self, version=None):
        script = postcheck_script(RELEASING.read_text(encoding="utf-8"), version or self.VERSION)
        return self_test_hang.run(
            ["bash", "-o", "pipefail", "-c", script],
            step="post-promotion check",
            cwd=self.operator,
            env=self.env,
            text=True,
            capture_output=True,
        )

    def backport(self, slug="hotfix-test"):
        script = backport_script(RELEASING.read_text(encoding="utf-8"), slug)
        self.log_before = len(self.push_log())
        return self_test_hang.run(
            ["bash", "-e", "-o", "pipefail", "-c", script],
            step="hotfix back-port",
            cwd=self.operator,
            env=self.env,
            text=True,
            capture_output=True,
        )

    def pushes_since_promote(self, ref):
        """Pushes to `ref` received since the last block started."""
        return [line for line in self.push_log()[self.log_before:] if line.endswith(f" {ref}")]

    def main_updates(self):
        return self.pushes_since_promote("refs/heads/main")

    def is_ancestor(self, ancestor, descendant):
        return self.git(
            self.origin, "merge-base", "--is-ancestor", ancestor, descendant, check=False
        ).returncode == 0

    def ref_exists(self, ref):
        return self.git(
            self.origin, "rev-parse", "--verify", "--quiet", ref, check=False
        ).returncode == 0

    def tree_gate_passes(self, branch):
        """The gate's tree test: merging origin/main into `branch` adds nothing `branch` lacks."""
        merged = self.git(self.operator, "merge-tree", "--write-tree", "origin/main", branch, check=False)
        tree = self.git(self.operator, "rev-parse", f"{branch}^{{tree}}").stdout.strip()
        return merged.returncode == 0 and merged.stdout.splitlines()[:1] == [tree]

    def assert_refused(self, result, branch, main_sha):
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.rev(self.origin, "main"), main_sha, "remote main must not move")
        self.assertEqual(self.main_updates(), [], "promotion must not push to main")
        self.assertFalse(self.ref_exists(f"refs/heads/{branch}"), f"promotion must not push {branch}")


# `gh` stub. `pr list` prints 1 when a pull request exists, else 0. `pr create` opens
# one unless GH_STUB_MODE is `fail` (refuses, opens nothing) or `created-then-fail`
# (opens it but exits nonzero, as a lost response would).
GH_STUB = """#!/bin/sh
printf '%s\\n' "$*" >> "$GH_STUB_LOG"
case "$2" in
  list) if [ -e "$GH_STUB_PR" ]; then echo 1; else echo 0; fi ;;
  create)
    case "$GH_STUB_MODE" in
      fail) exit 1 ;;
      created-then-fail) : > "$GH_STUB_PR"; exit 1 ;;
    esac
    : > "$GH_STUB_PR" ;;
esac
"""


class ReleasePreparationTests(PromotionFixture):
    """Step 8: commit the bump on a release branch, push it, open the PR, recover after a failure."""

    def setUp(self):
        super().setUp()
        self.build()
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        self.gh_log = self.root / "gh.log"
        stub = bin_dir / "gh"
        stub.write_text(GH_STUB)
        stub.chmod(0o755)
        self.env["PATH"] = f"{bin_dir}{os.pathsep}{self.env['PATH']}"
        self.env["GH_STUB_LOG"] = str(self.gh_log)
        self.env["GH_STUB_PR"] = str(self.root / "pull-request-exists")
        self.env["GH_STUB_MODE"] = "ok"
        self.branch = f"release/v{self.VERSION}"
        # An unrelated local commit that the old block pushed as the release branch.
        self.commit_file(self.operator, "unrelated.txt", "local\n", "unrelated local commit")
        self.unrelated = self.rev(self.operator, "HEAD")

    def stage_bump(self):
        (self.operator / "version.txt").write_text(f"{self.VERSION}\n")
        self.git(self.operator, "add", "--", "version.txt")

    def prepare(self):
        script = preparation_script(RELEASING.read_text(encoding="utf-8"), self.VERSION)
        self.log_before = len(self.push_log())
        # No `-e`: the documented block must stop itself, not rely on the shell.
        return self_test_hang.run(
            ["bash", "-o", "pipefail", "-c", script],
            step="release preparation",
            cwd=self.operator,
            env=self.env,
            text=True,
            capture_output=True,
        )

    def recover(self):
        script = recovery_script(RELEASING.read_text(encoding="utf-8"), self.VERSION)
        self.log_before = len(self.push_log())
        # Ordinary POSIX shell: no `-e` or pipefail to hide a broken chain.
        return self_test_hang.run(
            ["sh", "-c", script],
            step="release recovery",
            cwd=self.operator,
            env=self.env,
            text=True,
            capture_output=True,
        )

    def gh_calls(self):
        return self.gh_log.read_text().splitlines() if self.gh_log.exists() else []

    def pr_creates(self):
        return [call for call in self.gh_calls() if call.startswith("pr create")]

    def upstream(self, branch):
        result = self.git(self.operator, "rev-parse", "--abbrev-ref", f"{branch}@{{upstream}}", check=False)
        return result.stdout.strip() if result.returncode == 0 else None

    def assert_agent_main_tracks_integration(self):
        self.assertEqual(self.upstream("agent-main"), "origin/agent-main")

    def test_pushes_the_release_branch_and_opens_its_pull_request(self):
        self.stage_bump()

        result = self.prepare()

        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.git(self.operator, "branch", "--show-current").stdout.strip(), self.branch)
        pushed = self.rev(self.origin, f"refs/heads/{self.branch}")
        self.assertEqual(pushed, self.rev(self.operator, "HEAD"))
        self.assertEqual(self.git(self.operator, "log", "-1", "--format=%s", pushed).stdout.strip(),
                         f"chore: prepare v{self.VERSION} release [ORB-0]")
        self.assertEqual(self.show(self.operator, f"{pushed}:version.txt"), f"{self.VERSION}\n")
        self.assertEqual(len(self.pushes_since_promote(f"refs/heads/{self.branch}")), 1)
        self.assertEqual(self.gh_calls(), [f"pr create --base agent-main --head {self.branch}"])
        self.assertEqual(self.upstream(self.branch), f"origin/{self.branch}")
        self.assert_agent_main_tracks_integration()
        self.assertEqual(self.rev(self.operator, "agent-main"), self.unrelated)

    def test_failed_commit_pushes_nothing_and_opens_no_pull_request(self):
        # Empty index: `git commit` has nothing to commit and fails.
        result = self.prepare()

        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.pushes_since_promote(f"refs/heads/{self.branch}"), [])
        self.assertFalse(self.ref_exists(f"refs/heads/{self.branch}"), "release branch must not be pushed")
        self.assertEqual(self.gh_calls(), [])
        self.assert_agent_main_tracks_integration()

    def documented_remote_heads(self, version=None):
        """Run Step 8's remote-branch check as RELEASING.md writes it; return its output."""
        version = version or self.VERSION
        text = section(RELEASING.read_text(encoding="utf-8"), "### 8. Commit and open the release PR", 3)
        command = "git ls-remote --heads origin refs/heads/release/vX.Y.Z"
        self.assertIn(command, text, "Step 8 must document the remote-branch check")
        args = command.replace("vX.Y.Z", f"v{version}").split()
        # `check=True`: a failed command is no answer, so the helper fails the test.
        return self.git(self.operator, *args[1:]).stdout

    def test_collision_rejection_opens_no_pull_request(self):
        self.stage_bump()
        # A same-named branch already on origin with other history: the push is not a fast-forward.
        self.git(self.other, "checkout", "-b", "stale", "origin/main")
        self.commit_file(self.other, "stale.txt", "stale\n", "stale release branch")
        stale = self.rev(self.other, "HEAD")
        self.git(self.other, "push", "origin", f"HEAD:refs/heads/{self.branch}")

        result = self.prepare()

        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertTrue(
            "(fetch first)" in result.stderr or "(non-fast-forward)" in result.stderr,
            self.describe(result),
        )
        self.assertEqual(self.rev(self.origin, f"refs/heads/{self.branch}"), stale)
        self.assertEqual(self.documented_remote_heads().split()[0], stale, "the documented check must name the collision")
        self.assertEqual(self.gh_calls(), [])
        self.assert_agent_main_tracks_integration()

    def test_refused_first_publication_leaves_no_branch_and_opens_no_pull_request(self):
        self.stage_bump()
        self.write_hook(self.origin, refuse_release_creation=True)

        result = self.prepare()

        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertIn("pre-receive hook declined", result.stderr, self.describe(result))
        self.assertEqual(len(self.pushes_since_promote(f"refs/heads/{self.branch}")), 1, "the attempt must reach origin")
        self.assertFalse(self.ref_exists(f"refs/heads/{self.branch}"), "a policy refusal must leave the branch absent")
        self.assertEqual(self.documented_remote_heads(), "", "the documented check must report the branch absent")
        self.assertEqual(self.gh_calls(), [])
        self.assert_agent_main_tracks_integration()

    def test_recovery_after_lifted_refusal_publishes_the_same_commit(self):
        self.stage_bump()
        self.write_hook(self.origin, refuse_release_creation=True)
        refused = self.prepare()
        self.assertNotEqual(refused.returncode, 0, self.describe(refused))
        commit = self.rev(self.operator, "HEAD")
        self.write_hook(self.origin)

        recovered = self.recover()

        self.assertEqual(recovered.returncode, 0, self.describe(recovered))
        self.assertEqual(self.rev(self.operator, "HEAD"), commit, "recovery must reuse the commit")
        self.assertEqual(self.rev(self.origin, f"refs/heads/{self.branch}"), commit)
        self.assertEqual(self.pr_creates(), [f"pr create --base agent-main --head {self.branch}"])
        self.assertEqual(self.upstream(self.branch), f"origin/{self.branch}")

    def test_recovery_after_failed_push_publishes_the_same_commit(self):
        self.stage_bump()
        # The push cannot reach origin, but the commit before it succeeds.
        self.git(self.operator, "config", "remote.origin.pushurl", str(self.root / "unreachable.git"))
        result = self.prepare()
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        commit = self.rev(self.operator, "HEAD")
        self.assertFalse(self.ref_exists(f"refs/heads/{self.branch}"))
        self.assertEqual(self.gh_calls(), [])
        self.git(self.operator, "config", "--unset", "remote.origin.pushurl")

        recovered = self.recover()

        self.assertEqual(recovered.returncode, 0, self.describe(recovered))
        self.assertEqual(self.rev(self.operator, "HEAD"), commit, "recovery must reuse the commit")
        self.assertEqual(self.rev(self.operator, "HEAD^"), self.unrelated)
        self.assertEqual(self.rev(self.origin, f"refs/heads/{self.branch}"), commit)
        self.assertEqual(len(self.pushes_since_promote(f"refs/heads/{self.branch}")), 1)
        self.assertEqual(self.upstream(self.branch), f"origin/{self.branch}")
        self.assertEqual(self.pr_creates(), [f"pr create --base agent-main --head {self.branch}"])
        self.assert_agent_main_tracks_integration()

    def test_recovery_stops_when_remote_lookup_fails(self):
        self.stage_bump()
        self.git(self.operator, "config", "remote.origin.pushurl", str(self.root / "unreachable.git"))
        result = self.prepare()
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.git(self.operator, "config", "--unset", "remote.origin.pushurl")
        git_log = self.root / "git-stub.log"
        real_git = shutil.which("git", path=self.env["PATH"])
        self.assertIsNotNone(real_git)
        stub = self.root / "bin" / "git"
        stub.write_text(
            "#!/bin/sh\n"
            f"printf '%s\\n' \"$*\" >> {shlex.quote(str(git_log))}\n"
            "if [ \"$1\" = ls-remote ]; then exit 17; fi\n"
            f"exec {shlex.quote(real_git)} \"$@\"\n"
        )
        stub.chmod(0o755)

        recovered = self.recover()

        self.assertEqual(recovered.returncode, 17, self.describe(recovered))
        calls = git_log.read_text().splitlines()
        self.assertTrue(any(call.startswith("ls-remote ") for call in calls))
        self.assertFalse(any(call.startswith("push ") for call in calls))
        self.assertEqual(self.gh_calls(), [])
        self.assertFalse(self.ref_exists(f"refs/heads/{self.branch}"))

    def test_recovery_after_failed_pull_request_opens_it_without_a_new_push(self):
        self.stage_bump()
        self.env["GH_STUB_MODE"] = "fail"
        result = self.prepare()
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        commit = self.rev(self.operator, "HEAD")
        self.assertEqual(self.rev(self.origin, f"refs/heads/{self.branch}"), commit)
        self.env["GH_STUB_MODE"] = "ok"

        recovered = self.recover()

        self.assertEqual(recovered.returncode, 0, self.describe(recovered))
        self.assertEqual(self.rev(self.operator, "HEAD"), commit, "recovery must reuse the commit")
        self.assertEqual(self.pushes_since_promote(f"refs/heads/{self.branch}"), [], "origin already has the commit")
        self.assertEqual(self.pr_creates(), [f"pr create --base agent-main --head {self.branch}"] * 2)

    def test_recovery_recognizes_a_pull_request_whose_creation_reported_failure(self):
        self.stage_bump()
        self.env["GH_STUB_MODE"] = "created-then-fail"
        result = self.prepare()
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        commit = self.rev(self.operator, "HEAD")
        self.env["GH_STUB_MODE"] = "ok"

        recovered = self.recover()

        self.assertEqual(recovered.returncode, 0, self.describe(recovered))
        self.assertEqual(self.rev(self.operator, "HEAD"), commit, "recovery must reuse the commit")
        self.assertEqual(self.pushes_since_promote(f"refs/heads/{self.branch}"), [])
        self.assertEqual(len(self.pr_creates()), 1, "the existing pull request must not be opened again")

    def test_recovery_stops_when_origin_holds_other_history(self):
        self.stage_bump()
        self.git(self.other, "checkout", "-b", "stale", "origin/main")
        self.commit_file(self.other, "stale.txt", "stale\n", "stale release branch")
        stale = self.rev(self.other, "HEAD")
        self.git(self.other, "push", "origin", f"HEAD:refs/heads/{self.branch}")
        result = self.prepare()
        self.assertNotEqual(result.returncode, 0, self.describe(result))

        recovered = self.recover()

        self.assertNotEqual(recovered.returncode, 0, self.describe(recovered))
        self.assertEqual(self.rev(self.origin, f"refs/heads/{self.branch}"), stale, "recovery must not force-push")
        self.assertEqual(self.gh_calls(), [])

    def test_recovery_refuses_when_no_release_commit_exists(self):
        # Empty index: the commit fails, so there is no release commit to recover.
        result = self.prepare()
        self.assertNotEqual(result.returncode, 0, self.describe(result))

        recovered = self.recover()

        self.assertNotEqual(recovered.returncode, 0, self.describe(recovered))
        self.assertFalse(self.ref_exists(f"refs/heads/{self.branch}"), "recovery must not push without the release commit")
        self.assertEqual(self.gh_calls(), [])


class ReleaseTagTests(PromotionFixture):
    with_notes = True

    def land_squash_release(self):
        """Squash-merge a release branch into agent-main, leave the operator on the PR head.

        Another pull request lands afterwards, so neither the operator's `HEAD` nor
        its local `agent-main` is the landed release commit.
        """
        self.build()
        self.git(self.operator, "checkout", "-b", "release/prepare")
        self.commit_file(self.operator, "version.txt", f"{self.VERSION}\n", "bump")
        self.pr_head = self.rev(self.operator, "HEAD")
        self.git(self.operator, "push", "origin", "release/prepare")

        self.git(self.other, "fetch", "origin")
        self.git(self.other, "checkout", "agent-main")
        self.git(self.other, "merge", "--squash", "origin/release/prepare")
        self.git(self.other, "commit", "-m", "chore: prepare release (#1)")
        self.landed = self.rev(self.other, "HEAD")
        self.git(self.other, "push", "origin", "agent-main")
        self.commit_file(self.other, "later.txt", DEVELOPMENT, "later pull request")
        self.git(self.other, "push", "origin", "agent-main")
        self.assertNotEqual(self.landed, self.pr_head)

    def tag(self, release):
        script = tag_script(RUNBOOK.read_text(encoding="utf-8"), self.VERSION, release)
        self.log_before = len(self.push_log())
        return self_test_hang.run(
            ["bash", "-o", "pipefail", "-c", script],
            step="release tag",
            cwd=self.operator,
            env=self.env,
            text=True,
            capture_output=True,
        )

    def test_tags_the_landed_squash_commit_not_local_head(self):
        self.land_squash_release()
        head = self.rev(self.operator, "HEAD")
        self.assertEqual(head, self.pr_head)

        result = self.tag(self.landed)

        self.assertEqual(result.returncode, 0, self.describe(result))
        tag = f"v{self.VERSION}"
        self.assertEqual(self.git(self.operator, "cat-file", "-t", tag).stdout.strip(), "tag")
        self.assertEqual(self.rev(self.operator, f"{tag}^{{commit}}"), self.landed)
        self.assertEqual(self.rev(self.origin, f"{tag}^{{commit}}"), self.landed)
        self.assertEqual(self.rev(self.operator, "HEAD"), head, "tagging must not move HEAD")
        self.assertTrue(self.is_ancestor(tag, "agent-main"), "tag must be on agent-main")

    def test_runbook_refuses_invalid_selected_notes_before_tagging(self):
        self.land_squash_release()
        self.commit_file(self.other, "CHANGELOG.md", f"## {self.VERSION}\n" + "x" * 124999 + "\n", "oversized notes")
        self.git(self.other, "push", "origin", "agent-main")
        result = self.tag(self.rev(self.other, "HEAD"))
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.git(self.operator, "tag", "--list").stdout, "")
        self.assertFalse(self.ref_exists(f"refs/tags/v{self.VERSION}"))

    def test_stops_before_pushing_a_tag_outside_agent_main(self):
        self.land_squash_release()

        result = self.tag(self.pr_head)

        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.pushes_since_promote(f"refs/tags/v{self.VERSION}"), [])
        self.assertFalse(self.ref_exists(f"refs/tags/v{self.VERSION}"), "tag must not be pushed")
        self.assertEqual(self.git(self.operator, "tag", "--list").stdout, "", "no local tag either")


class RunbookTagEvidenceTests(unittest.TestCase):
    def test_tag_step_requires_exact_sha_test_check_and_full_ci_evidence_and_full_dispatch_recovery(self):
        text = RUNBOOK.read_text(encoding="utf-8")
        start = text.find("7. **Tag the release commit on `agent-main`.**")
        end = text.find("\n8. **Watch", start)
        self.assertGreaterEqual(start, 0, "runbook has no release tag step")
        self.assertGreater(end, start, "runbook tag step has no following step")
        tag_step = text[start:end]

        for required in (
            "explicit evidence that every job whose name starts with `Test` concluded `success` on that exact merged `release` SHA",
            "`Check / Clippy / Test` concluded `success` on that exact merged `release` SHA",
            "the overall CI workflow run's `conclusion` is `success` on that same SHA",
            "formatting, production Clippy, documentation and the supply-chain gate",
            "awaits `CI guardrails` and `CI QA guardrails`",
            "A green push run or required-check summary alone is insufficient",
            "[RELEASING.md §9b](../../RELEASING.md#9b-confirm-the-test-jobs-ran-on-the-release-commit)",
            "If the push run is missing, or any Test job does not conclude `success`, or `Check / Clippy / Test` does not conclude `success`, or the overall CI run's `conclusion` is not `success`",
            "[full CI dispatch and verification procedure](../development/hosted-ci.md#get-a-completed-result-for-a-chosen-agent-main-sha)",
            "for that exact SHA",
            "the manual `workflow_dispatch` fallback",
            "wait for the full CI run to conclude `success`, including `Check / Clippy / Test` concluding `success` and every Test job concluding `success`, before tagging",
        ):
            with self.subTest(required=required):
                self.assertIn(required, tag_step)


class ChecklistTagTests(PromotionFixture):
    with_notes = True

    def setUp(self):
        super().setUp()
        self.build()
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        stub = bin_dir / "gh"
        stub.write_text('#!/bin/sh\nprintf "%s\\n" "$MERGED_SHA"\n')
        stub.chmod(0o755)
        self.env["PATH"] = f"{bin_dir}{os.pathsep}{self.env['PATH']}"

    def tag_checklist(self, release, hotfix):
        text = RELEASING.read_text(encoding="utf-8")
        body = hotfix_section(text) if hotfix else section(text, "### 10. Tag and publish", 3)
        script = fenced_block(body, "git tag -a", "checklist tag").replace("<X.Y.Z>", self.VERSION)
        self.env["MERGED_SHA"] = release
        self.log_before = len(self.push_log())
        return self_test_hang.run(
            ["bash", "-o", "pipefail", "-c", script],
            step="checklist tag", cwd=self.operator, env=self.env, text=True, capture_output=True,
        )

    def assert_tagged(self, release):
        tag = f"v{self.VERSION}"
        self.assertEqual(self.git(self.operator, "cat-file", "-t", tag).stdout.strip(), "tag")
        self.assertEqual(self.rev(self.origin, f"{tag}^{{commit}}"), release)

    def assert_no_tag(self):
        tag = f"v{self.VERSION}"
        self.assertEqual(self.pushes_since_promote(f"refs/tags/{tag}"), [])
        self.assertFalse(self.ref_exists(f"refs/tags/{tag}"))
        self.assertEqual(self.git(self.operator, "tag", "--list").stdout, "")

    def test_selected_commit_notes_gate_all_tag_recipes(self):
        for hotfix in (False, True):
            for body in ("", "  \n", "x" * 124999 + "\n"):
                with self.subTest(hotfix=hotfix, length=len(body)):
                    self.git(self.operator, "restore", "CHANGELOG.md")
                    self.git(self.operator, "checkout", "-B", "candidate", "origin/main" if hotfix else "origin/agent-main")
                    self.commit_file(self.operator, "CHANGELOG.md", f"## {self.VERSION}\n{body}", "invalid notes")
                    if hotfix:
                        with self.main_accepts_pull_requests():
                            self.git(self.operator, "push", "origin", "HEAD:main")
                    else:
                        self.git(self.operator, "push", "origin", "HEAD:agent-main")
                    release = self.rev(self.operator, "HEAD")
                    (self.operator / "CHANGELOG.md").write_text(f"## {self.VERSION}\nvalid worktree notes\n")
                    result = self.tag_checklist(release, hotfix)
                    self.assertNotEqual(result.returncode, 0, self.describe(result))
                    self.assert_no_tag()

    def test_release_pr_check_reads_candidate_commit(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        block = workflow.split("      - &release-notes-preflight\n", 1)[1].split("\n      - ", 1)[0]
        script = textwrap.dedent(block.split("        run: |\n", 1)[1])
        self.env["RELEASE_BRANCH"] = f"release/v{self.VERSION}"
        for body, expected in (("valid\n", 0), ("  \n", 1), ("x" * 124999 + "\n", 1)):
            with self.subTest(length=len(body)):
                self.commit_file(self.operator, "CHANGELOG.md", f"## {self.VERSION}\n{body}", "candidate notes")
                (self.operator / "CHANGELOG.md").write_text(f"## {self.VERSION}\nvalid worktree notes\n")
                result = self_test_hang.run(["bash", "-c", script], step="release PR notes", cwd=self.operator,
                                            env=self.env, text=True, capture_output=True)
                self.assertEqual(result.returncode, expected, self.describe(result))

    def test_boundary_below_limit_tags_successfully(self):
        self.commit_file(self.operator, "CHANGELOG.md", f"## {self.VERSION}\n" + "x" * 124998 + "\n", "large valid notes")
        release = self.rev(self.operator, "HEAD")
        self.git(self.operator, "push", "origin", "agent-main")
        result = self.tag_checklist(release, hotfix=False)
        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assert_tagged(release)

    def test_hotfix_preparation_opens_pr_against_main(self):
        self.git(self.operator, "checkout", "-B", "main", "origin/main")
        (self.operator / "version.txt").write_text(f"{self.VERSION}\n")
        self.git(self.operator, "add", "version.txt")
        gh_log = self.root / "gh.log"
        stub = self.root / "bin" / "gh"
        stub.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$*\" > {shlex.quote(str(gh_log))}\n")
        text = RELEASING.read_text(encoding="utf-8")
        script = fenced_block(hotfix_section(text), "gh pr create --base main", "hotfix preparation")
        script = (script.replace("<agent> <agent-email>", "Release Agent <agent@example.com>")
                  .replace("<agent-email>", "agent@example.com").replace("<agent>", "Release Agent")
                  .replace("<task-id>", "ORB-0").replace("<X.Y.Z>", self.VERSION)
                  .replace("vX.Y.Z", f"v{self.VERSION}"))
        result = self_test_hang.run(
            ["bash", "-o", "pipefail", "-c", script],
            step="hotfix preparation", cwd=self.operator, env=self.env, text=True, capture_output=True,
        )
        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(gh_log.read_text().strip(), f"pr create --base main --head release/v{self.VERSION}")
        self.assertEqual(self.rev(self.origin, f"release/v{self.VERSION}"), self.rev(self.operator, "HEAD"))
        self.assertEqual(self.rev(self.origin, "main"), self.base)

    def test_hotfix_tags_main_only_merged_sha(self):
        self.land_hotfix_pull_request(path="version.txt", content=f"{self.VERSION}\n")
        release = self.rev(self.origin, "main")
        self.assertFalse(self.is_ancestor(release, "agent-main"))
        result = self.tag_checklist(release, hotfix=True)
        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assert_tagged(release)

    def test_hotfix_preflight_uses_agent_main_when_released_main_lacks_checker(self):
        self.git(self.operator, "checkout", "-B", "old-main", "origin/main")
        self.git(self.operator, "rm", "scripts/release/changelog-release-notes.sh")
        self.git(self.operator, "commit", "-m", "released main without checker")
        with self.main_accepts_pull_requests():
            self.git(self.operator, "push", "origin", "HEAD:main")

        for body in ("  \n", "x" * 124999 + "\n", "valid committed notes\n"):
            with self.subTest(length=len(body)):
                self.git(self.operator, "restore", "CHANGELOG.md")
                self.land_hotfix_pull_request(path="CHANGELOG.md", content=f"## {self.VERSION}\n{body}")
                release = self.rev(self.origin, "main")
                self.git(self.operator, "checkout", "-B", "candidate", "origin/main")
                self.assertFalse((self.operator / "scripts/release/changelog-release-notes.sh").exists())
                (self.operator / "CHANGELOG.md").write_text(f"## {self.VERSION}\nvalid worktree notes\n")
                result = self.tag_checklist(release, hotfix=True)
                if body.startswith("valid"):
                    self.assertEqual(result.returncode, 0, self.describe(result))
                    self.assert_tagged(release)
                else:
                    self.assertNotEqual(result.returncode, 0, self.describe(result))
                    self.assertIn("CHANGELOG", result.stderr)
                    self.assert_no_tag()

    def test_hotfix_rejects_sha_outside_main_before_tagging(self):
        self.commit_file(self.operator, "dev.txt", DEVELOPMENT, "development")
        outside = self.rev(self.operator, "HEAD")
        self.git(self.operator, "push", "origin", "agent-main")
        result = self.tag_checklist(outside, hotfix=True)
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assert_no_tag()

    def test_normal_checklist_rejects_main_only_sha(self):
        self.land_hotfix_pull_request()
        result = self.tag_checklist(self.rev(self.origin, "main"), hotfix=False)
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assert_no_tag()

    def test_normal_checklist_tags_integration_sha(self):
        self.commit_file(self.operator, "version.txt", f"{self.VERSION}\n", "release")
        release = self.rev(self.operator, "HEAD")
        self.git(self.operator, "push", "origin", "agent-main")
        result = self.tag_checklist(release, hotfix=False)
        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assert_tagged(release)


class ReleasePromotionTests(PromotionFixture):
    def test_later_development_commit_is_not_promoted(self):
        self.build()
        self.tag_release()
        self.land_development_after_tag()

        result = self.promote()
        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.rev(self.origin, self.pr_branch()), self.release)
        self.assertFalse(self.is_ancestor(self.development, self.pr_branch()), "later development was promoted")
        self.assertEqual(self.main_updates(), [], "the gate must not push main")
        self.assertEqual(self.rev(self.origin, "main"), self.base)

        self.merge_pull_request(self.pr_branch())
        check = self.postcheck()
        self.assertEqual(check.returncode, 0, self.describe(check))
        self.assertIn(f"promoted {self.release}", check.stdout)
        self.assertEqual(self.rev(self.origin, "main^2"), self.release)
        self.assertEqual(self.show(self.origin, "main:version.txt"), f"{self.VERSION}\n")
        self.assertTrue(self.is_ancestor(f"v{self.VERSION}", "main"), "tag must stay reachable from main")
        self.assertFalse(self.is_ancestor(self.development, "main"), "later development reached main")
        self.assertEqual(self.rev(self.origin, "agent-main"), self.development)
        self.assertEqual(self.rev(self.origin, f"v{self.VERSION}^{{commit}}"), self.release)

    def test_promotion_without_later_commits_passes_the_check(self):
        self.build()
        self.tag_release()

        result = self.promote()
        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.rev(self.origin, self.pr_branch()), self.release)
        self.assertEqual(
            self.push_log()[self.log_before:],
            [f"{ZERO} {self.release} refs/heads/{self.pr_branch()}"],
        )
        self.merge_pull_request(self.pr_branch())
        check = self.postcheck()
        self.assertEqual(check.returncode, 0, self.describe(check))
        self.assertEqual(self.rev(self.origin, "main^2"), self.release)

    def test_modify_delete_conflict_with_equal_tree_refuses_promotion(self):
        self.build()
        self.commit_file(self.operator, "base.txt", "release edit\n", "edit on agent-main")
        self.tag_release()
        self.git(self.other, "checkout", "-B", "hotfix", "origin/main")
        self.git(self.other, "rm", "base.txt")
        self.git(self.other, "commit", "-m", "delete on main")
        self.git(self.other, "push", "origin", "HEAD:refs/heads/hotfix/delete")
        self.merge_pull_request("hotfix/delete")
        main_before = self.rev(self.origin, "main")
        self.git(self.operator, "fetch", "origin")
        merged = self.git(self.operator, "merge-tree", "--write-tree", "origin/main", self.release, check=False)
        self.assertNotEqual(merged.returncode, 0, self.describe(merged))
        self.assertIn("CONFLICT (modify/delete)", merged.stdout)
        self.assertEqual(merged.stdout.splitlines()[0], self.rev(self.operator, f"{self.release}^{{tree}}"))

        result = self.promote()

        self.assert_refused(result, self.pr_branch(), main_before)
        self.assertEqual(self.push_log()[self.log_before:], [], "conflict must not push any ref")

    def test_divergent_main_hotfix_refuses_promotion(self):
        self.build()
        self.tag_release()
        self.land_development_after_tag()
        hotfix = self.land_hotfix_pull_request()
        main_before = self.rev(self.origin, "main")

        result = self.promote()

        self.assert_refused(result, self.pr_branch(), main_before)
        self.assertEqual(self.show(self.origin, "main:hotfix.txt"), HOTFIX)
        self.assertTrue(self.is_ancestor(hotfix, "main"))

    def test_release_missing_from_agent_main_is_not_promoted(self):
        self.build()
        # The tagged commit exists on origin only through the tag.
        self.commit_file(self.operator, "version.txt", f"{self.VERSION}\n", "release")
        self.git(self.operator, "tag", "-a", f"v{self.VERSION}", "-m", "release")
        self.git(self.operator, "push", "origin", f"v{self.VERSION}")
        self.assertFalse(self.is_ancestor(self.rev(self.operator, "HEAD"), "agent-main"))

        result = self.promote()

        self.assert_refused(result, self.pr_branch(), self.base)

    def test_missing_tag_is_not_promoted(self):
        self.build()
        self.tag_release()
        self.git(self.operator, "tag", "-d", f"v{self.VERSION}")
        self.git(self.origin, "tag", "-d", f"v{self.VERSION}")

        result = self.promote()

        self.assert_refused(result, self.pr_branch(), self.base)

    def test_postcheck_refuses_main_with_a_commit_the_release_lacks(self):
        self.build()
        self.tag_release()
        self.assertEqual(self.promote().returncode, 0)
        self.merge_pull_request(self.pr_branch())
        self.land_hotfix_pull_request()

        check = self.postcheck()

        self.assertNotEqual(check.returncode, 0, self.describe(check))
        self.assertNotIn("promoted ", check.stdout)


class StandardHotfixTests(PromotionFixture):
    def test_cherry_pick_and_bookkeeping_backport(self):
        self.build()
        self.commit_file(self.operator, "hotfix.txt", HOTFIX, "fix on agent-main")
        fix = self.rev(self.operator, "HEAD")
        self.git(self.operator, "push", "origin", "agent-main")
        self.commit_file(self.operator, "dev.txt", DEVELOPMENT, "later development")
        self.git(self.operator, "push", "origin", "agent-main")

        body = hotfix_section(RELEASING.read_text(encoding="utf-8"))
        script = fenced_block(body, "git cherry-pick <fix-commit>", "hotfix cherry-pick")
        script = script.replace("<slug>", "standard").replace("<fix-commit>", fix)
        result = self_test_hang.run(
            ["bash", "-o", "pipefail", "-c", script], step="hotfix cherry-pick",
            cwd=self.operator, env=self.env, text=True, capture_output=True,
        )
        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.rev(self.operator, "HEAD^"), self.base)
        self.assertEqual(self.show(self.operator, "HEAD:hotfix.txt"), HOTFIX)
        self.git(self.operator, "push", "origin", "hotfix/standard")
        self.merge_pull_request("hotfix/standard")
        self.assertFalse(self.is_ancestor(self.rev(self.origin, "agent-main"), "main"))

        self.git(self.operator, "checkout", "-b", "release/bookkeeping", "origin/main")
        (self.operator / "version.txt").write_text("1.0.1\n")
        (self.operator / "CHANGELOG.md").write_text("patch notes\n")
        self.git(self.operator, "add", "version.txt", "CHANGELOG.md")
        self.git(self.operator, "commit", "-m", "release bookkeeping")
        bookkeeping = self.rev(self.operator, "HEAD")
        self.git(self.operator, "push", "origin", "release/bookkeeping")
        self.merge_pull_request("release/bookkeeping")

        script = fenced_block(body, "git cherry-pick <bookkeeping-commit>", "bookkeeping back-port")
        script = script.replace("<slug>", "standard").replace("<bookkeeping-commit>", bookkeeping)
        result = self_test_hang.run(
            ["bash", "-o", "pipefail", "-c", script], step="bookkeeping back-port",
            cwd=self.operator, env=self.env, text=True, capture_output=True,
        )
        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.git(self.origin, "diff", "--name-only", "agent-main", "backport/standard").stdout.splitlines(),
                         ["CHANGELOG.md", "version.txt"])
        self.assertEqual(self.show(self.origin, "backport/standard:hotfix.txt"), HOTFIX)
        self.assertEqual(self.show(self.origin, "backport/standard:dev.txt"), DEVELOPMENT)
        self.git(self.operator, "push", "origin", "backport/standard:refs/heads/agent-main")
        self.git(self.operator, "fetch", "origin")
        self.assertTrue(self.tree_gate_passes("origin/agent-main"))


class HotfixBackportTests(PromotionFixture):
    def test_backport_fetches_remote_main_and_lands_on_agent_main(self):
        self.build()
        self.tag_release()
        self.land_development_after_tag()
        hotfix = self.land_hotfix_pull_request()
        self.git(self.operator, "fetch", "origin")
        self.assertFalse(self.tree_gate_passes("origin/agent-main"), "gate must refuse before the back-port")
        # A stale remote-tracking main, as a clone from before the hotfix would have.
        self.git(self.operator, "update-ref", "refs/remotes/origin/main", self.base)

        result = self.backport()

        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.show(self.origin, "backport/hotfix-test:hotfix.txt"), HOTFIX)
        self.assertEqual(self.show(self.origin, "backport/hotfix-test:dev.txt"), DEVELOPMENT)
        self.assertEqual(self.main_updates(), [], "the back-port must not push main")
        self.assertEqual(self.pushes_since_promote("refs/heads/agent-main"), [], "the back-port must not push agent-main")
        self.assertTrue(self.is_ancestor(hotfix, "main"))

        # Landing the back-port as a PR merge is a fast-forward of agent-main.
        self.git(self.operator, "push", "origin", "backport/hotfix-test:refs/heads/agent-main")
        self.git(self.operator, "fetch", "origin")
        self.assertEqual(self.show(self.origin, "agent-main:hotfix.txt"), HOTFIX)
        self.assertTrue(self.tree_gate_passes("origin/agent-main"), "gate must pass once the back-port lands")

    def test_next_promotion_after_backport_passes_gate_and_check(self):
        self.build()
        self.tag_release("1.0.0")
        self.assertEqual(self.promote("1.0.0").returncode, 0)
        self.merge_pull_request(self.pr_branch("1.0.0"))
        hotfix = self.land_hotfix_pull_request()
        self.assertEqual(self.backport().returncode, 0)
        self.git(self.operator, "push", "origin", "backport/hotfix-test:refs/heads/agent-main")

        release = self.tag_release("1.0.1")
        result = self.promote("1.0.1")
        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.rev(self.origin, self.pr_branch("1.0.1")), release)
        self.merge_pull_request(self.pr_branch("1.0.1"))
        check = self.postcheck("1.0.1")
        self.assertEqual(check.returncode, 0, self.describe(check))
        self.assertIn(f"promoted {release}", check.stdout)
        self.assertEqual(self.show(self.origin, "main:hotfix.txt"), HOTFIX)
        self.assertTrue(self.is_ancestor(hotfix, "main"))
        self.assertEqual(self.show(self.origin, "main:version.txt"), "1.0.1\n")

    def test_hotfix_version_bump_conflicting_with_next_release_stops_promotion(self):
        self.build()
        self.tag_release("1.0.0")
        self.assertEqual(self.promote("1.0.0").returncode, 0)
        self.merge_pull_request(self.pr_branch("1.0.0"))
        # The hotfix release bumps the same version line that the next release bumps.
        self.land_hotfix_pull_request(path="version.txt", content="1.0.1\n")
        self.assertEqual(self.backport().returncode, 0)
        self.git(self.operator, "push", "origin", "backport/hotfix-test:refs/heads/agent-main")
        self.tag_release("1.0.2")
        main_before = self.rev(self.origin, "main")

        result = self.promote("1.0.2")

        self.assert_refused(result, self.pr_branch("1.0.2"), main_before)


class PostHotfixPromotionTests(PromotionFixture):
    def setUp(self):
        super().setUp()
        self.build()
        self.commit_file(self.operator, "deps-template.txt", "deps-template\n", "initial template")
        self.commit_file(self.operator, "version.txt", "0.9.0\n", "initial version")
        self.commit_file(self.operator, "CHANGELOG.md", "old\n", "initial changelog")
        with self.main_accepts_pull_requests():
            self.git(self.operator, "push", "origin", "HEAD:main", "HEAD:agent-main")
        self.git(self.other, "fetch", "origin")
        self.git(self.other, "checkout", "-B", "hotfix", "origin/main")
        self.commit_file(self.other, "version.txt", "0.9.1\n", "hotfix version")
        self.commit_file(self.other, "CHANGELOG.md", "hotfix\n", "hotfix notes")

    def prepare_release(self, delete=False, clean_change=False, rename=False):
        if delete:
            self.git(self.other, "rm", "base.txt")
            self.git(self.other, "commit", "-m", "delete on main")
        if clean_change:
            self.commit_file(self.other, "main-only.txt", "unbackported\n", "main-only change")
        if rename:
            self.git(self.other, "mv", "deps-template.txt", "deps.lock")
            self.git(self.other, "commit", "-m", "rename template to lockfile on main")
        self.git(self.other, "push", "origin", "HEAD:refs/heads/hotfix/test")
        self.merge_pull_request("hotfix/test")
        self.sync_agent_main()
        if delete:
            self.commit_file(self.operator, "base.txt", "release edit\n", "edit on release")
        self.commit_file(self.operator, "CHANGELOG.md", "release including hotfix\n", "release notes")
        self.tag_release("1.0.0")
        self.git(self.operator, "fetch", "origin")

    def run_block(self, marker, release=None):
        body = section(RELEASING.read_text(encoding="utf-8"),
                       "#### Promoting the first release after a hotfix", 4)
        script = fenced_block(body, marker, "post-hotfix promotion")
        env = dict(self.env, release=release or self.release, tag="v1.0.0")
        return self_test_hang.run(["bash", "-o", "pipefail", "-c", script],
                                  step="post-hotfix promotion", cwd=self.operator,
                                  env=env, text=True, capture_output=True)

    def test_modify_delete_conflict_is_listed_even_when_tree_keeps_release_file(self):
        self.prepare_release(delete=True)
        result = self.run_block("git merge-tree --write-tree --name-only")
        self.assertEqual(result.returncode, 0, self.describe(result))
        conflicts, differences = result.stdout.split("Merged-tree differences:")
        self.assertIn("base.txt", conflicts.splitlines())
        self.assertIn("version.txt", conflicts.splitlines())
        self.assertIn("CHANGELOG.md", conflicts.splitlines())
        self.assertNotIn("base.txt", differences.splitlines())
        self.assertFalse(self.ref_exists("refs/heads/promote/v1.0.0"))

    def test_cleanly_merged_main_change_is_listed(self):
        self.prepare_release(clean_change=True)
        result = self.run_block("git merge-tree --write-tree --name-only")
        self.assertEqual(result.returncode, 0, self.describe(result))
        self.assertIn("main-only.txt", result.stdout.split("Merged-tree differences:")[1].splitlines())

    def test_cleanly_merged_main_rename_lists_both_paths(self):
        self.prepare_release(rename=True)
        for mode in ("true", "copies"):
            with self.subTest(diff_renames=mode):
                self.git(self.operator, "config", "diff.renames", mode)
                result = self.run_block("git merge-tree --write-tree --name-only")
                self.assertEqual(result.returncode, 0, self.describe(result))
                conflicts, differences = result.stdout.split("Merged-tree differences:")
                conflict_lines = conflicts.splitlines()
                difference_lines = differences.splitlines()
                self.assertNotIn("deps-template.txt", conflict_lines)
                self.assertNotIn("deps.lock", conflict_lines)
                self.assertIn("deps-template.txt", difference_lines)
                self.assertIn("deps.lock", difference_lines)

    def test_fatal_merge_tree_error_stops_check(self):
        self.prepare_release()
        result = self.run_block("git merge-tree --write-tree --name-only", release="missing-ref")
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertNotIn("Merged-tree differences:", result.stdout)

    def test_bookkeeping_conflicts_stop_promotion(self):
        self.prepare_release()
        before = self.push_log()
        result = self.promote("1.0.0")
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertEqual(self.push_log(), before)


class HotfixBookkeepingAlignmentTests(PromotionFixture):
    """The documented alignment makes the next exact-tag promotion merge clean."""

    def alignment(self, version):
        script = alignment_script(RELEASING.read_text(encoding="utf-8"), version)
        self.log_before = len(self.push_log())
        return self_test_hang.run(
            ["bash", "-o", "pipefail", "-c", script],
            step="bookkeeping alignment",
            cwd=self.operator,
            env=self.env,
            text=True,
            capture_output=True,
        )

    def land_divergent_bookkeeping(self, main_only=False, source_conflict=False):
        """Back-port hotfix bookkeeping, then tag a newer release that conflicts with it.

        Returns the newer release commit. `main_only` adds a file that exists only
        on main. `source_conflict` edits `feature.txt` on both sides.
        """
        self.build()
        self.sync_agent_main()
        self.commit_file(self.operator, "Cargo.toml", "0.1.0\n", "cargo 0.1.0")
        self.commit_file(self.operator, "CHANGELOG.md", "v0.1.0\n", "notes 0.1.0")
        self.git(self.operator, "push", "origin", "HEAD:agent-main")
        with self.main_accepts_pull_requests():
            self.git(self.operator, "push", "origin", "HEAD:main")

        self.commit_file(self.operator, "Cargo.toml", "0.2.0\n", "cargo 0.2.0")
        self.commit_file(self.operator, "CHANGELOG.md", "v0.2.0\n", "notes 0.2.0")
        self.commit_file(self.operator, "feature.txt", "shipped\n", "feature")
        self.git(self.operator, "tag", "-a", "v0.2.0", "-m", "release")
        self.git(self.operator, "push", "origin", "HEAD:agent-main")
        self.git(self.operator, "push", "origin", "v0.2.0")
        first = self.promote("0.2.0")
        self.assertEqual(first.returncode, 0, self.describe(first))
        self.merge_pull_request(self.pr_branch("0.2.0"))

        self.git(self.other, "fetch", "origin")
        self.git(self.other, "checkout", "-B", "hotfix", "origin/main")
        self.commit_file(self.other, "Cargo.toml", "0.2.1\n", "hotfix cargo")
        self.commit_file(self.other, "CHANGELOG.md", "v0.2.1 hotfix\n", "hotfix notes")
        self.git(self.other, "push", "origin", "HEAD:refs/heads/hotfix/book")
        self.merge_pull_request("hotfix/book")

        self.sync_agent_main()
        self.commit_file(self.operator, "Cargo.toml", "0.2.1\n", "backport cargo")
        self.commit_file(self.operator, "CHANGELOG.md", "v0.2.1 hotfix\n", "backport notes")
        self.git(self.operator, "push", "origin", "HEAD:agent-main")

        if main_only or source_conflict:
            self.git(self.other, "fetch", "origin")
            self.git(self.other, "checkout", "-B", "hotfix", "origin/main")
            if source_conflict:
                self.commit_file(self.other, "feature.txt", "main-side\n", "main feature")
            if main_only:
                self.commit_file(self.other, "extra.txt", "only-main\n", "main only")
            self.git(self.other, "push", "origin", "HEAD:refs/heads/hotfix/extra")
            self.merge_pull_request("hotfix/extra")
            self.sync_agent_main()

        self.commit_file(self.operator, "Cargo.toml", "0.3.0\n", "cargo 0.3.0")
        self.commit_file(self.operator, "CHANGELOG.md", "v0.3.0\nv0.2.1 hotfix\n", "notes 0.3.0")
        self.commit_file(self.operator, "feature.txt", "promoted\n", "feature update")
        release = self.rev(self.operator, "HEAD")
        self.git(self.operator, "tag", "-a", "v0.3.0", "-m", "release")
        self.git(self.operator, "push", "origin", "HEAD:agent-main")
        self.git(self.operator, "push", "origin", "v0.3.0")
        self.git(self.operator, "fetch", "origin")
        return release

    def test_alignment_refuses_unsupported_strategy_options_without_pushing(self):
        self.land_divergent_bookkeeping()
        before = self.push_log()
        branch_before = self.git(self.operator, "branch", "--show-current").stdout
        real_git = shutil.which("git", path=self.env["PATH"])
        self.assertIsNotNone(real_git)
        bin_dir = self.root / "old-git-bin"
        bin_dir.mkdir()
        stub = bin_dir / "git"
        stub.write_text(
            "#!/bin/sh\n"
            'if [ "$1" = merge-tree ]; then\n'
            '  for arg in "$@"; do\n'
            '    if [ "$arg" = -X ]; then echo "error: unknown switch X" >&2; exit 129; fi\n'
            "  done\n"
            "fi\n"
            f"exec {shlex.quote(real_git)} \"$@\"\n"
        )
        stub.chmod(0o755)
        self.env["PATH"] = f"{bin_dir}{os.pathsep}{self.env['PATH']}"

        result = self.alignment("0.3.0")

        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertIn("upgrade to Git 2.43 or later", result.stderr)
        self.assertNotIn("bookkeeping conflicts do not resolve", result.stderr)
        self.assertEqual(self.push_log(), before)
        self.assertEqual(self.git(self.operator, "branch", "--show-current").stdout, branch_before)
        self.assertFalse(self.ref_exists("refs/heads/align/v0.3.0"))

    def test_alignment_promotes_the_exact_tag(self):
        release = self.land_divergent_bookkeeping()
        refused = self.promote("0.3.0")
        self.assertNotEqual(refused.returncode, 0, self.describe(refused))
        self.assertFalse(self.ref_exists("refs/heads/promote/v0.3.0"))

        aligned = self.alignment("0.3.0")
        self.assertEqual(aligned.returncode, 0, self.describe(aligned))
        self.assertEqual(self.main_updates(), [], "alignment must not push main")
        self.assertTrue(self.ref_exists("refs/heads/align/v0.3.0"))
        self.assertNotEqual(self.rev(self.origin, "align/v0.3.0"), release)
        self.assertNotEqual(
            self.rev(self.origin, "align/v0.3.0^{tree}"),
            self.rev(self.origin, f"{release}^{{tree}}"),
        )
        self.merge_pull_request("align/v0.3.0")

        promoted = self.promote("0.3.0")
        self.assertEqual(promoted.returncode, 0, self.describe(promoted))
        self.assertEqual(self.rev(self.origin, self.pr_branch("0.3.0")), release)
        self.merge_pull_request(self.pr_branch("0.3.0"))
        self.assertEqual(self.rev(self.origin, "main^2"), release)
        self.assertEqual(
            self.rev(self.origin, "main^{tree}"),
            self.rev(self.origin, f"{release}^{{tree}}"),
        )
        check = self.postcheck("0.3.0")
        self.assertEqual(check.returncode, 0, self.describe(check))
        self.assertEqual(self.show(self.origin, "main:Cargo.toml"), "0.3.0\n")
        self.assertEqual(self.show(self.origin, "main:CHANGELOG.md"), "v0.3.0\nv0.2.1 hotfix\n")
        self.assertEqual(self.show(self.origin, "main:feature.txt"), "promoted\n")

        self.sync_agent_main()
        self.commit_file(self.operator, "Cargo.toml", "0.4.0\n", "cargo 0.4.0")
        self.commit_file(self.operator, "CHANGELOG.md", "v0.4.0\n", "notes 0.4.0")
        later = self.rev(self.operator, "HEAD")
        self.git(self.operator, "tag", "-a", "v0.4.0", "-m", "release")
        self.git(self.operator, "push", "origin", "HEAD:agent-main")
        self.git(self.operator, "push", "origin", "v0.4.0")
        later_promote = self.promote("0.4.0")
        self.assertEqual(later_promote.returncode, 0, self.describe(later_promote))
        self.assertEqual(self.rev(self.origin, self.pr_branch("0.4.0")), later)
        self.merge_pull_request(self.pr_branch("0.4.0"))
        self.assertEqual(self.rev(self.origin, "main^2"), later)
        self.assertEqual(
            self.rev(self.origin, "main^{tree}"),
            self.rev(self.origin, f"{later}^{{tree}}"),
        )

    def test_alignment_refuses_non_bookkeeping_conflict(self):
        self.land_divergent_bookkeeping(source_conflict=True)
        main_before = self.rev(self.origin, "main")
        result = self.alignment("0.3.0")
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertIn("refusing non-bookkeeping conflict: feature.txt", result.stderr)
        self.assertFalse(self.ref_exists("refs/heads/align/v0.3.0"))
        self.assertFalse(self.ref_exists("refs/heads/promote/v0.3.0"))
        self.assertEqual(self.rev(self.origin, "main"), main_before)
        refused = self.promote("0.3.0")
        self.assertNotEqual(refused.returncode, 0, self.describe(refused))

    def test_alignment_refuses_main_only_content(self):
        self.land_divergent_bookkeeping(main_only=True)
        main_before = self.rev(self.origin, "main")
        result = self.alignment("0.3.0")
        self.assertNotEqual(result.returncode, 0, self.describe(result))
        self.assertIn("do not resolve to the tagged tree", result.stderr)
        self.assertFalse(self.ref_exists("refs/heads/align/v0.3.0"))
        self.assertEqual(self.rev(self.origin, "main"), main_before)
        self.assertEqual(self.main_updates(), [])
        refused = self.promote("0.3.0")
        self.assertNotEqual(refused.returncode, 0, self.describe(refused))
        self.assertFalse(self.ref_exists("refs/heads/promote/v0.3.0"))


if __name__ == "__main__":
    unittest.main()

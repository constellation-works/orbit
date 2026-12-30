#!/usr/bin/env python3
"""Offline tests of release_candidate.py and of the workflow that calls it."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile
import textwrap
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
import self_test_hang
from guard_scratch import SCRATCH_ROOT

import release_candidate as candidate

try:
    import yaml
except ImportError:
    yaml = None

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/release/release_candidate.py"
WORKFLOW = ROOT / ".github/workflows/release.yml"
REPOSITORY = "offline/orbit"
RECIPE = "scripts/build/build-bundled-bwrap.sh"
SOURCES = ("bubblewrap-1.0.tar.xz", "libcap-2.0.tar.xz")
PINS = "".join(f"{prefix}_VERSION={version}\n{prefix}_SHA256="
               f"{hashlib.sha256(f'built {name}{chr(10)}'.encode()).hexdigest()}\n"
               for prefix, version, name in (("BWRAP", "1.0", SOURCES[0]),
                                             ("LIBCAP", "2.0", SOURCES[1])))


class Fixture(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="release-candidate-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.env = dict(PATH=os.environ["PATH"], LANG="C", TMPDIR=str(self.root),
                        PYTHONDONTWRITEBYTECODE="1", GIT_CONFIG_NOSYSTEM="1",
                        GIT_CONFIG_GLOBAL=os.devnull)

    def run_in(self, argv, cwd, step, **env):
        return self_test_hang.run(argv, step=step, cwd=cwd, env=dict(self.env, **env),
                                  text=True, capture_output=True)


class PlanTests(Fixture):
    def setUp(self):
        super().setUp()
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.git("init", "--quiet", "--initial-branch=agent-main")
        self.git("config", "user.name", "Test")
        self.git("config", "user.email", "test@example.com")
        self.commit = self.commit_version("1.2.3")
        self.head = self.commit_version("1.2.3", "later")
        self.git("update-ref", "refs/remotes/origin/agent-main", self.head)
        self.git("checkout", "--quiet", "--orphan", "elsewhere")
        self.stray = self.commit_version("1.2.3", "stray")
        self.git("checkout", "--quiet", "agent-main")

        self.api = self.root / "api.json"
        tools = self.root / "bin"
        tools.mkdir()
        gh = tools / "gh"
        gh.write_text(textwrap.dedent('''\
            #!/usr/bin/env python3
            import json
            import os
            import sys

            assert sys.argv[1:4] == ["api", "--paginate", "--slurp"], sys.argv
            answers = json.load(open(os.environ["FAKE_API"]))
            path, query = sys.argv[4].split("?")
            path = path.removeprefix("repos/offline/orbit/actions/")
            if path not in answers or query != "per_page=100":
                sys.exit("HTTP 502")
            pages = answers[path]
            print(json.dumps(pages if isinstance(pages, list) else [pages]))
            '''))
        gh.chmod(0o755)
        self.env.update(PATH=f"{tools}{os.pathsep}{self.env['PATH']}", FAKE_API=str(self.api))

    def git(self, *arguments):
        result = self.run_in(["git", *arguments], self.repo, "git")
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.strip()

    def commit_version(self, version, message="release"):
        (self.repo / "Cargo.toml").write_text(
            f'[workspace]\n\n[workspace.package]\nedition = "2024"\nversion = "{version}"\n')
        (self.repo / "note").write_text(message)
        self.git("add", "--all")
        self.git("commit", "--quiet", "--message", message)
        return self.git("rev-parse", "HEAD")

    def good_run(self, number=7, **changes):
        run = dict(id=number, display_title=f"release candidate 1.2.3 {self.commit}",
                   head_branch="agent-main", path=".github/workflows/release.yml",
                   event="workflow_dispatch", repository={"full_name": REPOSITORY},
                   head_repository={"full_name": REPOSITORY}, status="completed",
                   conclusion="success", head_sha=self.commit, run_attempt=1)
        run.update(changes)
        return run

    def good_artifact(self, number=7, **changes):
        artifact = dict(id=70, name="orbit-release-candidate", expired=False,
                        digest=f"sha256:{'d' * 64}", workflow_run={"id": number})
        artifact.update(changes)
        return artifact

    @staticmethod
    def page(key, items, total=None):
        return {key: items, "total_count": len(items) if total is None else total}

    def answer(self, runs, artifacts=None, number=7):
        artifacts = [self.good_artifact(number)] if artifacts is None else artifacts
        self.api.write_text(json.dumps({
            "workflows/release.yml/runs": self.page("workflow_runs", runs),
            f"runs/{number}/artifacts": self.page("artifacts", artifacts),
        }))

    def plan(self, event="push", **env):
        output = self.root / "output"
        output.write_text("")
        values = dict(GITHUB_EVENT_NAME=event, GITHUB_REPOSITORY=REPOSITORY,
                      GITHUB_REF="refs/heads/agent-main", GITHUB_REF_NAME="v1.2.3",
                      GITHUB_SHA=self.commit,
                      GITHUB_OUTPUT=str(output))
        values.update(env)
        result = self.run_in([sys.executable, str(SCRIPT), "plan"], self.repo, "plan", **values)
        outputs = dict(line.split("=", 1) for line in output.read_text().splitlines())
        if result.returncode:
            self.assertEqual(outputs, {}, "a refused plan publishes no outputs")
        return result, outputs

    def assert_refused(self, words, event="push", **env):
        result, _ = self.plan(event, **env)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(words, result.stderr)

    def test_a_tag_takes_a_fitting_candidate(self):
        self.answer([self.good_run()])
        result, outputs = self.plan()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(outputs, dict(mode="publish", build_cli="false", source="candidate",
                                       version="1.2.3", run_id="7", artifact_id="70"))

    def test_a_tag_builds_when_the_commit_has_no_candidate(self):
        other = self.good_run(display_title=f"release candidate 1.2.3 {self.head}")
        backfill = self.good_run(8, display_title="release")
        for runs in ([], [other, backfill]):
            self.answer(runs)
            result, outputs = self.plan()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((outputs["source"], outputs["build_cli"]), ("build", "true"))

    def test_each_wrong_value_of_a_candidate_run_is_refused(self):
        other = {"full_name": "fork/orbit"}
        for words, changes in (
            ("its title", dict(display_title=f"release candidate 1.2.4 {self.commit}")),
            ("its branch", dict(head_branch="main")),
            ("its workflow", dict(path=".github/workflows/other.yml")),
            ("its event", dict(event="push")),
            ("its repository", dict(repository=other)),
            ("its head repository", dict(head_repository=other)),
            ("its status", dict(status="in_progress")),
            ("its conclusion", dict(conclusion="failure")),
            ("its attempt", dict(run_attempt=2)),
            ("its attempt", dict(run_attempt=None)),
            ("its head commit", dict(head_sha=self.head)),
            ("its head commit", dict(head_sha="agent-main")),
            ("its head commit", dict(head_sha=None)),
        ):
            with self.subTest(words=words):
                self.answer([self.good_run(**changes)])
                self.assert_refused(words)

    def test_a_tag_off_agent_main_takes_no_candidate(self):
        self.answer([self.good_run(display_title=f"release candidate 1.2.3 {self.stray}",
                                   head_sha=self.stray)])
        self.assert_refused("is not on agent-main", GITHUB_SHA=self.stray)

    def test_each_wrong_artifact_is_refused(self):
        for words, artifacts in (
            ("holds 0", []),
            ("holds 0", [self.good_artifact(name="release-darwin-arm64")]),
            ("holds 2", [self.good_artifact(), self.good_artifact(id=71)]),
            ("expiry", [self.good_artifact(expired=True)]),
            ("artifact's run", [self.good_artifact(workflow_run={"id": 8})]),
            ("no sha256 digest", [self.good_artifact(digest=None)]),
        ):
            with self.subTest(words=words, artifacts=artifacts):
                self.answer([self.good_run()], artifacts)
                self.assert_refused(words)

    def test_the_newest_candidate_on_the_branch_decides(self):
        self.answer([self.good_run(), self.good_run(9, conclusion="cancelled")], number=9)
        self.assert_refused("run 9, does not fit")
        # A later start on another branch does not displace a good one.
        self.answer([self.good_run(), self.good_run(9, head_branch="topic",
                                                    conclusion="failure")])
        result, outputs = self.plan()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(outputs["run_id"], "7")

    def test_the_candidate_is_found_on_a_later_page(self):
        other = self.good_run(8, display_title="release")
        self.api.write_text(json.dumps({
            "workflows/release.yml/runs": [self.page("workflow_runs", [other], 2),
                                           self.page("workflow_runs", [self.good_run()], 2)],
            "runs/7/artifacts": self.page("artifacts", [self.good_artifact()]),
        }))
        result, outputs = self.plan()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(outputs["run_id"], "7")

    def test_a_list_that_may_be_cut_short_is_no_proof_of_none(self):
        other = self.good_run(8, display_title="release")
        for pages in ([self.page("workflow_runs", [other], 1001)],
                      [self.page("workflow_runs", [], 1)],
                      [self.page("workflow_runs", [other], 2),
                       self.page("workflow_runs", [other], 2)],
                      [self.page("workflow_runs", [other], 2),
                       self.page("workflow_runs", [], 1)],
                      [{"workflow_runs": []}], []):
            with self.subTest(pages=pages):
                self.api.write_text(json.dumps({"workflows/release.yml/runs": pages}))
                self.assert_refused("not certain to be complete")
        self.api.write_text(json.dumps({
            "workflows/release.yml/runs": self.page("workflow_runs", [self.good_run()]),
            "runs/7/artifacts": self.page("artifacts", [self.good_artifact()], 2),
        }))
        self.assert_refused("list of artifacts")

    def test_an_unanswered_question_stops_the_run(self):
        self.api.write_text("{}")
        self.assert_refused("gh api")
        self.assert_refused("the tag must be", GITHUB_REF_NAME="v1.2")

    def test_a_candidate_start(self):
        inputs = dict(INPUT_CANDIDATE_VERSION="1.2.3", INPUT_CANDIDATE_COMMIT=self.commit)
        result, outputs = self.plan("workflow_dispatch", **inputs)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((outputs["mode"], outputs["build_cli"], outputs["version"]),
                         ("candidate", "true", "1.2.3"))
        for words, changes in (
            ("start a release candidate on agent-main", dict(GITHUB_REF="refs/heads/topic")),
            ("start a release candidate on agent-main", dict(GITHUB_REF="refs/tags/agent-main")),
            ("without v", dict(INPUT_CANDIDATE_VERSION="v1.2.3")),
            # Only the commit the run was started on: not a short id, a ref, an
            # older or newer commit, or one from elsewhere.
            ("this run was started on", dict(INPUT_CANDIDATE_COMMIT=self.commit[:12])),
            ("this run was started on", dict(INPUT_CANDIDATE_COMMIT="agent-main")),
            ("this run was started on", dict(INPUT_CANDIDATE_COMMIT=self.head)),
            ("this run was started on", dict(INPUT_CANDIDATE_COMMIT=self.stray)),
            ("this run was started on", dict(GITHUB_SHA=self.head)),
            ("is version 1.2.3, not 1.2.4", dict(INPUT_CANDIDATE_VERSION="1.2.4")),
            ("give either tag", dict(INPUT_TAG="v1.2.3")),
            ("give either tag", dict(INPUT_CANDIDATE_COMMIT="")),
        ):
            with self.subTest(changes=changes):
                self.assert_refused(words, "workflow_dispatch", **dict(inputs, **changes))
        self.assert_refused("give either tag", "workflow_dispatch")

    def test_a_backfill_start(self):
        result, outputs = self.plan("workflow_dispatch", INPUT_TAG="v1.2.3",
                                    GITHUB_REF="refs/heads/topic")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((outputs["mode"], outputs["build_cli"], outputs["source"]),
                         ("backfill", "false", "none"))


class FileTests(Fixture):
    def setUp(self):
        super().setUp()
        self.recipe = self.root / "build.sh"
        self.recipe.write_text(PINS)
        self.dir = self.build()

    def build(self, desktop=True):
        root = Path(tempfile.mkdtemp(dir=self.root)) / "candidate"
        (root / "cli").mkdir(parents=True)
        for name in (*candidate.CLI_ASSETS, *SOURCES):
            (root / "cli" / name).write_text(f"built {name}\n")
        (root / "cli/orbit-version.txt").write_text("1.2.3\n")
        if desktop:
            (root / "desktop").mkdir()
            for name in candidate.DESKTOP_ASSETS:
                (root / "desktop" / name).write_text(f"built {name}\n")
        return root

    def call(self, command, root=None, desktop=True, **changes):
        values = dict(repository=REPOSITORY, commit="a" * 40, version="1.2.3", run_id="7",
                      recipe=str(self.recipe))
        if command == "record":
            values["run_attempt"] = "1"
        values.update(changes)
        argv = [sys.executable, str(SCRIPT), command, "--dir", str(root or self.dir),
                *(["--desktop"] if desktop else [])]
        for name, value in values.items():
            argv += [f"--{name.replace('_', '-')}", value]
        return self.run_in(argv, self.root, command)

    def recorded(self, **kwargs):
        root = self.build(**kwargs)
        result = self.call("record", root, **kwargs)
        self.assertEqual(result.returncode, 0, result.stderr)
        return root

    def assert_refused(self, result, words):
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(words, result.stderr)

    def test_a_recorded_candidate_verifies(self):
        for desktop in (True, False):
            root = self.recorded(desktop=desktop)
            result = self.call("verify", root, desktop=desktop)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_each_wrong_identity_is_refused(self):
        root = self.recorded()
        for name, value in (("repository", "fork/orbit"), ("commit", "b" * 40),
                            ("version", "1.2.4"), ("run_id", "8")):
            with self.subTest(name=name):
                self.assert_refused(self.call("verify", root, **{name: value}),
                                    f"record's {name} is")
        document = json.loads((root / "candidate.json").read_text())
        for name, value in (("run_attempt", 2), ("run_attempt", None), ("desktop", None)):
            with self.subTest(name=name, value=value):
                (root / "candidate.json").write_text(json.dumps(dict(document, **{name: value})))
                self.assert_refused(self.call("verify", root), f"record's {name} is")

    def test_only_a_first_attempt_is_recorded(self):
        self.assert_refused(self.call("record", run_attempt="2"), "is not re-run")
        self.assertFalse((self.dir / "candidate.json").exists())

    def test_the_tag_must_agree_on_desktop_bundles(self):
        for recorded in (True, False):
            with self.subTest(recorded=recorded):
                root = self.recorded(desktop=recorded)
                self.assert_refused(self.call("verify", root, desktop=not recorded),
                                    "record's desktop is")

    def test_the_sources_are_the_ones_the_build_script_pins(self):
        pins = candidate.pinned_sources(ROOT / RECIPE)
        self.assertEqual([name.split("-")[0] for name in pins], ["cli/bubblewrap", "cli/libcap"])
        for words, recipe in (("does not pin one bubblewrap", PINS.replace("BWRAP_V", "OLD_V")),
                              ("does not pin one libcap", PINS + "LIBCAP_VERSION=3.0\n")):
            with self.subTest(words=words):
                self.recipe.write_text(recipe)
                self.assert_refused(self.call("record"), words)

    def test_each_wrong_file_is_refused(self):
        asset = "cli/orbit-aarch64-apple-darwin.tar.gz"
        for words, damage in (
            ("does not match its recorded digest",
             lambda root: (root / asset).write_text("another build\n")),
            ("not the recorded ones", lambda root: (root / asset).unlink()),
            ("not the recorded ones", lambda root: (root / "cli/extra").write_text("extra\n")),
            ("an empty file", lambda root: (root / asset).write_text("")),
            ("holds a link", lambda root: (root / "cli/link").symlink_to("install.sh")),
            ("holds a folder", lambda root: (root / "other").mkdir()),
            ("cannot be read", lambda root: (root / "candidate.json").write_text("[]")),
            ("cannot be read", lambda root: (root / "candidate.json").unlink()),
        ):
            with self.subTest(words=words):
                root = self.recorded()
                damage(root)
                self.assert_refused(self.call("verify", root), words)

    def test_the_asset_list_must_be_complete_and_closed(self):
        for words, damage in (
            ("lacks cli/install.sh", lambda root: (root / "cli/install.sh").unlink()),
            ("lacks cli/libcap-2.0", lambda root: (root / "cli" / SOURCES[1]).unlink()),
            ("no asset: cli/libcap-2.1",
             lambda root: (root / "cli/libcap-2.1.tar.xz").write_text("another\n")),
            ("lacks cli/bubblewrap-1.0",
             lambda root: (root / "cli" / SOURCES[0]).rename(
                 root / "cli/bubblewrap-1.1.tar.xz")),
            ("not the source the build script pins",
             lambda root: (root / "cli" / SOURCES[0]).write_text("another source\n")),
            ("lacks desktop/", lambda root: (root / "desktop" / candidate.DESKTOP_ASSETS[0]).unlink()),
            ("no asset: cli/extra", lambda root: (root / "cli/extra").write_text("extra\n")),
            ("does not name version",
             lambda root: (root / "cli/orbit-version.txt").write_text("1.2.2\n")),
        ):
            with self.subTest(words=words):
                root = self.build()
                damage(root)
                self.assert_refused(self.call("record", root), words)
                self.assertFalse((root / "candidate.json").exists())
        # Bundles a run does not ship are no assets of it.
        self.assert_refused(self.call("record", desktop=False), "no asset: desktop/")


class _CIStr(str):
    """String matching GitHub Actions' case-insensitive == and != operators."""

    def __eq__(self, other):
        return (str.__eq__(self.casefold(), other.casefold())
                if isinstance(other, str) else NotImplemented)

    def __ne__(self, other):
        return (str.__ne__(self.casefold(), other.casefold())
                if isinstance(other, str) else NotImplemented)


@unittest.skipIf(yaml is None, "PyYAML not installed; the workflow guard skips locally without it")
class WorkflowTests(Fixture):
    def setUp(self):
        super().setUp()
        self.jobs = yaml.safe_load(WORKFLOW.read_text())["jobs"]

    def desktop_setting(self, desktop_release):
        output = self.root / "desktop-output"
        output.write_text("")
        script = self.step("plan", "Check desktop setting")["run"]
        result = self.run_in(["bash", "-c", script], self.root, "desktop setting",
                             DESKTOP_RELEASE=desktop_release, GITHUB_OUTPUT=str(output))
        self.assertEqual(result.returncode, 0, result.stderr)
        outputs = dict(line.split("=", 1) for line in output.read_text().splitlines())
        return outputs["enabled"]

    def ran(self, outputs, event="push", desktop_release="", failing=()):
        """The jobs GitHub would run: a skipped ancestor skips a job with no status function."""
        results, ancestors = {}, {}
        for name, job in self.jobs.items():
            needs = job.get("needs", [])
            needs = [needs] if isinstance(needs, str) else needs
            ancestors[name] = set(needs).union(*(ancestors[need] for need in needs))
            condition = " ".join(str(job.get("if", "True")).split())
            condition = condition.removeprefix("${{").removesuffix("}}").strip()
            guarded = "!cancelled()" in condition
            values = {"github.event_name": event, "github.ref": "",
                      "vars.ORBIT_DESKTOP_RELEASE": desktop_release}
            for need in needs:
                values[f"needs.{need}.result"] = results[need]
                if results[need] == "success":
                    for key, value in outputs.get(need, {}).items():
                        values[f"needs.{need}.outputs.{key}"] = value

            condition = condition.replace("!cancelled()", "True")
            condition = condition.replace("startsWith(github.ref, 'refs/tags/v')",
                                          str(event == "push"))
            condition = re.sub(r"\b(?:needs|github|vars)\.[\w.-]+",
                               lambda found: f"_ci({values.get(found[0], '')!r})", condition)
            condition = condition.replace("&&", " and ").replace("||", " or ")
            run = eval(condition, {"__builtins__": {}, "_ci": _CIStr})
            if not guarded:
                run = run and all(results[above] == "success" for above in ancestors[name])
            results[name] = ("failure" if name in failing else "success") if run else "skipped"
        return {name for name, result in results.items() if result != "skipped"}

    def outputs(self, mode="publish", source="build", macos="false", desktop_release=""):
        build = "true" if source == "build" and mode != "backfill" else "false"
        desktop = self.desktop_setting(desktop_release)
        return {"plan": dict(mode=mode, source=source, build_cli=build, desktop=desktop),
                "desktop-preflight": dict(enabled="true", macos=macos),
                "publish-release": dict(prerelease="false")}

    PUBLISHED = {"prepare-release", "verify-install", "publish-release", "bump-homebrew-tap",
                 "smoke-install-macos", "smoke-install-ubuntu",
                 "smoke-install-ubuntu-2204-bundled-bwrap"}
    DESKTOP = {"desktop-preflight", "publish-desktop"}
    BUILD = {"build-release", "build-bundled-bwrap"}

    def test_each_kind_of_run_runs_its_own_jobs(self):
        common = {"plan"} | self.PUBLISHED | self.DESKTOP
        self.assertEqual(self.ran(self.outputs()), common | self.BUILD | {"build-desktop"})
        self.assertEqual(self.ran(self.outputs(source="candidate")), common)
        self.assertEqual(self.ran(self.outputs(source="candidate", macos="true")), common)
        candidate_jobs = {"plan", "build-candidate-desktop", "candidate-install",
                          "record-candidate"} | self.BUILD
        for desktop_release in ("", "true", "False"):
            with self.subTest(ORBIT_DESKTOP_RELEASE=desktop_release):
                self.assertEqual(
                    self.ran(self.outputs("candidate", desktop_release=desktop_release),
                             "workflow_dispatch", desktop_release),
                    candidate_jobs)
        self.assertEqual(
            self.ran(self.outputs("candidate", desktop_release="false"),
                     "workflow_dispatch", "false"),
            candidate_jobs - {"build-candidate-desktop"})
        self.assertEqual(self.ran(self.outputs("backfill", "none"), "workflow_dispatch"),
                         {"plan", "build-desktop"} | self.DESKTOP)

    def test_a_refusal_stops_everything_after_it(self):
        self.assertEqual(self.ran(self.outputs(), failing=("plan",)), {"plan"})
        # A candidate the desktop plan refuses reaches no signing job; a run that
        # builds does not depend on that plan.
        ran = self.ran(self.outputs(source="candidate", macos="true"),
                       failing=("desktop-preflight",))
        self.assertEqual(ran, {"plan", "desktop-preflight"})
        ran = self.ran(self.outputs(), failing=("desktop-preflight",))
        self.assertLessEqual({"prepare-release", "publish-release"}, ran)
        self.assertFalse(ran & {"build-desktop", "publish-desktop"})
        ran = self.ran(self.outputs(source="candidate"), failing=("prepare-release",))
        self.assertEqual(ran, {"plan", "desktop-preflight", "prepare-release"})
        ran = self.ran(self.outputs("candidate"), "workflow_dispatch",
                       failing=("candidate-install",))
        self.assertNotIn("record-candidate", ran)

    def test_a_candidate_run_names_no_secret_and_writes_nothing(self):
        for name in self.ran(self.outputs("candidate"), "workflow_dispatch"):
            text = json.dumps(self.jobs[name])
            self.assertNotIn("secrets.", text, name)
            self.assertNotIn('"write"', json.dumps(self.jobs[name].get("permissions", {})), name)

    def test_a_tag_run_that_would_build_macos_refuses_a_candidate(self):
        script = self.jobs["desktop-preflight"]["steps"][0]["run"]
        apple = {name: "set" for name in re.findall(r"APPLE_[A-Z_]+", script)}
        self.assertEqual(len(apple), 6)
        for refused, source, desktop_release, secrets in (
            (True, "candidate", "", apple),
            (False, "candidate", "", {}),
            (False, "candidate", "", dict(list(apple.items())[1:])),
            (False, "candidate", "false", apple),
            (True, "candidate", "False", apple),
            (False, "candidate", "False", {}),
            (False, "build", "", apple),
        ):
            with self.subTest(source=source, desktop_release=desktop_release,
                              secrets=len(secrets)):
                output = self.root / "output"
                output.write_text("")
                result = self.run_in(
                    ["bash", "-c", script], self.root, "preflight", SOURCE=source,
                    EVENT_NAME="push", GITHUB_REF_NAME="v1.2.3", GITHUB_OUTPUT=str(output),
                    DESKTOP_RELEASE=desktop_release, **secrets)
                self.assertEqual(result.returncode, 1 if refused else 0, result.stderr)
                if refused:
                    self.assertIn("no signed macOS bundle", result.stderr)
                    self.assertEqual(output.read_text(), "")
                else:
                    outputs = dict(line.split("=", 1) for line in output.read_text().splitlines())
                    self.assertEqual(outputs["enabled"],
                                     "false" if desktop_release == "false" else "true")

    def test_candidate_desktop_builds_as_the_release_does(self):
        release, own = self.jobs["build-desktop"], self.jobs["build-candidate-desktop"]
        steps = {step.get("name", step.get("uses")): step for step in release["steps"]}
        for step in own["steps"][1:-1]:
            name = step.get("name", step.get("uses"))
            self.assertEqual(step, steps[name], name)
        linux = [step for step in release["steps"]
                 if "Linux" in step.get("name", "") or "runner.os == 'Linux'" in step.get("if", "")]
        for step in linux:
            self.assertIn(step, own["steps"])
        self.assertEqual(own["env"]["TAURI_CLI_VERSION"], release["env"]["TAURI_CLI_VERSION"])
        planned = self.jobs["desktop-preflight"]["steps"][0]["run"]
        legs = own["strategy"]["matrix"]["include"]
        self.assertEqual(len(legs), 2)
        for leg in legs:
            self.assertIn(json.dumps(leg, separators=(",", ":")), planned)

    def test_only_the_shared_desktop_build_names_a_checkout_ref(self):
        # Only the shared build-desktop job checks out a tag ref, for fresh tag
        # builds and manual backfills. Candidate jobs check out the run commit
        # so an input cannot execute arbitrary code on the default branch.
        named = {
            name: [step["with"]["ref"] for step in job.get("steps", [])
                   if step.get("uses", "").startswith("actions/checkout@")
                   and "ref" in step.get("with", {})]
            for name, job in self.jobs.items()
        }
        named = {name: refs for name, refs in named.items() if refs}
        self.assertEqual(named, {"build-desktop": ["refs/tags/${{ needs.desktop-preflight.outputs.tag }}"]})
        self.assertIn("build-desktop", self.ran(self.outputs()))
        self.assertIn("build-desktop", self.ran(self.outputs("backfill", "none"), "workflow_dispatch"))
        self.assertNotIn("build-desktop", self.ran(self.outputs(source="candidate")))
        candidate_jobs = self.ran(self.outputs("candidate"), "workflow_dispatch")
        self.assertFalse(candidate_jobs & set(named))

    def test_a_candidate_run_uses_no_cache(self):
        # On the default branch a saved cache reaches every later tag run.
        for name in self.ran(self.outputs("candidate"), "workflow_dispatch"):
            for step in self.jobs[name]["steps"]:
                self.assertNotIn("cache", step.get("uses", "").lower(), name)

    def step(self, job, name):
        return next(step for step in self.jobs[job]["steps"] if step.get("name") == name)

    def test_the_asset_lists_match_what_is_signed(self):
        signed = self.step("prepare-release", "Generate checksums")["run"]
        self.assertEqual(tuple(re.search(r"expected_assets=\((.*?)\)", signed, re.S)[1].split()),
                         candidate.CLI_ASSETS)
        published = self.step("publish-desktop", "Publish desktop assets")["run"]
        for name in candidate.DESKTOP_ASSETS:
            self.assertIn(name, published)

    def test_the_workflow_steps_record_and_check_one_candidate(self):
        for desktop_release in ("", "false", "False", "true"):
            with self.subTest(ORBIT_DESKTOP_RELEASE=desktop_release):
                desktop = self.desktop_setting(desktop_release)
                expected = "false" if desktop_release == "false" else "true"
                self.assertEqual(desktop, expected)
                work = Path(tempfile.mkdtemp(dir=self.root))
                shutil.copytree(ROOT / "scripts/release", work / "scripts/release")
                (work / "install.sh").write_text("installer\n")
                (work / RECIPE).parent.mkdir(parents=True, exist_ok=True)
                (work / RECIPE).write_text(PINS)
                (work / "candidate/cli").mkdir(parents=True)
                for name in (*candidate.CLI_ASSETS, *SOURCES):
                    if name not in ("install.sh", "orbit-version.txt"):
                        (work / "candidate/cli" / name).write_text(f"built {name}\n")
                if desktop == "true":
                    (work / "candidate/desktop").mkdir()
                    for name in candidate.DESKTOP_ASSETS:
                        (work / "candidate/desktop" / name).write_text(f"built {name}\n")
                env = dict(VERSION="1.2.3", RUN_ID="7", GITHUB_RUN_ID="7",
                           GITHUB_RUN_ATTEMPT="1", GITHUB_SHA="a" * 40,
                           GITHUB_REPOSITORY=REPOSITORY, DESKTOP=desktop)
                for job, name in (("record-candidate", "Record the candidate"),
                                  ("prepare-release", "Check the release candidate")):
                    script = self.step(job, name)["run"]
                    result = self.run_in(["bash", "-e", "-o", "pipefail", "-c", script], work,
                                         name, **env)
                    self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual((work / "dist/install.sh").read_text(), "installer\n")
                self.assertEqual(sorted(path.name for path in (work / "dist").iterdir()),
                                 sorted((*candidate.CLI_ASSETS, *SOURCES)))


if __name__ == "__main__":
    unittest.main()
